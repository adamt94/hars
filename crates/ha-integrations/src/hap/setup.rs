//! Pair-setup: a controller and an accessory exchange the keys of a
//! pairing, which only one who knows the accessory's setup code can
//! (`perform_pair_setup_part1` and `perform_pair_setup_part2`).

use super::client::{dial, plain};
use super::srp;
use super::tlv::{self, Tlv};
use super::verify::{open, seal};
use super::{Error, derive};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde_json::{Map, Value, json};
use std::fmt::Write;
use tokio::net::TcpStream;

/// Why there is no pairing (aiohomekit's exceptions).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The setup code is wrong, for one.
    Authentication,
    Busy,
    MaxTries,
    MaxPeers,
    /// It is paired already.
    Unavailable,
    /// It can't be reached, or didn't answer.
    Disconnected,
    /// Its answer ends within an item's head.
    Cut,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub kind: Kind,
    pub why: String,
}

fn no(kind: Kind, why: impl Into<String>) -> Refusal {
    let why = why.into();
    Refusal { kind, why }
}

fn other(why: impl Into<String>) -> Refusal {
    no(Kind::Other, why)
}

/// `repr(bytearray(bytes))`, which aiohomekit's messages have.
fn repr(bytes: &[u8]) -> String {
    let quote = match bytes.contains(&b'\'') && !bytes.contains(&b'"') {
        true => '"',
        false => '\'',
    };
    let mut out = format!("bytearray(b{quote}");
    for byte in bytes {
        match *byte {
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b if char::from(b) == quote => _ = write!(out, "\\{quote}"),
            b @ b' '..=b'~' => out.push(b.into()),
            b => _ = write!(out, "\\x{b:02x}"),
        }
    }
    out + &format!("{quote})")
}

/// `TLV.decode_bytes`, and what it raises.
fn decode(bytes: &[u8], expected: &[u8]) -> Result<Tlv, Refusal> {
    if let Some(reply) = Tlv::decode(bytes, expected) {
        return Ok(reply);
    }
    let mut rest = bytes;
    while let [_, length, value @ ..] = rest {
        let Some(next) = value.get(usize::from(*length)..) else {
            return Err(other(format!(
                "Not enough data for length {length} while decoding '{}'",
                repr(bytes)
            )));
        };
        rest = next;
    }
    Err(no(Kind::Cut, "pop from empty bytearray"))
}

/// `handle_state_step`: an accessory that names no state is let off.
fn step(reply: &Tlv, expected: u8) -> Result<(), Refusal> {
    let Some(state) = reply.get(tlv::STATE) else {
        return Ok(());
    };
    let wanted = repr(&[expected]);
    if state != [expected] {
        let got = repr(state);
        return Err(other(format!("Exepected state {wanted} but got {got}")));
    }
    let kind = match reply.get(tlv::ERROR) {
        None => return Ok(()),
        Some([tlv::ERROR_AUTHENTICATION]) => Kind::Authentication,
        Some([4]) => Kind::MaxPeers,
        Some([5]) => Kind::MaxTries,
        Some([6]) => Kind::Unavailable,
        Some([7]) => Kind::Busy,
        Some(_) => Kind::Other,
    };
    Err(no(kind, format!("step {wanted}")))
}

/// The connection it is said over, opened again if it was lost while the
/// user was looking for the code.
struct Line {
    hosts: Vec<String>,
    port: u16,
    open: Option<(TcpStream, String)>,
}

impl Line {
    async fn post(&mut self, body: &[u8]) -> Result<Vec<u8>, Refusal> {
        // Nothing comes unasked: one with something to read has ended.
        let still = |(stream, _): &(TcpStream, String)| {
            let read = stream.try_read(&mut [0]);
            read.is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock)
        };
        let gone = |e: Error| no(Kind::Disconnected, e.to_string());
        let (mut stream, host) = match self.open.take().filter(still) {
            Some(open) => open,
            None => dial(&self.hosts, self.port).await.map_err(gone)?,
        };
        let reply = plain(&mut stream, &host, "/pair-setup", body).await;
        let (status, reply) = reply.map_err(gone)?;
        if !(400..500).contains(&status) {
            self.open = Some((stream, host));
        }
        Ok(reply)
    }
}

/// A pairing half made: the accessory waits for its setup code, which it
/// may show now.
pub(crate) struct Setup {
    line: Line,
    salt: Vec<u8>,
    public: Vec<u8>,
}

impl Setup {
    pub async fn start(hosts: Vec<String>, port: u16, with_auth: bool) -> Result<Self, Refusal> {
        let mut line = Line {
            hosts,
            port,
            open: None,
        };
        let first = tlv::encode(&[(tlv::STATE, &[1]), (tlv::METHOD, &[u8::from(with_auth)])]);
        let reply = line.post(&first).await?;
        let expected = [tlv::STATE, tlv::ERROR, tlv::PUBLIC_KEY, tlv::SALT];
        let reply = decode(&reply, &expected)?;
        step(&reply, 2)?;
        let need = |kind, what| {
            let found = reply.get(kind).map(<[u8]>::to_vec);
            found.ok_or_else(|| other(format!("M2: Accessory did not send {what}")))
        };
        let public = need(tlv::PUBLIC_KEY, "public key")?;
        let salt = need(tlv::SALT, "salt")?;
        Ok(Self { line, salt, public })
    }

    /// The keys, as Home Assistant keeps them in an entry's data. The code
    /// is of the form `XXX-XX-XXX`.
    pub async fn finish(&mut self, code: &str) -> Result<Map<String, Value>, Refusal> {
        let mut ours = [0; 16];
        let mut seed = [0; 32];
        let random = SystemRandom::new();
        let filled = random.fill(&mut ours).and(random.fill(&mut seed));
        filled.map_err(|_| other("No random key"))?;
        let id = crate::switchbot_cloud::api::uuid4();
        let mut talk = Talk::new(code, &self.salt, &self.public, ours, seed, &id)?;
        let reply = self.line.post(&talk.third()).await?;
        let fifth = talk.fifth(&reply)?;
        let reply = self.line.post(&fifth).await?;
        talk.pairing(&reply)
    }
}

/// What the controller says once it has the code.
struct Talk {
    srp: srp::Client,
    seed: [u8; 32],
    pair: Ed25519KeyPair,
    id: String,
    /// The key that covers the last two messages.
    key: [u8; 32],
}

impl Talk {
    fn new(
        code: &str,
        salt: &[u8],
        public: &[u8],
        ours: [u8; 16],
        seed: [u8; 32],
        id: &str,
    ) -> Result<Self, Refusal> {
        let srp = srp::Client::new(code, salt, public, ours);
        let srp = srp.ok_or_else(|| other("M2: not a public key"))?;
        let pair = Ed25519KeyPair::from_seed_unchecked(&seed);
        Ok(Self {
            key: derive(
                &srp.key,
                b"Pair-Setup-Encrypt-Salt",
                b"Pair-Setup-Encrypt-Info",
            ),
            srp,
            seed,
            pair: pair.map_err(|_| other("No random key"))?,
            id: id.to_owned(),
        })
    }

    fn third(&self) -> Vec<u8> {
        tlv::encode(&[
            (tlv::STATE, &[3]),
            (tlv::PUBLIC_KEY, &self.srp.public),
            (tlv::PROOF, &self.srp.proof),
        ])
    }

    fn fifth(&mut self, reply: &[u8]) -> Result<Vec<u8>, Refusal> {
        let expected = [tlv::STATE, tlv::ERROR, tlv::PROOF, tlv::ENCRYPTED_DATA];
        let reply = decode(reply, &expected)?;
        step(&reply, 4)?;
        let proof = reply.get(tlv::PROOF);
        let proof = proof.ok_or_else(|| other("M5: not an error or a proof"))?;
        if !self.srp.agrees(proof) {
            return Err(no(Kind::Authentication, "Step #5: wrong proof!"));
        }
        let says = derive(
            &self.srp.key,
            b"Pair-Setup-Controller-Sign-Salt",
            b"Pair-Setup-Controller-Sign-Info",
        );
        let (id, public) = (self.id.as_bytes(), self.pair.public_key().as_ref());
        let signature = self.pair.sign(&[&says, id, public].concat());
        let said = tlv::encode(&[
            (tlv::IDENTIFIER, id),
            (tlv::PUBLIC_KEY, public),
            (tlv::SIGNATURE, signature.as_ref()),
        ]);
        let sealed = seal(&self.key, b"PS-Msg05", said).ok_or_else(|| other("step 5"))?;
        Ok(tlv::encode(&[
            (tlv::STATE, &[5]),
            (tlv::ENCRYPTED_DATA, &sealed),
        ]))
    }

    fn pairing(&self, reply: &[u8]) -> Result<Map<String, Value>, Refusal> {
        let expected = [tlv::STATE, tlv::ERROR, tlv::ENCRYPTED_DATA];
        let reply = decode(reply, &expected)?;
        step(&reply, 6)?;
        let sealed = reply.get(tlv::ENCRYPTED_DATA);
        let sealed = sealed.ok_or_else(|| other("M6: Encrypted data not sent be accessory"))?;
        let said = open(&self.key, b"PS-Msg06", sealed.to_vec()).ok_or_else(|| other("step 7"))?;
        let said = decode(&said, &[])?;
        let need = |kind, what| {
            let found = said.get(kind);
            found.ok_or_else(|| other(format!("Accessory did not send {what}")))
        };
        let signature = need(tlv::SIGNATURE, "signature")?;
        let id = need(tlv::IDENTIFIER, "identifier")?;
        let public = need(tlv::PUBLIC_KEY, "public key")?;
        let says = derive(
            &self.srp.key,
            b"Pair-Setup-Accessory-Sign-Salt",
            b"Pair-Setup-Accessory-Sign-Info",
        );
        UnparsedPublicKey::new(&ED25519, public)
            .verify(&[&says, id, public].concat(), signature)
            .map_err(|_| other("step #7"))?;
        let id = std::str::from_utf8(id).map_err(|e| other(e.to_string()))?;
        let data = json!({
            "AccessoryPairingID": id,
            "AccessoryLTPK": hex(public),
            "iOSPairingId": self.id,
            "iOSDeviceLTSK": hex(&self.seed),
            "iOSDeviceLTPK": hex(self.pair.public_key().as_ref()),
        });
        Ok(data.as_object().cloned().unwrap_or_default())
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        _ = write!(out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::verify::unhex;
    use super::*;

    /// `vectors/setup.json`: whole pairings of aiohomekit's controller with
    /// HAP-python's accessory.
    #[test]
    fn pairings_match_aiohomekit() {
        let v: Value = serde_json::from_str(include_str!("vectors/setup.json")).unwrap();
        for case in v.as_array().unwrap() {
            let hex = |v: &Value| unhex(v.as_str().unwrap()).unwrap();
            let message = |i: usize, side: usize| hex(&case["messages"][i][side]);
            let method = u8::from(case["with_auth"] == true);
            let first = tlv::encode(&[(tlv::STATE, &[1]), (tlv::METHOD, &[method])]);
            assert_eq!(first, message(0, 0));
            let second = Tlv::decode(&message(0, 1), &[]).unwrap();
            let salt = second.get(tlv::SALT).unwrap();
            let public = second.get(tlv::PUBLIC_KEY).unwrap();
            let id = case["result"]["iOSPairingId"].as_str().unwrap();
            let secret = hex(&case["secret"]).try_into().unwrap();
            let seed = hex(&case["seed"]).try_into().unwrap();
            let talk = |code: &str| Talk::new(code, salt, public, secret, seed, id).unwrap();
            let mut right = talk(case["pin"].as_str().unwrap());
            assert_eq!(right.third(), message(1, 0));
            assert_eq!(right.fifth(&message(1, 1)).unwrap(), message(2, 0));
            let data = right.pairing(&message(2, 1)).unwrap();
            assert_eq!(Value::Object(data), case["result"]);

            // Of another code, neither believes the other.
            let mut wrong = talk("031-45-155");
            assert_ne!(wrong.third(), message(1, 0));
            let why = wrong.fifth(&message(1, 1)).unwrap_err();
            assert_eq!(why.kind, Kind::Authentication);
            // Nor one that made its message up.
            let mut last = message(2, 1);
            *last.last_mut().unwrap() ^= 1;
            assert_eq!(right.pairing(&last).unwrap_err(), other("step 7"));
        }
        // Numbers with which anyone would agree.
        for zero in [&[0; 384], srp::modulus().as_slice()] {
            assert!(srp::Client::new("031-45-154", &[1; 16], zero, [1; 16]).is_none());
        }
        assert!(srp::Client::new("031-45-154", &[1; 16], &[1; 385], [1; 16]).is_none());
    }

    #[test]
    fn bytes_are_shown_as_python_does() {
        let shown = repr(b"\x00a'\\\n\xff");
        assert_eq!(shown, r#"bytearray(b"\x00a'\\\n\xff")"#);
        assert_eq!(repr(b"'\""), r#"bytearray(b'\'"')"#);
    }
}
