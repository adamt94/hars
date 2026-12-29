//! A controller's connection to one accessory: opened and verified, opened
//! again when it is lost, and one request on it at a time
//! (`SecureHomeKitConnection` and `IpPairing`).

use super::Error;
use super::http::{self, Message, Parser};
use super::model::{self, Id};
use super::session::Half;
use super::tlv::{self, Tlv};
use super::verify::{Keys, Pairing, Verify};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::time::Instant;

const JSON: &str = "application/hap+json";
const VERIFY: &str = "/pair-verify";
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
    /// It sent the list of what it has: whatever comes from now on is of
    /// that.
    Listed,
    /// The connection is there (again).
    Connected,
    Changes(Said),
}

struct Call {
    text: Vec<u8>,
    means: Means,
    reply: oneshot::Sender<Message>,
}

/// What an answer is news of. The connection tells that itself, in turn
/// with the events around it, and whether or not who asked still waits.
enum Means {
    /// What the accessory has.
    List,
    Nothing,
    /// The values of these: a part of a poll, which is told of as a whole.
    Values {
        ids: Vec<Id>,
        first: bool,
        last: bool,
    },
    /// These are set, but for those it has something to say of.
    Set(Vec<(Id, Value)>),
}

/// What an accessory says of its characteristics.
type Said = Vec<(Id, Map<String, Value>)>;

/// Who hears the news. The connection's code is there once, whoever does.
type Tell<'a> = &'a (dyn Fn(News) + Sync);

/// Puts answers and events in order for whoever follows the news.
struct Teller<'a> {
    news: Tell<'a>,
    /// A poll's answers so far, but for what was heard of since. They
    /// outlast a connection: the rest of the poll may come over the next.
    poll: BTreeMap<Id, Map<String, Value>>,
    /// How long they may still get, together.
    left: usize,
}

impl<'a> Teller<'a> {
    fn new(news: Tell<'a>) -> Self {
        Self {
            news,
            poll: BTreeMap::new(),
            left: 0,
        }
    }
}

impl Teller<'_> {
    fn tell(&mut self, said: Said) {
        if !said.is_empty() {
            for (id, _) in &said {
                self.poll.remove(id);
            }
            (self.news)(News::Changes(said));
        }
    }

    fn answer(&mut self, means: Means, answer: &Message) {
        match means {
            Means::Nothing => {}
            Means::List => (self.news)(News::Listed),
            Means::Values { ids, first, last } => {
                if first {
                    self.poll.clear();
                    self.left = http::MOST_BODY;
                }
                let Ok(left) = Client::fits(self.left, answer) else {
                    // Nor does any of the rest count.
                    (self.poll, self.left) = (BTreeMap::new(), 0);
                    return;
                };
                self.left = left;
                let fine = !(400..500).contains(&answer.status());
                if let Ok(data) = serde_json::from_slice(&answer.body)
                    && fine
                {
                    self.poll.extend(model::changes(data, &ids));
                    if last {
                        let whole = std::mem::take(&mut self.poll);
                        self.tell(whole.into_iter().collect());
                    }
                }
            }
            Means::Set(values) => {
                if let Ok(listed) = listed(answer)
                    && answer.status() < 400
                {
                    let taken = values.into_iter().filter(|(id, _)| !listed.contains(id));
                    let said = |value| Map::from_iter([("value".to_owned(), value)]);
                    self.tell(taken.map(|(id, value)| (id, said(value))).collect());
                }
            }
        }
    }
}

/// Those that an answer to a write lists, which it does when something
/// went wrong. Of one it says is fine aiohomekit doesn't take the value
/// either. An answer that says nothing of any is no success.
fn listed(answer: &Message) -> Result<Vec<Id>, Error> {
    if answer.status() == 204 {
        return Ok(Vec::new());
    }
    let bad = |why: &str| Err(Error::Malformed(why.to_owned()));
    let Ok(data) = serde_json::from_slice::<Value>(&answer.body) else {
        return bad("Session closed after receiving malformed response from device");
    };
    if !data.get("characteristics").is_some_and(Value::is_array) {
        let empty = data.as_object().is_some_and(Map::is_empty);
        return match empty && answer.status() < 300 {
            true => Ok(Vec::new()),
            false => bad("The device refused the request"),
        };
    }
    let all = model::changes(data, &[]);
    match all.iter().all(|(_, said)| said.contains_key("status")) {
        true => Ok(all.into_iter().map(|(id, _)| id).collect()),
        false => bad("The device didn't say what became of the request"),
    }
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

/// Where an accessory is: its addresses and its port. It may move.
pub(crate) struct Place {
    now: Mutex<(Vec<String>, u16)>,
    moved: Notify,
    missed: Notify,
}

impl Place {
    pub fn new(hosts: Vec<String>, port: u16) -> Self {
        Self {
            now: Mutex::new((hosts, port)),
            moved: Notify::new(),
            missed: Notify::new(),
        }
    }

    pub fn now(&self) -> (Vec<String>, u16) {
        self.now.lock().clone()
    }

    /// It is there now.
    pub fn moves(&self, hosts: &[String], port: u16) {
        let mut now = self.now.lock();
        if (now.0.as_slice(), now.1) != (hosts, port) {
            *now = (hosts.to_vec(), port);
            self.moved.notify_one();
        }
    }

    /// Until it is somewhere else than when it was last looked for.
    pub async fn moved(&self) {
        self.moved.notified().await;
    }

    /// Until it didn't answer there, or wasn't the one.
    pub async fn missed(&self) {
        self.missed.notified().await;
    }
}

pub(crate) struct Client {
    pairing: Pairing,
    at: Arc<Place>,
    state: watch::Sender<State>,
    /// Try to connect now.
    soon: Notify,
    /// The connection is out of step: drop it.
    hang_up: Notify,
}

impl Client {
    pub fn new(pairing: Pairing, at: Arc<Place>) -> Self {
        Self {
            pairing,
            at,
            state: watch::Sender::new(State::Down(None)),
            soon: Notify::new(),
            hang_up: Notify::new(),
        }
    }

    pub fn connected(&self) -> bool {
        matches!(*self.state.borrow(), State::Up(_))
    }

    /// Keeps the connection up. Without it, no request is answered.
    pub async fn run(&self, news: Tell<'_>) {
        let mut interval = Duration::from_millis(500);
        let mut teller = Teller::new(news);
        loop {
            let why = match self.connect().await {
                Ok((stream, host, keys)) => {
                    interval = Duration::from_millis(500);
                    let (calls, waiting) = mpsc::channel(4);
                    let line = Line { calls, host };
                    self.state.send_replace(State::Up(line));
                    news(News::Connected);
                    let why = self.serve(stream, keys, waiting, &mut teller).await;
                    self.state.send_replace(State::Down(None));
                    tracing::debug!("HomeKit: {} is gone: {why}", self.pairing.accessory_id);
                    continue;
                }
                Err(why) => why,
            };
            tracing::debug!("HomeKit: {}: {why}", self.pairing.accessory_id);
            let refused = matches!(why, Error::Auth(_));
            self.state.send_replace(State::Down(Some(why)));
            self.at.missed.notify_one();
            if refused {
                // Only a request is a reason to ask it again.
                self.soon.notified().await;
                continue;
            }
            interval = interval.mul_f64(1.5).min(Duration::from_secs(60));
            tokio::select! {
                () = tokio::time::sleep(interval) => {}
                () = self.soon.notified() => {}
                () = self.at.moved() => {}
            }
        }
    }

    async fn connect(&self) -> Result<(TcpStream, String, Keys), Error> {
        let (hosts, port) = self.at.now();
        let (mut stream, host) = dial(&hosts, port).await?;
        // Its going away without a word is noticed.
        socket2::SockRef::from(&stream).set_keepalive(true)?;
        let (verify, first) = Verify::start()?;
        let (_, reply) = plain(&mut stream, &host, VERIFY, &first).await?;
        let (last, keys) = verify.answer(&reply, &self.pairing)?;
        let (_, reply) = plain(&mut stream, &host, VERIFY, &last).await?;
        Verify::done(&reply)?;
        Ok((stream, host, keys))
    }

    /// Runs a connection until it ends, and says why it did.
    async fn serve(
        &self,
        mut stream: TcpStream,
        keys: Keys,
        mut calls: mpsc::Receiver<Call>,
        teller: &mut Teller<'_>,
    ) -> Error {
        let halves = (
            Half::new(&keys.to_accessory),
            Half::new(&keys.to_controller),
        );
        let (Some(mut out), Some(mut back)) = halves else {
            return Error::Disconnected("No session".into());
        };
        let (mut sealed, mut parser) = (Vec::new(), Parser::default());
        let mut asked: Option<(oneshot::Sender<Message>, Means, Instant)> = None;
        loop {
            let late = asked.as_ref().map(|(.., at)| *at);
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
                                teller.tell(model::changes(said, &[]));
                            }
                        } else if let Some((reply, means, _)) = asked.take() {
                            teller.answer(means, &message);
                            let _ = reply.send(message);
                        } else {
                            return Err(Error::Disconnected("An answer to nothing".into()));
                        }
                    }
                    more
                })(),
                call = calls.recv(), if asked.is_none() => match call {
                    // Whoever asked gave up before it was sent.
                    Some(call) if call.reply.is_closed() => Ok(()),
                    Some(call) => {
                        asked = Some((call.reply, call.means, Instant::now() + ANSWER));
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
        let (hosts, port) = self.at.now();
        let at = format!("{hosts:?}:{port}");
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
        means: Means,
    ) -> Result<Message, Error> {
        let line = self.line().await?;
        let (reply, answer) = oneshot::channel();
        let text = http::request(method, target, &line.host, body);
        let closed = || Error::Disconnected("Connection closed".into());
        let sent = line.calls.send(Call { text, means, reply }).await;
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
        let reply = self
            .request("GET", "/accessories", None, Means::List)
            .await?;
        model::parse(&reply.body)
            .ok_or_else(|| Error::Malformed("It sent no list of accessories".into()))
    }

    /// The path that asks for these.
    fn target(ids: &[Id]) -> String {
        let list: Vec<String> = ids.iter().map(|(a, i)| format!("{a}.{i}")).collect();
        format!("/characteristics?id={}", list.join(","))
    }

    /// Asks for these characteristics' values, which come as news, all at
    /// once.
    pub async fn poll(&self, ids: &[Id]) -> Result<(), Error> {
        let parts = ids.chunks(MOST).len();
        let mut left = http::MOST_BODY;
        for (i, ids) in ids.chunks(MOST).enumerate() {
            let means = Means::Values {
                ids: ids.to_vec(),
                first: i == 0,
                last: i + 1 == parts,
            };
            let reply = self.request("GET", &Self::target(ids), None, means).await?;
            let read = serde_json::from_slice::<serde::de::IgnoredAny>(&reply.body);
            read.map_err(|e| Error::Malformed(e.to_string()))?;
            left = Self::fits(left, &reply)?;
        }
        Ok(())
    }

    /// The values of these characteristics, for whoever has yet to follow
    /// the news.
    pub async fn read(&self, ids: &[Id]) -> Result<Said, Error> {
        let mut all = Vec::with_capacity(ids.len());
        let mut left = http::MOST_BODY;
        for ids in ids.chunks(MOST) {
            let target = Self::target(ids);
            let reply = self.request("GET", &target, None, Means::Nothing).await?;
            left = Self::fits(left, &reply)?;
            let data = serde_json::from_slice(&reply.body);
            let data = data.map_err(|e| Error::Malformed(e.to_string()))?;
            all.extend(model::changes(data, ids));
        }
        Ok(all)
    }

    /// Several answers together are no more than one can be.
    fn fits(left: usize, reply: &Message) -> Result<usize, Error> {
        let left = left.checked_sub(reply.body.len());
        left.ok_or_else(|| Error::Malformed("Its values are too long".into()))
    }

    async fn put(&self, all: Vec<Value>, means: Means) -> Result<Message, Error> {
        let body = json!({"characteristics": all}).to_string();
        let body = Some((JSON, body.as_bytes()));
        let reply = self.request("PUT", "/characteristics", body, means).await?;
        let read = serde_json::from_slice::<serde::de::IgnoredAny>(&reply.body);
        if reply.status() != 204 && read.is_err() {
            self.hang_up.notify_waiters();
            let why = "Session closed after receiving malformed response from device";
            return Err(Error::Disconnected(why.into()));
        }
        Ok(reply)
    }

    /// Sets characteristics. Those that the accessory takes and that can
    /// be read (the third of each) are then news: it doesn't tell the one
    /// who asked.
    pub async fn write(&self, values: Vec<(Id, Value, bool)>) -> Result<(), Error> {
        let one = |((aid, iid), value, _): &(Id, Value, bool)| json!({"aid": aid, "iid": iid, "value": value});
        let all = values.iter().map(one).collect();
        let shown = values.into_iter().filter(|(.., readable)| *readable);
        let shown = shown.map(|(id, value, _)| (id, value)).collect();
        let reply = self.put(all, Means::Set(shown)).await?;
        listed(&reply).map(|_| ())
    }

    /// Asks to be told of changes: an accessory at a time, as iOS does.
    /// What one of a bridge's won't tell is no reason not to ask the next.
    pub async fn subscribe(&self, ids: &[Id]) -> Result<(), Error> {
        for ids in ids.chunk_by(|a, b| a.0 == b.0) {
            let one = |(aid, iid): &Id| json!({"aid": aid, "iid": iid, "ev": true});
            self.put(ids.iter().map(one).collect(), Means::Nothing)
                .await?;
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
            .request("POST", "/pairings", Some((TLV, &body)), Means::Nothing)
            .await?;
        let reply = Tlv::decode(&reply.body, &[]);
        let reply = reply.ok_or_else(|| Error::Malformed("M2: cut short".into()))?;
        match (reply.get(tlv::STATE), reply.get(tlv::ERROR)) {
            (None | Some([2]), None) => Ok(()),
            (_, why) => Err(Error::Malformed(format!("Remove pairing failed: {why:?}"))),
        }
    }
}

/// What has come, without waiting for more: a turn's worth, so that one
/// who never stops talking is checked as it goes.
fn read(stream: &TcpStream, into: &mut Vec<u8>) -> Result<(), Error> {
    let mut part = [0; 4096];
    for _ in 0..16 {
        match stream.try_read(&mut part) {
            Ok(0) => return Err(Error::Disconnected("Connection closed".into())),
            Ok(n) => into.extend_from_slice(&part[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

async fn send(stream: &mut TcpStream, out: &mut Half, text: &[u8]) -> Result<(), Error> {
    let sealed = out.seal(text)?;
    match tokio::time::timeout(ANSWER, stream.write_all(&sealed)).await {
        Ok(sent) => Ok(sent?),
        Err(_) => Err(Error::Disconnected("Timeout while sending".into())),
    }
}

/// The first of an accessory's addresses to answer.
pub(super) async fn dial(hosts: &[String], port: u16) -> Result<(TcpStream, String), Error> {
    let mut tries = tokio::task::JoinSet::new();
    for (i, host) in hosts.iter().enumerate() {
        let host = host.clone();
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

/// A step of a handshake: the only requests sent in the clear. The reply's
/// status and body.
pub(super) async fn plain(
    stream: &mut TcpStream,
    host: &str,
    target: &str,
    body: &[u8],
) -> Result<(u16, Vec<u8>), Error> {
    let exchange = async {
        let text = http::request("POST", target, host, Some((TLV, body)));
        stream.write_all(&text).await?;
        let mut parser = Parser::plain();
        loop {
            stream.readable().await?;
            let more = read(stream, &mut parser.buffer);
            // An error's reply says which one in its body.
            if let Some(reply) = parser.next()? {
                return Ok((reply.status(), reply.body));
            }
            more?;
        }
    };
    let late = || Error::Disconnected("Timeout while waiting for response".into());
    let done = tokio::time::timeout(ANSWER, exchange).await;
    done.unwrap_or_else(|_| Err(late()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_poll_in_parts_is_told_as_a_whole_with_nothing_older_than_an_event() {
        let told = Mutex::new(Vec::new());
        let news = |news| {
            if let News::Changes(said) = news {
                let short = said
                    .into_iter()
                    .map(|((_, iid), said)| (iid, said["value"].clone()));
                told.lock().push(short.collect::<Vec<_>>());
            }
        };
        let mut teller = Teller::new(&news);
        let listed = |all: &[(u64, i32)]| {
            let one = |(iid, v): &(u64, i32)| json!({"aid": 1, "iid": iid, "value": v});
            json!({"characteristics": all.iter().map(one).collect::<Vec<_>>()})
        };
        let part = |teller: &mut Teller<'_>, first, last, all: &[(u64, i32)]| {
            let answer = Message {
                first: ["HTTP/1.1".into(), "200".into(), "OK".into()],
                body: listed(all).to_string().into_bytes(),
            };
            let ids = all.iter().map(|(iid, _)| (1, *iid)).collect();
            teller.answer(Means::Values { ids, first, last }, &answer);
        };
        // One that was given up halfway leaves nothing behind.
        part(&mut teller, true, false, &[(9, 9)]);
        part(&mut teller, true, false, &[(1, 10), (2, 20)]);
        assert!(told.lock().is_empty());
        teller.tell(model::changes(listed(&[(2, 21)]), &[]));
        part(&mut teller, false, true, &[(3, 30)]);
        let expected = [vec![(2, json!(21))], vec![(1, json!(10)), (3, json!(30))]];
        assert_eq!(*told.lock(), expected);
        // One that is in several answers is told of once.
        told.lock().clear();
        part(&mut teller, true, false, &[(1, 10), (2, 20)]);
        part(&mut teller, false, true, &[(1, 11), (3, 30)]);
        let expected = [vec![(1, json!(11)), (2, json!(20)), (3, json!(30))]];
        assert_eq!(*told.lock(), expected);
        // Nor does one that is too long in all leave anything.
        told.lock().clear();
        let mut long = Message {
            first: ["HTTP/1.1".into(), "200".into(), "OK".into()],
            body: listed(&[(1, 11)]).to_string().into_bytes(),
        };
        long.body.resize(http::MOST_BODY / 2 + 1, b' ');
        for (first, last) in [(true, false), (false, true)] {
            let ids = vec![(1, 1)];
            teller.answer(Means::Values { ids, first, last }, &long);
        }
        assert!(told.lock().is_empty());
    }
}
