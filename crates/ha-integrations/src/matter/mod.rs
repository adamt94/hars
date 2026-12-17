//! HA 2026.6.1 components/matter and matter-python-client 0.7.1.
//! One task owns the push stream and serializes service requests. Never
//! replay a command after losing its reply (particularly a lock command).
pub(crate) mod config_flow;
mod entities;
use crate::{
    components::Components,
    config_entries::{EntryState, Status},
    plugin::{entities::PluginEntityStore, protocol::EntityCallParams},
};
use futures_util::{SinkExt, StreamExt};
use ha_core::ServiceError;
use serde_json::{Map, Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{mpsc, oneshot},
    time::timeout,
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, http::Uri, protocol::WebSocketConfig},
};

pub const DOMAIN: &str = "matter";
pub const COMPONENTS: &[&str] = &[
    DOMAIN,
    "light",
    "switch",
    "sensor",
    "binary_sensor",
    "button",
    "climate",
    "cover",
    "fan",
    "lock",
    "select",
    "number",
    "vacuum",
];
const LIMIT: Duration = Duration::from_secs(15);
const OFFLINE: &str = "cannot_connect";
trait Transport: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Transport for T {}
type Socket = WebSocketStream<Box<dyn Transport>>;
type Result<T> = std::result::Result<T, &'static str>;
type Call = (EntityCallParams, oneshot::Sender<bool>);

async fn read(ws: &mut Socket) -> Result<Value> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(t))) => return serde_json::from_str(&t).map_err(|_| OFFLINE),
            Some(Ok(Message::Ping(_))) => ws.flush().await.map_err(|_| OFFLINE)?,
            Some(Ok(Message::Pong(_))) => (),
            _ => return Err(OFFLINE),
        }
    }
}
async fn connect(url: &str) -> Result<(Socket, u64)> {
    timeout(LIMIT, async {
        let uri = url.parse::<Uri>().map_err(|_| OFFLINE)?;
        let host = uri.host().ok_or(OFFLINE)?.trim_matches(['[', ']']);
        let port = uri.port_u16();
        let stream: Box<dyn Transport> = match uri.scheme_str() {
            Some("ws") => Box::new(
                ha_http::stream::connect_tcp(host, port.unwrap_or(80), LIMIT)
                    .await
                    .map_err(|_| OFFLINE)?,
            ),
            Some("wss") => Box::new(
                ha_http::stream::connect_tls(host, port.unwrap_or(443), LIMIT)
                    .await
                    .map_err(|_| OFFLINE)?,
            ),
            _ => return Err(OFFLINE),
        };
        let cfg = WebSocketConfig::default()
            .read_buffer_size(8192)
            .write_buffer_size(0)
            .max_message_size(Some(8 << 20))
            .max_frame_size(Some(8 << 20));
        let (mut ws, _) = tokio_tungstenite::client_async_with_config(url, stream, Some(cfg))
            .await
            .map_err(|_| OFFLINE)?;
        let info = read(&mut ws).await?;
        if info["schema_version"].as_u64().ok_or(OFFLINE)? < 11
            || info["min_supported_schema_version"]
                .as_u64()
                .ok_or(OFFLINE)?
                > 11
        {
            return Err("invalid_server_version");
        }
        Ok((ws, info["compressed_fabric_id"].as_u64().ok_or(OFFLINE)?))
    })
    .await
    .map_err(|_| OFFLINE)?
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
    let (tx, mut rx) = mpsc::channel::<Call>(16);
    let store = PluginEntityStore::matter(
        c.clone(),
        Arc::new(move |call| {
            let (reply, done) = oneshot::channel();
            let sent = tx.try_send((call, reply)).is_ok();
            Box::pin(async move {
                if sent && matches!(timeout(LIMIT, done).await, Ok(Ok(true))) {
                    Ok(())
                } else {
                    Err(ServiceError::Failed("Matter command failed".into()))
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
                let (mut ws, fabric) = connect(url).await?;
                ws.send(Message::text(
                    r#"{"message_id":"0","command":"start_listening"}"#,
                ))
                .await
                .map_err(|_| OFFLINE)?;
                let mut reply = read(&mut ws).await?;
                if reply["message_id"] != "0" {
                    return Err(OFFLINE);
                }
                let snapshot = reply["result"].as_array_mut().ok_or(OFFLINE)?;
                devices.store.deactivate_entry(&devices.id);
                devices.store.activate_entry(&devices.id);
                let mut nodes = entities::Nodes::new(fabric, &devices);
                for node in snapshot {
                    nodes.add(node.take())?;
                }
                Ok((ws, nodes))
            })
            .await;
            if let Ok(Ok((mut ws, mut nodes))) = setup {
                status.set(EntryState::Loaded, None);
                drop(ready.take());
                delay = 5;
                let _ = listen(&mut ws, &mut nodes, &mut rx).await;
            }
            devices.store.mark_all_unavailable();
            while rx.try_recv().is_ok() {}
            status.set(
                EntryState::SetupRetry,
                Some("Cannot connect to Matter Server".into()),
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
            msg = read(ws) => nodes.event(msg?)?,
            Some((call, reply)) = rx.recv() => {
                if reply.is_closed() { continue }
                let Some(mut request) = nodes.command(call) else { continue };
                seq += 1;
                let id = seq.to_string();
                request["message_id"] = json!(id);
                let ok = timeout(LIMIT, async {
                    ws.send(Message::text(request.to_string())).await.map_err(|_| OFFLINE)?;
                    loop {
                        let msg = read(ws).await?;
                        if msg["message_id"] == id {
                            return Result::Ok(msg.get("result").is_some() && msg.get("error_code").is_none())
                        }
                        nodes.event(msg)?;
                    }
                }).await.map_err(|_| OFFLINE)??;
                let _ = reply.send(ok);
            }
        }
    }
}

#[cfg(test)]
mod tests;
