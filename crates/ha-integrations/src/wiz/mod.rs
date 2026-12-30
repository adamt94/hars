//! Local WiZ UDP protocol, Home Assistant 2026.6.1 and pywizlight 0.6.3.
pub(crate) mod config_flow;
mod entities;
pub(crate) mod push;
mod scenes;
use crate::{
    components::Components,
    config_entries::{EntryState, Status},
    plugin::{entities::PluginEntityStore, protocol::EntityCallParams},
};
use serde_json::{Map, Value, json};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::UdpSocket,
    sync::{mpsc, oneshot},
    time::{Instant, sleep_until, timeout_at},
};

pub const DOMAIN: &str = "wiz";
pub const COMPONENTS: &[&str] = &[DOMAIN, "light", "switch", "sensor", "number"];
const PORT: u16 = 38899;
const OFFLINE: &str = "cannot_connect";
const INVALID: &str = "no_wiz_light";
type Result<T> = std::result::Result<T, &'static str>;
type Call = (EntityCallParams, oneshot::Sender<bool>);

fn valid_mac(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|m| m.len() == 12 && m.bytes().all(|b| b.is_ascii_hexdigit()))
}
fn short(mac: &str) -> String {
    mac[6..].to_ascii_uppercase()
}

async fn socket(addr: SocketAddr) -> Result<UdpSocket> {
    let socket = UdpSocket::bind(if addr.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })
    .await
    .map_err(|_| OFFLINE)?;
    socket.connect(addr).await.map_err(|_| OFFLINE)?;
    Ok(socket)
}
// The protocol has no transaction ID. Use a fresh source port per exchange
// so a delayed reply cannot acknowledge a subsequent setPilot.
const RETRY_MS: [u64; 6] = [750, 1500, 3000, 3000, 3000, 3000];
async fn request(addr: SocketAddr, method: &str, params: Value) -> Result<Value> {
    let sock = socket(addr).await?;
    let mut msg = json!({"method":method});
    if !params.is_null() {
        msg["params"] = params;
    }
    let bytes = msg.to_string();
    let deadline = Instant::now() + Duration::from_secs(13);
    for delay in RETRY_MS {
        let until = deadline.min(Instant::now() + Duration::from_millis(delay));
        if Instant::now() >= deadline {
            break;
        }
        if let Some(result) = attempt(&sock, method, bytes.as_bytes(), until).await? {
            return Ok(result);
        }
    }
    Err("bulb_time_out")
}

// A lease may change between writes. Each write attempt gets a new
// identity query, which keeps its own socket for all read retries.
async fn set_pilot(
    addr: SocketAddr,
    params: Value,
    mac: &str,
    reply: &oneshot::Sender<bool>,
) -> Result<Value> {
    let sock = socket(addr).await?;
    let bytes = json!({"method":"setPilot","params":params}).to_string();
    // Bound the whole operation to one identity and one command timeout.
    let deadline = Instant::now() + Duration::from_secs(26);
    for delay in RETRY_MS {
        let config = timeout_at(deadline, request(addr, "getSystemConfig", json!({})))
            .await
            .map_err(|_| OFFLINE)?
            .map_err(|_| OFFLINE)?;
        if reply.is_closed()
            || Instant::now() >= deadline
            || valid_mac(&config["mac"]).is_none_or(|m| !m.eq_ignore_ascii_case(mac))
        {
            return Err(OFFLINE);
        }
        let until = deadline.min(Instant::now() + Duration::from_millis(delay));
        if let Some(result) = attempt(&sock, "setPilot", bytes.as_bytes(), until).await? {
            return Ok(result);
        }
    }
    Err("bulb_time_out")
}

async fn attempt(
    sock: &UdpSocket,
    method: &str,
    bytes: &[u8],
    until: Instant,
) -> Result<Option<Value>> {
    let mut buf = [0; 8192];
    sock.send(bytes).await.map_err(|_| OFFLINE)?;
    while Instant::now() < until {
        let Ok(n) = timeout_at(until, sock.recv(&mut buf)).await else {
            break;
        };
        let Ok(mut reply) = serde_json::from_slice::<Value>(&buf[..n.map_err(|_| OFFLINE)?]) else {
            continue;
        };
        if reply["method"] != method {
            continue;
        }
        if reply["error"]["code"] == -32601 {
            return Ok(Some(Value::Null));
        }
        if !reply["result"].is_object() || reply["result"]["success"] == false {
            return Err(INVALID);
        }
        return Ok(Some(reply["result"].take()));
    }
    Ok(None)
}
async fn probe(addr: SocketAddr, expected: Option<&str>) -> Result<Device> {
    let config = request(addr, "getSystemConfig", json!({})).await?;
    let mac = valid_mac(&config["mac"]).ok_or(INVALID)?;
    if expected.is_some_and(|id| !mac.eq_ignore_ascii_case(id)) {
        return Err(INVALID);
    }
    let mut model = request(addr, "getModelConfig", json!({})).await?;
    if model.is_null() {
        model = request(addr, "getUserConfig", json!({})).await?;
    }
    Device::new(&config, &model)
}
struct Device {
    mac: String,
    kind: &'static str,
    model: Option<String>,
    firmware: Option<String>,
    hardware: Option<String>,
    kelvin: Option<(i64, i64)>,
    effects: bool,
    dual: bool,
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
                    Err(ha_core::ServiceError::Failed("WiZ command failed".into()))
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
        let ip = entry
            .get("data")
            .and_then(|d| d["host"].as_str()?.parse::<IpAddr>().ok());
        let mac = entry.get("unique_id").and_then(valid_mac);
        let (Some(ip), Some(mac)) = (ip, mac) else {
            status.set(EntryState::SetupError, None);
            return;
        };
        let addr = SocketAddr::new(ip, PORT);
        let mut delay = 5;
        loop {
            let result: Result<()> = async {
                let device = probe(addr, Some(mac)).await?;
                let mut power = None;
                let pilot = device.refresh(addr, &mut power, true).await?;
                e.setup(
                    &device,
                    entry.get("title").and_then(Value::as_str),
                    power.is_some(),
                )?;
                e.publish(&device, &pilot, power)?;
                let (tx, mut rx) = mpsc::channel(16);
                *active.lock() = Some(tx);
                status.set(EntryState::Loaded, None);
                drop(ready.take());
                delay = 5;
                device
                    .listen(
                        addr,
                        &e,
                        &mut rx,
                        power,
                        entry.get("pref_disable_polling") != Some(&Value::Bool(true)),
                    )
                    .await
            }
            .await;
            active.lock().take();
            e.store.mark_all_unavailable();
            status.set(EntryState::SetupRetry, result.err().map(str::to_owned));
            drop(ready.take());
            hass.setup_retry_wait(Duration::from_secs(delay)).await;
            delay = (delay * 2).min(600);
        }
    })
}
impl Device {
    async fn refresh(
        &self,
        addr: SocketAddr,
        power: &mut Option<f64>,
        initial: bool,
    ) -> Result<Value> {
        let pilot = request(addr, "getPilot", json!({})).await?;
        if !pilot["state"].is_boolean()
            || (!pilot["mac"].is_null()
                && valid_mac(&pilot["mac"]).is_none_or(|m| !m.eq_ignore_ascii_case(&self.mac)))
        {
            return Err(INVALID);
        }
        if initial || power.is_some() {
            let watts = request(addr, "getPower", Value::Null).await?;
            *power = watts["power"].as_f64().map(|v| v / 1000.);
        }
        Ok(pilot)
    }
    async fn listen(
        &self,
        addr: SocketAddr,
        e: &Entry,
        rx: &mut mpsc::Receiver<Call>,
        mut power: Option<f64>,
        poll: bool,
    ) -> Result<()> {
        let sock = socket(addr).await?;
        let mut push = e
            .store
            .components()
            .wiz_push
            .subscribe(addr.ip(), &self.mac)
            .ok();
        let mut ack = [0; 512];
        let mut awaiting_ack = false;
        let registration = json!({
            "method": "registration",
            "params": {
                "phoneIp": sock.local_addr().map_err(|_| OFFLINE)?.ip(),
                "phoneMac": format!("{:012x}", rand::random::<u64>() & 0xffffffffffff),
                "register": true
            }
        })
        .to_string();
        let mut register = Instant::now();
        let interval = Duration::from_secs(15);
        let mut refresh = Instant::now() + interval;
        let mut requested = false;
        let mut last_push = None;
        loop {
            tokio::select! {
                _ = sleep_until(register), if push.is_some() => {
                    // A transient registration failure must not remove
                    // the independent push route, even with polling off.
                    awaiting_ack = sock.send(registration.as_bytes()).await.is_ok();
                    register = Instant::now() + Duration::from_secs(20);
                }
                _ = sock.recv(&mut ack), if awaiting_ack => {
                    awaiting_ack = false;
                }
                pilot = async { push.as_mut().unwrap().next().await }, if push.is_some() => {
                    e.publish(self, &pilot, power)?;
                    last_push = Some(Instant::now());
                    refresh = Instant::now() + interval;
                    requested = false;
                }
                Some((call, reply)) = rx.recv() => {
                    if reply.is_closed() {
                        continue;
                    }
                    let Some(params) = self.command(&call) else {
                        let _ = reply.send(false);
                        continue;
                    };
                    match set_pilot(addr, params, &self.mac, &reply).await {
                        Ok(result) if result["success"] == true => {
                            let _ = reply.send(true);
                            refresh = Instant::now() + Duration::from_millis(350);
                            requested = true;
                        }
                        Ok(_) | Err(INVALID) => {
                            let _ = reply.send(false);
                        }
                        Err(_) => {
                            e.store.mark_all_unavailable();
                            last_push = None;
                            let _ = reply.send(false);
                        }
                    }
                }
                _ = sleep_until(refresh), if poll || requested => {
                    if last_push.is_none_or(|t: Instant| t.elapsed() > Duration::from_secs(33)) {
                        match self.refresh(addr, &mut power, false).await {
                            Ok(pilot) => e.publish(self, &pilot, power)?,
                            // Keep listening so a valid push can recover the
                            // loaded entry even if queries are still failing.
                            Err(_) => e.store.mark_all_unavailable(),
                        }
                    }
                    requested = false;
                    refresh = Instant::now() + interval;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
