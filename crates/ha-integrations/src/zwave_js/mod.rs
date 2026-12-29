//! HA 2026.6.1 components/zwave_js and zwave-js-server-python 0.71.0.
//! Each connection owns its command queue, so a service call made while
//! disconnected cannot reach a replacement controller.
mod client;
use client::connect;
pub(crate) mod config_flow;
mod entities;
use crate::json_socket::{LIMIT, OFFLINE, Result, Socket, read};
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
pub const COMPONENTS: &[&str] = &[DOMAIN, "switch"];
type Call = (EntityCallParams, oneshot::Sender<bool>);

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
    let store = PluginEntityStore::builtin(
        DOMAIN,
        COMPONENTS,
        c.clone(),
        Arc::new(move |call| {
            let (reply, done) = oneshot::channel();
            let sent = sender
                .lock()
                .as_ref()
                .is_some_and(|tx| tx.try_send((call, reply)).is_ok());
            Box::pin(async move {
                if sent && matches!(timeout(LIMIT, done).await, Ok(Ok(true))) {
                    Ok(())
                } else {
                    Err(ServiceError::Failed("Z-Wave command failed".into()))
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
    let devices = Entry { id, store };
    tokio::spawn(async move {
        let Some(url) = entry.get("data").and_then(|d| d["url"].as_str()) else {
            status.set(EntryState::SetupError, None);
            return;
        };
        let mut delay = 5;
        loop {
            let setup = timeout(LIMIT, async {
                let (ws, home, snapshot) =
                    client::subscribe(url, entry.get("unique_id").and_then(Value::as_str)).await?;
                devices.store.deactivate_entry(&devices.id);
                devices.store.activate_entry(&devices.id);
                let mut nodes = entities::Nodes::new(home, &devices);
                for node in snapshot {
                    nodes.add(node)?;
                }
                Result::Ok((ws, nodes))
            })
            .await;
            if let Ok(Ok((mut ws, mut nodes))) = setup {
                let (tx, mut rx) = mpsc::channel(16);
                *active.lock() = Some(tx);
                status.set(EntryState::Loaded, None);
                drop(ready.take());
                delay = 5;
                let _ = listen(&mut ws, &mut nodes, &mut rx).await;
            }
            devices.store.mark_all_unavailable();
            active.lock().take();
            status.set(
                EntryState::SetupRetry,
                Some("Cannot connect to Z-Wave JS Server".into()),
            );
            drop(ready.take());
            hass.setup_retry_wait(Duration::from_secs(delay)).await;
            delay = (delay * 2).min(600);
        }
    })
}

async fn listen(
    ws: &mut Socket,
    nodes: &mut entities::Nodes<'_>,
    rx: &mut mpsc::Receiver<Call>,
) -> Result<()> {
    let mut seq = 0u64;
    loop {
        tokio::select! {
            msg = client::receive(ws) => nodes.event(msg?)?,
            Some((call, reply)) = rx.recv() => {
                if reply.is_closed() { continue }
                let Some(mut request) = nodes.command(call) else { continue };
                seq += 1;
                let id = seq.to_string();
                request["messageId"] = json!(id);
                let ok = timeout(LIMIT, async {
                    ws.send(Message::text(request.to_string())).await.map_err(|_| OFFLINE)?;
                    loop {
                        let msg = read(ws).await?;
                        if msg["messageId"] == id {
                            return Result::Ok(msg["success"]==true && matches!(msg["result"]["result"]["status"].as_u64(),Some(1|254|255)))
                        }
                        nodes.event(msg)?;
                    }
                }).await.map_err(|_| OFFLINE)??;
                let _ = reply.send(ok);
            }
        }
    }
}
