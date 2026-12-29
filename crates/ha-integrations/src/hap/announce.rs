//! Says on mDNS that an accessory is here (`AccessoryMDNSServiceInfo` of
//! HAP-python 5.0.0, sent as python-zeroconf does): when it starts, when
//! what it says changes, when it is asked for, and when it goes.

use crate::mdns::{A, AAAA, IN, PACKET, PTR, Reader, SOCKET, SRV, TXT, listen, write_name};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio::time::Instant;

pub(crate) const KIND: &str = "_hap._tcp.local.";
/// Asked for every kind of service there is.
const KINDS: &str = "_services._dns-sd._udp.local.";
const ANY: u16 = 255;
/// Records with a host in them are kept for less long.
const HOST_TTL: u32 = 120;
const TTL: u32 = 4500;
/// In an answer to a program that doesn't speak mDNS (RFC 6762 6.7).
const LEGACY_TTL: u32 = 10;
/// This is the only one with that name: forget the others.
const FLUSH: u16 = 0x8000;
/// Asked for an answer to the asker alone.
const UNICAST: u16 = 0x8000;
/// News is said this often, this far apart.
const TIMES: u8 = 3;
const APART: Duration = Duration::from_secs(1);

/// What is said of an accessory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Said {
    /// Its service's, without the kind.
    pub name: String,
    pub host: String,
    /// `0.0.0.0` and `::` stand for the machine's own.
    pub addresses: Vec<IpAddr>,
    pub port: u16,
    pub text: Vec<String>,
}

/// The records of it that a packet has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Wants {
    kinds: bool,
    kind: bool,
    service: bool,
    text: bool,
    host: bool,
}

impl Wants {
    const ALL: Self = Self {
        kinds: false,
        kind: true,
        service: true,
        text: true,
        host: true,
    };

    fn any(self) -> bool {
        self != Self::default()
    }

    fn and(self, more: Self) -> Self {
        Self {
            kinds: self.kinds || more.kinds,
            kind: self.kind || more.kind,
            service: self.service || more.service,
            text: self.text || more.text,
            host: self.host || more.host,
        }
    }
}

/// A question about it.
#[derive(Debug, PartialEq)]
struct Asked {
    wants: Wants,
    /// Everyone who asked wants to be answered alone.
    alone: bool,
    id: u16,
    /// The questions as they came.
    questions: Vec<(String, u16)>,
}

impl Said {
    fn full(&self) -> String {
        format!("{}.{KIND}", self.name)
    }

    /// Whether it may have such an address.
    fn has(&self, of: fn(&IpAddr) -> bool) -> bool {
        self.addresses.iter().any(of)
    }

    /// Where it is, if that is known. `at` is where it is said.
    fn where_is(&self, at: SocketAddrV4) -> Option<Vec<IpAddr>> {
        let mut all = Vec::with_capacity(self.addresses.len());
        for address in &self.addresses {
            let address = match address {
                IpAddr::V4(a) if a.is_unspecified() => own_address(at).map(IpAddr::V4),
                IpAddr::V6(a) if a.is_unspecified() => own_address_v6().map(IpAddr::V6),
                address => Some(*address),
            };
            all.extend(address.filter(|a| !all.contains(a)));
        }
        (!all.is_empty()).then_some(all)
    }

    /// Reads a packet. `None` if it doesn't ask for this.
    fn asked(&self, packet: &[u8]) -> Option<Asked> {
        let mut reader = Reader { packet, at: 0 };
        let id = reader.u16()?;
        // Only standard queries.
        if reader.u16()? & 0xf800 != 0 {
            return None;
        }
        let (count, answers) = (reader.u16()?, reader.u16()?);
        reader.bytes(4)?;
        let full = self.full();
        let mut asked = Asked {
            wants: Wants::default(),
            alone: true,
            id,
            questions: Vec::new(),
        };
        for _ in 0..count {
            let name = reader.name()?;
            let (kind, class) = (reader.u16()?, reader.u16()?);
            if ![IN, ANY].contains(&(class & !UNICAST)) {
                continue;
            }
            let is = |this: &str| name.eq_ignore_ascii_case(this);
            let of = |this: u16| kind == this || kind == ANY;
            let wants = Wants {
                kinds: is(KINDS) && of(PTR),
                kind: is(KIND) && of(PTR),
                service: is(&full) && of(SRV),
                text: is(&full) && of(TXT),
                host: is(&self.host)
                    && (of(A) && self.has(IpAddr::is_ipv4)
                        || of(AAAA) && self.has(IpAddr::is_ipv6)),
            };
            if wants.any() {
                asked.wants = asked.wants.and(wants);
                asked.alone &= class & UNICAST != 0;
                asked.questions.push((name, kind));
            }
        }
        // What the asker knows needn't be said.
        for _ in 0..answers {
            let Some(name) = reader.name() else { break };
            let (Some(kind), Some(_), Some(ttl)) = (reader.u16(), reader.u16(), reader.u32())
            else {
                break;
            };
            let Some(length) = reader.u16() else { break };
            let data = reader.at;
            if reader.bytes(length.into()).is_none() {
                break;
            }
            let end = reader.at;
            if kind == PTR && ttl >= TTL / 2 && name.eq_ignore_ascii_case(KIND) {
                reader.at = data;
                let known = reader.name();
                if known.is_some_and(|known| known.eq_ignore_ascii_case(&full)) {
                    asked.wants.kind = false;
                }
                reader.at = end;
            }
        }
        asked.wants.any().then_some(asked)
    }

    /// `addresses` is where it is; `most` is the longest its records may be
    /// kept.
    fn packet(&self, wants: Wants, addresses: &[IpAddr], most: u32, to: Option<&Asked>) -> Vec<u8> {
        // Whoever learns of it needs the rest too.
        let more = match (wants.kind, wants.service) {
            (true, _) => Wants::ALL,
            (_, true) => Wants {
                host: true,
                ..Wants::default()
            },
            _ => Wants::default(),
        };
        let full = self.full();
        let mut out = Vec::with_capacity(512);
        out.extend(to.map_or(0, |to| to.id).to_be_bytes());
        // An answer, and the last word on it.
        out.extend([0x84, 0]);
        out.extend([0; 8]);
        let questions = to.map_or(&[][..], |to| &to.questions);
        for (name, kind) in questions {
            write_name(&mut out, name, KIND);
            out.extend(kind.to_be_bytes());
            out.extend(IN.to_be_bytes());
        }
        // Without mDNS "the only one" is no class.
        let flush = if to.is_some() { 0 } else { FLUSH };
        let mut counts = [questions.len() as u16, 0, 0, 0];
        for (place, set) in [(1, wants), (3, more)] {
            let first = place == 1;
            let has = |of: fn(&Wants) -> bool| of(&set) && (first || !of(&wants));
            let mut record = |name: &str, kind: u16, class: u16, ttl: u32, data: Vec<u8>| {
                write_name(&mut out, name, KIND);
                out.extend(kind.to_be_bytes());
                out.extend(class.to_be_bytes());
                out.extend(ttl.min(most).to_be_bytes());
                out.extend((data.len() as u16).to_be_bytes());
                out.extend(data);
                counts[place] += 1;
            };
            let name = |name: &str, mut data: Vec<u8>| {
                write_name(&mut data, name, KIND);
                data
            };
            if has(|w| w.kinds) {
                record(KINDS, PTR, IN, TTL, name(KIND, Vec::new()));
            }
            if has(|w| w.kind) {
                record(KIND, PTR, IN, TTL, name(&full, Vec::new()));
            }
            if has(|w| w.service) {
                let mut data = vec![0; 4];
                data.extend(self.port.to_be_bytes());
                record(&full, SRV, IN | flush, HOST_TTL, name(&self.host, data));
            }
            if has(|w| w.text) {
                let mut data = Vec::new();
                for text in &self.text {
                    let text = &text.as_bytes()[..text.len().min(255)];
                    data.push(text.len() as u8);
                    data.extend(text);
                }
                record(&full, TXT, IN | flush, TTL, data);
            }
            if has(|w| w.host) {
                for address in addresses {
                    let (kind, data) = match address {
                        IpAddr::V4(a) => (A, a.octets().to_vec()),
                        IpAddr::V6(a) => (AAAA, a.octets().to_vec()),
                    };
                    record(&self.host, kind, IN | flush, HOST_TTL, data);
                }
            }
        }
        for (i, count) in counts.iter().enumerate() {
            out[4 + 2 * i..6 + 2 * i].copy_from_slice(&count.to_be_bytes());
        }
        out
    }
}

/// The machine's address on the network that leads to `at`. Nothing is
/// sent.
pub(crate) fn own_address(at: SocketAddrV4) -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect(at).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(address) if !address.is_unspecified() => Some(address),
        _ => None,
    }
}

/// The same for IPv6: that which leads to the site's mDNS group, or else out
/// to the internet.
fn own_address_v6() -> Option<Ipv6Addr> {
    let to = [
        Ipv6Addr::new(0xff05, 0, 0, 0, 0, 0, 0, 0xfb),
        Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1),
    ];
    to.into_iter().find_map(|to| {
        let socket = std::net::UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).ok()?;
        socket.connect((to, 5353)).ok()?;
        match socket.local_addr().ok()?.ip() {
            IpAddr::V6(a) if !a.is_unspecified() && !a.is_loopback() => Some(a),
            _ => None,
        }
    })
}

/// The socket it is said on, and what to take back when that ends.
struct Voice {
    socket: Arc<UdpSocket>,
    at: SocketAddrV4,
    said: Option<Said>,
}

impl Voice {
    fn packet(&self, said: &Said, wants: Wants, most: u32) -> Option<Vec<u8>> {
        let addresses = said.where_is(self.at)?;
        Some(said.packet(wants, &addresses, most, None))
    }

    async fn say(&mut self, said: &Said, wants: Wants) {
        let Some(packet) = self.packet(said, wants, u32::MAX) else {
            return;
        };
        if let Err(e) = self.socket.send_to(&packet, self.at).await {
            tracing::debug!("homekit: {} can't be announced: {e}", said.name);
        }
        if self.said.as_ref() != Some(said) {
            self.said = Some(said.clone());
        }
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        let gone = self.said.take();
        let packet = gone.and_then(|said| self.packet(&said, Wants::ALL, 0));
        if let Some(packet) = packet {
            let _ = self.socket.try_send_to(&packet, self.at.into());
        }
    }
}

/// Announces what `what` has, until it is dropped. `at` is the mDNS group,
/// or a stand-in for it on 127.0.0.1.
pub(crate) async fn run(at: SocketAddrV4, mut what: watch::Receiver<Said>) {
    let socket = loop {
        match listen(at) {
            Ok(socket) => break Arc::new(socket),
            Err(e) => tracing::debug!("homekit: no mDNS socket: {e}"),
        }
        tokio::time::sleep(SOCKET).await;
    };
    let mut voice = Voice {
        socket: socket.clone(),
        at,
        said: None,
    };
    let mut buffer = vec![0; PACKET];
    let mut said = what.borrow_and_update().clone();
    // What is to be said, and when.
    let mut left = TIMES;
    let mut wants = Wants::ALL;
    let mut due = Some(Instant::now());
    let mut last: Option<Instant> = None;
    loop {
        tokio::select! {
            changed = what.changed() => {
                if changed.is_err() {
                    return;
                }
                let new = what.borrow_and_update().clone();
                if new != said {
                    if new.name != said.name {
                        // Dropped, it takes the old name back.
                        voice = Voice { socket: socket.clone(), at, said: None };
                    }
                    said = new;
                    (left, wants, due) = (TIMES, Wants::ALL, Some(Instant::now()));
                }
            }
            () = async { tokio::time::sleep_until(due.unwrap_or_else(Instant::now)).await },
                if due.is_some() =>
            {
                voice.say(&said, wants).await;
                let now = Instant::now();
                last = Some(now);
                left = left.saturating_sub(1);
                due = (left > 0).then(|| now + APART);
                wants = if left > 0 { Wants::ALL } else { Wants::default() };
            }
            got = socket.recv_from(&mut buffer) => {
                let Ok((length, SocketAddr::V4(from))) = got else {
                    // The network went: not a reason to spin.
                    tokio::time::sleep(APART).await;
                    continue;
                };
                let Some(asked) = said.asked(&buffer[..length]) else {
                    continue;
                };
                // From another port it is a program without mDNS, as long as
                // it is mDNS that is spoken here.
                let legacy = at.ip().is_multicast() && from.port() != at.port();
                if legacy || asked.alone {
                    if let Some(addresses) = said.where_is(at) {
                        let (most, to) = match legacy {
                            true => (LEGACY_TTL, Some(&asked)),
                            false => (u32::MAX, None),
                        };
                        let packet = said.packet(asked.wants, &addresses, most, to);
                        let _ = socket.send_to(&packet, from).await;
                    }
                    continue;
                }
                // Others may have the same to say of theirs: not all at
                // once, and not more than once a second.
                let some = Duration::from_millis(rand::random_range(20..120));
                let mut when = Instant::now() + some;
                if let Some(last) = last {
                    when = when.max(last + APART);
                }
                wants = wants.and(asked.wants);
                due = Some(due.map_or(when, |due| due.min(when)));
                left = left.max(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mdns::{Browser, Event, browse};

    fn said() -> Said {
        Said {
            name: "Test. Bridge 0A1B2C".into(),
            host: "0123-hap.local.".into(),
            addresses: vec![Ipv4Addr::new(192, 0, 2, 7).into()],
            port: 21064,
            text: vec!["id=AA:BB".into(), "c#=2".into()],
        }
    }

    fn found(packet: &[u8]) -> Vec<Event> {
        Browser::new(KIND, &["id", "c#"], false).receive(packet, Instant::now())
    }

    #[tokio::test]
    async fn is_found_by_who_asks_and_then_gone() {
        let group = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let SocketAddr::V4(at) = group.local_addr().unwrap() else {
            panic!()
        };
        let what = watch::Sender::new(said());
        let task = tokio::spawn(run(at, what.subscribe()));
        let mut buffer = [0; 2000];
        let (n, from) = group.recv_from(&mut buffer).await.unwrap();
        let first = buffer[..n].to_vec();
        let events = found(&first);
        let [Event::Found(service)] = &events[..] else {
            panic!("{events:?}");
        };
        assert_eq!(service.name, format!("Test. Bridge 0A1B2C.{KIND}"));
        assert_eq!(service.port, 21064);
        assert_eq!(service.addresses, [IpAddr::from([192, 0, 2, 7])]);
        assert_eq!(service.text[1], ("c#".to_owned(), "2".to_owned()));

        // A question for the asker alone.
        let mut question = browse(KIND);
        let class = question.len() - 2;
        question[class] |= 0x80;
        group.send_to(&question, from).await.unwrap();
        let (n, _) = group.recv_from(&mut buffer).await.unwrap();
        // One answer, and the rest that goes with it.
        assert_eq!(buffer[4..12], [0, 0, 0, 1, 0, 0, 0, 3]);
        assert_eq!(buffer[12..n], first[12..]);

        // News is said, then that it goes.
        what.send_modify(|said| said.text[1] = "c#=3".into());
        let (n, _) = group.recv_from(&mut buffer).await.unwrap();
        let events = found(&buffer[..n]);
        assert!(matches!(&events[..], [Event::Found(s)] if s.text[1].1 == "3"));
        task.abort();
        let _ = task.await;
        let mut browser = Browser::new(KIND, &["id", "c#"], false);
        browser.receive(&first, Instant::now());
        let gone = loop {
            let (n, _) = group.recv_from(&mut buffer).await.unwrap();
            let events = browser.receive(&buffer[..n], Instant::now());
            if events.iter().any(|e| matches!(e, Event::Lost(_))) {
                break true;
            }
        };
        assert!(gone);
    }

    #[test]
    fn answers_only_what_it_is_asked() {
        let said = said();
        let asks = |name: &str, kind: u16| {
            let mut packet = vec![0, 9, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
            write_name(&mut packet, name, KIND);
            packet.extend(kind.to_be_bytes());
            packet.extend(IN.to_be_bytes());
            packet
        };
        let wants = |packet: &[u8]| said.asked(packet).map(|a| a.wants);
        assert_eq!(wants(&asks("_http._tcp.local.", PTR)), None);
        assert_eq!(wants(&asks("0123-hap.local.", 28)), None);
        assert!(wants(&asks("0123-HAP.local.", A)).unwrap().host);
        assert!(wants(&asks(&said.full(), ANY)).unwrap().text);
        assert!(wants(&asks(KINDS, PTR)).unwrap().kinds);
        assert!(wants(&asks(KIND, PTR)).unwrap().kind);
        // Its own announcement is no question.
        let address = [Ipv4Addr::LOCALHOST.into()];
        let own = said.packet(Wants::ALL, &address, u32::MAX, None);
        assert_eq!(wants(&own), None);
        // Nor does one who knows it need to hear of it again.
        let mut known = asks(KIND, PTR);
        known[7] = 1;
        write_name(&mut known, KIND, KIND);
        known.extend([0, 12, 0, 1]);
        known.extend(4000_u32.to_be_bytes());
        let mut full = Vec::new();
        write_name(&mut full, &said.full(), KIND);
        known.extend((full.len() as u16).to_be_bytes());
        known.extend(full);
        assert_eq!(wants(&known), None);
        for cut in 0..known.len() {
            let _ = said.asked(&known[..cut]);
        }
        // One that is only at an IPv6 address says no other.
        let six = Said {
            addresses: vec!["2001:db8::7".parse().unwrap()],
            ..said.clone()
        };
        assert!(six.asked(&asks("0123-hap.local.", A)).is_none());
        let asked = six.asked(&asks("0123-hap.local.", AAAA)).unwrap();
        let at = six.where_is(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9));
        let answer = six.packet(asked.wants, &at.unwrap(), TTL, None);
        assert_eq!(answer[4..8], [0, 0, 0, 1]);
        let end = [&[0, 16, 0x20, 1, 0xd, 0xb8][..], &[0; 11], &[7]].concat();
        assert!(answer.ends_with(&end));
        // One that listens on IPv6 alone never says an IPv4 address.
        let own = |all: &[&str]| Said {
            addresses: all.iter().map(|a| a.parse().unwrap()).collect(),
            ..said.clone()
        };
        let at = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9);
        let six = own(&["::"]);
        assert!(six.asked(&asks("0123-hap.local.", A)).is_none());
        let known = six.where_is(at).unwrap_or_default();
        assert!(known.iter().all(IpAddr::is_ipv6));
        let four = own(&["0.0.0.0", "127.0.0.1"]).where_is(at);
        assert_eq!(four.unwrap(), [IpAddr::from([127, 0, 0, 1])]);
        assert_eq!(own(&[]).where_is(at), None);
        // A plain DNS program gets its question back.
        let question = asks("0123-hap.local.", A);
        let asked = said.asked(&question).unwrap();
        let answer = said.packet(asked.wants, &address, LEGACY_TTL, Some(&asked));
        assert_eq!(answer[..2], [0, 9]);
        assert_eq!(answer[4..8], [0, 1, 0, 1]);
        assert_eq!(answer[12..question.len()], question[12..]);
        assert!(answer.ends_with(&[0, 1, 0, 1, 0, 0, 0, 10, 0, 4, 127, 0, 0, 1]));
    }
}
