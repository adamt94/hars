//! Cast devices on mDNS (`_googlecast._tcp.local.`), without the socket:
//! packets go in, and what appeared or went comes out. Only what a Cast
//! device's announcement needs is read (`PTR`, `SRV`, `TXT`, `A`); every
//! other device's packets on the network are dropped after a look at their
//! records' names.

use super::models::{Device, Service, UNKNOWN_MODEL, kind_at};
use super::uuid::Uuid;
use std::net::Ipv4Addr;
use std::time::Duration;
use tokio::time::Instant;

const TYPE: &str = "_googlecast._tcp.local.";
const A: u16 = 1;
const PTR: u16 = 12;
const TXT: u16 = 16;
const SRV: u16 = 33;
const IN: u16 = 1;

/// zeroconf keeps a `PTR` for at least this long.
const MIN_TTL: u32 = 1125;
/// Questions for the records an instance's announcement left out.
const TRIES: u8 = 3;
/// More instances than a home has: what a packet can make is bounded.
const MAX_INSTANCES: usize = 256;
/// The questions about instances that a packet has room for.
const QUESTIONS: usize = 16;

fn write_name(out: &mut Vec<u8>, name: &str) {
    // An instance's name can have dots in it; they are kept as one label.
    let labels = match name.strip_suffix(TYPE) {
        Some(instance) if !instance.is_empty() => Some(instance.trim_end_matches('.'))
            .into_iter()
            .chain(TYPE.split('.')),
        _ => None.into_iter().chain(name.split('.')),
    };
    for label in labels.filter(|l| !l.is_empty()) {
        let label = &label.as_bytes()[..label.len().min(63)];
        out.push(label.len() as u8);
        out.extend(label);
    }
    out.push(0);
}

/// A question for each name and record type.
fn query(questions: &[(&str, u16)]) -> Vec<u8> {
    let mut out = vec![0; 12];
    out[4..6].copy_from_slice(&(questions.len() as u16).to_be_bytes());
    for (name, kind) in questions {
        write_name(&mut out, name);
        out.extend(kind.to_be_bytes());
        out.extend(IN.to_be_bytes());
    }
    out
}

/// "Which Cast devices are there?"
pub fn browse() -> Vec<u8> {
    query(&[(TYPE, PTR)])
}

/// A packet's bytes, read in order.
struct Reader<'a> {
    packet: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let bytes = self.packet.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(bytes)
    }

    fn u16(&mut self) -> Option<u16> {
        self.bytes(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Option<u32> {
        self.bytes(4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// A name, its compression pointers followed. Pointers only ever go
    /// back, so it ends.
    fn name(&mut self) -> Option<String> {
        let mut name = String::new();
        let mut at = self.at;
        let mut end = None;
        let mut before = self.at;
        loop {
            let length = usize::from(*self.packet.get(at)?);
            match length {
                0 => {
                    self.at = end.unwrap_or(at + 1);
                    return Some(name);
                }
                1..=63 => {
                    let label = self.packet.get(at + 1..at + 1 + length)?;
                    if name.len() + length > 255 {
                        return None;
                    }
                    name.push_str(&String::from_utf8_lossy(label));
                    name.push('.');
                    at += 1 + length;
                }
                0xc0.. => {
                    let low = usize::from(*self.packet.get(at + 1)?);
                    let to = (length & 0x3f) << 8 | low;
                    if to >= before {
                        return None;
                    }
                    end.get_or_insert(at + 2);
                    before = to;
                    at = to;
                }
                _ => return None,
            }
        }
    }
}

/// A `TXT` record's keys that matter.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Text {
    id: Option<String>,
    model: Option<String>,
    name: Option<String>,
}

fn parse_text(mut data: &[u8]) -> Text {
    let mut text = Text::default();
    while let Some((&length, rest)) = data.split_first() {
        let (entry, rest) = rest.split_at(rest.len().min(length.into()));
        data = rest;
        let entry = String::from_utf8_lossy(entry);
        let Some((key, value)) = entry.split_once('=') else {
            continue;
        };
        let field = match key {
            "id" => &mut text.id,
            "md" => &mut text.model,
            "fn" => &mut text.name,
            _ => continue,
        };
        // The first of a key counts.
        field.get_or_insert_with(|| value.to_owned());
    }
    text
}

#[derive(Debug)]
struct Instance {
    /// As it was announced first.
    name: String,
    seen: Instant,
    ttl: Duration,
    /// How many of its refreshes were asked for.
    refreshed: usize,
    target: Option<(String, u16)>,
    text: Option<Text>,
    /// Questions sent for what is missing, and when to send another.
    asked: u8,
    ask_at: Option<Instant>,
    /// What was said of it last.
    told: Option<(Device, Service)>,
}

/// When an instance is asked for again, in hundredths of its life.
const REFRESH: [u32; 3] = [75, 85, 95];

impl Instance {
    fn complete(&self) -> bool {
        self.target.is_some() && self.text.is_some()
    }

    fn expires(&self) -> Instant {
        self.seen + self.ttl
    }

    /// The next refresh, or its end.
    fn next(&self) -> Instant {
        let due = match REFRESH.get(self.refreshed) {
            Some(share) => self.seen + self.ttl * *share / 100,
            None => self.expires(),
        };
        self.ask_at.map_or(due, |ask| ask.min(due))
    }
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// A device appeared, or changed.
    Found(Device, Service),
    /// The instance with this name went.
    Lost(String),
}

/// The Cast devices on the network, as their announcements say.
#[derive(Debug, Default)]
pub struct Browser {
    instances: Vec<Instance>,
    /// The hosts' addresses. Kept while an instance names the host.
    hosts: Vec<(String, Ipv4Addr)>,
}

impl Browser {
    /// Read a packet that came at `now`.
    pub fn receive(&mut self, packet: &[u8], now: Instant) -> Vec<Event> {
        self.read(packet, now);
        self.settle(now)
    }

    /// `None` where the packet ends early or isn't one.
    fn read(&mut self, packet: &[u8], now: Instant) -> Option<()> {
        let mut reader = Reader { packet, at: 2 };
        // Only answers.
        if reader.u16()? & 0x8000 == 0 {
            return None;
        }
        let questions = reader.u16()?;
        let records =
            usize::from(reader.u16()?) + usize::from(reader.u16()?) + usize::from(reader.u16()?);
        for _ in 0..questions {
            reader.name()?;
            reader.bytes(4)?;
        }
        let start = reader.at;
        // The records can come in any order: the instances first, then what
        // is said of them, then their hosts.
        for pass in [PTR, SRV, A] {
            reader.at = start;
            for _ in 0..records {
                let name = reader.name()?;
                let kind = reader.u16()?;
                let class = reader.u16()?;
                let ttl = reader.u32()?;
                let length = usize::from(reader.u16()?);
                let data = reader.at;
                reader.bytes(length)?;
                let end = reader.at;
                if class & 0x7fff != IN {
                    continue;
                }
                match (pass, kind) {
                    (PTR, PTR) if name.eq_ignore_ascii_case(TYPE) => {
                        reader.at = data;
                        if let Some(instance) = reader.name() {
                            self.announce(instance, ttl, now);
                        }
                    }
                    (SRV, SRV) => {
                        reader.at = data + 4;
                        let port = reader.u16();
                        let target = reader.name();
                        if let (Some(port), Some(target), Some(instance)) =
                            (port, target, self.instance(&name))
                            && ttl > 0
                        {
                            instance.target = Some((target.to_lowercase(), port));
                        }
                    }
                    (SRV, TXT) => {
                        if let Some(instance) = self.instance(&name)
                            && ttl > 0
                        {
                            instance.text = Some(parse_text(&packet[data..end]));
                        }
                    }
                    (A, A) if length == 4 && ttl > 0 => {
                        let name = name.to_lowercase();
                        let address: [u8; 4] = packet[data..end].try_into().ok()?;
                        self.address(name, address.into());
                    }
                    _ => {}
                }
                reader.at = end;
            }
        }
        Some(())
    }

    fn instance(&mut self, name: &str) -> Option<&mut Instance> {
        self.instances
            .iter_mut()
            .find(|i| i.name.eq_ignore_ascii_case(name))
    }

    fn announce(&mut self, name: String, ttl: u32, now: Instant) {
        // A subtype's name, which some send.
        if name
            .to_lowercase()
            .ends_with("_sub._googlecast._tcp.local.")
        {
            return;
        }
        let life = Duration::from_secs(ttl.max(MIN_TTL).into());
        if let Some(instance) = self.instance(&name) {
            instance.seen = now;
            instance.refreshed = 0;
            // What went unanswered is asked for again.
            if instance.asked >= TRIES {
                instance.asked = 0;
            }
            // A goodbye.
            instance.ttl = if ttl == 0 { Duration::ZERO } else { life };
        } else if ttl > 0 && self.instances.len() < MAX_INSTANCES {
            self.instances.push(Instance {
                name,
                seen: now,
                ttl: life,
                refreshed: 0,
                target: None,
                text: None,
                asked: 0,
                ask_at: None,
                told: None,
            });
        }
    }

    fn address(&mut self, host: String, address: Ipv4Addr) {
        let named = |i: &Instance| i.target.as_ref().is_some_and(|(target, _)| *target == host);
        if !self.instances.iter().any(named) {
            return;
        }
        match self.hosts.iter_mut().find(|(h, _)| *h == host) {
            Some((_, known)) => *known = address,
            None => self.hosts.push((host, address)),
        }
    }

    /// What changed: instances that are over go, and complete ones are told
    /// of if they are news.
    fn settle(&mut self, now: Instant) -> Vec<Event> {
        let mut events = Vec::new();
        self.instances.retain(|instance| {
            let stays = instance.expires() > now;
            if !stays && instance.told.is_some() {
                events.push(Event::Lost(instance.name.clone()));
            }
            stays
        });
        let instances = &self.instances;
        self.hosts.retain(|(host, _)| {
            let named = |i: &Instance| i.target.as_ref().is_some_and(|(target, _)| target == host);
            instances.iter().any(named)
        });
        for instance in &mut self.instances {
            let (Some((target, port)), Some(text)) = (&instance.target, &instance.text) else {
                // Its announcement was cut short: ask for the rest.
                if instance.asked == 0 && instance.ask_at.is_none() {
                    instance.ask_at = Some(now);
                }
                continue;
            };
            let address = self.hosts.iter().find(|(host, _)| host == target);
            if address.is_none() && instance.asked < TRIES {
                if instance.ask_at.is_none() {
                    instance.ask_at = Some(now);
                }
                continue;
            }
            if address.is_some() {
                instance.ask_at = None;
                instance.asked = 0;
            }
            let Some(uuid) = text.id.as_deref().and_then(Uuid::parse) else {
                continue;
            };
            let model = text.model.clone().filter(|m| !m.is_empty());
            let model = model.unwrap_or_else(|| UNKNOWN_MODEL.to_owned());
            let device = Device {
                uuid,
                name: text.name.clone(),
                kind: kind_at(*port, &model),
                model,
            };
            let service = Service {
                instance: Some(instance.name.clone()),
                // Without an address the system may know the host's name.
                host: address.map_or_else(
                    || target.trim_end_matches('.').to_owned(),
                    |(_, address)| address.to_string(),
                ),
                port: *port,
            };
            let news = (device, service);
            if instance.told.as_ref() != Some(&news) {
                instance.told = Some(news.clone());
                events.push(Event::Found(news.0, news.1));
            }
        }
        events
    }

    /// When [`Browser::tick`] is next due.
    pub fn next(&self) -> Option<Instant> {
        self.instances.iter().map(Instance::next).min()
    }

    /// What is due at `now`: the query to send, if any, and the instances
    /// that are over.
    pub fn tick(&mut self, now: Instant) -> (Option<Vec<u8>>, Vec<Event>) {
        let mut again = false;
        let mut missing = Vec::new();
        for instance in &mut self.instances {
            // The others stay due, and are asked for in the next packet.
            if instance.ask_at.is_some_and(|at| at <= now) && missing.len() + 2 <= QUESTIONS {
                instance.asked += 1;
                instance.ask_at = (instance.asked < TRIES)
                    .then(|| now + Duration::from_secs(1 << instance.asked));
                if !instance.complete() {
                    missing.push((instance.name.clone(), SRV));
                    missing.push((instance.name.clone(), TXT));
                } else if let Some((target, _)) = &instance.target {
                    missing.push((target.clone(), A));
                }
            }
            while let Some(share) = REFRESH.get(instance.refreshed)
                && instance.seen + instance.ttl * *share / 100 <= now
            {
                instance.refreshed += 1;
                again = true;
            }
        }
        let mut questions: Vec<(&str, u16)> = missing
            .iter()
            .map(|(name, kind)| (name.as_str(), *kind))
            .collect();
        if again {
            questions.push((TYPE, PTR));
        }
        let query = (!questions.is_empty()).then(|| query(&questions));
        (query, self.settle(now))
    }
}

#[cfg(test)]
mod tests {
    use super::super::status::CastType;
    use super::*;
    use serde_json::{Value, json};

    fn hex(text: &Value) -> Vec<u8> {
        let text = text.as_str().unwrap();
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    fn vectors() -> Value {
        serde_json::from_str(include_str!("vectors/discovery.json")).unwrap()
    }

    /// `vectors/discovery.json`: packets zeroconf wrote, and the devices
    /// PyChromecast's `CastBrowser` read from them.
    #[tokio::test(start_paused = true)]
    async fn announcements_as_pychromecast_reads_them() {
        let vectors = vectors();
        assert_eq!(browse(), hex(&vectors["query"]));
        for case in vectors["mdns"].as_array().unwrap() {
            let about = &case["about"];
            let now = Instant::now();
            let mut browser = Browser::default();
            let events = browser.receive(&hex(&case["packet"]), now);
            let found: Vec<Value> = events
                .iter()
                .map(|e| {
                    let Event::Found(device, service) = e else {
                        panic!("{about}: {e:?}");
                    };
                    assert_eq!(service.instance.as_deref(), case["service"].as_str());
                    let kind = device.kind.clone().map(|(cast_type, maker)| {
                        let cast_type = match cast_type {
                            CastType::Cast => "cast",
                            CastType::Audio => "audio",
                            CastType::Group => "group",
                        };
                        (cast_type, maker)
                    });
                    json!({"uuid": device.uuid.to_string(), "model": device.model,
                           "name": device.name, "host": service.host, "port": service.port,
                           "cast_type": kind.as_ref().map(|k| k.0),
                           "manufacturer": kind.as_ref().map(|k| &k.1)})
                })
                .collect();
            assert_eq!(Value::from(found.clone()), case["devices"], "{about}");
            // The same again is no news.
            assert_eq!(browser.receive(&hex(&case["packet"]), now), [], "{about}");
            let lost = browser.receive(&hex(&case["goodbye"]), now);
            let expected: Vec<Event> = found
                .iter()
                .map(|_| Event::Lost(case["service"].as_str().unwrap().to_owned()))
                .collect();
            assert_eq!(lost, expected, "{about}");
            assert_eq!(browser.next(), None, "{about}");
            assert!(browser.hosts.is_empty(), "{about}");
        }
    }

    /// Asked for again at 75, 85 and 95 % of its life, and gone at its end.
    #[tokio::test(start_paused = true)]
    async fn a_silent_device_is_asked_for_and_then_lost() {
        let vectors = vectors();
        let start = Instant::now();
        let mut browser = Browser::default();
        browser.receive(&hex(&vectors["mdns"][0]["packet"]), start);
        let life = f64::from(MIN_TTL);
        for share in [0.75, 0.85, 0.95] {
            let next = browser.next().unwrap();
            assert_eq!(next, start + Duration::from_secs_f64(life * share));
            assert_eq!(browser.tick(next), (Some(browse()), vec![]));
        }
        let end = browser.next().unwrap();
        assert_eq!(end, start + Duration::from_secs(MIN_TTL.into()));
        let (query, events) = browser.tick(end);
        assert_eq!(query, None);
        assert!(matches!(&events[..], [Event::Lost(name)] if name.starts_with("Chromecast-1.")));
        assert_eq!(browser.next(), None);
    }

    /// Records that come one by one are asked for, three times at most.
    #[tokio::test(start_paused = true)]
    async fn missing_records_are_asked_for() {
        let packet = hex(&vectors()["mdns"][0]["packet"]);
        // Only the PTR: the three additional records cut off.
        let mut only = packet.clone();
        only[11] = 0;
        let mut now = Instant::now();
        let mut browser = Browser::default();
        assert_eq!(browser.receive(&only, now), []);
        for n in 0..TRIES {
            now = browser.next().unwrap();
            let (query, events) = browser.tick(now);
            let query = query.unwrap();
            assert_eq!((&query[4..6], events), (&[0, 2][..], vec![]), "{n}");
        }
        // Then not before its refresh.
        assert!(browser.next().unwrap() > now + Duration::from_secs(60));
        // Announced again, it is asked for again.
        now += Duration::from_secs(30);
        browser.receive(&only, now);
        for n in 0..TRIES {
            now = browser.next().unwrap();
            assert!(browser.tick(now).0.is_some(), "{n}");
        }
        assert!(browser.next().unwrap() > now + Duration::from_secs(60));
        // The rest comes late.
        let events = browser.receive(&packet, now);
        assert!(matches!(&events[..], [Event::Found(..)]), "{events:?}");
    }

    /// More instances than one query has room for: the others are asked for
    /// at once in the next, and none gives up a try.
    #[tokio::test(start_paused = true)]
    async fn many_missing_records_take_more_queries() {
        let now = Instant::now();
        let mut browser = Browser::default();
        for n in 0..20 {
            browser.announce(format!("Device-{n}.{TYPE}"), 120, now);
        }
        browser.settle(now);
        let mut questions = Vec::new();
        while browser.next().unwrap() <= now {
            let (query, _) = browser.tick(now);
            questions.push(query.unwrap()[5]);
        }
        assert_eq!(questions, [16, 16, 8]);
        assert!(browser.instances.iter().all(|i| i.asked == 1));
    }

    /// Whatever comes, reading it ends without a panic.
    #[tokio::test(start_paused = true)]
    async fn broken_packets_are_dropped() {
        let vectors = vectors();
        let now = Instant::now();
        for case in vectors["mdns"].as_array().unwrap() {
            let packet = hex(&case["packet"]);
            for n in 0..packet.len() {
                Browser::default().receive(&packet[..n], now);
                for flip in [0x01, 0x80, 0xc0, 0xff] {
                    let mut broken = packet.clone();
                    broken[n] ^= flip;
                    let mut browser = Browser::default();
                    browser.receive(&broken, now);
                    browser.tick(now);
                }
            }
        }
        // A name that points at itself.
        let mut looped = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0];
        looped.extend([0xc0, 12, 0, 12, 0, 1, 0, 0, 0, 9, 0, 0]);
        assert_eq!(Browser::default().receive(&looped, now), []);
        // A question isn't an answer.
        assert_eq!(Browser::default().receive(&browse(), now), []);
    }
}
