//! A controller's connection to one accessory: opened and verified, opened
//! again when it is lost, and one request on it at a time
//! (`SecureHomeKitConnection` and `IpPairing`).

use super::Error;
use super::http::{self, Message, Parser};
use super::model::{self, Id};
use super::session::Half;
use super::tlv::{self, Tlv};
use super::verify::{Keys, Pairing, Verify};
use serde_json::{Map, Value, json};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::time::Instant;

const JSON: &str = "application/hap+json";
const TLV: &str = "application/pairing+tlv8";
/// What an accessory has to answer a request.
const ANSWER: Duration = Duration::from_secs(30);
/// What a request waits for a connection, and a connection attempt takes.
const CONNECT: Duration = Duration::from_secs(10);
/// Between attempts at an accessory's several addresses.
const STAGGER: Duration = Duration::from_millis(250);
/// The most characteristics asked for at once: accessories differ in what
/// they can take, and don't say.
const MOST: usize = 49;

/// What an accessory says without being asked.
pub(crate) enum News {
    /// The connection is there (again).
    Connected,
    Changes(Vec<(Id, Map<String, Value>)>),
}

struct Call {
    text: Vec<u8>,
    reply: oneshot::Sender<Message>,
}

#[derive(Clone)]
struct Line {
    calls: mpsc::Sender<Call>,
    /// The address that answered.
    host: String,
}

enum State {
    /// With why the last attempt failed.
    Down(Option<Error>),
    Up(Line),
}

pub(crate) struct Client {
    pairing: Pairing,
    hosts: Vec<String>,
    port: u16,
    state: watch::Sender<State>,
    /// Try to connect now.
    soon: Notify,
    /// The connection is out of step: drop it.
    hang_up: Notify,
}

impl Client {
    pub fn new(pairing: Pairing, hosts: Vec<String>, port: u16) -> Self {
        Self {
            pairing,
            hosts,
            port,
            state: watch::Sender::new(State::Down(None)),
            soon: Notify::new(),
            hang_up: Notify::new(),
        }
    }

    pub fn connected(&self) -> bool {
        matches!(*self.state.borrow(), State::Up(_))
    }

    /// Keeps the connection up. Without it, no request is answered.
    pub async fn run(&self, news: impl Fn(News)) {
        let mut interval = Duration::from_millis(500);
        loop {
            let why = match self.connect().await {
                Ok((stream, host, keys)) => {
                    interval = Duration::from_millis(500);
                    let (calls, waiting) = mpsc::channel(4);
                    let line = Line { calls, host };
                    self.state.send_replace(State::Up(line));
                    news(News::Connected);
                    let why = self.serve(stream, keys, waiting, &news).await;
                    self.state.send_replace(State::Down(None));
                    tracing::debug!("HomeKit: {} is gone: {why}", self.pairing.accessory_id);
                    continue;
                }
                Err(why) => why,
            };
            tracing::debug!("HomeKit: {}: {why}", self.pairing.accessory_id);
            let refused = matches!(why, Error::Auth(_));
            self.state.send_replace(State::Down(Some(why)));
            if refused {
                // Only a request is a reason to ask it again.
                self.soon.notified().await;
                continue;
            }
            interval = interval.mul_f64(1.5).min(Duration::from_secs(60));
            tokio::select! {
                () = tokio::time::sleep(interval) => {}
                () = self.soon.notified() => {}
            }
        }
    }

    /// The first of its addresses to answer.
    async fn dial(&self) -> Result<(TcpStream, String), Error> {
        let mut tries = tokio::task::JoinSet::new();
        for (i, host) in self.hosts.iter().enumerate() {
            let (host, port) = (host.clone(), self.port);
            tries.spawn(async move {
                tokio::time::sleep(STAGGER * i as u32).await;
                let stream = TcpStream::connect((host.as_str(), port)).await?;
                Ok::<_, Error>((stream, host))
            });
        }
        let mut last = Error::Disconnected("It has no address".into());
        let first = async {
            while let Some(tried) = tries.join_next().await {
                match tried {
                    Ok(Ok(first)) => return Ok(first),
                    Ok(Err(e)) => last = e,
                    Err(_) => {}
                }
            }
            Err(last)
        };
        let first = tokio::time::timeout(CONNECT, first).await;
        first.unwrap_or_else(|_| Err(Error::Disconnected("Timeout".into())))
    }

    async fn connect(&self) -> Result<(TcpStream, String, Keys), Error> {
        let (mut stream, host) = self.dial().await?;
        // Its going away without a word is noticed.
        socket2::SockRef::from(&stream).set_keepalive(true)?;
        let (verify, first) = Verify::start()?;
        let reply = plain(&mut stream, &host, &first).await?;
        let (last, keys) = verify.answer(&reply, &self.pairing)?;
        let reply = plain(&mut stream, &host, &last).await?;
        Verify::done(&reply)?;
        Ok((stream, host, keys))
    }

    /// Runs a connection until it ends, and says why it did.
    async fn serve(
        &self,
        mut stream: TcpStream,
        keys: Keys,
        mut calls: mpsc::Receiver<Call>,
        news: &impl Fn(News),
    ) -> Error {
        let halves = (
            Half::new(&keys.to_accessory),
            Half::new(&keys.to_controller),
        );
        let (Some(mut out), Some(mut back)) = halves else {
            return Error::Disconnected("No session".into());
        };
        let (mut sealed, mut parser) = (Vec::new(), Parser::default());
        let mut asked: Option<(oneshot::Sender<Message>, Instant)> = None;
        loop {
            let late = asked.as_ref().map(|(_, at)| *at);
            let done: Result<(), Error> = tokio::select! {
                ready = stream.readable() => (|| {
                    ready?;
                    // What came before the end still counts.
                    let more = read(&stream, &mut sealed);
                    back.open(&mut sealed, &mut parser.buffer)?;
                    while let Some(message) = parser.next()? {
                        if message.is_event() {
                            // One that can't be read is passed over.
                            if let Ok(said) = serde_json::from_slice(&message.body) {
                                news(News::Changes(model::changes(said, &[])));
                            }
                        } else if let Some((reply, _)) = asked.take() {
                            let _ = reply.send(message);
                        } else {
                            return Err(Error::Disconnected("An answer to nothing".into()));
                        }
                    }
                    more
                })(),
                call = calls.recv(), if asked.is_none() => match call {
                    Some(call) => {
                        asked = Some((call.reply, Instant::now() + ANSWER));
                        send(&mut stream, &mut out, &call.text).await
                    }
                    None => Err(Error::Disconnected("Closed".into())),
                },
                () = tokio::time::sleep_until(late.unwrap_or_else(Instant::now)), if late.is_some() => {
                    Err(Error::Disconnected("Timeout while waiting for response".into()))
                }
                () = self.hang_up.notified() => {
                    Err(Error::Disconnected("Session closed".into()))
                }
            };
            if let Err(why) = done {
                return why;
            }
        }
    }

    /// `_ensure_connected`.
    async fn line(&self) -> Result<Line, Error> {
        let mut state = self.state.subscribe();
        let refused = |state: &State| matches!(state, State::Down(Some(Error::Auth(_))));
        if refused(&state.borrow()) {
            self.state.send_replace(State::Down(None));
            self.soon.notify_one();
        }
        let line = async {
            loop {
                match &*state.borrow_and_update() {
                    State::Up(line) => return Ok(line.clone()),
                    State::Down(Some(why @ Error::Auth(_))) => return Err(why.clone()),
                    State::Down(_) => {}
                }
                if state.changed().await.is_err() {
                    return Err(Error::Disconnected("Closed".into()));
                }
            }
        };
        if let Ok(line) = tokio::time::timeout(CONNECT, line).await {
            return line;
        }
        let at = format!("{:?}:{}", self.hosts, self.port);
        Err(Error::Disconnected(match &*self.state.borrow() {
            State::Down(Some(why)) => format!("Error while connecting to device {at}: {why}"),
            _ => format!("Timeout while waiting for connection to device {at}"),
        }))
    }

    async fn request(
        &self,
        method: &str,
        target: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<Message, Error> {
        let line = self.line().await?;
        let (reply, answer) = oneshot::channel();
        let text = http::request(method, target, &line.host, body);
        let closed = || Error::Disconnected("Connection closed".into());
        let sent = line.calls.send(Call { text, reply }).await;
        sent.map_err(|_| closed())?;
        // Else the line would look open for as long as this waits.
        drop(line);
        let answer = answer.await.map_err(|_| closed())?;
        match answer.status() {
            code @ 400..=499 => Err(Error::Disconnected(format!(
                "Got HTTP error {code} for {method} against {target}"
            ))),
            _ => Ok(answer),
        }
    }

    pub async fn accessories(&self) -> Result<Vec<model::Accessory>, Error> {
        let reply = self.request("GET", "/accessories", None).await?;
        model::parse(&reply.body)
            .ok_or_else(|| Error::Malformed("It sent no list of accessories".into()))
    }

    /// The values of these characteristics.
    pub async fn read(&self, ids: &[Id]) -> Result<Vec<(Id, Map<String, Value>)>, Error> {
        let mut all = Vec::with_capacity(ids.len());
        for ids in ids.chunks(MOST) {
            let list: Vec<String> = ids.iter().map(|(a, i)| format!("{a}.{i}")).collect();
            let target = format!("/characteristics?id={}", list.join(","));
            let reply = self.request("GET", &target, None).await?;
            let data = serde_json::from_slice(&reply.body);
            let data = data.map_err(|e| Error::Malformed(e.to_string()))?;
            all.extend(model::changes(data, ids));
        }
        Ok(all)
    }

    /// Puts to some characteristics, and gives those that were refused.
    async fn put(&self, all: Vec<Value>) -> Result<Vec<Id>, Error> {
        let body = json!({"characteristics": all}).to_string();
        let body = Some((JSON, body.as_bytes()));
        let reply = self.request("PUT", "/characteristics", body).await?;
        if reply.status() == 204 {
            return Ok(Vec::new());
        }
        let Ok(data) = serde_json::from_slice::<Value>(&reply.body) else {
            self.hang_up.notify_waiters();
            let why = "Session closed after receiving malformed response from device";
            return Err(Error::Disconnected(why.into()));
        };
        let refused = |said: &Map<String, Value>| {
            said.get("status").and_then(Value::as_i64).unwrap_or(0) != 0
        };
        let all = model::changes(data, &[]);
        let all = all.into_iter().filter(|(_, said)| refused(said));
        Ok(all.map(|(id, _)| id).collect())
    }

    /// Sets characteristics; those the accessory refused are given back.
    pub async fn write(&self, values: &[(Id, Value)]) -> Result<Vec<Id>, Error> {
        let one =
            |((aid, iid), value): &(Id, Value)| json!({"aid": aid, "iid": iid, "value": value});
        self.put(values.iter().map(one).collect()).await
    }

    /// Asks to be told of changes: an accessory at a time, as iOS does.
    pub async fn subscribe(&self, ids: &[Id]) -> Result<(), Error> {
        for ids in ids.chunk_by(|a, b| a.0 == b.0) {
            let one = |(aid, iid): &Id| json!({"aid": aid, "iid": iid, "ev": true});
            self.put(ids.iter().map(one).collect()).await?;
        }
        Ok(())
    }

    /// Ends the pairing, so that the accessory can be paired again.
    pub async fn unpair(&self) -> Result<(), Error> {
        let body = tlv::encode(&[
            (tlv::STATE, &[1]),
            (tlv::METHOD, &[tlv::REMOVE_PAIRING]),
            (tlv::IDENTIFIER, self.pairing.controller_id.as_bytes()),
        ]);
        let reply = self
            .request("POST", "/pairings", Some((TLV, &body)))
            .await?;
        let reply = Tlv::decode(&reply.body, &[]);
        let reply = reply.ok_or_else(|| Error::Malformed("M2: cut short".into()))?;
        match (reply.get(tlv::STATE), reply.get(tlv::ERROR)) {
            (None | Some([2]), None) => Ok(()),
            (_, why) => Err(Error::Malformed(format!("Remove pairing failed: {why:?}"))),
        }
    }
}

/// What has come, without waiting for more.
fn read(stream: &TcpStream, into: &mut Vec<u8>) -> Result<(), Error> {
    let mut part = [0; 4096];
    loop {
        match stream.try_read(&mut part) {
            Ok(0) => return Err(Error::Disconnected("Connection closed".into())),
            Ok(n) => into.extend_from_slice(&part[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
            Err(e) => return Err(e.into()),
        }
    }
}

async fn send(stream: &mut TcpStream, out: &mut Half, text: &[u8]) -> Result<(), Error> {
    let sealed = out.seal(text)?;
    match tokio::time::timeout(ANSWER, stream.write_all(&sealed)).await {
        Ok(sent) => Ok(sent?),
        Err(_) => Err(Error::Disconnected("Timeout while sending".into())),
    }
}

/// A step of the handshake: the only request sent in the clear.
async fn plain(stream: &mut TcpStream, host: &str, body: &[u8]) -> Result<Vec<u8>, Error> {
    let exchange = async {
        let text = http::request("POST", "/pair-verify", host, Some((TLV, body)));
        stream.write_all(&text).await?;
        let mut parser = Parser::default();
        loop {
            stream.readable().await?;
            let more = read(stream, &mut parser.buffer);
            // An error's reply says which one in its body.
            if let Some(reply) = parser.next()? {
                return Ok(reply.body);
            }
            more?;
        }
    };
    let late = || Error::Disconnected("Timeout while waiting for response".into());
    let done = tokio::time::timeout(ANSWER, exchange).await;
    done.unwrap_or_else(|_| Err(late()))
}
