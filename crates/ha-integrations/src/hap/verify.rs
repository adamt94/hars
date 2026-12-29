//! Pair-verify: a paired controller and an accessory show each other that
//! they hold the keys they exchanged when they were paired, and agree on
//! the keys of a session.

use super::tlv::{self, Tlv};
use super::{Error, derive, session};
use ring::aead::Aad;
use ring::agreement::{EphemeralPrivateKey, UnparsedPublicKey, X25519, agree_ephemeral};
use ring::rand::SystemRandom;
use ring::signature::{ED25519, Ed25519KeyPair, UnparsedPublicKey as Verifier};
use serde_json::{Map, Value};

/// What pairing left with the controller, as Home Assistant keeps it in
/// the entry's data.
#[derive(Clone)]
pub(crate) struct Pairing {
    pub accessory_id: String,
    accessory_key: Vec<u8>,
    pub controller_id: String,
    /// The Ed25519 seed of the controller's own key.
    controller_secret: Vec<u8>,
}

pub(super) fn unhex(text: &str) -> Option<Vec<u8>> {
    let digits = text.as_bytes();
    (digits.len() % 2 == 0).then_some(())?;
    let digit = |b: &u8| char::from(*b).to_digit(16).map(|d| d as u8);
    digits
        .chunks_exact(2)
        .map(|pair| Some(digit(&pair[0])? << 4 | digit(&pair[1])?))
        .collect()
}

impl Pairing {
    pub fn parse(data: &Map<String, Value>) -> Option<Self> {
        let text = |key: &str| data.get(key).and_then(Value::as_str);
        Some(Self {
            accessory_id: text("AccessoryPairingID")?.to_owned(),
            accessory_key: unhex(text("AccessoryLTPK")?)?,
            controller_id: text("iOSPairingId")?.to_owned(),
            controller_secret: unhex(text("iOSDeviceLTSK")?)?,
        })
    }
}

/// The keys of a session's two directions.
#[derive(Debug, PartialEq)]
pub(crate) struct Keys {
    pub to_accessory: [u8; 32],
    pub to_controller: [u8; 32],
}

impl Keys {
    pub fn new(shared: &[u8]) -> Self {
        let key = |info: &[u8]| derive(shared, b"Control-Salt", info);
        Self {
            to_accessory: key(b"Control-Write-Encryption-Key"),
            to_controller: key(b"Control-Read-Encryption-Key"),
        }
    }
}

fn invalid(why: impl Into<String>) -> Error {
    Error::Disconnected(why.into())
}

pub(super) fn seal(key: &[u8; 32], name: &[u8; 8], mut text: Vec<u8>) -> Option<Vec<u8>> {
    let key = session::key(key)?;
    key.seal_in_place_append_tag(session::nonce(*name), Aad::empty(), &mut text)
        .ok()?;
    Some(text)
}

pub(super) fn open(key: &[u8; 32], name: &[u8; 8], mut sealed: Vec<u8>) -> Option<Vec<u8>> {
    let key = session::key(key)?;
    let text = key.open_in_place(session::nonce(*name), Aad::empty(), &mut sealed);
    text.ok().map(|text| text.to_vec())
}

/// The key that covers the handshake's own messages.
pub(super) fn handshake_key(shared: &[u8]) -> [u8; 32] {
    derive(
        shared,
        b"Pair-Verify-Encrypt-Salt",
        b"Pair-Verify-Encrypt-Info",
    )
}

/// `handle_state_step`: an accessory that names no state is let off.
fn step(reply: &Tlv, expected: u8) -> Result<(), Error> {
    let Some(state) = reply.get(tlv::STATE) else {
        return Ok(());
    };
    if state != [expected] {
        return Err(invalid(format!(
            "Expected state {expected} but got {state:?}"
        )));
    }
    let why = match reply.get(tlv::ERROR) {
        None => return Ok(()),
        Some([tlv::ERROR_AUTHENTICATION]) => {
            return Err(Error::Auth(format!("step {expected}")));
        }
        Some([3]) => "Backoff",
        Some([4]) => "MaxPeers",
        Some([5]) => "MaxTries",
        Some([6]) => "Unavailable",
        Some([7]) => "Busy",
        Some(_) => "Invalid",
    };
    Err(invalid(format!("step {expected}: {why}")))
}

/// The controller's side.
pub(crate) struct Verify {
    secret: EphemeralPrivateKey,
    public: Vec<u8>,
}

impl Verify {
    /// The first message to `POST /pair-verify`.
    pub fn start() -> Result<(Self, Vec<u8>), Error> {
        let no_key = |_| invalid("No random key");
        let secret =
            EphemeralPrivateKey::generate(&X25519, &SystemRandom::new()).map_err(no_key)?;
        let public = secret.compute_public_key().map_err(no_key)?;
        let public = public.as_ref().to_vec();
        let first = tlv::encode(&[(tlv::STATE, &[1]), (tlv::PUBLIC_KEY, &public)]);
        Ok((Self { secret, public }, first))
    }

    /// The second message, and the session's keys if [`Verify::done`] then
    /// finds nothing wrong with the reply to it.
    pub fn answer(self, reply: &[u8], pairing: &Pairing) -> Result<(Vec<u8>, Keys), Error> {
        let expected = [tlv::STATE, tlv::PUBLIC_KEY, tlv::ENCRYPTED_DATA];
        let reply = Tlv::decode(reply, &expected).ok_or_else(|| invalid("M2: cut short"))?;
        step(&reply, 2)?;
        let missing = |what: &str| invalid(format!("M2: Missing {what}"));
        let theirs = reply.get(tlv::PUBLIC_KEY);
        let theirs = theirs.ok_or_else(|| missing("public key"))?;
        let sealed = reply.get(tlv::ENCRYPTED_DATA);
        let sealed = sealed.ok_or_else(|| missing("encrypted data"))?;
        let peer = UnparsedPublicKey::new(&X25519, theirs);
        let shared = agree_ephemeral(self.secret, &peer, <[u8]>::to_vec);
        let shared = shared.map_err(|_| invalid("M2: not a public key"))?;
        let last = answer(&shared, &self.public, theirs, sealed, pairing)?;
        Ok((last, Keys::new(&shared)))
    }

    pub fn done(reply: &[u8]) -> Result<(), Error> {
        let reply = Tlv::decode(reply, &[tlv::STATE, tlv::ERROR]);
        step(&reply.ok_or_else(|| invalid("M4: cut short"))?, 4)
    }
}

/// Checks the accessory's proof and makes the controller's.
fn answer(
    shared: &[u8],
    ours: &[u8],
    theirs: &[u8],
    sealed: &[u8],
    pairing: &Pairing,
) -> Result<Vec<u8>, Error> {
    let key = handshake_key(shared);
    let text = open(&key, b"PV-Msg02", sealed.to_vec()).ok_or_else(|| invalid("step 3"))?;
    let proof = Tlv::decode(&text, &[]).ok_or_else(|| invalid("M2: cut short"))?;
    let missing = |what: &str| invalid(format!("M2: Encrypted data did not contain {what}"));
    let id = proof.get(tlv::IDENTIFIER);
    let id = id.ok_or_else(|| missing("identifier"))?;
    let signature = proof.get(tlv::SIGNATURE);
    let signature = signature.ok_or_else(|| missing("signature"))?;
    if id != pairing.accessory_id.as_bytes() {
        return Err(invalid("step 3: another accessory answered"));
    }
    Verifier::new(&ED25519, &pairing.accessory_key)
        .verify(&[theirs, id, ours].concat(), signature)
        .map_err(|_| invalid("step 3: wrong signature"))?;

    let id = pairing.controller_id.as_bytes();
    let secret = Ed25519KeyPair::from_seed_unchecked(&pairing.controller_secret)
        .map_err(|_| invalid("The entry's key is not one"))?;
    let signature = secret.sign(&[ours, id, theirs].concat());
    let proof = tlv::encode(&[(tlv::IDENTIFIER, id), (tlv::SIGNATURE, signature.as_ref())]);
    let sealed = seal(&key, b"PV-Msg03", proof).ok_or_else(|| invalid("step 3"))?;
    Ok(tlv::encode(&[
        (tlv::STATE, &[3]),
        (tlv::ENCRYPTED_DATA, &sealed),
    ]))
}

#[cfg(test)]
mod tests {
    use super::super::session::Half;
    use super::*;

    fn hex(v: &Value) -> Vec<u8> {
        unhex(v.as_str().unwrap()).unwrap()
    }

    /// A handshake between aiohomekit's controller and HAP-python's
    /// accessory (`scripts/vectors/homekit.py`), and the session after it.
    #[test]
    fn verify_and_session_match_aiohomekit() {
        let v: Value = serde_json::from_str(include_str!("vectors/verify.json")).unwrap();
        let pairing = Pairing::parse(v["pairing"].as_object().unwrap()).unwrap();
        let shared = hex(&v["shared"]);
        let m1 = Tlv::decode(&hex(&v["m1"]), &[]).unwrap();
        let m2 = Tlv::decode(&hex(&v["m2"]), &[]).unwrap();
        let ours = m1.get(tlv::PUBLIC_KEY).unwrap();
        let theirs = m2.get(tlv::PUBLIC_KEY).unwrap();
        let sealed = m2.get(tlv::ENCRYPTED_DATA).unwrap();
        let m3 = answer(&shared, ours, theirs, sealed, &pairing).unwrap();
        assert_eq!(m3, hex(&v["m3"]));
        Verify::done(&hex(&v["m4"])).unwrap();

        let keys = Keys::new(&shared);
        let mut out = Half::new(&keys.to_accessory).unwrap();
        for sent in v["sent"].as_array().unwrap() {
            assert_eq!(out.seal(&hex(&sent[0])).unwrap(), hex(&sent[1]));
        }
        let mut back = Half::new(&keys.to_controller).unwrap();
        let (mut buffer, mut text) = (Vec::new(), Vec::new());
        // In pieces that don't fall in with the blocks.
        for part in hex(&v["received"][1]).chunks(700) {
            buffer.extend(part);
            back.open(&mut buffer, &mut text).unwrap();
        }
        assert_eq!(text, hex(&v["received"][0]));
        assert!(buffer.is_empty());

        // Another accessory at the address, or one with another key.
        let mut other = v["pairing"].as_object().unwrap().clone();
        other["AccessoryPairingID"] = "11:22:33:44:55:66".into();
        let other = Pairing::parse(&other).unwrap();
        assert!(answer(&shared, ours, theirs, sealed, &other).is_err());
        let mut other = v["pairing"].as_object().unwrap().clone();
        other["AccessoryLTPK"] = other["iOSDeviceLTPK"].clone();
        let other = Pairing::parse(&other).unwrap();
        assert!(answer(&shared, ours, theirs, sealed, &other).is_err());
        let mut sealed = sealed.to_vec();
        sealed[0] ^= 1;
        assert!(answer(&shared, ours, theirs, &sealed, &pairing).is_err());
    }

    #[test]
    fn a_pairing_the_accessory_forgot_is_an_authentication_error() {
        let forgot = Verify::done(&[tlv::STATE, 1, 4, tlv::ERROR, 1, 2]);
        assert_eq!(forgot, Err(Error::Auth("step 4".into())));
        let busy = Verify::done(&[tlv::STATE, 1, 4, tlv::ERROR, 1, 7]);
        assert!(matches!(busy, Err(Error::Disconnected(_))));
        // Some accessories leave the state out.
        assert_eq!(Verify::done(&[]), Ok(()));
    }
}
