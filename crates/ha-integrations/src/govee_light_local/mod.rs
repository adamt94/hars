//! Govee LAN API. One entry owns the discovery socket and all light state.
mod light;
mod models;
use self::light::State;
use crate::{
    components::Components,
    config_entries::{EntryState, Status},
    flow::{Cx, Flow, Handler, Step, StepFuture},
    plugin::{entities::PluginEntityStore, protocol::EntityCallParams},
};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    task::Poll,
    time::Duration,
};
use tokio::{
    net::UdpSocket,
    sync::{mpsc, oneshot},
    time::{Instant, sleep_until, timeout_at},
};

pub const DOMAIN: &str = "govee_light_local";
pub const COMPONENTS: &[&str] = &[DOMAIN, "light"];
const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const SCAN: &[u8] = br#"{"msg":{"cmd":"scan","data":{"account_topic":"reserve"}}}"#;
const STATUS: &[u8] = br#"{"msg":{"cmd":"devStatus","data":{}}}"#;
const TIMEOUT: Duration = Duration::from_secs(90);
type Call = (EntityCallParams, oneshot::Sender<bool>);

pub const HANDLER: Handler = Handler {
    domain: DOMAIN,
    class: "DiscoveryFlow",
    version: 1,
    minor_version: 1,
    steps: &["user", "confirm"],
    single_config_entry: true,
    new: || Box::new(Setup),
};
struct Setup;
impl Flow for Setup {
    fn step<'a>(
        &'a mut self,
        cx: &'a mut Cx<'_>,
        step: &'a str,
        input: Option<Map<String, Value>>,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            cx.set_unique_id(DOMAIN);
            if step != "confirm" || input.is_none() {
                return Step::Form {
                    step_id: "confirm".into(),
                    schema: None,
                    errors: None,
                    description_placeholders: None,
                };
            }
            if !cx.current_entries("host").is_empty() {
                return Step::abort("single_instance_allowed");
            }
            if discover(true, cx.entries.config_dir()).await.is_err() {
                return Step::abort("no_devices_found");
            }
            Step::CreateEntry {
                title: "Govee light local".into(),
                data: Map::new(),
                options: None,
            }
        })
    }
}

// HA network/util.py selects the configured adapters or the one routing
// mDNS. Connecting the probe chooses a local address without sending data.
fn sources(dir: Option<PathBuf>) -> io::Result<Vec<Ipv4Addr>> {
    let configured = if let Some(dir) = dir {
        let data = ha_core::storage::Store::new(&dir, "core.network", 1, 1, false)
            .load::<Value>()
            .map_err(|e| io::Error::other(e.to_string()))?
            .unwrap_or_default();
        serde_json::from_value::<Vec<String>>(
            data.get("configured_adapters")
                .cloned()
                .unwrap_or_else(|| json!([])),
        )?
    } else {
        vec![]
    };
    let adapters = if_addrs::get_if_addrs()?;
    let route = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .ok()
        .and_then(|s| {
            s.connect((Ipv4Addr::new(224, 0, 0, 251), 1)).ok()?;
            Some(s.local_addr().ok()?.ip())
        });
    let addresses: Vec<_> = adapters.iter().map(|a| (a.name.as_str(), a.ip())).collect();
    Ok(enabled_ips(&addresses, &configured, route))
}

fn enabled_ips(
    addresses: &[(&str, IpAddr)],
    configured: &[String],
    route: Option<IpAddr>,
) -> Vec<Ipv4Addr> {
    let external = |ip: IpAddr| {
        !ip.is_loopback()
            && !ip.is_unspecified()
            && !ip.is_multicast()
            && match ip {
                IpAddr::V4(v) => !v.is_link_local(),
                IpAddr::V6(v) => !v.is_unicast_link_local(),
            }
    };
    let selected = |name: &str| configured.iter().any(|s| s == name);
    let explicit = addresses.iter().any(|&(name, _)| selected(name));
    let default = addresses
        .iter()
        .find(|&&(_, ip)| Some(ip) == route && external(ip));
    let mut ips = Vec::new();
    for &(name, addr) in addresses {
        let IpAddr::V4(ip) = addr else { continue };
        // HA enables an adapter as a unit, even when only IPv6 qualified it.
        let enabled = if explicit {
            selected(name)
        } else if let Some((default_name, _)) = default {
            name == *default_name
        } else {
            addresses
                .iter()
                .any(|&(other, ip)| name == other && external(ip))
        };
        if enabled && !ip.is_unspecified() && !ips.contains(&ip) {
            ips.push(ip);
        }
    }
    ips
}
struct Lan {
    sockets: Vec<UdpSocket>,
    command_port: u16,
}
impl Lan {
    async fn bind_one(ip: Ipv4Addr, port: u16) -> io::Result<UdpSocket> {
        let socket = UdpSocket::bind((ip, port)).await?;
        socket.set_multicast_ttl_v4(2)?;
        socket2::SockRef::from(&socket).set_multicast_if_v4(&ip)?;
        socket.join_multicast_v4(GROUP, ip)?;
        Ok(socket)
    }
    async fn bind(ips: Vec<Ipv4Addr>, port: u16, confirm: bool) -> io::Result<Self> {
        let mut sockets = Vec::new();
        for ip in ips {
            // HA's confirmation probes run independently. Entry setup
            // instead retries if a configured listener cannot start.
            let socket = match Self::bind_one(ip, port).await {
                Ok(socket) => socket,
                Err(_) if confirm => continue,
                Err(err) => return Err(err),
            };
            sockets.push(socket);
        }
        if sockets.is_empty() {
            return Err(io::ErrorKind::AddrNotAvailable.into());
        }
        Ok(Self {
            sockets,
            command_port: 4003,
        })
    }

    async fn scan(&self) {
        for socket in &self.sockets {
            let _ = socket.send_to(SCAN, (GROUP, 4001)).await;
        }
    }
    // Preserve the receiving interface for status and service commands.
    async fn recv(&self, buf: &mut [u8]) -> io::Result<(usize, usize, Ipv4Addr)> {
        std::future::poll_fn(|cx| {
            for (index, socket) in self.sockets.iter().enumerate() {
                let mut read = tokio::io::ReadBuf::new(buf);
                if let Poll::Ready(result) = socket.poll_recv_from(cx, &mut read)
                    && let SocketAddr::V4(addr) = result?
                {
                    return Poll::Ready(Ok((read.filled().len(), index, *addr.ip())));
                }
            }
            Poll::Pending
        })
        .await
    }
    async fn send(&self, route: (usize, Ipv4Addr), bytes: &[u8]) -> io::Result<usize> {
        self.sockets[route.0]
            .send_to(bytes, (route.1, self.command_port))
            .await
    }
}

struct Advertisement {
    id: String,
    sku: String,
    route: (usize, Ipv4Addr),
}
fn advertisement(msg: &Value, route: (usize, Ipv4Addr)) -> Option<Advertisement> {
    let ip = route.1;
    if msg["cmd"] != "scan" || ip.is_multicast() || ip.is_unspecified() || ip.is_broadcast() {
        return None;
    }
    let data = &msg["data"];
    // A datagram cannot redirect subsequent commands to an unrelated host.
    if let Some(s) = data["ip"].as_str().filter(|s| !s.is_empty())
        && s.parse::<Ipv4Addr>().ok() != Some(ip)
    {
        return None;
    }
    let id = data["device"].as_str()?;
    let sku = data["sku"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("UNKNOWN");
    if id.is_empty()
        || id.len() > 64
        || sku.len() > 32
        || !sku.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b':')
    {
        return None;
    }
    Some(Advertisement {
        id: id.into(),
        sku: sku.into(),
        route,
    })
}
async fn discover(
    confirm: bool,
    dir: Option<PathBuf>,
) -> Result<(Lan, Advertisement), &'static str> {
    let ips = tokio::task::spawn_blocking(move || sources(dir))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or("cannot_connect")?;
    let lan = Lan::bind(ips, 4002, confirm).await.map_err(|e| {
        if e.kind() == io::ErrorKind::AddrInUse {
            "port_in_use"
        } else {
            "cannot_connect"
        }
    })?;
    let mut buf = [0; 2048];
    let start = Instant::now();
    for tick in 1..=if confirm { 5 } else { 1 } {
        lan.scan().await;
        let until = start + Duration::from_secs(if confirm { tick } else { 5 });
        while Instant::now() < until {
            let Ok(Ok((n, index, ip))) = timeout_at(until, lan.recv(&mut buf)).await else {
                break;
            };
            if let Ok(packet) = serde_json::from_slice::<Value>(&buf[..n])
                && let Some(ad) = advertisement(&packet["msg"], (index, ip))
            {
                return Ok((lan, ad));
            }
        }
    }
    Err("no_devices_found")
}
struct Entry {
    id: String,
    store: PluginEntityStore,
}
impl Drop for Entry {
    fn drop(&mut self) {
        self.store.deactivate_entry(&self.id);
        // Reload retains enabled registry rows. Preserve any existing
        // offline placeholder, including lights this task never discovered.
        // Permanent removal is handled by the config-entry manager.
        let components = self.store.components();
        if let Some(registry) = components.registry() {
            let hass = components.hass();
            for row in &registry.snapshot().entities {
                if row.platform == DOMAIN
                    && row.config_entry_id.as_deref() == Some(self.id.as_str())
                    && row.disabled_by.is_none()
                    && let Ok(id) = ha_core::EntityId::parse(&row.entity_id)
                    && hass.states().get(&id).is_none()
                {
                    hass.set_state_if_absent(id, "unavailable", row.unavailable_attributes());
                }
            }
        }
    }
}
struct Device {
    route: Option<(usize, Ipv4Addr)>,
    seen: Instant,
    flags: u8,
    state: State,
    available: bool,
}
type Devices = HashMap<String, Device>;
impl Entry {
    fn unavailable(&self, id: &str, d: &mut Device) {
        if d.available {
            d.available = false;
            let _ = self
                .store
                .publish(&self.id, id, "unavailable".into(), Map::new());
        }
    }
    async fn found(&self, lan: &Lan, devices: &mut Devices, ad: Advertisement) {
        let Advertisement { id, route, sku } = ad;

        // A changed identity invalidates the old destination even if
        // the replacement cannot yet be admitted to the active table.
        for (other, d) in devices.iter_mut() {
            if other != &id && d.route == Some(route) {
                d.route = None;
                self.unavailable(other, d);
            }
        }
        // Bound live state, not the number of lights seen since startup.
        // Registry records survive eviction and recover their original IDs.
        if devices.len() >= 512 && !devices.contains_key(&id) {
            devices.retain(|key, d| {
                if d.seen.elapsed() >= TIMEOUT {
                    self.unavailable(key, d);
                    self.store.detach_single_entity_device(&self.id, key);
                    false
                } else {
                    true
                }
            });
            if devices.len() >= 512 {
                return;
            }
        }
        let d = if let Some(d) = devices.get_mut(&id) {
            d
        } else {
            let Ok(flags) = self.add(&id, &sku) else {
                return;
            };
            devices.entry(id.clone()).or_insert(Device {
                route: None,
                seen: Instant::now(),
                flags,
                state: State::default(),
                available: false,
            })
        };
        let query = d.route != Some(route) || !d.available;
        d.route = Some(route);
        d.seen = Instant::now();
        if !d.available {
            d.available = true;
            self.publish(&id, d.flags, d.state);
        }
        if query {
            let _ = lan.send(route, STATUS).await;
        }
    }
    async fn handle(
        &self,
        lan: &Lan,
        devices: &mut Devices,
        route: (usize, Ipv4Addr),
        msg: &Value,
    ) {
        if let Some(ad) = advertisement(msg, route) {
            self.found(lan, devices, ad).await;
        } else if msg["cmd"] == "devStatus"
            && let Some((id, d)) = devices.iter_mut().find(|(_, d)| d.route == Some(route))
            && d.state.report(&msg["data"]).is_some()
        {
            d.seen = Instant::now();
            d.available = true;
            self.publish(id, d.flags, d.state);
        }
    }
    async fn control(&self, lan: &Lan, devices: &mut Devices, c: EntityCallParams) -> Option<()> {
        let d = devices.get_mut(&c.unique_id)?;
        if !d.available || d.seen.elapsed() >= TIMEOUT {
            return None;
        }
        let mut next = d.state;
        for packet in next.command(d.flags, &c.service, &c.data)? {
            lan.send(d.route?, packet.to_string().as_bytes())
                .await
                .ok()?;
        }
        d.state = next;
        self.publish(&c.unique_id, d.flags, next);
        Some(())
    }
    async fn listen(
        &self,
        lan: Lan,
        devices: &mut Devices,
        mut rx: mpsc::Receiver<Call>,
        poll: bool,
    ) {
        let mut buf = [0; 2048];
        let mut scan = Instant::now() + Duration::from_secs(60);
        let mut update = Instant::now() + Duration::from_secs(30);
        loop {
            tokio::select! {
                result = lan.recv(&mut buf) => {
                    let Ok((n, index, ip)) = result else { return };
                    if let Ok(packet) = serde_json::from_slice::<Value>(&buf[..n]) {
                        self.handle(&lan, devices, (index, ip), &packet["msg"]).await;
                    }
                }
                Some((call, done)) = rx.recv() => {
                    if !done.is_closed() {
                        let ok = self.control(&lan, devices, call).await.is_some();
                        let _ = done.send(ok);
                    }
                }
                _ = sleep_until(scan) => {
                    lan.scan().await;
                    scan = Instant::now() + Duration::from_secs(60);
                }
                _ = sleep_until(update) => {
                    for (id, d) in devices.iter_mut() {
                        if d.seen.elapsed() >= TIMEOUT {
                            self.unavailable(id, d);
                        }
                        if poll && let Some(route) = d.route {
                            let _ = lan.send(route, STATUS).await;
                        }
                    }
                    update = Instant::now() + Duration::from_secs(30);
                }
            }
        }
    }
}
pub fn spawn(
    c: &Arc<Components>,
    entry: Map<String, Value>,
    status: Status,
) -> tokio::task::JoinHandle<()> {
    let dir = status.entry().and_then(|(entries, _)| entries.config_dir());
    let mut ready = Some(c.hass().setup_guard());
    let hass = c.hass().clone();
    let active = Arc::new(parking_lot::Mutex::new(None::<mpsc::Sender<Call>>));
    let sender = active.clone();
    let store = PluginEntityStore::builtin(
        DOMAIN,
        COMPONENTS,
        c.clone(),
        Arc::new(move |call| {
            let tx = sender.lock().clone();
            Box::pin(async move {
                let send = async {
                    let (reply, done) = oneshot::channel();
                    tx?.send((call, reply)).await.ok()?;
                    done.await.ok()
                };
                if tokio::time::timeout(Duration::from_secs(30), send)
                    .await
                    .is_ok_and(|v| v == Some(true))
                {
                    Ok(())
                } else {
                    Err(ha_core::ServiceError::Failed("Govee command failed".into()))
                }
            })
        }),
    );
    let id = entry
        .get("entry_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    store.activate_entry(&id);
    let e = Entry { id, store };
    tokio::spawn(async move {
        let poll = entry.get("pref_disable_polling") != Some(&Value::Bool(true));
        let mut delay = 5;
        let mut devices = Devices::new();
        loop {
            let error = match discover(false, dir.clone()).await {
                Ok((lan, ad)) => {
                    e.found(&lan, &mut devices, ad).await;
                    let (tx, rx) = mpsc::channel(16);
                    *active.lock() = Some(tx);
                    status.set(EntryState::Loaded, None);
                    drop(ready.take());
                    delay = 5;
                    e.listen(lan, &mut devices, rx, poll).await;
                    active.lock().take();
                    for (id, d) in &mut devices {
                        d.route = None;
                        e.unavailable(id, d);
                    }
                    "cannot_connect"
                }
                Err(code) => code,
            };
            status.set(EntryState::SetupRetry, Some(error.into()));
            drop(ready.take());
            hass.setup_retry_wait(Duration::from_secs(delay)).await;
            delay = (delay * 2).min(600);
        }
    })
}
#[cfg(test)]
mod tests;
