//! The `shelly` integration (`components/shelly` on `aioshelly==13.26.1`),
//! supporting Gen2, Gen3 and Gen4 Shelly devices over local HTTP (`/shelly`)
//! and WebSocket JSON-RPC push (`/rpc`) with optional SHA-256 Digest auth.
//!
//! Supported platforms: `switch`, `light` (relay-as-light, dimmer, CCT, RGB,
//! RGBW, RGBCCT), `cover` (position and slat tilt), `button` (restart),
//! `event` (momentary inputs + `shelly.click`), `binary_sensor` (switch inputs,
//! power protection flags, cloud, restart required, external power, smoke,
//! flood), and `sensor` (power, energy Wh->kWh, voltage, current, frequency,
//! temperature, humidity, illuminance, battery, Wi-Fi RSSI, uptime).
//!
//! Not yet: Gen1 CoIoT/HTTP devices, sleepy/battery outbound WebSocket server
//! (`/api/shelly/ws`), virtual/dynamic components, BLU TRV gateways, Shelly
//! scripts, `update`/`climate`/`media_player`/`valve`/`text`/`number`/`select`
//! platforms, zeroconf/BLE discovery and provisioning, reauth/reconfigure/options
//! flows.

pub mod config_flow;
mod entity;
mod models;
mod register;
pub mod rpc;
#[cfg(test)]
mod tests;

use crate::components::Components;
use crate::config_entries::{EntryState, Status};
use entity::{DeviceEntities, RpcCmdError, RpcCommand};
use ha_core::SetupGuard;
use rpc::{DEVICE_IO_TIMEOUT, Notification, RpcError, WS_HEARTBEAT, WsRpc};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

pub const DOMAIN: &str = "shelly";
pub const DEFAULT_PORT: u16 = 80;

/// What a running `shelly` entry adds to `get_config`'s `components`.
pub const COMPONENTS: &[&str] = &[
    DOMAIN,
    "switch",
    "light",
    "cover",
    "button",
    "event",
    "binary_sensor",
    "sensor",
];

/// `components/shelly/const.py::RPC_RECONNECT_INTERVAL`.
const RPC_RECONNECT_INTERVAL: Duration = Duration::from_secs(60);
/// `components/shelly/const.py::RPC_SENSORS_POLLING_INTERVAL`.
const RPC_SENSORS_POLLING_INTERVAL: Duration = Duration::from_secs(60);
/// `components/shelly/const.py::RPC_COVER_UPDATE_TIME_SEC`.
const RPC_COVER_UPDATE_INTERVAL: Duration = Duration::from_secs(1);

const COMMAND_QUEUE: usize = 32;

/// Settings parsed from a `shelly` config entry (`core.config_entries`).
#[derive(Debug, Clone)]
pub struct Config {
    pub entry_id: String,
    pub title: String,
    pub unique_id: Option<String>,
    pub pref_disable_new: bool,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub generation: u64,
}

impl Config {
    pub fn of(entry: &Map<String, Value>) -> Result<Self, String> {
        let data = entry
            .get("data")
            .and_then(Value::as_object)
            .ok_or_else(|| "missing data".to_owned())?;
        let host = data
            .get("host")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "missing host".to_owned())?
            .to_owned();
        let port = match data.get("port") {
            None | Some(Value::Null) => DEFAULT_PORT,
            Some(v) => v
                .as_u64()
                .and_then(|p| u16::try_from(p).ok())
                .ok_or_else(|| format!("invalid port {v}"))?,
        };
        let generation = data.get("gen").and_then(Value::as_u64).unwrap_or(1);
        Ok(Self {
            entry_id: entry
                .get("entry_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            title: entry
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(&host)
                .to_owned(),
            unique_id: entry
                .get("unique_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            pref_disable_new: entry
                .get("pref_disable_new_entities")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            host,
            port,
            username: data
                .get("username")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            password: data
                .get("password")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            generation,
        })
    }
}

/// Run one `shelly` config entry until shutdown or task abort (entry removal).
pub async fn run(
    components: Arc<Components>,
    entry: Map<String, Value>,
    ready: SetupGuard,
    status: Status,
) {
    let hass = components.hass().clone();
    status.set(EntryState::SetupInProgress, None);
    let cfg = match Config::of(&entry) {
        Ok(c) => c,
        Err(why) => {
            tracing::error!("Invalid Shelly entry: {why}");
            status.set(EntryState::SetupError, None);
            ready.done();
            return;
        }
    };

    if !(2..=4).contains(&cfg.generation) {
        tracing::warn!(
            "Shelly entry {} is generation {}; only Gen2/Gen3/Gen4 RPC devices are supported yet",
            cfg.title,
            cfg.generation
        );
        status.set(
            EntryState::SetupError,
            Some("Only Shelly Gen2/Gen3/Gen4 RPC devices are supported".into()),
        );
        ready.done();
        return;
    }

    let mut ready = Some(ready);
    let mut entities = DeviceEntities::new(
        components.clone(),
        cfg.entry_id.clone(),
        cfg.title.clone(),
        cfg.pref_disable_new,
    );
    let mut ever_loaded = false;
    let mut retry_delay = 5u64;

    loop {
        let username = cfg
            .username
            .as_deref()
            .or_else(|| cfg.password.as_deref().map(|_| "admin"));
        let connect = WsRpc::connect_and_init(
            &cfg.host,
            cfg.port,
            username,
            cfg.password.as_deref(),
            cfg.unique_id.as_deref(),
        )
        .await;

        let (mut client, mut snap) = match connect {
            Ok(pair) => pair,
            Err(RpcError::InvalidAuth) => {
                tracing::error!(
                    "shelly {}: authentication failed; stopping reconnect",
                    cfg.title
                );
                status.set(
                    EntryState::SetupError,
                    Some("Invalid authentication".into()),
                );
                drop(ready.take());
                std::future::pending::<()>().await;
                return;
            }
            Err(err) => {
                tracing::info!("shelly {}: connect failed: {err}", cfg.title);
                if ever_loaded {
                    entities.mark_unavailable();
                    tokio::time::sleep_until(Instant::now() + RPC_RECONNECT_INTERVAL).await;
                } else {
                    status.set(
                        EntryState::SetupRetry,
                        Some(format!(
                            "Device communication error occurred for {}",
                            cfg.title
                        )),
                    );
                    drop(ready.take());
                    hass.setup_retry_wait(Duration::from_secs(retry_delay))
                        .await;
                    retry_delay = (retry_delay * 2).min(600);
                }
                continue;
            }
        };

        if !models::is_firmware_supported(snap.generation(), snap.model(), snap.firmware_version())
        {
            tracing::error!(
                "shelly {}: unsupported firmware {}",
                cfg.title,
                snap.firmware_version()
            );
            client.close().await;
            status.set(
                EntryState::SetupRetry,
                Some(format!("{} is running an unsupported firmware", cfg.title)),
            );
            drop(ready.take());
            hass.setup_retry_wait(Duration::from_secs(retry_delay))
                .await;
            retry_delay = (retry_delay * 2).min(600);
            continue;
        }

        let (cmd_tx, mut cmd_rx) = mpsc::channel::<RpcCommand>(COMMAND_QUEUE);
        entities.link.set_connected(cmd_tx);
        entities.on_connect(&cfg.host, cfg.port, &snap);

        ever_loaded = true;
        retry_delay = 5;
        status.set(EntryState::Loaded, None);
        drop(ready.take());

        let auth_failed =
            run_session(&mut client, &mut snap.status, &mut entities, &mut cmd_rx).await;
        client.close().await;
        entities.mark_unavailable();

        // Drain any commands queued during disconnect.
        while let Ok(cmd) = cmd_rx.try_recv() {
            let _ = cmd.reply.send(Err(RpcCmdError::Communication));
        }

        if auth_failed {
            tracing::error!(
                "shelly {}: authentication rejected during session; stopping reconnect",
                cfg.title
            );
            status.set(
                EntryState::SetupError,
                Some("Invalid authentication".into()),
            );
            std::future::pending::<()>().await;
            return;
        }

        tokio::time::sleep_until(Instant::now() + RPC_RECONNECT_INTERVAL).await;
    }
}

/// Drive one live WebSocket session until disconnect or fatal auth failure.
/// Returns `true` if the device rejected authentication.
async fn run_session(
    client: &mut WsRpc,
    status: &mut Map<String, Value>,
    entities: &mut DeviceEntities,
    cmd_rx: &mut mpsc::Receiver<RpcCommand>,
) -> bool {
    let mut next_ping = Instant::now() + WS_HEARTBEAT;
    let poll_enabled = entities.has_polling_sensors();
    let mut next_poll = Instant::now() + RPC_SENSORS_POLLING_INTERVAL;
    let mut next_cover_tick = Instant::now() + RPC_COVER_UPDATE_INTERVAL;

    loop {
        let moving_covers = entities.moving_cover_ids();
        let has_moving_cover = !moving_covers.is_empty();

        tokio::select! {
            notif = client.next_notification() => {
                next_ping = Instant::now() + WS_HEARTBEAT;
                match notif {
                    Ok(Notification::FullStatus(full)) => {
                        *status = full;
                        entities.write_all(status, true);
                    }
                    Ok(Notification::Status(delta)) => {
                        rpc::merge_dicts(status, delta);
                        entities.write_all(status, true);
                    }
                    Ok(Notification::Event(events)) => {
                        entities.handle_events(&events);
                    }
                    Err(err) => {
                        tracing::debug!("shelly: session ended: {err}");
                        return false;
                    }
                }
            }
            Some(cmd) = cmd_rx.recv() => {
                next_ping = Instant::now() + WS_HEARTBEAT;
                match client.call(&cmd.method, cmd.params, DEVICE_IO_TIMEOUT).await {
                    Ok(_) => {
                        let _ = cmd.reply.send(Ok(()));
                    }
                    Err(RpcError::InvalidAuth) => {
                        let _ = cmd.reply.send(Err(RpcCmdError::Communication));
                        return true;
                    }
                    Err(RpcError::Call { .. }) => {
                        let _ = cmd.reply.send(Err(RpcCmdError::Rpc));
                    }
                    Err(_) => {
                        let _ = cmd.reply.send(Err(RpcCmdError::Communication));
                        return false;
                    }
                }
            }
            () = tokio::time::sleep_until(next_ping) => {
                if client.send_ping().await.is_err() {
                    return false;
                }
                next_ping = Instant::now() + WS_HEARTBEAT;
            }
            () = tokio::time::sleep_until(next_poll), if poll_enabled => {
                next_poll = Instant::now() + RPC_SENSORS_POLLING_INTERVAL;
                next_ping = Instant::now() + WS_HEARTBEAT;
                match client.call("Shelly.GetStatus", None, DEVICE_IO_TIMEOUT).await {
                    Ok(Value::Object(fresh)) => {
                        for (k, v) in fresh {
                            status.insert(k, v);
                        }
                        entities.write_all(status, true);
                    }
                    Ok(_) => {}
                    Err(RpcError::InvalidAuth) => return true,
                    Err(_) => return false,
                }
            }
            () = tokio::time::sleep_until(next_cover_tick), if has_moving_cover => {
                next_cover_tick = Instant::now() + RPC_COVER_UPDATE_INTERVAL;
                next_ping = Instant::now() + WS_HEARTBEAT;
                for cover_id in moving_covers {
                    match client
                        .call("Cover.GetStatus", Some(json!({"id": cover_id})), DEVICE_IO_TIMEOUT)
                        .await
                    {
                        Ok(Value::Object(cs)) => {
                            let key = format!("cover:{cover_id}");
                            if let Some(Value::Object(existing)) = status.get_mut(&key) {
                                rpc::merge_dicts(existing, cs);
                            }
                            entities.write_all(status, true);
                        }
                        Ok(_) => {}
                        Err(RpcError::InvalidAuth) => return true,
                        Err(_) => return false,
                    }
                }
            }
        }
    }
}
