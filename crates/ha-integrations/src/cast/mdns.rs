//! Cast devices on mDNS (`_googlecast._tcp.local.`), as [`crate::mdns`]
//! hears of them.

use super::models::{Device, Service, UNKNOWN_MODEL, kind_at};
use super::uuid::Uuid;
use crate::mdns;
use tokio::time::Instant;

const TYPE: &str = "_googlecast._tcp.local.";

/// "Which Cast devices are there?"
pub fn browse() -> Vec<u8> {
    mdns::browse(TYPE)
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// A device appeared, or changed.
    Found(Device, Service),
    /// The instance with this name went.
    Lost(String),
}

fn found(service: mdns::Service) -> Option<Event> {
    let text = |key: &str| {
        let found = service.text.iter().find(|(k, _)| k == key);
        found.map(|(_, value)| value.clone())
    };
    let model = text("md").filter(|m| !m.is_empty());
    let model = model.unwrap_or_else(|| UNKNOWN_MODEL.to_owned());
    let device = Device {
        uuid: Uuid::parse(&text("id")?)?,
        name: text("fn"),
        kind: kind_at(service.port, &model),
        model,
    };
    // Without an address the system may know the host's name.
    let host = service.addresses.first().map_or_else(
        || service.host.trim_end_matches('.').to_owned(),
        ToString::to_string,
    );
    let service = Service {
        instance: Some(service.name),
        host,
        port: service.port,
    };
    Some(Event::Found(device, service))
}

/// The Cast devices on the network, as their announcements say.
#[derive(Debug)]
pub struct Browser {
    services: mdns::Browser,
    /// The instances that are devices.
    told: Vec<String>,
}

impl Default for Browser {
    fn default() -> Self {
        Self {
            services: mdns::Browser::new(TYPE, &["id", "md", "fn"], false),
            told: Vec::new(),
        }
    }
}

impl Browser {
    fn events(&mut self, events: Vec<mdns::Event>) -> Vec<Event> {
        let event = |event| match event {
            mdns::Event::Found(service) => {
                let name = service.name.clone();
                let found = found(service)?;
                if !self.told.contains(&name) {
                    self.told.push(name);
                }
                Some(found)
            }
            mdns::Event::Lost(name) => {
                let i = self.told.iter().position(|told| *told == name)?;
                Some(Event::Lost(self.told.swap_remove(i)))
            }
        };
        events.into_iter().filter_map(event).collect()
    }

    /// Read a packet that came at `now`.
    pub fn receive(&mut self, packet: &[u8], now: Instant) -> Vec<Event> {
        let events = self.services.receive(packet, now);
        self.events(events)
    }

    /// When [`Browser::tick`] is next due.
    pub fn next(&self) -> Option<Instant> {
        self.services.next()
    }

    /// What is due at `now`: the query to send, if any, and the instances
    /// that are over.
    pub fn tick(&mut self, now: Instant) -> (Option<Vec<u8>>, Vec<Event>) {
        let (query, events) = self.services.tick(now);
        (query, self.events(events))
    }
}

#[cfg(test)]
mod tests {
    use super::super::status::CastType;
    use super::*;
    use crate::mdns::{MIN_TTL, TRIES};
    use serde_json::{Value, json};
    use std::time::Duration;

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
            assert!(browser.services.hosts.is_empty(), "{about}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_update_reaches_every_instance_using_it() {
        let now = Instant::now();
        let mut browser = Browser::default();
        let mut packet = hex(&vectors()["mdns"][0]["packet"]);
        assert_eq!(browser.receive(&packet, now).len(), 1);
        // Change only the PTR name (the SRV and TXT owners point to it).
        let name = b"Chromecast-1";
        let start = packet.windows(name.len()).position(|w| w == name).unwrap();
        packet[start + name.len() - 1] = b'2';
        assert_eq!(browser.receive(&packet, now).len(), 1);
        assert!(browser.receive(&browse(), now).is_empty());
        // An A record alone changes both devices, with no new PTR.
        let mut address = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0];
        mdns::write_name(&mut address, "chromecast-1.local.", TYPE);
        address.extend([0, 1, 0, 1, 0, 0, 0, 120, 0, 4, 192, 0, 2, 99]);
        let events = browser.receive(&address, now);
        assert_eq!(events.len(), 2);
        assert!(
            events
                .iter()
                .all(|event| matches!(event, Event::Found(_, s) if s.host == "192.0.2.99"))
        );
        assert!(browser.receive(&address, now).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_target_drops_the_old_address_and_falls_back_to_its_name() {
        let mut packet = hex(&vectors()["mdns"][0]["packet"]);
        let mut browser = Browser::default();
        let now = Instant::now();
        assert_eq!(browser.receive(&packet, now).len(), 1);
        // The same instance moves, with no address for the new SRV target.
        packet[11] = 2;
        let host = b"chromecast-1";
        let start = packet.windows(host.len()).position(|w| w == host).unwrap();
        packet[start + host.len() - 1] = b'2';
        assert!(browser.receive(&packet, now).is_empty());
        assert!(browser.services.hosts.is_empty());
        for attempt in 1..=TRIES {
            let (query, events) = browser.tick(browser.next().unwrap());
            assert!(query.is_some());
            if attempt < TRIES {
                assert!(events.is_empty());
            } else {
                assert!(
                    matches!(&events[..], [Event::Found(_, s)] if s.host == "chromecast-2.local")
                );
            }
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
            browser
                .services
                .announce(format!("Device-{n}.{TYPE}"), 120, now);
        }
        browser.services.settle(now);
        let mut questions = Vec::new();
        while browser.next().unwrap() <= now {
            let (query, _) = browser.tick(now);
            questions.push(query.unwrap()[5]);
        }
        assert_eq!(questions, [16, 16, 8]);
        assert!(browser.services.instances.iter().all(|i| i.asked == 1));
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
