//! HA 2026.6.1 components/zwave_js and zwave-js-server-python 0.71.0.
//! Each connection owns its command queue, so a service call made while
//! disconnected cannot reach a replacement controller.
mod client;
use client::connect;
mod color;
pub(crate) mod config_flow;
mod cover;
mod entities;
mod notification;
mod scales;
mod sensor;
mod thermostat;
use crate::json_socket::{LIMIT, OFFLINE, Result, Socket};
use crate::{
    components::Components,
    config_entries::{EntryState, Status},
    plugin::{entities::PluginEntityStore, protocol::EntityCallParams},
};
use futures_util::SinkExt;
use ha_core::ServiceError;
use serde_json::{Map, Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};
use tokio_tungstenite::tungstenite::Message;
pub const DOMAIN: &str = "zwave_js";
pub const COMPONENTS: &[&str] = &[
    DOMAIN,
    "switch",
    "number",
    "select",
    "button",
    "lock",
    "light",
    "fan",
    "cover",
    "sensor",
    "binary_sensor",
    "climate",
    "siren",
];
// A paired temperature write must never switch between Away and Auto
// setpoints while awaiting the low setpoint acknowledgement.
type RangeKey = Arc<std::sync::OnceLock<u64>>;
type Call = (EntityCallParams, oneshot::Sender<bool>, Option<RangeKey>);

fn check_range(pair: &RangeKey, request: &Value) -> bool {
    match request["valueId"]["propertyKey"].as_u64() {
        Some(low @ (1 | 13)) => pair.set(low + 1).is_ok(),
        Some(high @ (2 | 14)) => pair.get() == Some(&high),
        _ => false,
    }
}

struct Entry {
    id: String,
    store: PluginEntityStore,
}
impl Drop for Entry {
    fn drop(&mut self) {
        self.store.deactivate_entry(&self.id)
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
    let queues = EntityQueues::default();
    let store = PluginEntityStore::builtin(
        DOMAIN,
        COMPONENTS,
        c.clone(),
        Arc::new(move |call| {
            // Capture this connection before waiting for queue space. A
            // reconnect drops its receiver and cannot replay a queued call.
            Box::pin(queues.submit(sender.lock().clone(), call))
        }),
    )
    .with_domain_scoped_ids();
    let id = entry
        .get("entry_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    store.activate_entry(&id);
    let devices = Entry { id, store };
    tokio::spawn(async move {
        let Some(url) = entry.get("data").and_then(|d| d["url"].as_str()) else {
            status.set(EntryState::SetupError, None);
            return;
        };
        let mut delay = 5;
        loop {
            let setup = async {
                let (ws, home, snapshot) =
                    client::subscribe(url, entry.get("unique_id").and_then(Value::as_str)).await?;
                devices.store.deactivate_entry(&devices.id);
                devices.store.activate_entry(&devices.id);
                let mut nodes = entities::Nodes::new(home, &devices);
                let mut present = std::collections::HashSet::with_capacity(snapshot.len());
                for node in snapshot {
                    present.insert(
                        node["nodeId"]
                            .as_u64()
                            .and_then(|id| u16::try_from(id).ok())
                            .ok_or(OFFLINE)?,
                    );
                    nodes.add(node)?;
                }
                if entry["data"]["keep_old_devices"] != true {
                    nodes.reconcile(&present)
                }
                Result::Ok((ws, nodes))
            }
            .await;
            let reason = match setup.as_ref().err().copied() {
                Some("wrong_home") => "Z-Wave network ID differs from the configured network",
                Some("invalid_server_version") => "Incompatible Z-Wave JS Server schema",
                _ => "Cannot connect to Z-Wave JS Server",
            };
            if let Ok((mut ws, mut nodes)) = setup {
                let (tx, mut rx) = mpsc::channel(16);
                *active.lock() = Some(tx);
                status.set(EntryState::Loaded, None);
                drop(ready.take());
                delay = 5;
                let _ = listen(&mut ws, &mut nodes, &mut rx).await;
            }
            devices.store.mark_all_unavailable();
            active.lock().take();
            status.set(EntryState::SetupRetry, Some(reason.into()));
            drop(ready.take());
            hass.setup_retry_wait(Duration::from_secs(delay)).await;
            delay = (delay * 2).min(600);
        }
    })
}

async fn dispatch_one(
    tx: Option<mpsc::Sender<Call>>,
    call: EntityCallParams,
    pair: Option<RangeKey>,
) -> std::result::Result<(), ServiceError> {
    let attempt = async {
        let (reply, done) = oneshot::channel();
        tx?.send((call, reply, pair)).await.ok()?;
        done.await.ok()
    };
    match timeout(LIMIT, attempt).await {
        Ok(Some(true)) => Ok(()),
        _ => Err(ServiceError::Failed("Z-Wave command failed".into())),
    }
}

async fn listen(
    ws: &mut Socket,
    nodes: &mut entities::Nodes<'_>,
    rx: &mut mpsc::Receiver<Call>,
) -> Result<()> {
    use entities::Command;
    let mut seq = 0u64;
    // Each result completes only its own call. Caller deadlines expire
    // independently, including when a mesh node never replies.
    let mut pending = Vec::<(u64, u16, oneshot::Sender<bool>)>::new();
    loop {
        tokio::select! {
            msg = client::receive(ws) => {
                let msg=msg?;
                if msg["type"]=="result" {
                    if let Some(id)=msg["messageId"].as_str().and_then(|s|s.parse::<u64>().ok())
                        && let Some(i)=pending.iter().position(|p|p.0==id) {
                        let (id,node,reply)=pending.swap_remove(i);
                        // HA ignores the inner supervision status on a successful set_value.
                        if msg["success"]==true && !reply.is_closed() { nodes.completed(node,id,msg["result"]["result"]["status"].as_u64())?; }
                        let _=reply.send(msg["success"]==true);
                    }
                    continue;
                }
                let e=&msg["event"];
                if e["source"]=="node" && let Some(node)=e["nodeId"].as_u64().and_then(|n|u16::try_from(n).ok()){
                    match e["event"].as_str(){
                        Some("sleep"|"dead")=>{
                            nodes.status(node,true);
                            while let Some(i)=pending.iter().position(|p|p.1==node){
                                let (id,node,reply)=pending.swap_remove(i);
                                if !reply.is_closed() { nodes.completed(node,id,None)?; }
                                let _=reply.send(true);
                            }
                        }
                        Some("wake up"|"alive")=>nodes.status(node,false),
                        _=>()
                    }
                }
                nodes.event(msg)?;
            },
            Some((call, reply,pair)) = rx.recv() => {
                if reply.is_closed() { continue }
                let (node,wait,mut request)=match nodes.prepare(call,seq+1){
                    None=>continue,
                    Some(Command::Noop)=>{let _=reply.send(pair.is_none_or(|p|p.get().is_none()));continue},
                    Some(Command::Set{node,wait,request})=>(node,wait,request),
                };
                if let Some(pair)=pair && !check_range(&pair,&request){continue;}
                pending.retain(|(_,_,reply)|!reply.is_closed());
                seq += 1;
                request["messageId"]=json!(seq.to_string());
                timeout(LIMIT,ws.send(Message::text(request.to_string()))).await.map_err(|_|OFFLINE)?.map_err(|_|OFFLINE)?;
                if wait {pending.push((seq,node,reply));}else{nodes.completed(node,seq,None)?;let _=reply.send(true);}
            }
        }
    }
}

// A light or climate service can span multiple controller acknowledgements. Serialize
// only calls to that entity. The weak map retains no idle task or mutex.
#[derive(Default)]
struct EntityQueues(
    parking_lot::Mutex<std::collections::HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>>,
);

impl EntityQueues {
    fn submit(
        &self,
        tx: Option<mpsc::Sender<Call>>,
        call: EntityCallParams,
    ) -> impl Future<Output = std::result::Result<(), ServiceError>> + Send + 'static + use<> {
        let queue = matches!(call.domain.as_str(), "climate" | "light").then(|| {
            let mut queues = self.0.lock();
            queues.retain(|_, q| q.strong_count() > 0);
            if let Some(q) = queues
                .get(&call.unique_id)
                .and_then(std::sync::Weak::upgrade)
            {
                return q;
            }
            let q = Arc::new(tokio::sync::Mutex::new(()));
            queues.insert(call.unique_id.clone(), Arc::downgrade(&q));
            q
        });
        async move {
            let _guard = match queue {
                Some(q) => Some(
                    timeout(LIMIT, q.lock_owned())
                        .await
                        .map_err(|_| ServiceError::Failed("Z-Wave entity busy".into()))?,
                ),
                None => None,
            };
            dispatch(tx, call).await
        }
    }
}

// HA awaits the mode before selecting the setpoint, then writes low before high.
// Keep every step on this connection and stop immediately on command failure.
async fn dispatch(
    tx: Option<mpsc::Sender<Call>>,
    mut call: EntityCallParams,
) -> std::result::Result<(), ServiceError> {
    // Color Switch is acknowledged before the power/brightness write.
    if call.domain == "light" && matches!(call.service.as_str(), "turn_on" | "turn_off") {
        let mut colors = call.clone();
        colors.service = if call.service == "turn_on" {
            "colors_on"
        } else {
            "colors_off"
        }
        .into();
        dispatch_one(tx.clone(), colors, None).await?;
    }
    if call.domain == "climate" && call.service == "set_temperature" {
        if let Some(mode) = call.data.remove("hvac_mode") {
            let mut change = call.clone();
            change.service = "set_hvac_mode".into();
            change.data = Map::from_iter([("hvac_mode".into(), mode)]);
            dispatch_one(tx.clone(), change, None).await?;
        }
        if call.data.contains_key("target_temp_high")
            && let Some(low) = call.data.remove("target_temp_low")
        {
            let mut first = call.clone();
            first.data = Map::from_iter([("target_temp_low".into(), low)]);
            let pair = RangeKey::default();
            dispatch_one(tx.clone(), first, Some(pair.clone())).await?;
            if pair.get().is_none() {
                return Ok(());
            }
            return dispatch_one(tx, call, Some(pair)).await;
        }
    }
    dispatch_one(tx, call, None).await
}

#[cfg(test)]
mod tests;
