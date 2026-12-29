//! An accessory on 127.0.0.1, for the tests: the other side of the
//! handshake and the session, serving a database.

use super::derive;
use super::http::{Message, Parser};
use super::model::Id;
use super::session::Half;
use super::srp;
use super::tlv::{self, Tlv};
use super::verify::{Keys, handshake_key, open, seal};
use parking_lot::Mutex;
use ring::agreement::{EphemeralPrivateKey, UnparsedPublicKey, X25519, agree_ephemeral};
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

#[derive(Default)]
pub(crate) struct Behaviour {
    /// It was reset: it knows no controller.
    pub forgot: bool,
    /// Answers no request, though it is there.
    pub silent: bool,
    /// Answers `PUT`s that ask for events with an error.
    pub no_events: bool,
    /// Refuses to tell of this accessory of its own.
    pub deaf: Option<u64>,
    /// Takes its time over every answer until this is off again.
    pub hold: bool,
    /// Says these right after the next answer, in one go with it.
    pub then: Vec<Value>,
    /// Ends the connection after the next answer.
    pub leave: bool,
    /// Answers `PUT`s with this head and body.
    pub put: Option<(&'static str, &'static str)>,
    /// What it says of these instead of a value.
    pub status: HashMap<Id, i64>,
    /// What it answers the next messages of a pair-setup, in hex: nothing
    /// for "gone", and for `None` what it should.
    pub setup: VecDeque<Option<String>>,
    /// Keeps its answer to this message of a pair-setup.
    pub keep: Option<u8>,
}

/// The accessory's side of a pair-setup.
struct Pairing {
    srp: srp::Server,
    key: [u8; 64],
}

struct Inner {
    id: String,
    port: u16,
    database: Mutex<Value>,
    behaviour: Mutex<Behaviour>,
    /// The requests since they were last taken: the method and target, and
    /// a `PUT`'s characteristics.
    requests: Mutex<Vec<(String, Value)>>,
    events: tokio::sync::broadcast::Sender<Value>,
    subscribed: Mutex<HashSet<Id>>,
    connections: Mutex<usize>,
    /// The controller's public key, while it is paired.
    controller: Mutex<Option<Vec<u8>>>,
    pairing: Mutex<Option<Pairing>>,
    /// The states of the pair-setup messages it got.
    states: Mutex<Vec<u8>>,
    /// Off, no connection is taken and those there are end.
    on: watch::Sender<bool>,
}

#[derive(Clone)]
pub(crate) struct Accessory(Arc<Inner>);

fn seed(from: u8) -> Vec<u8> {
    (from..from + 32).collect()
}

fn public(seed: &[u8]) -> Vec<u8> {
    let pair = Ed25519KeyPair::from_seed_unchecked(seed).unwrap();
    pair.public_key().as_ref().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn ids(data: &Value) -> Id {
    (data["aid"].as_u64().unwrap(), data["iid"].as_u64().unwrap())
}

impl Accessory {
    pub async fn start(id: &str, accessories: &Value) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let this = Self(Arc::new(Inner {
            id: id.to_owned(),
            port: listener.local_addr().unwrap().port(),
            database: Mutex::new(json!({"accessories": accessories})),
            behaviour: Mutex::default(),
            requests: Mutex::default(),
            events: tokio::sync::broadcast::Sender::new(64),
            subscribed: Mutex::default(),
            connections: Mutex::default(),
            controller: Mutex::new(Some(public(&seed(32)))),
            pairing: Mutex::default(),
            states: Mutex::default(),
            on: watch::Sender::new(true),
        }));
        let serving = this.clone();
        tokio::spawn(async move {
            let mut on = serving.0.on.subscribe();
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                if !*on.borrow_and_update() {
                    continue;
                }
                let (serving, mut on) = (serving.clone(), on.clone());
                tokio::spawn(async move {
                    tokio::select! {
                        _ = serving.serve(stream) => {}
                        _ = on.wait_for(|on| !on) => {}
                    }
                });
            }
        });
        this
    }

    /// The data of an entry that is paired with it.
    pub fn entry(&self) -> Map<String, Value> {
        let public = |seed: &[u8]| hex(&public(seed));
        let data = json!({
            "AccessoryPairingID": self.0.id,
            "AccessoryLTPK": public(&seed(0)),
            "iOSPairingId": "00000000-0000-4000-8000-000000000001",
            "iOSDeviceLTSK": hex(&seed(32)),
            "iOSDeviceLTPK": public(&seed(32)),
            "AccessoryIP": "127.0.0.1",
            "AccessoryIPs": ["127.0.0.1"],
            "AccessoryPort": self.0.port,
            "Connection": "IP",
        });
        data.as_object().unwrap().clone()
    }

    pub fn behave(&self, change: impl FnOnce(&mut Behaviour)) {
        change(&mut self.0.behaviour.lock());
    }

    /// It was reset: whoever has the code can pair with it.
    pub fn reset(&self) {
        *self.0.controller.lock() = None;
    }

    pub fn paired(&self) -> bool {
        self.0.controller.lock().is_some()
    }

    pub fn port(&self) -> u16 {
        self.0.port
    }

    pub fn states(&self) -> Vec<u8> {
        self.0.states.lock().clone()
    }

    /// Goes off the network, or back on it.
    pub fn turn(&self, on: bool) {
        self.0.on.send_replace(on);
    }

    /// Whether someone is connected, or was until just now.
    pub fn busy(&self) -> bool {
        // The other one is the listener's.
        self.0.on.receiver_count() > 1
    }

    /// The handshakes that ended well.
    pub fn connections(&self) -> usize {
        *self.0.connections.lock()
    }

    pub fn take(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut *self.0.requests.lock())
    }

    pub fn asked(&self) -> Vec<(String, Value)> {
        self.0.requests.lock().clone()
    }

    pub fn subscribed(&self) -> HashSet<Id> {
        self.0.subscribed.lock().clone()
    }

    /// Tells the controller something, if it asked to be told.
    pub fn tell(&self, said: Value) {
        assert!(self.subscribed().contains(&ids(&said)), "{said}");
        self.0.events.send(said).unwrap();
    }

    /// Has other parts from now on.
    pub fn becomes(&self, accessories: &Value) {
        *self.0.database.lock() = json!({"accessories": accessories});
    }

    /// Changes a value without a word.
    pub fn set(&self, (aid, iid): Id, value: Value) {
        let mut database = self.0.database.lock();
        let c = Self::find(&mut database, (aid, iid)).unwrap();
        c.insert("value".into(), value);
    }

    fn find(database: &mut Value, id: Id) -> Option<&mut Map<String, Value>> {
        let accessories = database["accessories"].as_array_mut()?.iter_mut();
        let mut services = accessories
            .filter(|a| a["aid"] == id.0)
            .flat_map(|a| a["services"].as_array_mut().unwrap());
        let found = services.find_map(|s| {
            let mut all = s["characteristics"].as_array_mut()?.iter_mut();
            all.find(|c| c["iid"] == id.1)
        });
        found?.as_object_mut()
    }

    /// `POST /pair-verify` twice. `None` if the controller isn't let in.
    async fn verify(&self, stream: &mut TcpStream) -> Option<Keys> {
        let mut parser = Parser::default();
        let mut m1 = plain_request(stream, &mut parser).await?;
        while m1.first[1] == "/pair-setup" {
            let answer = self.set_up(&m1.body)?;
            let state = self.states().last().copied();
            while state.is_some() && self.0.behaviour.lock().keep == state {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            plain_answer(stream, &answer).await?;
            m1 = plain_request(stream, &mut parser).await?;
        }
        assert_eq!(m1.first[..2], ["POST".to_owned(), "/pair-verify".into()]);
        let theirs = Tlv::decode(&m1.body, &[])?.get(tlv::PUBLIC_KEY)?.to_vec();
        let secret = EphemeralPrivateKey::generate(&X25519, &SystemRandom::new()).ok()?;
        let ours = secret.compute_public_key().ok()?.as_ref().to_vec();
        let peer = UnparsedPublicKey::new(&X25519, &theirs);
        let shared = agree_ephemeral(secret, &peer, <[u8]>::to_vec).ok()?;
        let key = handshake_key(&shared);
        let id = self.0.id.as_bytes();
        let pair = Ed25519KeyPair::from_seed_unchecked(&seed(0)).ok()?;
        let signature = pair.sign(&[&ours, id, &theirs].concat());
        let proof = tlv::encode(&[(tlv::IDENTIFIER, id), (tlv::SIGNATURE, signature.as_ref())]);
        let m2 = tlv::encode(&[
            (tlv::STATE, &[2]),
            (tlv::PUBLIC_KEY, &ours),
            (tlv::ENCRYPTED_DATA, &seal(&key, b"PV-Msg02", proof)?),
        ]);
        plain_answer(stream, &m2).await?;

        let m3 = plain_request(stream, &mut parser).await?;
        let m3 = Tlv::decode(&m3.body, &[])?;
        let proof = open(&key, b"PV-Msg03", m3.get(tlv::ENCRYPTED_DATA)?.to_vec())?;
        let proof = Tlv::decode(&proof, &[])?;
        let id = proof.get(tlv::IDENTIFIER)?;
        let known = self.0.controller.lock().clone();
        let said = [&theirs, id, &ours].concat();
        let known = known.is_some_and(|known| {
            ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, known)
                .verify(&said, proof.get(tlv::SIGNATURE).unwrap())
                .is_ok()
        });
        if !known || self.0.behaviour.lock().forgot {
            let refused: &[u8] = &[tlv::ERROR_AUTHENTICATION];
            let m4 = tlv::encode(&[(tlv::STATE, &[4]), (tlv::ERROR, refused)]);
            plain_answer(stream, &m4).await?;
            return None;
        }
        plain_answer(stream, &tlv::encode(&[(tlv::STATE, &[4])])).await?;
        Some(Keys::new(&shared))
    }

    /// The answer to a message of a pair-setup with the code 031-45-154.
    fn set_up(&self, sent: &[u8]) -> Option<Vec<u8>> {
        let sent = Tlv::decode(sent, &[])?;
        let state = sent.get(tlv::STATE)?[0];
        self.0.states.lock().push(state);
        let mut pairing = self.0.pairing.lock();
        let answer = match state {
            1 => {
                let salt = std::array::from_fn(|i| i as u8);
                let srp = srp::Server::new("031-45-154", salt, [7; 16])?;
                let answer = tlv::encode(&[
                    (tlv::STATE, &[2]),
                    (tlv::SALT, &salt),
                    (tlv::PUBLIC_KEY, &srp.public),
                ]);
                let key = [0; 64];
                *pairing = Some(Pairing { srp, key });
                answer
            }
            3 => {
                let pairing = pairing.as_mut()?;
                let (public, proof) = (sent.get(tlv::PUBLIC_KEY)?, sent.get(tlv::PROOF)?);
                match pairing.srp.agree(public, proof) {
                    Some((key, proof)) => {
                        pairing.key = key;
                        tlv::encode(&[(tlv::STATE, &[4]), (tlv::PROOF, &proof)])
                    }
                    None => tlv::encode(&[
                        (tlv::STATE, &[4]),
                        (tlv::ERROR, &[tlv::ERROR_AUTHENTICATION]),
                    ]),
                }
            }
            _ => {
                let secret = pairing.as_ref()?.key;
                let key = derive(
                    &secret,
                    b"Pair-Setup-Encrypt-Salt",
                    b"Pair-Setup-Encrypt-Info",
                );
                let said = open(&key, b"PS-Msg05", sent.get(tlv::ENCRYPTED_DATA)?.to_vec())?;
                let said = Tlv::decode(&said, &[])?;
                let says = derive(
                    &secret,
                    b"Pair-Setup-Accessory-Sign-Salt",
                    b"Pair-Setup-Accessory-Sign-Info",
                );
                let pair = Ed25519KeyPair::from_seed_unchecked(&seed(0)).ok()?;
                let (id, ours) = (self.0.id.as_bytes(), pair.public_key().as_ref());
                let signature = pair.sign(&[&says, id, ours].concat());
                let says = tlv::encode(&[
                    (tlv::IDENTIFIER, id),
                    (tlv::PUBLIC_KEY, ours),
                    (tlv::SIGNATURE, signature.as_ref()),
                ]);
                let said = said.get(tlv::PUBLIC_KEY)?.to_vec();
                *self.0.controller.lock() = Some(said);
                let sealed = seal(&key, b"PS-Msg06", says)?;
                tlv::encode(&[(tlv::STATE, &[6]), (tlv::ENCRYPTED_DATA, &sealed)])
            }
        };
        match self.0.behaviour.lock().setup.pop_front().flatten() {
            Some(gone) if gone == "gone" => None,
            Some(other) => super::verify::unhex(&other),
            None => Some(answer),
        }
    }

    async fn serve(&self, mut stream: TcpStream) -> Option<()> {
        let keys = self.verify(&mut stream).await?;
        *self.0.connections.lock() += 1;
        self.0.subscribed.lock().clear();
        let mut events = self.0.events.subscribe();
        let mut back = Half::new(&keys.to_accessory)?;
        let mut out = Half::new(&keys.to_controller)?;
        let (mut sealed, mut parser) = (Vec::new(), Parser::default());
        loop {
            let mut part = [0; 1000];
            tokio::select! {
                n = stream.read(&mut part) => {
                    let n = n.ok().filter(|n| *n != 0)?;
                    sealed.extend(&part[..n]);
                    back.open(&mut sealed, &mut parser.buffer).unwrap();
                    while let Some(request) = parser.next().unwrap() {
                        let Some(answer) = self.answer(request) else { continue };
                        while self.0.behaviour.lock().hold {
                            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                        }
                        let mut answer = out.seal(&answer).unwrap();
                        for said in std::mem::take(&mut self.0.behaviour.lock().then) {
                            answer.extend(out.seal(&event(&said)).unwrap());
                        }
                        // In pieces that end anywhere.
                        for part in answer.chunks(1500) {
                            stream.write_all(part).await.ok()?;
                        }
                        if std::mem::take(&mut self.0.behaviour.lock().leave) {
                            return None;
                        }
                    }
                }
                said = events.recv() => {
                    let event = event(&said.unwrap());
                    stream.write_all(&out.seal(&event).unwrap()).await.ok()?;
                }
            }
        }
    }

    fn answer(&self, request: Message) -> Option<Vec<u8>> {
        let [method, target, _] = &request.first;
        let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let sent = body.get("characteristics").cloned().unwrap_or_default();
        let name = format!("{method} {target}");
        self.0.requests.lock().push((name.clone(), sent.clone()));
        let behaviour = self.0.behaviour.lock();
        if behaviour.silent {
            return None;
        }
        let mut database = self.0.database.lock();
        let code = |id: Id| behaviour.status.get(&id).copied().unwrap_or(0);
        let kind = "application/hap+json";
        if name == "GET /accessories" {
            let body = database.to_string();
            return Some(response("HTTP/1.1 200 OK", kind, body.as_bytes()));
        }
        if name == "POST /pairings" {
            let asked = Tlv::decode(&request.body, &[])?;
            assert_eq!(asked.get(tlv::METHOD), Some(&[tlv::REMOVE_PAIRING][..]));
            *self.0.controller.lock() = None;
            let answer = tlv::encode(&[(tlv::STATE, &[2])]);
            let kind = "application/pairing+tlv8";
            return Some(response("HTTP/1.1 200 OK", kind, &answer));
        }
        let mut all = Vec::new();
        if let Some(asked) = name.strip_prefix("GET /characteristics?id=") {
            for id in asked.split(',') {
                let (aid, iid) = id.split_once('.').unwrap();
                let id = (aid.parse().unwrap(), iid.parse().unwrap());
                let Some(found) = Self::find(&mut database, id) else {
                    all.push(json!({"aid": id.0, "iid": id.1, "status": GONE}));
                    continue;
                };
                assert!(found["perms"].as_array().unwrap().contains(&json!("pr")));
                let mut said = json!({"aid": id.0, "iid": id.1, "status": code(id)});
                // One without a value says nothing of it.
                let value = found.get("value").filter(|v| !v.is_null() && code(id) == 0);
                if let Some(value) = value {
                    said["value"] = value.clone();
                }
                all.push(said);
            }
        } else {
            assert_eq!(name, "PUT /characteristics");
            let of = |aid| sent[0]["aid"] == aid && sent[0].get("ev").is_some();
            if behaviour.deaf.is_some_and(of) {
                let head = "HTTP/1.1 207 Multi-Status";
                return Some(response(head, kind, br#"{"status": -70406}"#));
            }
            if let Some((head, body)) = behaviour.put {
                return Some(response(head, kind, body.as_bytes()));
            }
            for c in sent.as_array().unwrap() {
                let id = ids(c);
                let Some(found) = Self::find(&mut database, id) else {
                    all.push(json!({"aid": id.0, "iid": id.1, "status": GONE}));
                    continue;
                };
                if c.get("ev").is_some() {
                    if behaviour.no_events {
                        let head = "HTTP/1.1 400 Bad Request";
                        return Some(response(head, kind, b""));
                    }
                    assert!(found["perms"].as_array().unwrap().contains(&json!("ev")));
                    self.0.subscribed.lock().insert(id);
                } else if code(id) == 0 {
                    found.insert("value".into(), c["value"].clone());
                }
                all.push(json!({"aid": id.0, "iid": id.1, "status": code(id)}));
            }
            if all.iter().all(|said| said["status"] == 0) {
                return Some(b"HTTP/1.1 204 No Content\r\n\r\n".to_vec());
            }
        }
        let fine = all.iter().all(|said| said["status"] == 0);
        if fine {
            for said in &mut all {
                said.as_object_mut().unwrap().remove("status");
            }
        }
        let head = match fine {
            true => "HTTP/1.1 200 OK",
            false => "HTTP/1.1 207 Multi-Status",
        };
        let body = json!({"characteristics": all}).to_string();
        Some(response(head, kind, body.as_bytes()))
    }
}

/// "Resource does not exist": it was asked for by someone who has yet to
/// hear that the accessory changed.
const GONE: i64 = -70409;

fn response(head: &str, kind: &str, body: &[u8]) -> Vec<u8> {
    let length = body.len();
    let head = format!("{head}\r\nContent-Type: {kind}\r\nContent-Length: {length}\r\n\r\n");
    [head.as_bytes(), body].concat()
}

fn event(said: &Value) -> Vec<u8> {
    let body = json!({"characteristics": [said]}).to_string();
    response("EVENT/1.0 200 OK", "application/hap+json", body.as_bytes())
}

async fn plain_request(stream: &mut TcpStream, parser: &mut Parser) -> Option<Message> {
    loop {
        if let Some(message) = parser.next().unwrap() {
            return Some(message);
        }
        let mut part = [0; 1000];
        let n = stream.read(&mut part).await.ok().filter(|n| *n != 0)?;
        parser.buffer.extend(&part[..n]);
    }
}

async fn plain_answer(stream: &mut TcpStream, body: &[u8]) -> Option<()> {
    let answer = response("HTTP/1.1 200 OK", "application/pairing+tlv8", body);
    stream.write_all(&answer).await.ok()
}
