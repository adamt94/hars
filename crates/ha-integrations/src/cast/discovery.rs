//! PyChromecast's `CastBrowser`: the devices mDNS announces, and those at
//! the hosts the entry names (`known_hosts`), for networks mDNS doesn't
//! cross. What is found goes to the [`Hub`].
//!
//! Unlike PyChromecast this doesn't also poll every host mDNS found, every
//! 30 s: mDNS says when one changes. A device whose announcement ends is
//! still reached where it last was ([`super::connection`]).

use super::dial::{self, Host};
use super::hub::Hub;
use super::mdns::{self, Browser, Event};
use super::models::{Device, Kind, Service};
use super::status::CastType;
use super::uuid::Uuid;
use crate::mdns::{FIRST, PACKET, SOCKET, listen};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::task::JoinSet;
use tokio::time::Instant;

/// `HOSTLISTENER_CYCLE_TIME` and `HOSTLISTENER_MAX_FAIL`.
const CYCLE: Duration = Duration::from_secs(30);
const MAX_FAIL: u8 = 5;
/// `HOST_BROWSER_BLOCKED_MODEL_PREFIXES`: these crash if they are polled.
const POLLED_ONCE: [&str; 2] = ["HK", "JBL"];

/// A device that can't be reached has them asked for again, this often.
const AGAIN: Duration = Duration::from_secs(60);
/// A failed browse after the startup burst needs its own retry. There
/// may be no known services yet whose expiry could prompt a refresh.
#[derive(Default)]
struct BrowseRetry {
    delay: Duration,
    at: Option<Instant>,
}

impl BrowseRetry {
    fn sent(&mut self, now: Instant, success: bool) {
        if success {
            *self = Self::default();
        } else {
            self.delay = (self.delay * 2).clamp(Duration::from_secs(4), SOCKET);
            self.at = Some(now + self.delay);
        }
    }
}

/// More devices, models or hosts than a home has: what the network can make
/// `hars` keep, and connect to, is bounded.
const MOST: usize = 256;
struct Known {
    device: Device,
    services: Vec<Service>,
    /// Its details are being asked for.
    asking: bool,
}

struct KnownHost {
    host: String,
    failures: u8,
    done: bool,
    /// It hasn't answered the last request yet.
    asking: bool,
}

/// What a request to a device answered.
enum Answer {
    Details {
        uuid: Uuid,
        kind: Kind,
        dynamic: bool,
    },
    Host(String, Result<Host, ha_http::Error>),
}

struct Discovery {
    hub: Arc<Hub>,
    browser: Browser,
    known: Vec<Known>,
    hosts: Vec<KnownHost>,
    /// `unknown_models`: asked for once each.
    models: Vec<(String, Kind)>,
    requests: JoinSet<Answer>,
    client: Option<ha_http::Client>,
}

impl Discovery {
    fn client(&mut self) -> Option<ha_http::Client> {
        if self.client.is_none() {
            match dial::client(self.hub.at.stand_ins) {
                Ok(client) => self.client = Some(client),
                Err(e) => tracing::error!("cast: {e}"),
            }
        }
        self.client.clone()
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Found(device, service) => {
                let instance = service.instance.clone();
                let same = |s: &Service| s.instance == instance;
                // An instance that names another device now is that one's.
                self.lost(same, Some(device.uuid));
                self.found(device, service, same);
            }
            Event::Lost(name) => {
                self.lost(|s| s.instance.as_deref() == Some(name.as_str()), None);
            }
        }
    }

    /// The services `service` picks are gone, but for device `but`'s.
    fn lost(&mut self, service: impl Fn(&Service) -> bool, but: Option<Uuid>) {
        for known in &mut self.known {
            if Some(known.device.uuid) == but || !known.services.iter().any(&service) {
                continue;
            }
            known.services.retain(|s| !service(s));
            tracing::debug!(
                "Removed a service of cast device {}, which has {} left",
                known.device.uuid,
                known.services.len()
            );
            self.hub.moved(known.device.uuid, known.services.clone());
        }
    }

    /// A device is at `service`, which replaces the one `same` picks.
    fn found(&mut self, device: Device, service: Service, same: impl Fn(&Service) -> bool) {
        tracing::debug!(
            "Discovered new or updated chromecast {device:?} at {}:{}",
            service.host,
            service.port
        );
        let uuid = device.uuid;
        if !self.hub.wants(uuid) || !self.hub.at.allows(&service.host) {
            return;
        }
        let i = match self.known.iter().position(|k| k.device.uuid == uuid) {
            Some(i) => i,
            None => {
                let hub = &self.hub;
                self.known
                    .retain(|k| !k.services.is_empty() || k.asking || hub.in_use(k.device.uuid));
                if self.known.len() >= MOST {
                    tracing::debug!("cast: too many devices; {uuid} is left out");
                    return;
                }
                self.known.push(Known {
                    device: device.clone(),
                    services: Vec::new(),
                    asking: false,
                });
                self.known.len() - 1
            }
        };
        let known = &mut self.known[i];
        // A kind that was asked for stays.
        let kind = device.kind.clone().or(known.device.kind.take());
        known.device = Device { kind, ..device };
        known.services.retain(|s| !same(s));
        known.services.push(service);
        self.offer(i);
    }

    /// Hand a device to the hub, once all is known that it needs.
    fn offer(&mut self, i: usize) {
        let known = &self.known[i];
        let uuid = known.device.uuid;
        if self.hub.settled(uuid) {
            self.hub.moved(uuid, known.services.clone());
            return;
        }
        let Some(service) = known.services.first().filter(|_| !known.asking) else {
            return;
        };
        let host = service.host.clone();
        let mut device = known.device.clone();
        if device.kind.is_none() {
            let asked = self.models.iter().find(|(model, _)| *model == device.model);
            device.kind = asked.map(|(_, kind)| kind.clone());
        }
        let kind = device.kind.clone();
        if kind.as_ref().is_some_and(|(t, _)| *t != CastType::Group) {
            self.hub.add(device, false, known.services.clone());
            return;
        }
        let Some(client) = self.client() else {
            return;
        };
        self.known[i].asking = true;
        let ports = self.hub.at.ports;
        self.requests.spawn(async move {
            let kind = match kind {
                Some(kind) => kind,
                None => dial::kind(&client, &host, ports).await,
            };
            let dynamic =
                kind.0 == CastType::Group && dial::is_dynamic(&client, &host, ports, uuid).await;
            Answer::Details {
                uuid,
                kind,
                dynamic,
            }
        });
    }

    fn on_answer(&mut self, answer: Answer) {
        match answer {
            Answer::Details {
                uuid,
                kind,
                dynamic,
            } => {
                let Some(known) = self.known.iter_mut().find(|k| k.device.uuid == uuid) else {
                    return;
                };
                known.asking = false;
                if known.device.kind.is_none() {
                    tracing::info!(
                        "Fetched cast details for unknown model '{}': {kind:?}",
                        known.device.model
                    );
                    if self.models.len() < MOST {
                        self.models.push((known.device.model.clone(), kind.clone()));
                    }
                    known.device.kind = Some(kind);
                }
                if !known.services.is_empty() {
                    let (device, services) = (known.device.clone(), known.services.clone());
                    self.hub.add(device, dynamic, services);
                }
            }
            Answer::Host(host, answer) => self.on_host(&host, answer),
        }
    }

    /// `HostBrowser._poll_hosts`, for each host that isn't done, nor still
    /// to answer.
    fn poll_hosts(&mut self) {
        let Some(client) = self.client() else {
            return;
        };
        for state in &mut self.hosts {
            if state.done || state.asking {
                continue;
            }
            state.asking = true;
            let (client, host) = (client.clone(), state.host.clone());
            let ports = self.hub.at.ports;
            self.requests.spawn(async move {
                let answer = dial::host(&client, &host, ports).await;
                Answer::Host(host, answer)
            });
        }
    }

    fn on_host(&mut self, host: &str, answer: Result<Host, ha_http::Error>) {
        let Some(state) = self.hosts.iter_mut().find(|h| h.host == host) else {
            return;
        };
        state.asking = false;
        let found = match answer {
            Ok(found) => found,
            Err(e) => {
                tracing::debug!("Failed to get device info for {host}: {e}");
                state.failures = state.failures.saturating_add(1);
                if state.failures == MAX_FAIL {
                    self.lost(|s| s.instance.is_none() && s.host == host, None);
                }
                return;
            }
        };
        state.failures = 0;
        // Only a speaker is polled on, for the groups it comes to lead:
        // polling makes some TVs drop frames.
        if let Some((device, _)) = found.devices.first() {
            state.done = device.kind.as_ref().is_none_or(|k| k.0 != CastType::Audio)
                || POLLED_ONCE.iter().any(|p| device.model.starts_with(p));
        }
        for leader in found.leaders {
            self.know_host(leader);
        }
        let here = |s: &Service| s.instance.is_none() && s.host == host;
        let gone: Vec<Uuid> = self
            .known
            .iter()
            .filter(|k| k.services.iter().any(here))
            .map(|k| k.device.uuid)
            .filter(|uuid| !found.devices.iter().any(|(d, _)| d.uuid == *uuid))
            .collect();
        for uuid in gone {
            self.lost_of(uuid, here);
        }
        for (device, port) in found.devices {
            let service = Service {
                instance: None,
                host: host.to_owned(),
                port,
            };
            let known = self.known.iter().any(|k| {
                k.device.uuid == device.uuid
                    && k.device.name == device.name
                    && k.device.model == device.model
                    && k.services.contains(&service)
            });
            if !known {
                self.found(device, service, here);
            }
        }
    }

    fn know_host(&mut self, host: String) {
        if self.hosts.len() < MOST
            && self.hub.at.allows(&host)
            && !self.hosts.iter().any(|h| h.host == host)
        {
            self.hosts.push(KnownHost::new(host));
        }
    }

    fn lost_of(&mut self, uuid: Uuid, service: impl Fn(&Service) -> bool) {
        if let Some(known) = self.known.iter_mut().find(|k| k.device.uuid == uuid) {
            known.services.retain(|s| !service(s));
            self.hub.moved(uuid, known.services.clone());
        }
    }
}

impl KnownHost {
    fn new(host: String) -> Self {
        Self {
            host,
            failures: 0,
            done: false,
            asking: false,
        }
    }
}

/// Look for devices, for as long as the task runs.
pub async fn run(hub: Arc<Hub>, known_hosts: Vec<String>) {
    let at = hub.at.mdns;
    let mut discovery = Discovery {
        hub: hub.clone(),
        browser: Browser::default(),
        known: Vec::new(),
        hosts: Vec::new(),
        models: Vec::new(),
        requests: JoinSet::new(),
        client: None,
    };
    for host in known_hosts {
        discovery.know_host(host);
    }
    let start = Instant::now();
    let mut poll_at = (!discovery.hosts.is_empty()).then_some(start);
    let mut socket: Option<UdpSocket> = None;
    let mut socket_at = start;
    let mut told = false;
    // When to ask for devices: at the start, or because one isn't where
    // it was.
    let mut first = FIRST.map(|wait| start + wait).into_iter().peekable();
    let mut retry = BrowseRetry::default();
    let mut asked = start;
    let mut again: Option<Instant> = None;
    let mut packet = vec![0; PACKET];
    loop {
        let now = Instant::now();
        if socket.is_none() && socket_at <= now {
            match listen(at) {
                Ok(opened) => {
                    socket = Some(opened);
                    if first.peek().is_none() {
                        again = Some(now);
                    }
                }
                Err(e) => {
                    if !told {
                        told = true;
                        tracing::warn!(
                            "cast: can't look for devices with mDNS ({e}); trying again every \
                             {} s, and using the known hosts",
                            SOCKET.as_secs()
                        );
                    }
                    socket_at = now + SOCKET;
                }
            }
        }
        let (query, events) = discovery.browser.tick(now);
        for event in events {
            discovery.on_event(event);
        }
        let mut browse = false;
        while first.next_if(|at| *at <= now).is_some() {
            browse = true;
        }
        if again.is_some_and(|at| at <= now) {
            again = None;
            browse = true;
        }
        if let Some(socket) = &socket {
            if let Some(query) = query {
                asked = now;
                if let Err(e) = socket.send_to(&query, at).await {
                    tracing::debug!("cast: mDNS query: {e}");
                }
            }
            if browse || retry.at.is_some_and(|at| at <= now) {
                asked = now;
                let sent = socket.send_to(&mdns::browse(), at).await;
                if first.peek().is_none() {
                    retry.sent(now, sent.is_ok());
                }
                if let Err(e) = sent {
                    tracing::debug!("cast: mDNS browse: {e}");
                }
            }
        }
        if poll_at.is_some_and(|at| at <= now) {
            discovery.poll_hosts();
            poll_at = Some(now + CYCLE);
        }
        if discovery.hosts.iter().all(|h| h.done) {
            poll_at = None;
        }
        let wake = [
            discovery.browser.next().filter(|_| socket.is_some()),
            first.peek().copied().filter(|_| socket.is_some()),
            again.filter(|_| socket.is_some()),
            retry.at.filter(|_| socket.is_some()),
            poll_at,
            socket.is_none().then_some(socket_at),
        ];
        let wake = wake.into_iter().flatten().min();
        tokio::select! {
            read = async { match &socket {
                Some(socket) => socket.recv_from(&mut packet).await,
                None => std::future::pending().await,
            } } => match read {
                Ok((length, _)) => {
                    let events = discovery.browser.receive(&packet[..length], Instant::now());
                    for event in events {
                        discovery.on_event(event);
                    }
                }
                Err(e) => {
                    tracing::debug!("cast: mDNS socket: {e}");
                    socket = None;
                    socket_at = Instant::now() + SOCKET;
                }
            },
            Some(answer) = discovery.requests.join_next() => {
                if let Ok(answer) = answer {
                    discovery.on_answer(answer);
                }
            }
            () = hub.look_again.notified() => {
                again.get_or_insert((asked + AGAIN).max(Instant::now()));
            }
            () = async { match wake {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            } } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{counted, hub, service, setup, tv};
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn failed_browses_back_off_until_the_network_returns() {
        let mut retry = BrowseRetry::default();
        for seconds in [4, 8, 16, 32, 60, 60] {
            let now = Instant::now();
            retry.sent(now, false);
            let wait = Duration::from_secs(seconds);
            assert_eq!(retry.at, Some(now + wait));
            tokio::time::advance(wait).await;
        }
        retry.sent(Instant::now(), true);
        assert_eq!(retry.at, None);
        retry.sent(Instant::now(), false);
        assert_eq!(retry.delay, Duration::from_secs(4));
    }

    fn discovery(hub: Arc<Hub>) -> Discovery {
        Discovery {
            hub,
            browser: Browser::default(),
            known: Vec::new(),
            hosts: Vec::new(),
            models: Vec::new(),
            requests: JoinSet::new(),
            client: None,
        }
    }

    fn numbered(n: usize) -> Device {
        let uuid = Uuid::parse(&format!("11111111-2222-3333-4444-{n:012}")).unwrap();
        Device { uuid, ..tv() }
    }

    /// One announcement whose device keeps changing: what is kept of it and
    /// connected to is bounded, and a device that isn't wanted isn't kept.
    #[tokio::test(start_paused = true)]
    async fn made_up_devices_are_bounded() {
        let setup = setup();
        let (dial, _) = counted(|| Err(std::io::ErrorKind::ConnectionRefused.into()));
        let hub = hub(&setup, dial);
        let mut discovery = discovery(hub.clone());
        for n in 0..MOST + 50 {
            discovery.on_event(Event::Found(numbered(n), service(1)));
        }
        assert_eq!(discovery.known.len(), MOST);
        assert_eq!(setup.registry.snapshot().entities.len(), MOST);
        hub.stop();
    }

    /// Groups nothing is known of but their name go when they are over.
    #[tokio::test(start_paused = true)]
    async fn a_device_that_isnt_used_is_forgotten() {
        let setup = setup();
        let (dial, _) = counted(|| Err(std::io::ErrorKind::ConnectionRefused.into()));
        let hub = hub(&setup, dial);
        let mut discovery = discovery(hub.clone());
        discovery.known.push(Known {
            device: numbered(1),
            services: Vec::new(),
            asking: false,
        });
        discovery.on_event(Event::Found(numbered(2), service(1)));
        assert_eq!(discovery.known.len(), 1);
        hub.stop();
    }

    /// With stand-ins no other machine is asked or connected to.
    #[tokio::test(start_paused = true)]
    async fn stand_ins_are_on_this_machine() {
        let setup = setup();
        let (dial, times) = counted(|| Err(std::io::ErrorKind::ConnectionRefused.into()));
        let entry = serde_json::json!({"entry_id": "cast-entry"});
        let at = super::super::Where {
            stand_ins: true,
            dial,
            ..Default::default()
        };
        let hub = Hub::new(setup.components.clone(), entry.as_object().unwrap(), at);
        let mut discovery = discovery(hub.clone());
        for host in ["192.0.2.31", "a-tv.local", "127.0.0.1", "127.0.0.1"] {
            discovery.know_host(host.into());
        }
        assert_eq!(discovery.hosts.len(), 1);
        // One that hasn't answered isn't asked again.
        discovery.poll_hosts();
        discovery.poll_hosts();
        assert_eq!(discovery.requests.len(), 1);
        let elsewhere = Service {
            host: "192.0.2.31".into(),
            ..service(1)
        };
        discovery.on_event(Event::Found(tv(), elsewhere));
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(discovery.known.is_empty());
        assert!(times.lock().is_empty());
        hub.stop();
    }
}
