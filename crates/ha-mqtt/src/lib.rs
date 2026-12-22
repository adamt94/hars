//! MQTT subscription requests shared by the automation engine and the broker
//! client. Only changes to the set go through watch, never broker messages.
//! The client can start after the automations (a broker added from Settings).

pub mod packet;

use ha_core::template::{Template, Var};
use std::collections::BTreeMap;
use std::sync::{
    Arc, OnceLock, Weak,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::watch;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Ascii,
    Latin1,
    Raw,
}

/// Actual topic, payload, parsed JSON when available and delivered QoS.
pub type Callback = dyn Fn(&str, Var, Option<Var>, u8) + Send + Sync;

/// HA converts a bytes literal once when attaching the trigger.
pub enum Payload {
    Text(String),
    Bytes(Vec<u8>),
}

pub struct Filter {
    pub topic: String,
    pub qos: u8,
    pub encoding: Encoding,
    pub payload: Option<Payload>,
    pub value_template: Option<Arc<Template>>,
    pub callback: Weak<Callback>,
}

pub type Filters = BTreeMap<u64, Arc<Filter>>;

#[derive(Default)]
pub struct Topics {
    next: AtomicU64,
    filters: OnceLock<watch::Sender<Filters>>,
}

impl Topics {
    // No watch channel on installations with neither a broker nor triggers.
    fn filters(&self) -> &watch::Sender<Filters> {
        self.filters.get_or_init(Default::default)
    }

    pub fn watch(&self) -> watch::Receiver<Filters> {
        self.filters().subscribe()
    }

    pub fn listen(
        self: &Arc<Self>,
        topic: String,
        qos: u8,
        encoding: Encoding,
        payload: Option<String>,
        value_template: Option<Arc<Template>>,
        callback: Arc<Callback>,
    ) -> Result<Subscription, String> {
        valid_subscribe_topic(&topic)?;
        let filter = Filter {
            topic,
            qos,
            encoding,
            payload: payload.map(|s| match bytes_literal(&s) {
                Some(bytes) => Payload::Bytes(bytes),
                None => Payload::Text(s),
            }),
            value_template,
            callback: Arc::downgrade(&callback),
        };
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.filters().send_modify(|filters| {
            filters.insert(id, Arc::new(filter));
        });
        Ok(Subscription {
            topics: self.clone(),
            id,
            _callback: callback,
        })
    }
}

/// Dropping this detaches the trigger, including while a value template
/// is rendering. The broker holds only a weak reference to the callback.
pub struct Subscription {
    topics: Arc<Topics>,
    id: u64,
    _callback: Arc<Callback>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.topics.filters().send_modify(|filters| {
            filters.remove(&self.id);
        });
    }
}

/// `valid_subscribe_topic`.
pub fn valid_subscribe_topic(topic: &str) -> Result<(), String> {
    valid_topic(topic)?;
    let bytes = topic.as_bytes();
    for (i, &c) in bytes.iter().enumerate() {
        if c == b'+'
            && ((i > 0 && bytes[i - 1] != b'/') || (i + 1 < bytes.len() && bytes[i + 1] != b'/'))
        {
            return Err("Single-level wildcard must occupy an entire level of the filter".into());
        }
    }
    if let Some(i) = topic.find('#') {
        if i != topic.len() - 1 {
            return Err(
                "Multi-level wildcard must be the last character in the topic filter.".into(),
            );
        }
        if topic.len() > 1 && bytes[i - 1] != b'/' {
            return Err("Multi-level wildcard must be after a topic level separator.".into());
        }
    }
    Ok(())
}

/// `valid_topic`.
pub fn valid_topic(topic: &str) -> Result<(), String> {
    if topic.is_empty() {
        return Err("MQTT topic name/filter must not be empty.".into());
    }
    if topic.len() > 65535 {
        return Err("MQTT topic name/filter must not be longer than 65535 encoded bytes.".into());
    }
    for c in topic.chars() {
        if c == '\0' {
            return Err("MQTT topic name/filter must not contain null character.".into());
        }
        if c <= '\u{1f}' || ('\u{7f}'..='\u{9f}').contains(&c) {
            return Err("MQTT topic name/filter must not contain control characters.".into());
        }
        if ('\u{fdd0}'..='\u{fdef}').contains(&c)
            || matches!(u32::from(c) & 0xFFFF, 0xFFFE | 0xFFFF)
        {
            return Err("MQTT topic name/filter must not contain non-characters.".into());
        }
    }
    Ok(())
}

/// `MQTTMatcher`: whether `topic` matches the filter.
pub fn matches(filter: &str, topic: &str) -> bool {
    let mut f = filter.split('/');
    let mut t = topic.split('/');
    let mut first = true;
    loop {
        match (f.next(), t.next()) {
            (Some("#"), _) => return !(first && topic.starts_with('$')),
            (Some("+"), Some(_)) => {
                if first && topic.starts_with('$') {
                    return false;
                }
            }
            (Some(a), Some(b)) if a == b => {}
            (None, None) => return true,
            _ => return false,
        }
        first = false;
    }
}

/// `convert_outgoing_mqtt_payload`: a Python bytes literal (`b'\x01'`)
/// as its bytes.
pub fn bytes_literal(s: &str) -> Option<Vec<u8>> {
    let body = s
        .strip_prefix("b'")
        .and_then(|r| r.strip_suffix('\''))
        .or_else(|| s.strip_prefix("b\"").and_then(|r| r.strip_suffix('"')))?;
    if body.as_bytes().contains(&0) {
        return None;
    }
    let mut out = Vec::with_capacity(body.len());
    let b = body.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            if !b[i].is_ascii() || b[i] == s.as_bytes()[1] || matches!(b[i], b'\n' | b'\r') {
                return None;
            }
            out.push(b[i]);
            i += 1;
            continue;
        }
        let c = *b.get(i + 1)?;
        i += 2;
        match c {
            b'\\' => out.push(b'\\'),
            b'\'' => out.push(b'\''),
            b'"' => out.push(b'"'),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'0'..=b'7' => {
                let mut v = u32::from(c - b'0');
                let mut n = 1;
                while n < 3 && i < b.len() && (b'0'..=b'7').contains(&b[i]) {
                    v = v * 8 + u32::from(b[i] - b'0');
                    i += 1;
                    n += 1;
                }
                out.push((v & 0xFF) as u8);
            }
            b'x' => {
                let hex = std::str::from_utf8(b.get(i..i + 2)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 2;
            }
            other => {
                out.push(b'\\');
                out.push(other);
            }
        }
    }
    Some(out)
}
