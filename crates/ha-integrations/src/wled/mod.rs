//! WLED 0.23.0. One task owns the live snapshot, HTTP writes and push stream.
//! A service submitted to a disconnected device cannot survive reconnection.
pub(crate) mod config_flow;
mod entities;
use crate::{
    components::Components,
    config_entries::{EntryState, Status},
    json_socket::{self, LIMIT, OFFLINE, Result, Socket},
    plugin::{entities::PluginEntityStore, protocol::EntityCallParams},
};
use futures_util::SinkExt;
use ha_http::{Method, header};
use serde_json::{Map, Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, sleep_until, timeout},
};
use tokio_tungstenite::tungstenite::{Message, http::Uri};

pub const DOMAIN: &str = "wled";
pub const COMPONENTS: &[&str] = &[
    DOMAIN, "light", "number", "select", "button", "sensor", "switch",
];
type Call = (EntityCallParams, oneshot::Sender<bool>);

struct Device {
    host: String,
    mac: String,
    data: Value,
    keep: bool,
}

fn host(raw: &str) -> Result<String> {
    let raw = raw.trim();
    if let Ok(ip) = raw.parse::<std::net::Ipv6Addr>() {
        return Ok(format!("[{ip}]"));
    }
    let host = if raw.contains("://") {
        let uri = raw.parse::<Uri>().map_err(|_| OFFLINE)?;
        uri.host().ok_or(OFFLINE)?.to_owned()
    } else {
        let a = raw
            .parse::<tokio_tungstenite::tungstenite::http::uri::Authority>()
            .map_err(|_| OFFLINE)?;
        if raw.contains('@') || a.host().is_empty() {
            return Err(OFFLINE);
        }
        raw.to_owned()
    };
    Ok(host)
}
fn mac(raw: &str) -> Result<String> {
    let s = raw.trim().replace([':', '-', '.'], "").to_ascii_lowercase();
    if s.len() != 12 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(OFFLINE);
    }
    Ok(s)
}

async fn request(host: &str, path: &str, body: Option<Value>) -> Result<Value> {
    let client = ha_http::Client::new(crate::USER_AGENT)
        .map_err(|_| OFFLINE)?
        .with_max_body(2 << 20);
    let url = format!("http://{host}/{path}");
    let method = if body.is_some() {
        Method::POST
    } else {
        Method::GET
    };
    let headers = [(header::CONTENT_TYPE, "application/json".into())];
    let response = timeout(
        LIMIT,
        client.request(
            method,
            &url,
            if body.is_some() { &headers } else { &[] },
            body.map(|v| v.to_string().into()),
        ),
    )
    .await
    .map_err(|_| OFFLINE)?
    .map_err(|_| OFFLINE)?;
    if !response.status.is_success() {
        return Err(OFFLINE);
    }
    if path == "reset" {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&response.body).map_err(|_| OFFLINE)
}

async fn connect(raw: &str, expected: Option<&str>) -> Result<Device> {
    let host = host(raw)?;
    let data = request(&host, "json", None).await?;
    let mut device = Device::parse(host, data, expected)?;
    device.data["presets"] = request(&device.host, "presets.json", None).await?;
    Ok(device)
}

impl Device {
    fn parse(host: String, data: Value, expected: Option<&str>) -> Result<Self> {
        let info = &data["info"];
        let id = mac(info["mac"].as_str().ok_or(OFFLINE)?)?;
        if let Some(expected) = expected
            && id != mac(expected)?
        {
            return Err("unique_id_mismatch");
        }
        let (major, minor) = version(info)?;
        if major == 0 && minor < 14 {
            return Err("unsupported_version");
        }
        validate(&data["state"])?;
        validate_catalog(&data)?;
        Ok(Self {
            host,
            mac: id,
            data,
            keep: false,
        })
    }
    fn name(&self) -> &str {
        self.data["info"]["name"].as_str().unwrap_or("WLED")
    }
    fn segments(&self) -> &[Value] {
        self.data["state"]["seg"].as_array().unwrap()
    }
    fn main(&self) -> bool {
        self.keep || self.segments().len() > 1
    }
    async fn update(&mut self, mut msg: Value) -> Result<bool> {
        let mut refresh = false;
        if let Some(info) = msg.get("info") {
            if mac(info["mac"].as_str().ok_or(OFFLINE)?)? != self.mac {
                return Err("unique_id_mismatch");
            }
            let old = &self.data["info"];
            refresh = old["leds"]["seglc"] != info["leds"]["seglc"]
                || old["leds"]["lc"] != info["leds"]["lc"]
                || old["cpalcount"] != info["cpalcount"]
                || old["umpalnames"] != info["umpalnames"]
                || old["umpalcount"] != info["umpalcount"];
            if old["fs"]["pmt"] != info["fs"]["pmt"]
                || info["uptime"].as_u64() < old["uptime"].as_u64()
            {
                refresh = true;
                self.data["presets"] = request(&self.host, "presets.json", None).await?;
            }
            self.data["info"] = msg["info"].take();
        }
        if let Some(state) = msg.get("state") {
            validate(state)?;
            self.data["state"] = msg["state"].take();
        }
        validate_catalog(&msg)?;
        for key in ["effects", "palettes"] {
            if msg.get(key).is_some() && self.data[key] != msg[key] {
                self.data[key] = msg[key].take();
                refresh = true;
            }
        }
        Ok(refresh)
    }
    async fn write(&mut self, call: &EntityCallParams) -> Result<bool> {
        if call.domain == "button" && call.service == "press" {
            request(&self.host, "reset", None).await?;
            return Ok(true);
        }
        let Some(writes) = self.commands(call) else {
            return Ok(false);
        };
        for mut body in writes {
            body["v"] = json!(true);
            let state = request(&self.host, "json/state", Some(body)).await?;
            validate(&state)?;
            self.data["state"] = state;
        }
        Ok(true)
    }
}
fn version(info: &Value) -> Result<(u32, u32)> {
    let mut parts = info["ver"].as_str().ok_or(OFFLINE)?.split('.');
    let mut next = || parts.next().and_then(|s| s.parse().ok()).ok_or(OFFLINE);
    Ok((next()?, next()?))
}
// Lists are copied into each segment's capabilities. Bound the expansion
// independently of the HTTP and WebSocket frame limit.
fn validate_catalog(data: &Value) -> Result<()> {
    for key in ["effects", "palettes"] {
        if let Some(list) = data[key].as_array()
            && (list.len() > 512
                || list
                    .iter()
                    .any(|s| s.as_str().is_none_or(|s| s.len() > 256)))
        {
            return Err(OFFLINE);
        }
    }
    Ok(())
}
fn validate(state: &Value) -> Result<()> {
    let segments = state["seg"].as_array().ok_or(OFFLINE)?;
    if segments.len() > 256 || !state["on"].is_boolean() || !state["bri"].is_u64() {
        return Err(OFFLINE);
    }
    Ok(())
}

struct Entry {
    id: String,
    store: PluginEntityStore,
    known: std::collections::HashSet<String>,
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
                if timeout(LIMIT * 2, send)
                    .await
                    .is_ok_and(|v| v == Some(true))
                {
                    Ok(())
                } else {
                    Err(ha_core::ServiceError::Failed("WLED command failed".into()))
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
    let mut entities = Entry {
        id,
        store,
        known: Default::default(),
    };
    tokio::spawn(async move {
        let Some(host) = entry.get("data").and_then(|d| d["host"].as_str()) else {
            status.set(EntryState::SetupError, None);
            return;
        };
        let expected = entry.get("unique_id").and_then(Value::as_str);
        let keep = entry
            .get("options")
            .is_some_and(|o| o["keep_master_light"] == true);
        let mut delay = 5;
        loop {
            let result: Result<()> = async {
                let mut device = connect(host, expected).await?;
                device.keep = keep;
                entities.setup(&device)?;
                let (tx, mut rx) = mpsc::channel(16);
                *active.lock() = Some(tx);
                status.set(EntryState::Loaded, None);
                drop(ready.take());
                delay = 5;
                listen(&mut device, &mut entities, &mut rx).await
            }
            .await;
            active.lock().take();
            entities.store.mark_all_unavailable();
            if let Err(reason @ ("unique_id_mismatch" | "unsupported_version")) = result {
                status.set(EntryState::SetupError, Some(reason.into()));
                return;
            }
            status.set(EntryState::SetupRetry, result.err().map(str::to_owned));
            drop(ready.take());
            hass.setup_retry_wait(Duration::from_secs(delay)).await;
            delay = (delay * 2).min(600);
        }
    })
}

async fn websocket(d: &Device) -> Option<Socket> {
    if d.data["info"]["ws"].as_u64().is_some() {
        timeout(
            LIMIT,
            json_socket::open_bounded(&format!("ws://{}/ws", d.host), 2 << 20),
        )
        .await
        .ok()?
        .ok()
    } else {
        None
    }
}

async fn listen(d: &mut Device, e: &mut Entry, rx: &mut mpsc::Receiver<Call>) -> Result<()> {
    let mut ws = websocket(d).await;
    let mut ping = false;
    let mut next = Instant::now() + Duration::from_secs(if ws.is_some() { 30 } else { 10 });
    loop {
        tokio::select! {
            Some((call,reply))=rx.recv()=>{
                if reply.is_closed(){continue;}
                let ok=d.write(&call).await?;
                if ok{e.publish(d,false)?;}
                let _=reply.send(ok);
            }
            frame=async{json_socket::frame(ws.as_mut().unwrap()).await},if ws.is_some()=>{
                match frame{
                    Ok(msg)=>{
                        if let Some(msg)=msg{let refresh=d.update(msg).await?;e.publish(d,refresh)?;}
                        ping=false;
                        next=Instant::now()+Duration::from_secs(30);
                    }
                    Err(_)=>{ws=None;next=Instant::now();}
                }
            }
            _=sleep_until(next)=>{
                if let Some(socket)=&mut ws{
                    if ping{return Err(OFFLINE);}
                    timeout(LIMIT,socket.send(Message::Ping(Default::default()))).await.map_err(|_|OFFLINE)?.map_err(|_|OFFLINE)?;
                    ping=true;
                    next=Instant::now()+Duration::from_secs(15);
                }else{
                    let refresh=d.update(request(&d.host,"json",None).await?).await?;
                    e.publish(d,refresh)?;
                    ws=websocket(d).await;
                    next=Instant::now()+Duration::from_secs(if ws.is_some(){30}else{10});
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
