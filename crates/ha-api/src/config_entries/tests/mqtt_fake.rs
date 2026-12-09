//! The broker of `scripts/vectors/mqtt_flow.py` (`Refusing`, on `mqtt.py`'s
//! `Broker`), reached through `hars`'s MQTT dial: each connection is an
//! in-memory pipe, and `mqtt_down` refuses the dial as a port nothing
//! listens on does. It keeps each connection's `CONNECT`, decoded as that
//! script decodes it, and what the connection sent after it.

use ha_integrations::mqtt::client::{Dial, Stream};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The broker's address in the vectors.
pub const HOST: &str = "127.0.0.1";
pub const PORT: u16 = 41883;

/// One connection: its `CONNECT`, what came after, and whether it ended.
struct Conn {
    connect: Value,
    then: Vec<Value>,
    closed: bool,
}

#[derive(Default)]
pub struct MqttFake {
    mode: Mutex<String>,
    conns: Mutex<Vec<Arc<Mutex<Conn>>>>,
    /// Connections already handed to a step.
    seen: Mutex<usize>,
}

impl MqttFake {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            mode: Mutex::new("mqtt_ok".into()),
            ..Default::default()
        })
    }

    /// An `api` step's mode, if it is one of this broker's.
    pub fn set(&self, mode: &str) -> bool {
        if !mode.starts_with("mqtt_") {
            return false;
        }
        *self.mode.lock() = mode.to_owned();
        true
    }

    /// The dial `hars` is given.
    pub fn dial(self: &Arc<Self>) -> Dial {
        let fake = self.clone();
        Arc::new(move |host, port| {
            let fake = fake.clone();
            Box::pin(async move {
                if host != HOST || port != PORT || *fake.mode.lock() == "mqtt_down" {
                    return Err(std::io::ErrorKind::ConnectionRefused.into());
                }
                let (ours, theirs) = tokio::io::duplex(1 << 16);
                tokio::spawn(fake.serve(theirs));
                Ok(Box::new(ours) as Box<dyn Stream>)
            })
        })
    }

    /// The connections opened since the last call that have ended, as the
    /// generator records them (`connect`, `then`), once `want` of them
    /// have (or 5 s have passed). The rest (the entry's client) are left.
    pub async fn take_closed(&self, want: usize) -> Vec<Value> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let closed = {
                let conns = self.conns.lock();
                let seen = *self.seen.lock();
                conns[seen.min(conns.len())..]
                    .iter()
                    .filter(|c| c.lock().closed)
                    .count()
            };
            if closed >= want || tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let conns = self.conns.lock();
        let mut seen = self.seen.lock();
        let out = conns[*seen..]
            .iter()
            .filter_map(|c| {
                let c = c.lock();
                c.closed
                    .then(|| json!({"connect": c.connect, "then": c.then}))
            })
            .collect();
        *seen = conns.len();
        out
    }

    async fn serve(self: Arc<Self>, mut s: tokio::io::DuplexStream) {
        let mut buf = Vec::new();
        let mut conn: Option<Arc<Mutex<Conn>>> = None;
        let mut v5 = false;
        'read: loop {
            while let Some((first, body, used)) = frame(&buf) {
                buf.drain(..used);
                let kind = first >> 4;
                let Some(c) = &conn else {
                    if kind != 1 {
                        break 'read;
                    }
                    let connect = decode_connect(&body);
                    v5 = connect["level"] == 5;
                    let c = Arc::new(Mutex::new(Conn {
                        connect,
                        then: Vec::new(),
                        closed: false,
                    }));
                    self.conns.lock().push(c.clone());
                    conn = Some(c);
                    // As `Refusing.answer`, then `Broker.answer`.
                    let reply: &[u8] = match (self.mode.lock().as_str(), v5) {
                        ("mqtt_refuse", true) => &[0x20, 3, 0, 0x86, 0],
                        ("mqtt_refuse", false) => &[0x20, 2, 0, 4],
                        (_, true) => &[0x20, 3, 0, 0, 0],
                        (_, false) => &[0x20, 2, 0, 0],
                    };
                    let refused = reply[3] != 0;
                    if s.write_all(reply).await.is_err() || refused {
                        break 'read;
                    }
                    continue;
                };
                c.lock().then.push(decode_other(first, &body));
                let reply = match kind {
                    // SUBACK: each topic's QoS granted.
                    8 => {
                        let mut i = 2;
                        if v5 {
                            let (len, n) = varint(&body[i..]).unwrap_or((0, 1));
                            i += n + len;
                        }
                        let mut topics = Vec::new();
                        while i + 2 <= body.len() {
                            let len = usize::from(u16::from_be_bytes([body[i], body[i + 1]]));
                            i += 2 + len;
                            topics.push(body.get(i).copied().unwrap_or(0) & 3);
                            i += 1;
                        }
                        let mut out = body[..2].to_vec();
                        if v5 {
                            out.push(0);
                        }
                        out.extend(topics);
                        packet(0x90, &out)
                    }
                    // PUBLISH at QoS 1 or 2: PUBACK or PUBREC.
                    3 if first & 0x06 != 0 => {
                        let len = usize::from(u16::from_be_bytes([body[0], body[1]]));
                        let id = &body[2 + len..4 + len];
                        packet(if first & 0x02 != 0 { 0x40 } else { 0x50 }, id)
                    }
                    6 => packet(0x70, &body[..2]),
                    12 => vec![0xd0, 0],
                    14 => break 'read,
                    _ => Vec::new(),
                };
                if !reply.is_empty() && s.write_all(&reply).await.is_err() {
                    break 'read;
                }
            }
            let mut chunk = [0u8; 1024];
            match s.read(&mut chunk).await {
                Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                _ => break,
            }
        }
        if let Some(c) = conn {
            c.lock().closed = true;
        }
    }
}

fn packet(first: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![first, u8::try_from(body.len()).unwrap()];
    out.extend_from_slice(body);
    out
}

fn varint(b: &[u8]) -> Option<(usize, usize)> {
    let (mut n, mut mult) = (0usize, 1usize);
    for (i, byte) in b.iter().enumerate().take(4) {
        n += usize::from(byte & 0x7f) * mult;
        mult *= 128;
        if byte & 0x80 == 0 {
            return Some((n, i + 1));
        }
    }
    None
}

/// One whole packet at the front of `buf`: its first byte, its body and
/// how many bytes it took.
fn frame(buf: &[u8]) -> Option<(u8, Vec<u8>, usize)> {
    let first = *buf.first()?;
    let (len, n) = varint(&buf[1..])?;
    let end = 1 + n + len;
    (buf.len() >= end).then(|| (first, buf[1 + n..end].to_vec(), end))
}

fn str16(b: &[u8], i: &mut usize) -> String {
    let len = usize::from(u16::from_be_bytes([b[*i], b[*i + 1]]));
    let s = String::from_utf8_lossy(&b[*i + 2..*i + 2 + len]).into_owned();
    *i += 2 + len;
    s
}

/// `mqtt.py`'s `decode` of a `CONNECT`, a random client id (22
/// characters) written `<random>`. Properties are left out but for an
/// empty set, which is all `hars` and HA send in these vectors.
fn decode_connect(b: &[u8]) -> Value {
    let mut i = 0;
    let protocol = str16(b, &mut i);
    let (level, flags) = (b[i], b[i + 1]);
    let keepalive = u16::from_be_bytes([b[i + 2], b[i + 3]]);
    i += 4;
    let mut out = Map::new();
    out.insert("type".into(), json!("CONNECT"));
    out.insert("protocol".into(), json!(protocol));
    out.insert("level".into(), json!(level));
    out.insert("clean".into(), json!(flags & 0x02 != 0));
    out.insert("keepalive".into(), json!(keepalive));
    let props = |b: &[u8], i: &mut usize| {
        let (len, n) = varint(&b[*i..]).unwrap();
        *i += n + len;
        if len == 0 {
            json!({})
        } else {
            json!({"undecoded": len})
        }
    };
    if level == 5 {
        out.insert("properties".into(), props(b, &mut i));
    }
    let client_id = str16(b, &mut i);
    let client_id = if client_id.len() == 22 {
        "<random>".to_owned()
    } else {
        client_id
    };
    out.insert("client_id".into(), json!(client_id));
    if flags & 0x04 != 0 {
        let mut will = Map::new();
        will.insert("qos".into(), json!((flags >> 3) & 3));
        will.insert("retain".into(), json!(flags & 0x20 != 0));
        if level == 5 {
            will.insert("properties".into(), props(b, &mut i));
        }
        will.insert("topic".into(), json!(str16(b, &mut i)));
        will.insert("payload".into(), json!(str16(b, &mut i)));
        out.insert("will".into(), Value::Object(will));
    }
    if flags & 0x80 != 0 {
        out.insert("username".into(), json!(str16(b, &mut i)));
    }
    if flags & 0x40 != 0 {
        out.insert("password".into(), json!(str16(b, &mut i)));
    }
    Value::Object(out)
}

/// The other packets, by type: only a `DISCONNECT` follows a `CONNECT` on
/// the connections these vectors compare.
fn decode_other(first: u8, body: &[u8]) -> Value {
    match first >> 4 {
        14 if body.is_empty() => json!({"type": "DISCONNECT"}),
        14 => json!({"type": "DISCONNECT", "reason": body[0]}),
        kind => json!({"type": format!("packet {kind}")}),
    }
}
