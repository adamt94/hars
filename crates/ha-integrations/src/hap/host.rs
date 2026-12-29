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

/// `MAX_CONFIG_VERSION`.
const MOST_VERSION: u64 = 65535;
const ADMIN: u8 = 1;

/// A controller's id: a UUID, whatever its case and hyphens.
pub(crate) type Uuid = [u8; 16];

fn uuid(id: &[u8]) -> Option<Uuid> {
    let text = std::str::from_utf8(id).ok()?.replace('-', "");
    unhex(&text)?.try_into().ok()
}

/// As Python writes it.
fn hyphens(id: &Uuid) -> String {
    let h = hex(id);
    let [a, b, c, d, e] = [&h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]];
    format!("{a}-{b}-{c}-{d}-{e}")
}

pub(crate) struct Controller {
    pub id: Uuid,
    /// The id as the controller itself wrote it.
    raw: Option<Vec<u8>>,
    key: Vec<u8>,
    permissions: u8,
}

/// A pair-setup under way.
struct Trying {
    srp: srp::Server,
    /// The secret both have, once the controller showed that it does.
    key: Option<[u8; 64]>,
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
    trying: Option<Trying>,
}

/// The request makes no sense: HTTP 500.
#[derive(Debug, PartialEq)]
pub(crate) struct Nonsense;

/// An answer, and whether whom it is paired with changed.
type Answer = Result<(Vec<u8>, bool), Nonsense>;

fn refuse(state: u8, why: u8) -> Vec<u8> {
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
            trying: None,
        })
    }

    /// `AccessoryEncoder.load_into`.
    pub fn load(file: &Value) -> Option<Self> {
        let map = |key: &str| file.get(key).and_then(Value::as_object);
        let seed = unhex(file.get("private_key")?.as_str()?)?;
        let mut this = Self::with(file.get("mac")?.as_str()?.to_owned(), seed.try_into().ok()?)?;
        this.version = file.get("config_version")?.as_u64()?;
        let hash = file.get("accessories_hash").and_then(Value::as_str);
        this.hash = hash.map(str::to_owned);
        let properties = map("client_properties");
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
                key: unhex(key.as_str()?)?,
                permissions: permissions as u8,
            });
        }
        Some(this)
    }

    /// `AccessoryEncoder.persist`.
    pub fn to_json(&self) -> Value {
        let mut clients = Map::new();
        let mut properties = Map::new();
        let mut raw = Map::new();
        for c in &self.controllers {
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

    fn is_admin(&self, id: &Uuid) -> bool {
        let of = self.controllers.iter().find(|c| c.id == *id);
        of.is_some_and(|c| c.permissions & ADMIN != 0)
    }

    pub fn knows(&self, id: &Uuid) -> bool {
        self.controllers.iter().any(|c| c.id == *id)
    }

    fn add(&mut self, id: &[u8], key: &[u8], permissions: u8) -> Result<(), Nonsense> {
        let raw = Some(id.to_vec());
        let id = uuid(id).ok_or(Nonsense)?;
        let new = Controller {
            id,
            raw,
            key: key.to_vec(),
            permissions,
        };
        match self.controllers.iter_mut().find(|c| c.id == id) {
            Some(there) => *there = new,
            None => self.controllers.push(new),
        }
        Ok(())
    }

    /// `remove_paired_client`: with the last administrator all go.
    fn remove(&mut self, id: &Uuid) {
        self.controllers.retain(|c| c.id != *id);
        if !self.controllers.iter().any(|c| c.permissions & ADMIN != 0) {
            self.controllers.clear();
        }
    }

    /// `POST /pair-setup`.
    pub fn set_up(&mut self, sent: &[u8]) -> Answer {
        if self.paired() {
            return Ok((refuse(2, tlv::ERROR_UNAVAILABLE), false));
        }
        let sent = Tlv::decode(sent, &[]).ok_or(Nonsense)?;
        let need = |kind| sent.get(kind).ok_or(Nonsense);
        match need(tlv::STATE)? {
            [1] => {
                let salt = random();
                let srp = srp::Server::new(&self.code, salt, random()).ok_or(Nonsense)?;
                let answer = tlv::encode(&[
                    (tlv::STATE, &[2]),
                    (tlv::SALT, &salt),
                    (tlv::PUBLIC_KEY, &srp.public),
                ]);
                self.trying = Some(Trying { srp, key: None });
                Ok((answer, false))
            }
            [3] => {
                let trying = self.trying.as_mut().ok_or(Nonsense)?;
                let (public, proof) = (need(tlv::PUBLIC_KEY)?, need(tlv::PROOF)?);
                let agreed = trying.srp.agree(public, proof);
                trying.key = agreed.map(|(key, _)| key);
                let answer = match agreed {
                    Some((_, proof)) => tlv::encode(&[(tlv::STATE, &[4]), (tlv::PROOF, &proof)]),
                    // Most likely the code was wrong.
                    None => refuse(4, tlv::ERROR_AUTHENTICATION),
                };
                Ok((answer, false))
            }
            [5] => self.exchange(need(tlv::ENCRYPTED_DATA)?),
            _ => Err(Nonsense),
        }
    }

    /// The last step of a pair-setup, in which each gets the other's key.
    fn exchange(&mut self, sealed: &[u8]) -> Answer {
        let refused = Ok((refuse(6, tlv::ERROR_AUTHENTICATION), false));
        let Some(secret) = self.trying.as_ref().and_then(|t| t.key) else {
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
        self.add(id, theirs, ADMIN)?;
        self.trying = None;
        let answer = tlv::encode(&[(tlv::STATE, &[6]), (tlv::ENCRYPTED_DATA, &sealed)]);
        Ok((answer, true))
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
    ) -> Result<Option<(Uuid, Keys, bool)>, Nonsense> {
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
        Ok(Some((id, Keys::new(&half.shared), news)))
    }

    /// `POST /pairings` from the controller with this id.
    pub fn manage(&mut self, from: &Uuid, sent: &[u8]) -> Answer {
        if !self.is_admin(from) {
            return Ok((refuse(2, tlv::ERROR_AUTHENTICATION), false));
        }
        let sent = Tlv::decode(sent, &[]).ok_or(Nonsense)?;
        let need = |kind| sent.get(kind).ok_or(Nonsense);
        let mut answer = vec![(tlv::STATE, vec![2])];
        let mut changed = false;
        match *need(tlv::METHOD)?.first().ok_or(Nonsense)? {
            tlv::ADD_PAIRING => {
                let &[permissions] = need(tlv::PERMISSIONS)? else {
                    return Err(Nonsense);
                };
                self.add(need(tlv::IDENTIFIER)?, need(tlv::PUBLIC_KEY)?, permissions)?;
                changed = true;
            }
            tlv::REMOVE_PAIRING => {
                let id = uuid(need(tlv::IDENTIFIER)?).ok_or(Nonsense)?;
                // One it doesn't know is gone too.
                changed = self.knows(&id);
                if changed {
                    self.remove(&id);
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
