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
    sync::Arc,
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
            if discover(true).await.is_err() {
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

struct Lan {
    socket: UdpSocket,
    interfaces: Vec<Ipv4Addr>,
    command_port: u16,
}
impl Lan {
    async fn bind() -> io::Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 4002)).await?;
        socket.set_multicast_ttl_v4(2)?;
        let adapters = tokio::task::spawn_blocking(if_addrs::get_if_addrs).await??;
        let mut interfaces = Vec::new();
        for adapter in adapters {
            if let IpAddr::V4(ip) = adapter.ip()
                && !ip.is_loopback()
                && !interfaces.contains(&ip)
                && socket.join_multicast_v4(GROUP, ip).is_ok()
            {
                interfaces.push(ip);
            }
        }
        if interfaces.is_empty() {
            interfaces.push(Ipv4Addr::UNSPECIFIED);
        }
        Ok(Self {
            socket,
            interfaces,
            command_port: 4003,
        })
    }
    async fn scan(&self) {
        for ip in &self.interfaces {
            if socket2::SockRef::from(&self.socket)
                .set_multicast_if_v4(ip)
                .is_ok()
            {
                let _ = self.socket.send_to(SCAN, (GROUP, 4001)).await;
            }
        }
    }
    async fn send(&self, ip: Ipv4Addr, bytes: &[u8]) -> io::Result<usize> {
        self.socket.send_to(bytes, (ip, self.command_port)).await
    }
}

struct Advertisement {
    id: String,
    sku: String,
    ip: Ipv4Addr,
}
fn advertisement(msg: &Value, ip: Ipv4Addr) -> Option<Advertisement> {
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
        ip,
    })
}
async fn discover(confirm: bool) -> Result<(Lan, Advertisement), &'static str> {
    let lan = Lan::bind().await.map_err(|e| {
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
            let Ok(Ok((n, SocketAddr::V4(addr)))) =
                timeout_at(until, lan.socket.recv_from(&mut buf)).await
            else {
                break;
            };
            if let Ok(packet) = serde_json::from_slice::<Value>(&buf[..n])
                && let Some(ad) = advertisement(&packet["msg"], *addr.ip())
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
    }
}
struct Device {
    ip: Option<Ipv4Addr>,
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
        let Advertisement { id, ip, sku } = ad;
        if !devices.contains_key(&id) && devices.len() >= 512 {
            return;
        }
        for (other, d) in devices.iter_mut() {
            if other != &id && d.ip == Some(ip) {
                d.ip = None;
                self.unavailable(other, d);
            }
        }
        let d = if let Some(d) = devices.get_mut(&id) {
            d
        } else {
            let Ok(flags) = self.add(&id, &sku) else {
                return;
            };
            devices.entry(id.clone()).or_insert(Device {
                ip: None,
                seen: Instant::now(),
                flags,
                state: State::default(),
                available: false,
            })
        };
        let query = d.ip != Some(ip) || !d.available;
        d.ip = Some(ip);
        d.seen = Instant::now();
        if !d.available {
            d.available = true;
            self.publish(&id, d.flags, d.state);
        }
        if query {
            let _ = lan.send(ip, STATUS).await;
        }
    }
    async fn handle(&self, lan: &Lan, devices: &mut Devices, ip: Ipv4Addr, msg: &Value) {
        if let Some(ad) = advertisement(msg, ip) {
            self.found(lan, devices, ad).await;
        } else if msg["cmd"] == "devStatus"
            && let Some((id, d)) = devices.iter_mut().find(|(_, d)| d.ip == Some(ip))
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
            lan.send(d.ip?, packet.to_string().as_bytes()).await.ok()?;
        }
        d.state = next;
        self.publish(&c.unique_id, d.flags, next);
        Some(())
    }
    async fn listen(
        &self,
        lan: Lan,
        mut devices: Devices,
        mut rx: mpsc::Receiver<Call>,
        poll: bool,
    ) {
        let mut buf = [0; 2048];
        let mut scan = Instant::now() + Duration::from_secs(60);
        let mut update = Instant::now() + Duration::from_secs(30);
        loop {
            tokio::select! {
                result = lan.socket.recv_from(&mut buf) => {
                    let Ok((n,SocketAddr::V4(addr)))=result else {return};
                    if let Ok(packet)=serde_json::from_slice::<Value>(&buf[..n]){
                        self.handle(&lan,&mut devices,*addr.ip(),&packet["msg"]).await;
                    }
                }
                Some((call,done)) = rx.recv() => {
                    if !done.is_closed(){
                        let ok=self.control(&lan,&mut devices,call).await.is_some();
                        let _=done.send(ok);
                    }
                }
                _ = sleep_until(scan) => {
                    lan.scan().await;
                    scan=Instant::now()+Duration::from_secs(60);
                }
                _ = sleep_until(update) => {
                    for (id,d) in &mut devices {
                        if d.seen.elapsed()>=TIMEOUT {self.unavailable(id,d);}
                        if poll && let Some(ip)=d.ip {let _=lan.send(ip,STATUS).await;}
                    }
                    update=Instant::now()+Duration::from_secs(30);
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
        loop {
            let error = match discover(false).await {
                Ok((lan, ad)) => {
                    let mut devices = Devices::new();
                    e.found(&lan, &mut devices, ad).await;
                    let (tx, rx) = mpsc::channel(16);
                    *active.lock() = Some(tx);
                    status.set(EntryState::Loaded, None);
                    drop(ready.take());
                    delay = 5;
                    e.listen(lan, devices, rx, poll).await;
                    active.lock().take();
                    e.store.mark_all_unavailable();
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
