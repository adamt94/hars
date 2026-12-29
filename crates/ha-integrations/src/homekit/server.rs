//! The connections of controllers to a bridge (`HAPServerProtocol` and
//! `HAPServerHandler` of HAP-python 5.0.0).

use super::bridge::Bridge;
use crate::hap::host::{Host, Nonsense, Trying, Verifying, Who, refuse};
use crate::hap::http::{Message, Parser};
use crate::hap::session::Half;
use crate::hap::tlv::{self, Tlv};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, Semaphore};
use tokio::time::Instant;

/// `EVENT_COALESCE_TIME_WINDOW`.
const TOGETHER: Duration = Duration::from_millis(500);
/// `IDLE_CONNECTION_TIMEOUT_SECONDS`.
const IDLE: Duration = Duration::from_secs(90 * 60 * 60);
/// A stranger that says nothing doesn't keep its place.
const STRANGER: Duration = Duration::from_secs(5 * 60);
/// One that doesn't take what it is sent is gone.
const STUCK: Duration = Duration::from_secs(30);
/// More than the devices of a home's people and hubs.
const MOST: usize = 128;

const JSON: &str = "application/hap+json";
const TLV: &str = "application/pairing+tlv8";

/// Takes connections until it is dropped, and they with it.
pub(super) async fn serve(bridge: Arc<Bridge>, listener: TcpListener) {
    let places = Arc::new(Semaphore::new(MOST));
    let mut all = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            came = listener.accept() => match came {
                Ok((stream, _)) => {
                    if let Ok(place) = places.clone().try_acquire_owned() {
                        let bridge = bridge.clone();
                        all.spawn(async move {
                            let _place = place;
                            let _ = visit(bridge, stream).await;
                        });
                    }
                }
                // Out of files, most likely: not a reason to spin.
                Err(e) => {
                    tracing::debug!("homekit: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            },
            Some(_) = all.join_next() => {}
        }
    }
}

/// The session of a controller that said who it is.
struct Session {
    bridge: Arc<Bridge>,
    id: u64,
    who: Who,
    wake: Arc<Notify>,
    from: Half,
    to: Half,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.bridge.leave(self.id);
    }
}

struct Answer {
    status: u16,
    kind: &'static str,
    body: Vec<u8>,
    /// What comes after it is encrypted.
    session: Option<Box<Session>>,
}

impl Answer {
    fn new(status: u16, kind: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            kind,
            body: body.into(),
            session: None,
        }
    }

    fn json(status: u16, body: &Value) -> Self {
        Self::new(status, JSON, body.to_string())
    }

    fn empty(status: u16) -> Self {
        Self::new(status, "", Vec::new())
    }

    fn tlv(body: Vec<u8>) -> Self {
        Self::new(200, TLV, body)
    }

    /// The request makes no sense.
    fn nonsense() -> Self {
        Self::json(500, &json!({"status": -70402}))
    }

    fn unprivileged() -> Self {
        Self::json(401, &json!({"status": -70401}))
    }

    fn head(&self, protocol: &str) -> String {
        let reason = match self.status {
            200 => "OK",
            204 => "No Content",
            207 => "Multi-Status",
            400 => "Bad Request",
            401 => "Unauthorized",
            _ => "Internal Server Error",
        };
        let mut head = format!("{protocol} {} {reason}\r\n", self.status);
        if !self.kind.is_empty() {
            head += &format!("Content-Type: {}\r\n", self.kind);
        }
        if self.status != 204 {
            head += &format!("Content-Length: {}\r\n", self.body.len());
        }
        head + "\r\n"
    }

    fn bytes(&self, protocol: &str) -> Vec<u8> {
        let mut out = self.head(protocol).into_bytes();
        out.extend(&self.body);
        out
    }
}

async fn send(
    stream: &mut TcpStream,
    session: Option<&mut Box<Session>>,
    bytes: Vec<u8>,
) -> Option<()> {
    let bytes = match session {
        Some(session) => session.to.seal(&bytes).ok()?,
        None => bytes,
    };
    let sent = tokio::time::timeout(STUCK, stream.write_all(&bytes));
    sent.await.ok()?.ok()
}

/// The handshakes that a connection has begun.
#[derive(Default)]
struct Halves {
    verify: Option<Verifying>,
    setup: Option<Trying>,
}

async fn woken(wake: Option<&Notify>) {
    match wake {
        Some(wake) => wake.notified().await,
        None => std::future::pending().await,
    }
}

/// `None` when the connection is over.
async fn visit(bridge: Arc<Bridge>, mut stream: TcpStream) -> Option<()> {
    let _ = stream.set_nodelay(true);
    let mut session: Option<Box<Session>> = None;
    let mut parser = Parser::plain();
    let mut sealed = Vec::new();
    let mut halves = Halves::default();
    let mut news_at: Option<Instant> = None;
    let mut active = Instant::now();
    loop {
        let wake = session.as_ref().map(|s| s.wake.clone());
        let idle = if session.is_some() { IDLE } else { STRANGER };
        let into = match session {
            Some(_) => &mut sealed,
            None => &mut parser.buffer,
        };
        tokio::select! {
            read = stream.read_buf(into) => {
                if read.ok()? == 0 {
                    return None;
                }
                active = Instant::now();
            }
            () = woken(wake.as_deref()) => {}
            () = tokio::time::sleep_until(news_at.unwrap_or(active)), if news_at.is_some() => {
                news_at = None;
                if session.as_ref().is_some_and(|s| !bridge.welcome(s.id)) {
                    return None;
                }
                let news = session.as_ref().and_then(|s| bridge.take_news(s.id));
                if let Some(news) = news {
                    let event = Answer::json(200, &news).bytes("EVENT/1.0");
                    send(&mut stream, session.as_mut(), event).await?;
                    active = Instant::now();
                }
            }
            () = tokio::time::sleep_until(active + idle) => return None,
        }
        if let Some(session) = &mut session {
            session.from.open(&mut sealed, &mut parser.buffer).ok()?;
        }
        while let Some(request) = parser.next().ok()? {
            // It may have come with the one that ended the pairing.
            if session.as_ref().is_some_and(|s| !bridge.welcome(s.id)) {
                return None;
            }
            let mut answer = handle(&bridge, session.as_deref(), &mut halves, request).await;
            let bytes = answer.bytes("HTTP/1.1");
            send(&mut stream, session.as_mut(), bytes).await?;
            if let Some(new) = answer.session.take() {
                sealed = std::mem::take(&mut parser.buffer);
                parser = Parser::default();
                session = Some(new);
                let session = session.as_mut()?;
                session.from.open(&mut sealed, &mut parser.buffer).ok()?;
            }
            active = Instant::now();
        }
        if let Some(session) = &session {
            if !bridge.welcome(session.id) {
                return None;
            }
            match bridge.news_for(session.id) {
                Some(true) => news_at = Some(Instant::now()),
                Some(false) => _ = news_at.get_or_insert_with(|| Instant::now() + TOGETHER),
                None => news_at = None,
            }
        }
    }
}

async fn handle(
    bridge: &Arc<Bridge>,
    session: Option<&Session>,
    halves: &mut Halves,
    request: Message,
) -> Answer {
    let [method, target, _] = &request.first;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let json = || serde_json::from_slice::<Value>(&request.body);
    match (method.as_str(), path, session) {
        ("POST", "/pair-setup", _) => {
            let done = set_up(bridge, &mut halves.setup, request.body).await;
            done.map_or_else(|Nonsense| Answer::nonsense(), Answer::tlv)
        }
        ("POST", "/pair-verify", _) => verify(bridge, &mut halves.verify, &request.body)
            .unwrap_or_else(|Nonsense| Answer::nonsense()),
        ("POST", "/pairings", Some(session)) => {
            let who = session.who;
            let done = bridge.pair(2, move |host| host.manage(&who, &request.body));
            let done = done.await;
            done.map_or_else(|Nonsense| Answer::nonsense(), Answer::tlv)
        }
        ("POST", "/identify", _) => match bridge.host.lock().paired() {
            true => Answer::json(400, &json!({"status": -70401})),
            false => Answer::empty(204),
        },
        ("GET", "/accessories" | "/characteristics", None) => Answer::unprivileged(),
        ("PUT", "/characteristics" | "/prepare", None) => Answer::empty(401),
        ("GET", "/accessories", Some(_)) => Answer::json(200, &bridge.database(true)),
        ("GET", "/characteristics", Some(_)) => {
            let ids = query.split('&').find_map(|part| part.strip_prefix("id="));
            let ids = ids.map(|ids| ids.replace("%2C", ",").replace("%2c", ","));
            match ids.and_then(|ids| bridge.read(&ids)) {
                Some((all, fine)) => Answer::json(if fine { 200 } else { 207 }, &all),
                None => Answer::nonsense(),
            }
        }
        ("PUT", "/characteristics", Some(session)) => {
            let done = json().map_err(|_| ());
            match done.and_then(|body| bridge.write(session.id, &body)) {
                Ok(None) => Answer::empty(204),
                Ok(Some(results)) => Answer::json(207, &results),
                Err(()) => Answer::nonsense(),
            }
        }
        ("PUT", "/prepare", Some(session)) => match json() {
            Ok(body) => Answer::json(200, &bridge.prepare(session.id, &body)),
            Err(_) => Answer::nonsense(),
        },
        _ => Answer::nonsense(),
    }
}

/// `handle_pairing`. Each connection has a setup of its own.
async fn set_up(
    bridge: &Arc<Bridge>,
    trying: &mut Option<Trying>,
    body: Vec<u8>,
) -> Result<Vec<u8>, Nonsense> {
    let sent = Tlv::decode(&body, &[]);
    if bridge.host.lock().paired() {
        let state = sent.as_ref().and_then(|sent| sent.get(tlv::STATE));
        let state = match state {
            Some([state @ (3 | 5)]) => state + 1,
            _ => 2,
        };
        return Ok(refuse(state, tlv::ERROR_UNAVAILABLE));
    }
    let sent = sent.ok_or(Nonsense)?;
    let state = match sent.get(tlv::STATE).ok_or(Nonsense)? {
        [state] => *state,
        _ => return Err(Nonsense),
    };
    // Every step is tried once.
    let begun = trying.take();
    if state == 5 {
        let sealed = sent.get(tlv::ENCRYPTED_DATA).ok_or(Nonsense)?.to_vec();
        let last = move |host: &mut Host| host.exchange(begun.as_ref(), &sealed);
        return bridge.pair(6, last).await;
    }
    // It goes with the arithmetic, which goes on when the connection ends.
    let mut door = bridge.door.clone().lock_owned().await;
    let now = Instant::now();
    let (step, answer) = match state {
        1 if !door.start(now) => return Ok(refuse(2, tlv::ERROR_BACKOFF)),
        1 => {
            let code = bridge.host.lock().code.clone();
            let step = tokio::task::spawn_blocking(move || {
                let _door = door;
                Trying::new(&code)
            });
            step.await.ok().flatten().ok_or(Nonsense)?
        }
        3 if !door.open(now) => return Ok(refuse(4, tlv::ERROR_BACKOFF)),
        3 => {
            let mut begun = begun.ok_or(Nonsense)?;
            let step = tokio::task::spawn_blocking(move || {
                let public = sent.get(tlv::PUBLIC_KEY).ok_or(Nonsense)?;
                let proof = sent.get(tlv::PROOF).ok_or(Nonsense)?;
                let answer = begun.agree(public, proof);
                door.tried(answer.is_some(), now);
                Ok(answer.map(|answer| (begun, answer)))
            });
            match step.await.unwrap_or(Err(Nonsense))? {
                Some(step) => step,
                // Most likely the code was wrong.
                None => return Ok(refuse(4, tlv::ERROR_AUTHENTICATION)),
            }
        }
        _ => return Err(Nonsense),
    };
    *trying = Some(step);
    Ok(answer)
}

/// `handle_pair_verify`.
fn verify(
    bridge: &Arc<Bridge>,
    half: &mut Option<Verifying>,
    body: &[u8],
) -> Result<Answer, Nonsense> {
    let refuse = |state| Answer::tlv(refuse(state, tlv::ERROR_AUTHENTICATION));
    let mut host = bridge.host.lock();
    if !host.paired() {
        return Ok(refuse(2));
    }
    let sent = Tlv::decode(body, &[]).ok_or(Nonsense)?;
    match sent.get(tlv::STATE).ok_or(Nonsense)? {
        [1] => {
            let (answer, new) = host.verify(sent.get(tlv::PUBLIC_KEY).ok_or(Nonsense)?)?;
            *half = Some(new);
            Ok(Answer::tlv(answer))
        }
        [3] => {
            let half = half.take().ok_or(Nonsense)?;
            let sealed = sent.get(tlv::ENCRYPTED_DATA).ok_or(Nonsense)?;
            let Some((who, keys, news)) = host.verified(&half, sealed)? else {
                return Ok(refuse(4));
            };
            drop(host);
            if news {
                bridge.save();
            }
            let new = Half::new(&keys.to_accessory).zip(Half::new(&keys.to_controller));
            let (from, to) = new.ok_or(Nonsense)?;
            let (id, wake) = bridge.enter(who);
            let mut answer = Answer::tlv(tlv::encode(&[(tlv::STATE, &[4])]));
            answer.session = Some(Box::new(Session {
                bridge: bridge.clone(),
                id,
                who,
                wake,
                from,
                to,
            }));
            Ok(answer)
        }
        _ => Err(Nonsense),
    }
}
