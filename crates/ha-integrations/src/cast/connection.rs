//! The task that keeps one device connected: it tries where the device was
//! found, runs the protocol ([`Session`]) and sends the entity's commands.

use super::hub::Hub;
use super::models::Service;
use super::proto;
use super::session::{Command, Failure, Reply, Session};
use super::status::CastType;
use super::uuid::Uuid;
use crate::esphome::client::{BoxStream, Dial};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};
use tokio::time::{Instant, sleep_until, timeout};

/// PyChromecast's socket timeout.
const CONNECT: Duration = Duration::from_secs(30);
/// The wait before a service is tried again, doubled up to the second.
const RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(300);
/// A connection that ends sooner is waited after as a failed one is, from
/// the second on: a device that hangs up on us isn't dialled in a loop.
const SHORT: Duration = Duration::from_secs(5);

/// `HB_PING_TIME`: a ping goes out with the first message that comes this
/// long after the last (devices ping every 5 s, so no timer of ours wakes
/// anything then), or by itself after [`PING_ALONE`].
const PING: Duration = Duration::from_secs(10);
const PING_ALONE: Duration = Duration::from_secs(15);
/// No answer to a ping for this long: the connection is dead.
const DEAD: Duration = Duration::from_secs(20);
/// `APP_AUDIBLE`'s wait.
const APP_WAIT: Duration = Duration::from_secs(1);
const WRITE: Duration = Duration::from_secs(10);
/// A read buffer larger than this isn't kept.
const KEEP: usize = 8 * 1024;

/// A command and where its result goes.
#[derive(Debug)]
pub struct Op {
    pub command: Command,
    pub reply: Reply,
}

/// Where a device can be reached now, for its task.
#[derive(Debug, Default)]
pub struct Link {
    services: Mutex<Vec<Service>>,
    changed: Notify,
}

impl Link {
    pub fn set(&self, services: Vec<Service>) {
        *self.services.lock() = services;
        self.changed.notify_one();
    }
}

/// TCP, then TLS with whatever certificate the device has made itself.
pub fn tls() -> Dial {
    let tls = ha_http::stream::Tls::danger_accept_any();
    Arc::new(move |host, port| {
        let (host, tls) = (host.to_owned(), tls.clone());
        Box::pin(async move {
            let stream = TcpStream::connect((host.as_str(), port)).await?;
            let _ = stream.set_nodelay(true);
            Ok(Box::new(tls.handshake(host, stream).await?) as BoxStream)
        })
    })
}

struct Retry {
    service: Service,
    failures: u32,
    at: Instant,
}

fn refuse(op: Op, service: Option<&Service>) {
    let (host, port) = service.map_or_else(Default::default, |s| (s.host.clone(), s.port));
    let _ = op.reply.send(Err(Failure::Connecting(host, port)));
}

/// Keep the device connected, for as long as the task runs.
pub async fn run(
    hub: Arc<Hub>,
    uuid: Uuid,
    name: String,
    cast_type: CastType,
    link: Arc<Link>,
    mut ops: mpsc::Receiver<Op>,
) {
    let mut retries: Vec<Retry> = Vec::new();
    // Where it was last, for when nothing announces it any more.
    let mut last: Option<Service> = None;
    let mut known: Vec<Service> = Vec::new();
    let mut short = 0;
    let mut told = false;
    loop {
        let mut services = link.services.lock().clone();
        if services.iter().any(|s| !known.contains(s)) {
            // It is somewhere new, or back: tried at once.
            retries.clear();
        }
        known.clone_from(&services);
        if services.is_empty() {
            services.extend(last.clone());
        }
        retries.retain(|r| services.contains(&r.service));
        let now = Instant::now();
        let waits = |s: &Service| retries.iter().any(|r| r.service == *s && r.at > now);
        let Some(service) = services.iter().find(|s| !waits(s)).cloned() else {
            let next = retries.iter().map(|r| r.at).min();
            tokio::select! {
                () = async { match next {
                    Some(at) => sleep_until(at).await,
                    None => std::future::pending().await,
                } } => {}
                () = link.changed.notified() => {}
                op = ops.recv() => match op {
                    Some(op) => refuse(op, services.first()),
                    None => return,
                },
            }
            continue;
        };
        let mut dial = std::pin::pin!(timeout(CONNECT, (hub.at.dial)(&service.host, service.port)));
        let stream = loop {
            tokio::select! {
                stream = &mut dial => break match stream {
                    Ok(stream) => stream.map_err(|e| e.to_string()),
                    Err(_) => Err("timed out".to_owned()),
                },
                op = ops.recv() => match op {
                    Some(op) => refuse(op, Some(&service)),
                    None => return,
                },
            }
        };
        let failed = match stream {
            Ok(stream) => {
                last = Some(service.clone());
                retries.clear();
                told = false;
                let up = Instant::now();
                let why = drive(&hub, uuid, cast_type, stream, &mut ops).await;
                tracing::debug!("cast: {name}: connection lost: {why}");
                short = if up.elapsed() < SHORT { short + 1 } else { 0 };
                (short > 1).then_some(why)
            }
            Err(why) => Some(why),
        };
        if let Some(why) = failed {
            let failures = match retries.iter().position(|r| r.service == service) {
                Some(i) => retries.swap_remove(i).failures + 1,
                None => short,
            };
            let wait = (RETRY * (1 << failures.min(6))).min(MAX_RETRY);
            if !told {
                told = true;
                tracing::warn!(
                    "Failed to connect to {name} at {}:{} ({why}); retrying in {} s",
                    service.host,
                    service.port,
                    wait.as_secs()
                );
            }
            retries.push(Retry {
                service,
                failures,
                at: Instant::now() + wait,
            });
            // It may have moved.
            hub.look_again.notify_one();
        }
    }
}

/// Run one connection until it ends; why it did.
async fn drive(
    hub: &Hub,
    uuid: Uuid,
    cast_type: CastType,
    mut stream: BoxStream,
    ops: &mut mpsc::Receiver<Op>,
) -> String {
    let mut session = Session::start(cast_type);
    hub.connected(uuid);
    let why = exchange(hub, uuid, &mut session, &mut stream, ops).await;
    session.lost();
    hub.lost(uuid, &mut session);
    why
}

async fn exchange(
    hub: &Hub,
    uuid: Uuid,
    session: &mut Session,
    stream: &mut BoxStream,
    ops: &mut mpsc::Receiver<Op>,
) -> String {
    let mut buffer: Vec<u8> = Vec::new();
    let mut pinged = Instant::now();
    let mut ponged = pinged;
    let mut open_at: Option<Instant> = None;
    loop {
        if !session.out.is_empty() {
            let write = async {
                stream.write_all(&session.out).await?;
                stream.flush().await
            };
            match timeout(WRITE, write).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return e.to_string(),
                Err(_) => return "it takes no messages".into(),
            }
            session.out.clear();
            session.out.shrink_to(KEEP);
        }
        let wake = (pinged + PING_ALONE).min(ponged + DEAD);
        let wake = open_at.map_or(wake, |at| at.min(wake));
        tokio::select! {
            () = session.cancelled() => {}
            read = stream.read_buf(&mut buffer) => match read {
                Ok(0) => return "closed by the device".into(),
                Err(e) => return e.to_string(),
                Ok(_) => {
                    if let Err(why) = take(hub, uuid, session, &mut buffer) {
                        return why;
                    }
                    if std::mem::take(&mut session.ponged) {
                        ponged = Instant::now();
                    }
                    if session.open_later {
                        session.open_later = false;
                        open_at = Some(Instant::now() + APP_WAIT);
                    }
                    if pinged.elapsed() >= PING {
                        pinged = Instant::now();
                        session.ping();
                    }
                }
            },
            op = ops.recv() => match op {
                // One whose caller gave up isn't sent.
                Some(op) if op.reply.is_closed() => {}
                Some(op) => session.command(op.command, op.reply),
                None => return "stopped".into(),
            },
            () = sleep_until(wake) => {
                let now = Instant::now();
                if open_at.is_some_and(|at| at <= now) {
                    open_at = None;
                    session.open_app();
                }
                if ponged + DEAD <= now {
                    return "no answer to a ping".into();
                }
                if pinged + PING_ALONE <= now {
                    pinged = now;
                    session.ping();
                }
            }
        }
    }
}

/// Hand the whole messages in `buffer` to the session.
fn take(hub: &Hub, uuid: Uuid, session: &mut Session, buffer: &mut Vec<u8>) -> Result<(), String> {
    let mut at = 0;
    loop {
        let rest = &buffer[at..];
        let length = proto::frame_length(rest).map_err(|n| format!("a message of {n} bytes"))?;
        let Some(frame) = length.and_then(|n| rest.get(4..4 + n)) else {
            break;
        };
        at += 4 + frame.len();
        if let Some(message) = proto::decode(frame) {
            session.receive(&message);
            hub.update(uuid, session);
        }
    }
    buffer.drain(..at);
    if buffer.is_empty() {
        buffer.shrink_to(KEEP);
    }
    Ok(())
}
