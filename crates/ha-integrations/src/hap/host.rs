//! The accessory's side of a pairing: whom it is paired with, and what it
//! answers to `/pair-setup`, `/pair-verify` and `/pairings` (HAP-python
//! 5.0.0's `State`, `AccessoryEncoder` and `HAPServerHandler`, Apache-2.0).

use super::derive;
use super::setup::hex;
use super::srp;
use super::tlv::{self, Tlv};
use super::verify::{Keys, handshake_key, open, seal, unhex};
use ring::agreement::{EphemeralPrivateKey, UnparsedPublicKey, X25519, agree_ephemeral};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey as Verifier};
use serde_json::{Map, Value, json};
use std::time::Duration;
use tokio::time::Instant;

/// `MAX_CONFIG_VERSION`.
const MOST_VERSION: u64 = 65535;
const ADMIN: u8 = 1;

/// A controller's id: a UUID, whatever its case and hyphens.
type Uuid = [u8; 16];

fn uuid(id: &[u8]) -> Option<Uuid> {
    let text = std::str::from_utf8(id).ok()?.replace('-', "");
    unhex(&text)?.try_into().ok()
}

/// A controller's key, if it is as long as one.
fn public_key(bytes: &[u8]) -> Option<Vec<u8>> {
    (bytes.len() == 32).then(|| bytes.to_vec())
}

/// `XX:XX:XX:XX:XX:XX`.
fn is_mac(text: &str) -> bool {
    let mut pairs = 0;
    text.split(':').all(|pair| {
        pairs += 1;
        pair.len() == 2 && pair.bytes().all(|b| b.is_ascii_hexdigit())
    }) && pairs == 6
}

/// As Python writes it.
fn hyphens(id: &Uuid) -> String {
    let h = hex(id);
    let [a, b, c, d, e] = [&h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]];
    format!("{a}-{b}-{c}-{d}-{e}")
}

#[derive(Clone)]
pub(crate) struct Controller {
    pub id: Uuid,
    /// The id as the controller itself wrote it.
    raw: Option<Vec<u8>>,
    key: Vec<u8>,
    permissions: u8,
    /// Which pairing it is: another when it is paired anew.
    since: u64,
}

/// A controller by its pairing: a session ends with the one it began with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Who {
    id: Uuid,
    since: u64,
}

#[cfg(test)]
impl Who {
    pub fn any(n: u8) -> Self {
        Self {
            id: [n; 16],
            since: 0,
        }
    }
}

/// A pair-setup under way, which belongs to a connection.
pub(crate) struct Trying {
    srp: srp::Server,
    /// The secret both have, once the controller showed that it does.
    key: Option<[u8; 64]>,
}

impl Trying {
    /// Its first step, and the answer. It takes some milliseconds.
    pub fn new(code: &str) -> Option<(Self, Vec<u8>)> {
        let salt = random();
        let srp = srp::Server::new(code, salt, random())?;
        let answer = tlv::encode(&[
            (tlv::STATE, &[2]),
            (tlv::SALT, &salt),
            (tlv::PUBLIC_KEY, &srp.public),
        ]);
        Some((Self { srp, key: None }, answer))
    }

    /// The second: the answer to a controller that knows the code. It takes
    /// some milliseconds.
    pub fn agree(&mut self, public: &[u8], proof: &[u8]) -> Option<Vec<u8>> {
        let (key, proof) = self.srp.agree(public, proof)?;
        self.key = Some(key);
        Some(tlv::encode(&[(tlv::STATE, &[4]), (tlv::PROOF, &proof)]))
    }
}

/// How often the bridge may be tried by those it isn't paired with, all
/// together. HAP-python has no such limit.
pub(crate) struct Door {
    /// Wrong codes in a row.
    wrong: u32,
    closed_until: Option<Instant>,
    /// Setups that may be started now.
    left: u32,
    filled: Instant,
}

/// Setups that may be started at once, and one more each second.
const STARTS: u32 = 10;
/// Wrong codes before it takes longer with each.
const MISTAKES: u32 = 5;
const LONGEST_WAIT: Duration = Duration::from_secs(60);

impl Door {
    pub fn new(now: Instant) -> Self {
        Self {
            wrong: 0,
            closed_until: None,
            left: STARTS,
            filled: now,
        }
    }

    /// Whether a code may be tried.
    pub fn open(&self, now: Instant) -> bool {
        self.closed_until.is_none_or(|until| until <= now)
    }

    /// Whether a setup may be started, which counts.
    pub fn start(&mut self, now: Instant) -> bool {
        let more = now.duration_since(self.filled).as_secs();
        if more > 0 {
            self.filled += Duration::from_secs(more);
            let more = u32::try_from(more).unwrap_or(STARTS);
            self.left = self.left.saturating_add(more).min(STARTS);
        }
        let may = self.open(now) && self.left > 0;
        self.left -= u32::from(may);
        may
    }

    pub fn tried(&mut self, right: bool, now: Instant) {
        self.wrong = if right { 0 } else { self.wrong + 1 };
        if let Some(more) = self.wrong.checked_sub(MISTAKES) {
            let wait = Duration::from_secs(1 << more.min(6)).min(LONGEST_WAIT);
            self.closed_until = Some(now + wait);
        }
    }
}

/// The accessory's keys, and whom it is paired with: what its `.state` file
/// has.
pub(crate) struct Host {
    pub mac: String,
    /// `XXX-XX-XXX`: another each time it starts.
    pub code: String,
    pub setup_id: String,
    pair: Ed25519KeyPair,
    seed: [u8; 32],
    pub controllers: Vec<Controller>,
    pub version: u64,
    pub hash: Option<String>,
    /// The last pairing's [`Who::since`].
    since: u64,
}

/// The request makes no sense: HTTP 500.
#[derive(Debug, PartialEq)]
pub(crate) struct Nonsense;

/// An answer, and whom it is paired with from then on, if that changed.
/// It counts once it is written down.
pub(crate) type Answer = Result<(Vec<u8>, Option<Vec<Controller>>), Nonsense>;

pub(crate) fn refuse(state: u8, why: u8) -> Vec<u8> {
    tlv::encode(&[(tlv::STATE, &[state]), (tlv::ERROR, &[why])])
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    // Without the system's random numbers there is no safe way on.
    #[allow(clippy::expect_used)]
    SystemRandom::new().fill(&mut bytes).expect("random bytes");
    bytes
}

/// `n` of these characters.
fn pick(from: &[u8], n: usize) -> String {
    use rand::seq::IndexedRandom;
    let mut rng = rand::rng();
    let one = |_| char::from(from.choose(&mut rng).copied().unwrap_or(b'0'));
    (0..n).map(one).collect()
}

fn setup_key(secret: &[u8; 64], what: &str) -> [u8; 32] {
    let (salt, info) = (
        format!("Pair-Setup-{what}-Salt"),
        format!("Pair-Setup-{what}-Info"),
    );
    derive(secret, salt.as_bytes(), info.as_bytes())
}

/// The first half of a pair-verify, which belongs to a connection.
pub(crate) struct Verifying {
    shared: Vec<u8>,
    theirs: Vec<u8>,
    ours: Vec<u8>,
}

impl Controller {
    pub fn who(&self) -> Who {
        Who {
            id: self.id,
            since: self.since,
        }
    }
}

/// `remove_paired_client`: with the last administrator all go.
fn without(all: &[Controller], id: &Uuid) -> Vec<Controller> {
    let left = all.iter().filter(|c| c.id != *id);
    let left: Vec<_> = left.cloned().collect();
    match left.iter().any(|c| c.permissions & ADMIN != 0) {
        true => left,
        false => Vec::new(),
    }
}

impl Host {
    pub fn new() -> Option<Self> {
        let digits = pick(b"0123456789ABCDEF", 12);
        let pairs = digits.as_bytes().chunks(2).map(String::from_utf8_lossy);
        let mac = pairs.collect::<Vec<_>>().join(":");
        Self::with(mac, random())
    }

    fn with(mac: String, seed: [u8; 32]) -> Option<Self> {
        let code = pick(b"0123456789", 8);
        Some(Self {
            mac,
            code: format!("{}-{}-{}", &code[..3], &code[3..5], &code[5..]),
            setup_id: pick(b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ", 4),
            pair: Ed25519KeyPair::from_seed_unchecked(&seed).ok()?,
            seed,
            controllers: Vec::new(),
            version: 1,
            hash: None,
            since: 0,
        })
    }

    /// `AccessoryEncoder.load_into`.
    pub fn load(file: &Value) -> Option<Self> {
        let map = |key: &str| file.get(key).and_then(Value::as_object);
        let seed = unhex(file.get("private_key")?.as_str()?)?;
        let mac = file.get("mac")?.as_str().filter(|mac| is_mac(mac))?;
        let mut this = Self::with(mac.to_owned(), seed.try_into().ok()?)?;
        let public = unhex(file.get("public_key")?.as_str()?)?;
        if public != this.pair.public_key().as_ref() {
            // Controllers know it by this one.
            return None;
        }
        this.version = file.get("config_version")?.as_u64()?;
        let hash = file.get("accessories_hash").and_then(Value::as_str);
        this.hash = hash.map(str::to_owned);
        let properties = match file.get("client_properties") {
            None => None,
            // One that is damaged gives nobody rights.
            Some(all) => Some(all.as_object()?),
        };
        let raw = map("client_uuid_to_bytes");
        for (id, key) in map("paired_clients")? {
            let permissions = match properties {
                // Before there were any, all were administrators.
                None => u64::from(ADMIN),
                Some(all) => {
                    let of = all.get(id).and_then(|p| p.get("permissions"));
                    of.and_then(Value::as_u64).unwrap_or(0)
                }
            };
            let raw = raw.and_then(|r| r.get(id)).and_then(Value::as_str);
            this.controllers.push(Controller {
                id: uuid(id.as_bytes())?,
                raw: raw.and_then(unhex),
                key: public_key(&unhex(key.as_str()?)?)?,
                permissions: permissions as u8,
                since: 0,
            });
        }
        Some(this)
    }

    /// `AccessoryEncoder.persist`.
    pub fn to_json(&self) -> Value {
        self.with_controllers(&self.controllers)
    }

    /// The file it is to have when it is paired with these.
    pub fn with_controllers(&self, controllers: &[Controller]) -> Value {
        let mut clients = Map::new();
        let mut properties = Map::new();
        let mut raw = Map::new();
        for c in controllers {
            let id = hyphens(&c.id);
            clients.insert(id.clone(), hex(&c.key).into());
            properties.insert(id.clone(), json!({"permissions": c.permissions}));
            if let Some(bytes) = &c.raw {
                raw.insert(id, hex(bytes).into());
            }
        }
        json!({
            "mac": self.mac,
            "config_version": self.version,
            "paired_clients": clients,
            "client_properties": properties,
            "accessories_hash": self.hash,
            "client_uuid_to_bytes": raw,
            "private_key": hex(&self.seed),
            "public_key": hex(self.pair.public_key().as_ref()),
        })
    }

    pub fn paired(&self) -> bool {
        !self.controllers.is_empty()
    }

    /// `set_accessories_hash`: whether what it serves isn't what it was.
    pub fn serves(&mut self, hash: String) -> bool {
        if self.hash.as_ref() == Some(&hash) {
            return false;
        }
        self.hash = Some(hash);
        self.version = match self.version + 1 {
            next if next > MOST_VERSION => 1,
            next => next,
        };
        true
    }

    /// From now on it is paired with these.
    pub fn pair_with(&mut self, mut all: Vec<Controller>) {
        for c in all.iter_mut().filter(|c| c.raw.is_none()) {
            // One may have said how it writes its id meanwhile.
            let now = self.controllers.iter().find(|now| now.who() == c.who());
            c.raw = now.and_then(|now| now.raw.clone());
        }
        self.controllers = all;
    }

    fn is_admin(&self, who: &Who) -> bool {
        let of = self.controllers.iter().find(|c| c.who() == *who);
        of.is_some_and(|c| c.permissions & ADMIN != 0)
    }

    /// Whether it is still the pairing it was.
    pub fn knows(&self, who: &Who) -> bool {
        self.controllers.iter().any(|c| c.who() == *who)
    }

    /// Those it is paired with, and this one.
    pub fn and(
        &mut self,
        id: &[u8],
        key: &[u8],
        permissions: u8,
    ) -> Result<Vec<Controller>, Nonsense> {
        let mut all = self.controllers.clone();
        let raw = Some(id.to_vec());
        let id = uuid(id).ok_or(Nonsense)?;
        self.since += 1;
        let mut new = Controller {
            id,
            raw,
            key: public_key(key).ok_or(Nonsense)?,
            permissions,
            since: self.since,
        };
        match all.iter_mut().find(|c| c.id == id) {
            Some(there) => {
                if there.key == new.key {
                    // Only what it may do changes.
                    new.since = there.since;
                }
                *there = new;
            }
            None => all.push(new),
        }
        Ok(all)
    }

    /// The last step of a pair-setup, in which each gets the other's key.
    pub fn exchange(&mut self, trying: Option<&Trying>, sealed: &[u8]) -> Answer {
        if self.paired() {
            // Another was faster.
            return Ok((refuse(6, tlv::ERROR_UNAVAILABLE), None));
        }
        let refused = Ok((refuse(6, tlv::ERROR_AUTHENTICATION), None));
        let Some(secret) = trying.and_then(|t| t.key) else {
            return refused;
        };
        let key = setup_key(&secret, "Encrypt");
        let Some(said) = open(&key, b"PS-Msg05", sealed.to_vec()) else {
            return refused;
        };
        let said = Tlv::decode(&said, &[]).ok_or(Nonsense)?;
        let need = |kind| said.get(kind).ok_or(Nonsense);
        let (id, theirs) = (need(tlv::IDENTIFIER)?, need(tlv::PUBLIC_KEY)?);
        let says = setup_key(&secret, "Controller-Sign");
        Verifier::new(&ED25519, theirs)
            .verify(&[&says, id, theirs].concat(), need(tlv::SIGNATURE)?)
            .map_err(|_| Nonsense)?;

        let says = setup_key(&secret, "Accessory-Sign");
        let (mac, ours) = (self.mac.as_bytes(), self.pair.public_key().as_ref());
        let signature = self.pair.sign(&[&says, mac, ours].concat());
        let reply = tlv::encode(&[
            (tlv::IDENTIFIER, mac),
            (tlv::PUBLIC_KEY, ours),
            (tlv::SIGNATURE, signature.as_ref()),
        ]);
        let sealed = seal(&key, b"PS-Msg06", reply).ok_or(Nonsense)?;
        let controllers = self.and(id, theirs, ADMIN)?;
        let answer = tlv::encode(&[(tlv::STATE, &[6]), (tlv::ENCRYPTED_DATA, &sealed)]);
        Ok((answer, Some(controllers)))
    }

    /// The first message to `POST /pair-verify`.
    pub fn verify(&self, theirs: &[u8]) -> Result<(Vec<u8>, Verifying), Nonsense> {
        let secret =
            EphemeralPrivateKey::generate(&X25519, &SystemRandom::new()).map_err(|_| Nonsense)?;
        let ours = secret.compute_public_key().map_err(|_| Nonsense)?;
        let ours = ours.as_ref().to_vec();
        let peer = UnparsedPublicKey::new(&X25519, theirs);
        let shared = agree_ephemeral(secret, &peer, <[u8]>::to_vec).map_err(|_| Nonsense)?;
        let mac = self.mac.as_bytes();
        let signature = self.pair.sign(&[&ours, mac, theirs].concat());
        let proof = tlv::encode(&[(tlv::IDENTIFIER, mac), (tlv::SIGNATURE, signature.as_ref())]);
        let sealed = seal(&handshake_key(&shared), b"PV-Msg02", proof).ok_or(Nonsense)?;
        let answer = tlv::encode(&[
            (tlv::STATE, &[2]),
            (tlv::ENCRYPTED_DATA, &sealed),
            (tlv::PUBLIC_KEY, &ours),
        ]);
        let theirs = theirs.to_vec();
        Ok((
            answer,
            Verifying {
                shared,
                theirs,
                ours,
            },
        ))
    }

    /// The second: who the controller is, and the keys of its session.
    /// `Ok(None)` if it isn't one it is paired with. The flag says that its
    /// way to write its id was news.
    pub fn verified(
        &mut self,
        half: &Verifying,
        sealed: &[u8],
    ) -> Result<Option<(Who, Keys, bool)>, Nonsense> {
        let key = handshake_key(&half.shared);
        let Some(said) = open(&key, b"PV-Msg03", sealed.to_vec()) else {
            return Ok(None);
        };
        let said = Tlv::decode(&said, &[]).ok_or(Nonsense)?;
        let raw = said.get(tlv::IDENTIFIER).ok_or(Nonsense)?;
        let id = uuid(raw).ok_or(Nonsense)?;
        let Some(known) = self.controllers.iter_mut().find(|c| c.id == id) else {
            tracing::warn!("A controller asked for a session without being paired");
            return Ok(None);
        };
        let signed = [&half.theirs, raw, &half.ours].concat();
        let signature = said.get(tlv::SIGNATURE).unwrap_or_default();
        let checked = Verifier::new(&ED25519, &known.key).verify(&signed, signature);
        if checked.is_err() {
            return Ok(None);
        }
        let news = known.raw.is_none();
        known.raw.get_or_insert_with(|| raw.to_vec());
        Ok(Some((known.who(), Keys::new(&half.shared), news)))
    }

    /// `POST /pairings` from this controller.
    pub fn manage(&mut self, from: &Who, sent: &[u8]) -> Answer {
        if !self.is_admin(from) {
            return Ok((refuse(2, tlv::ERROR_AUTHENTICATION), None));
        }
        let sent = Tlv::decode(sent, &[]).ok_or(Nonsense)?;
        let need = |kind| sent.get(kind).ok_or(Nonsense);
        let mut answer = vec![(tlv::STATE, vec![2])];
        let mut changed = None;
        match *need(tlv::METHOD)?.first().ok_or(Nonsense)? {
            tlv::ADD_PAIRING => {
                let &[permissions] = need(tlv::PERMISSIONS)? else {
                    return Err(Nonsense);
                };
                let (id, key) = (need(tlv::IDENTIFIER)?, need(tlv::PUBLIC_KEY)?);
                changed = Some(self.and(id, key, permissions)?);
            }
            tlv::REMOVE_PAIRING => {
                let id = uuid(need(tlv::IDENTIFIER)?).ok_or(Nonsense)?;
                // One it doesn't know is gone too.
                if self.controllers.iter().any(|c| c.id == id) {
                    changed = Some(without(&self.controllers, &id));
                }
            }
            tlv::LIST_PAIRINGS => {
                for (i, c) in self.controllers.iter().enumerate() {
                    if i > 0 {
                        answer.push((tlv::SEPARATOR, Vec::new()));
                    }
                    // iOS unpairs from one that writes its id in lower case.
                    let id = c.raw.clone();
                    let id = id.unwrap_or_else(|| hyphens(&c.id).to_uppercase().into_bytes());
                    answer.push((tlv::IDENTIFIER, id));
                    answer.push((tlv::PUBLIC_KEY, c.key.clone()));
                    answer.push((tlv::PERMISSIONS, vec![c.permissions & ADMIN]));
                }
            }
            _ => return Err(Nonsense),
        }
        let answer: Vec<_> = answer.iter().map(|(k, v)| (*k, v.as_slice())).collect();
        Ok((tlv::encode(&answer), changed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn guessing_takes_longer_with_each_wrong_code() {
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut door = Door::new(start);
        for _ in 0..4 {
            door.tried(false, start);
            assert!(door.open(start));
        }
        // One already begun has to wait too.
        door.tried(false, start);
        assert!(!door.open(start) && door.open(at(1)));
        for _ in 0..20 {
            door.tried(false, start);
        }
        assert!(!door.open(at(59)) && door.open(at(60)));
        assert!(!door.start(at(59)) && door.start(at(60)));
        door.tried(true, at(60));
        door.tried(false, at(60));
        assert!(door.open(at(60)));

        // Starting costs time too, so that is limited as well.
        let mut door = Door::new(start);
        assert_eq!((0..100).filter(|_| door.start(start)).count(), 10);
        assert!(door.start(at(1)) && !door.start(at(1)));
        assert_eq!((0..100).filter(|_| door.start(at(500))).count(), 10);
    }

    #[test]
    fn a_pairing_made_anew_is_another() {
        let mut host = Host::new().unwrap();
        let (a, b) = ([b'1'; 32], [b'2'; 32]);
        host.controllers = host.and(&a, &[1; 32], ADMIN).unwrap();
        let first = host.controllers[0].who();
        host.controllers = host.and(&b, &[2; 32], 0).unwrap();
        // More rights are no new pairing; another key is.
        let second = host.controllers[1].who();
        assert!(!host.is_admin(&second));
        host.controllers = host.and(&b, &[2; 32], ADMIN).unwrap();
        assert!(host.is_admin(&second));
        host.controllers = host.and(&b, &[3; 32], ADMIN).unwrap();
        assert!(!host.knows(&second) && !host.is_admin(&second));
        // Nor is one that left the same when it comes back.
        host.controllers = without(&host.controllers, &first.id);
        assert!(!host.knows(&first));
        host.controllers = host.and(&a, &[1; 32], ADMIN).unwrap();
        assert!(!host.knows(&first));
        // What is learnt while a change is written stays.
        host.controllers[0].raw = None;
        let new = host.and(&a, &[1; 32], ADMIN).unwrap();
        let mut new: Vec<_> = [&host.controllers[0], &new[1]].map(Clone::clone).into();
        new[0].permissions = 0;
        host.controllers[0].raw = Some(b.to_vec());
        host.pair_with(new);
        assert_eq!(host.controllers[0].raw.as_deref(), Some(&b[..]));
        // With the last administrator all go.
        host.controllers = host.and(&b, &[3; 32], 0).unwrap();
        assert!(without(&host.controllers, &first.id).is_empty());
    }

    #[test]
    fn a_damaged_file_is_no_pairing() {
        let mut host = Host::new().unwrap();
        host.controllers = host.and(&[b'1'; 32], &[1; 32], 0).unwrap();
        let file = host.to_json();
        let who = |host: &Host| host.controllers[0].who();
        assert!(!host.is_admin(&who(&host)));
        let again = Host::load(&file).unwrap();
        assert!(!again.is_admin(&who(&again)));
        for damaged in [json!(null), json!([]), json!("x")] {
            let mut file = file.clone();
            file["client_properties"] = damaged;
            assert!(Host::load(&file).is_none());
        }
        for (key, damaged) in [
            ("mac", "\u{e9}12345"),
            ("mac", "00:11:22:33:44"),
            ("mac", "00:11:22:33:44:5\u{e9}"),
            ("private_key", &"01".repeat(32)),
            ("public_key", &"01".repeat(32)),
        ] {
            let mut file = file.clone();
            file[key] = damaged.into();
            assert!(Host::load(&file).is_none(), "{key} {damaged}");
        }
        // Before there were any, all were administrators.
        let mut older = file.clone();
        older.as_object_mut().unwrap().remove("client_properties");
        let older = Host::load(&older).unwrap();
        assert!(older.is_admin(&who(&older)));
        for key in ["", "0101", &"01".repeat(33)] {
            let mut file = file.clone();
            let all = file["paired_clients"].as_object_mut().unwrap();
            all.values_mut().for_each(|k| *k = key.into());
            assert!(Host::load(&file).is_none(), "{key}");
            assert!(host.and(&[b'2'; 32], key.as_bytes(), 0).is_err());
        }
    }
}
