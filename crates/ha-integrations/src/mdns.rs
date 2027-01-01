//! Services on mDNS (`_googlecast._tcp.local.`, `_hap._tcp.local.`): the
//! [`Browser`] is without the socket: packets go in, and what appeared or
//! went comes out. Only what the announcement of a service of its type
//! needs is read (`PTR`, `SRV`, `TXT`, `A`, `AAAA`); every other packet on
//! the network is dropped after a look at its records' names.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::time::Instant;

/// Where mDNS is spoken.
pub const MDNS: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);
/// The largest mDNS packet.
pub(crate) const PACKET: usize = 9000;
/// When services are asked for after the start, then only as their
/// announcements age.
pub(crate) const FIRST: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_secs(1),
    Duration::from_secs(3),
];
/// Without a socket (no network yet), the wait to try again.
pub(crate) const SOCKET: Duration = Duration::from_secs(60);

pub(crate) const A: u16 = 1;
pub(crate) const PTR: u16 = 12;
pub(crate) const TXT: u16 = 16;
pub(crate) const AAAA: u16 = 28;
pub(crate) const SRV: u16 = 33;
pub(crate) const IN: u16 = 1;
/// The addresses kept of a host.
const MOST_ADDRESSES: usize = 16;

/// zeroconf keeps a `PTR` for at least this long.
pub(crate) const MIN_TTL: u32 = 1125;
/// Questions for the records an instance's announcement left out.
pub(crate) const TRIES: u8 = 3;
/// Unanswered, they are only sent again for an announcement that comes this
/// long after the last: an answer to them is one too.
const REST: Duration = Duration::from_secs(20);
/// More instances than a home has: what a packet can make is bounded.
const MAX_INSTANCES: usize = 256;
/// The questions about instances that a packet has room for.
const QUESTIONS: usize = 16;

/// Whether a service with this address can be reached there
/// (`HomeKitService.from_service_info`'s filter).
pub(crate) fn usable(address: &IpAddr) -> bool {
    match address {
        IpAddr::V4(a) => !a.is_link_local() && !a.is_unspecified(),
        IpAddr::V6(a) => !a.is_unicast_link_local() && !a.is_unspecified(),
    }
}

/// A socket that hears what is sent to `at`: the mDNS group, shared with
/// the machine's other mDNS programs, or a stand-in on 127.0.0.1.
pub(crate) fn listen(at: SocketAddrV4) -> std::io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_nonblocking(true)?;
    let from = if at.ip().is_multicast() {
        socket.set_reuse_address(true)?;
        #[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
        socket.set_reuse_port(true)?;
        SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, at.port())
    } else {
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)
    };
    socket.bind(&SocketAddr::V4(from).into())?;
    if at.ip().is_multicast() {
        socket.join_multicast_v4(at.ip(), &Ipv4Addr::UNSPECIFIED)?;
        // As mDNS asks (RFC 6762 section 11).
        socket.set_multicast_ttl_v4(255)?;
    }
    UdpSocket::from_std(socket.into())
}

pub(crate) fn write_name(out: &mut Vec<u8>, name: &str, kind: &str) {
    // An instance's name can have dots in it; they are kept as one label.
    let labels = match name.strip_suffix(kind) {
        Some(instance) if !instance.is_empty() => Some(instance.trim_end_matches('.'))
            .into_iter()
            .chain(kind.split('.')),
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
fn query(questions: &[(&str, u16)], of: &str) -> Vec<u8> {
    let mut out = vec![0; 12];
    out[4..6].copy_from_slice(&(questions.len() as u16).to_be_bytes());
    for (name, kind) in questions {
        write_name(&mut out, name, of);
        out.extend(kind.to_be_bytes());
        out.extend(IN.to_be_bytes());
    }
    out
}

/// "Which services of this type are there?"
pub(crate) fn browse(kind: &str) -> Vec<u8> {
    query(&[(kind, PTR)], kind)
}

/// A packet's bytes, read in order.
pub(crate) struct Reader<'a> {
    pub packet: &'a [u8],
    pub at: usize,
}

impl<'a> Reader<'a> {
    pub fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let bytes = self.packet.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(bytes)
    }

    pub fn u16(&mut self) -> Option<u16> {
        self.bytes(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }

    pub fn u32(&mut self) -> Option<u32> {
        self.bytes(4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// A name, its compression pointers followed. Pointers only ever go
    /// back, so it ends.
    pub fn name(&mut self) -> Option<String> {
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

/// A `TXT` record's keys and values.
pub(crate) type Text = Vec<(String, String)>;

/// Those with one of these keys, in any case.
fn parse_text(mut data: &[u8], keys: &[&str]) -> Text {
    let mut text = Text::new();
    while let Some((&length, rest)) = data.split_first() {
        let (entry, rest) = rest.split_at(rest.len().min(length.into()));
        data = rest;
        let entry = String::from_utf8_lossy(entry);
        let Some((key, value)) = entry.split_once('=') else {
            continue;
        };
        // The first of a key counts.
        if keys.iter().any(|k| k.eq_ignore_ascii_case(key)) && !text.iter().any(|(k, _)| k == key) {
            text.push((key.to_owned(), value.to_owned()));
        }
    }
    text
}

/// A service as it is announced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Service {
    /// Its instance's whole name.
    pub name: String,
    pub host: String,
    /// The IPv4 addresses first, and of those the latest first.
    pub addresses: Vec<IpAddr>,
    pub port: u16,
    pub text: Text,
}

#[derive(Debug)]
pub(crate) struct Instance {
    /// As it was announced first.
    name: String,
    seen: Instant,
    ttl: Duration,
    /// How many of its refreshes were asked for.
    refreshed: usize,
    target: Option<(String, u16)>,
    text: Option<Text>,
    /// Questions sent for what is missing, and when to send another.
    pub(crate) asked: u8,
    ask_at: Option<Instant>,
    /// What it said may be old: ask for all of it, once.
    doubted: bool,
    /// Its service data or address list needs comparing with the last report.
    dirty: bool,
    /// What was said of it last.
    told: Option<Service>,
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
        if self.doubted {
            return self.seen;
        }
        let due = match REFRESH.get(self.refreshed) {
            Some(share) => self.seen + self.ttl * *share / 100,
            None => self.expires(),
        };
        self.ask_at.map_or(due, |ask| ask.min(due))
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Event {
    /// A service appeared, or changed.
    Found(Service),
    /// The instance with this name went.
    Lost(String),
}

/// The services of a type on the network, as their announcements say.
#[derive(Debug)]
pub(crate) struct Browser {
    kind: &'static str,
    /// The `TXT` keys that matter.
    keys: &'static [&'static str],
    /// Whether IPv6 addresses do.
    v6: bool,
    pub(crate) instances: Vec<Instance>,
    // An SRV changed host. Drop orphaned addresses after the whole packet.
    prune_hosts: bool,
    /// The hosts' addresses. Kept while an instance names the host.
    pub(crate) hosts: Vec<(String, Vec<IpAddr>)>,
}

impl Browser {
    pub fn new(kind: &'static str, keys: &'static [&'static str], v6: bool) -> Self {
        Self {
            kind,
            keys,
            v6,
            instances: Vec::new(),
            hosts: Vec::new(),
            prune_hosts: false,
        }
    }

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
        // The hosts whose addresses of a family are this packet's.
        let mut fresh: Vec<(String, bool)> = Vec::new();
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
                    (PTR, PTR) if name.eq_ignore_ascii_case(self.kind) => {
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
                            let target = (target.to_lowercase(), port);
                            if instance.target.as_ref() != Some(&target) {
                                let replaced = instance.target.replace(target).is_some();
                                instance.dirty = true;
                                self.prune_hosts |= replaced;
                            }
                        }
                    }
                    (SRV, TXT) => {
                        let keys = self.keys;
                        if let Some(instance) = self.instance(&name)
                            && ttl > 0
                        {
                            let text = parse_text(&packet[data..end], keys);
                            if instance.text.as_ref() != Some(&text) {
                                instance.text = Some(text);
                                instance.dirty = true;
                            }
                        }
                    }
                    (A, A) if length == 4 && ttl > 0 => {
                        let name = name.to_lowercase();
                        let address: [u8; 4] = packet[data..end].try_into().ok()?;
                        self.address(name, Ipv4Addr::from(address).into(), &mut fresh);
                    }
                    (A, AAAA) if self.v6 && length == 16 && ttl > 0 => {
                        let name = name.to_lowercase();
                        let address: [u8; 16] = packet[data..end].try_into().ok()?;
                        self.address(name, address.into(), &mut fresh);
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

    pub(crate) fn announce(&mut self, name: String, ttl: u32, now: Instant) {
        // Only a name of this type is an instance's, and a subtype's, which
        // some send, isn't.
        let lower = name.to_lowercase();
        let instance = lower.strip_suffix(self.kind);
        let instance = instance.and_then(|rest| rest.strip_suffix('.'));
        let subtype = |i: &str| {
            let rest = i.strip_suffix("._sub");
            let last = rest.and_then(|rest| rest.rsplit('.').next());
            i == "_sub" || last.is_some_and(|label| label.starts_with('_'))
        };
        if instance.is_none_or(|i| i.is_empty() || subtype(i)) {
            return;
        }
        let life = Duration::from_secs(ttl.max(MIN_TTL).into());
        if let Some(instance) = self.instance(&name) {
            // What went unanswered is asked for again.
            if instance.asked >= TRIES && now.duration_since(instance.seen) >= REST {
                instance.asked = 0;
                instance.dirty = true;
            }
            instance.seen = now;
            instance.refreshed = 0;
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
                doubted: false,
                told: None,
                dirty: true,
            });
        }
    }

    /// A packet's addresses of a family replace those that were known.
    fn address(&mut self, host: String, address: IpAddr, fresh: &mut Vec<(String, bool)>) {
        let named = |i: &Instance| i.target.as_ref().is_some_and(|(target, _)| *target == host);
        let mut used = false;
        for instance in &mut self.instances {
            if named(instance) {
                instance.dirty = true;
                used = true;
            }
        }
        if !used {
            return;
        }
        let v4 = address.is_ipv4();
        let i = match self.hosts.iter().position(|(h, _)| *h == host) {
            Some(i) => i,
            None => {
                self.hosts.push((host.clone(), Vec::new()));
                self.hosts.len() - 1
            }
        };
        let known = &mut self.hosts[i].1;
        if !fresh.iter().any(|(h, four)| *h == host && *four == v4) {
            known.retain(|a| a.is_ipv4() != v4);
            fresh.push((host, v4));
        }
        known.retain(|a| *a != address);
        let first = known.iter().position(|a| a.is_ipv4() == v4);
        let first = first.unwrap_or(if v4 { 0 } else { known.len() });
        known.insert(first, address);
        known.truncate(MOST_ADDRESSES);
    }

    /// What changed: instances that are over go, and complete ones are told
    /// of if they are news.
    pub(crate) fn settle(&mut self, now: Instant) -> Vec<Event> {
        let mut events = Vec::new();
        let before = self.instances.len();
        self.instances.retain(|instance| {
            let stays = instance.expires() > now;
            if !stays && instance.told.is_some() {
                events.push(Event::Lost(instance.name.clone()));
            }
            stays
        });
        if std::mem::take(&mut self.prune_hosts) || before != self.instances.len() {
            let instances = &self.instances;
            self.hosts.retain(|(host, _)| {
                let named =
                    |i: &Instance| i.target.as_ref().is_some_and(|(target, _)| target == host);
                instances.iter().any(named)
            });
        }
        for instance in &mut self.instances {
            if !std::mem::take(&mut instance.dirty) {
                continue;
            }
            let (Some((target, port)), Some(text)) = (&instance.target, &instance.text) else {
                // Its announcement was cut short: ask for the rest.
                if instance.asked == 0 && instance.ask_at.is_none() {
                    instance.ask_at = Some(now);
                }
                continue;
            };
            let addresses = self.hosts.iter().find(|(host, _)| host == target);
            let addresses = addresses.map_or(&[][..], |(_, all)| all);
            // One that can be used is asked for.
            let known = addresses.iter().any(|a| !self.v6 || usable(a));
            if !known && instance.asked < TRIES {
                if instance.ask_at.is_none() {
                    instance.ask_at = Some(now);
                }
                if addresses.is_empty() {
                    continue;
                }
            }
            if known {
                instance.ask_at = None;
                instance.asked = 0;
            }
            let told = instance.told.as_ref();
            let same = |s: &Service| {
                s.host == *target && s.port == *port && s.addresses == addresses && s.text == *text
            };
            if !told.is_some_and(same) {
                let service = Service {
                    name: instance.name.clone(),
                    host: target.clone(),
                    addresses: addresses.to_vec(),
                    port: *port,
                    text: text.clone(),
                };
                instance.told = Some(service.clone());
                events.push(Event::Found(service));
            }
        }
        events
    }

    /// The next [`Browser::tick`], due now, asks for all there is to know of
    /// every instance: it may have changed without a word.
    #[cfg(feature = "homekit")]
    pub fn doubt(&mut self) {
        for instance in &mut self.instances {
            instance.doubted = instance.complete();
        }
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
            let due = instance.ask_at.is_some_and(|at| at <= now);
            let doubted = instance.doubted;
            let questions = if doubted { 4 } else { 2 };
            if (due || doubted) && missing.len() + questions <= QUESTIONS {
                instance.doubted = false;
                if due {
                    instance.asked += 1;
                    // With no address, fall back to the host name on the last try.
                    instance.dirty |= instance.asked == TRIES;
                    instance.ask_at = (instance.asked < TRIES)
                        .then(|| now + Duration::from_secs(1 << instance.asked));
                }
                if doubted || !instance.complete() {
                    missing.push((instance.name.clone(), SRV));
                    missing.push((instance.name.clone(), TXT));
                }
                if instance.complete()
                    && let Some((target, _)) = &instance.target
                {
                    missing.push((target.clone(), A));
                    if self.v6 {
                        missing.push((target.clone(), AAAA));
                    }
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
            questions.push((self.kind, PTR));
        }
        let query = (!questions.is_empty()).then(|| query(&questions, self.kind));
        (query, self.settle(now))
    }
}
