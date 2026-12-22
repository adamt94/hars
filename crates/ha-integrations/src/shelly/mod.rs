//! The `shelly` integration (`components/shelly` on `aioshelly==13.26.1`),
//! supporting Gen2, Gen3 and Gen4 Shelly devices over local HTTP (`/shelly`)
//! and WebSocket JSON-RPC push (`/rpc`) with optional SHA-256 Digest auth.
//!
//! Supported platforms: `switch`, `light` (relay-as-light, dimmer, CCT, RGB,
//! RGBW, RGBCCT), `cover` (position and slat tilt), `button` (restart),
//! `event` (momentary inputs + `shelly.click`), `binary_sensor` (switch inputs,
//! power protection flags, cloud, restart required, external power, smoke,
//! flood), and `sensor` (power, energy Wh->kWh including `emdata`/`em1data`
//! and returned/consumed energy, voltage including 3-phase, current, frequency,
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
use rpc::{
    DEVICE_INIT_TIMEOUT, DEVICE_IO_TIMEOUT, DEVICE_POLL_TIMEOUT, InitSnapshot, Notification,
    ResponseAction, RpcError, WS_HEARTBEAT, WS_PONG_TIMEOUT, WsEvent, WsRpc,
};
use serde_json::{Map, Value, json};
use std::fmt;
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
/// `components/shelly/const.py::ENTRY_RELOAD_COOLDOWN`.
const ENTRY_RELOAD_COOLDOWN: Duration = Duration::from_secs(60);

const COMMAND_QUEUE: usize = 32;

/// Settings parsed from a `shelly` config entry (`core.config_entries`).
#[derive(Clone)]
pub struct Config {
    pub entry_id: String,
    pub title: String,
    pub unique_id: Option<String>,
    pub pref_disable_new: bool,
    pub pref_disable_polling: bool,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub generation: u64,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("entry_id", &self.entry_id)
            .field("title", &self.title)
            .field("unique_id", &self.unique_id)
            .field("pref_disable_new", &self.pref_disable_new)
            .field("pref_disable_polling", &self.pref_disable_polling)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .field("generation", &self.generation)
            .finish()
    }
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
            pref_disable_polling: entry
                .get("pref_disable_polling")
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

        let auth_failed = run_session(
            &cfg,
            &mut client,
            &mut snap.status,
            &mut entities,
            &mut cmd_rx,
        )
        .await;
        entities.mark_unavailable();
        client.close().await;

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

        // Mirror HA's `_async_disconnected` -> `async_request_refresh()`: try
        // reconnecting immediately once after an established session drops;
        // if that attempt fails, the `Err` branch above sleeps
        // `RPC_RECONNECT_INTERVAL` (60 s) before retrying.
    }
}

/// Apply one push notification immediately in receive order.
/// Push notifications update only push-backed entities (`!s.polling`) so
/// polling-coordinator health stays decoupled from push updates, matching HA.
fn apply_notification(
    status: &mut Map<String, Value>,
    entities: &mut DeviceEntities,
    reload_deadline: &mut Option<Instant>,
    changed_keys: &mut Vec<String>,
    notif: Notification,
) -> Result<(), RpcError> {
    match notif {
        Notification::FullStatus(full) => {
            rpc::validate_status_bounds(&full)?;
            *status = full;
            entities.write_push(status);
        }
        Notification::Status(delta) => {
            rpc::merge_dicts_tracked(status, delta, changed_keys)?;
            entities.write_changed_push(status, changed_keys);
        }
        Notification::Event(events) => {
            // Coalesce subsequent config events into the already-pending
            // reload window (HA `Debouncer(immediate=False)`).
            if entities.handle_events(&events) && reload_deadline.is_none() {
                *reload_deadline = Some(Instant::now() + ENTRY_RELOAD_COOLDOWN);
            }
        }
    }
    Ok(())
}

struct PendingPoll {
    id: u64,
    deadline: Instant,
    retried_auth: bool,
}

enum PollOutcome {
    Done,
    RetryAuth,
    AuthFailed,
    Disconnect,
}

/// Process a response frame belonging to an in-flight pipelined `Shelly.GetStatus` poll.
fn handle_poll_response(
    cfg: &Config,
    client: &mut WsRpc,
    status: &mut Map<String, Value>,
    entities: &mut DeviceEntities,
    poll: PendingPoll,
    frame: Map<String, Value>,
) -> PollOutcome {
    match client.decode_response(frame, "Shelly.GetStatus", !poll.retried_auth) {
        ResponseAction::Ok(Value::Object(fresh)) => {
            // Mirror `aioshelly.rpc_device.device.poll`: shallowly replace
            // returned top-level keys (`_status.update`) and refresh only
            // polling-coordinator entities.
            if rpc::replace_top_level(status, fresh).is_err() {
                return PollOutcome::Disconnect;
            }
            entities.write_polling(status, true);
            PollOutcome::Done
        }
        ResponseAction::Ok(_) => {
            tracing::debug!(
                "shelly {}: polling Shelly.GetStatus returned non-object",
                cfg.title
            );
            entities.write_polling(status, false);
            PollOutcome::Done
        }
        ResponseAction::RetryAuth => PollOutcome::RetryAuth,
        ResponseAction::Error(RpcError::InvalidAuth) => PollOutcome::AuthFailed,
        ResponseAction::Error(RpcError::Call { method, code }) => {
            tracing::debug!(
                "shelly {}: polling {method} failed with RPC error {code}",
                cfg.title
            );
            entities.write_polling(status, false);
            PollOutcome::Done
        }
        ResponseAction::Error(_) => PollOutcome::Disconnect,
    }
}

/// Drive one live WebSocket session until disconnect or fatal auth failure.
/// Returns `true` if the device rejected authentication.
async fn run_session(
    cfg: &Config,
    client: &mut WsRpc,
    status: &mut Map<String, Value>,
    entities: &mut DeviceEntities,
    cmd_rx: &mut mpsc::Receiver<RpcCommand>,
) -> bool {
    let mut next_ping = Instant::now() + WS_HEARTBEAT;
    let mut pong_deadline: Option<Instant> = None;
    let mut reload_deadline: Option<Instant> = None;
    let mut poll_enabled = !cfg.pref_disable_polling && entities.has_polling_sensors();
    let mut next_poll = Instant::now() + RPC_SENSORS_POLLING_INTERVAL;
    let mut pending_poll: Option<PendingPoll> = None;
    let mut next_cover_tick = Instant::now() + RPC_COVER_UPDATE_INTERVAL;
    let mut was_moving_cover = false;
    let mut changed_keys: Vec<String> = Vec::new();
    let mut deferred_poll_frame: Option<Map<String, Value>> = None;

    loop {
        // Apply any poll reply that arrived interleaved while awaiting a
        // foreground command, cover poll, or config reload.
        if let Some(frame) = deferred_poll_frame.take()
            && let Some(poll) = pending_poll.take()
        {
            match handle_poll_response(cfg, client, status, entities, poll, frame) {
                PollOutcome::Done => {}
                PollOutcome::RetryAuth => {
                    match client
                        .send_request("Shelly.GetStatus", None, DEVICE_IO_TIMEOUT, pong_deadline)
                        .await
                    {
                        Ok(id) => {
                            pending_poll = Some(PendingPoll {
                                id,
                                deadline: Instant::now() + DEVICE_POLL_TIMEOUT,
                                retried_auth: true,
                            });
                        }
                        Err(_) => return false,
                    }
                }
                PollOutcome::AuthFailed => return true,
                PollOutcome::Disconnect => return false,
            }
        }

        let moving_covers = entities.moving_cover_ids();
        let has_moving_cover = !moving_covers.is_empty();
        if has_moving_cover && !was_moving_cover {
            next_cover_tick = Instant::now() + RPC_COVER_UPDATE_INTERVAL;
        }
        was_moving_cover = has_moving_cover;

        let awaiting_pong = pong_deadline.is_some();
        let pong_at = pong_deadline.unwrap_or(next_ping);
        let has_reload = reload_deadline.is_some();
        let reload_at = reload_deadline.unwrap_or(next_ping);
        let has_pending_poll = pending_poll.is_some();
        let poll_timeout_at = pending_poll.as_ref().map_or(next_ping, |p| p.deadline);

        tokio::select! {
            ev = client.next_event() => {
                match ev {
                    Ok(WsEvent::Pong) => {
                        pong_deadline = None;
                        next_ping = Instant::now() + WS_HEARTBEAT;
                    }
                    Ok(WsEvent::Notification(notif)) => {
                        pong_deadline = None;
                        next_ping = Instant::now() + WS_HEARTBEAT;
                        if apply_notification(
                            status,
                            entities,
                            &mut reload_deadline,
                            &mut changed_keys,
                            notif,
                        )
                        .is_err()
                        {
                            tracing::warn!("shelly {}: status limit exceeded; reconnecting", cfg.title);
                            return false;
                        }
                    }
                    Ok(WsEvent::Response(frame)) => {
                        pong_deadline = None;
                        next_ping = Instant::now() + WS_HEARTBEAT;
                        if pending_poll
                            .as_ref()
                            .is_some_and(|p| frame.get("id").and_then(Value::as_u64) == Some(p.id))
                        {
                            deferred_poll_frame = Some(frame);
                        }
                    }
                    Err(err) => {
                        tracing::debug!("shelly {}: session ended: {err}", cfg.title);
                        return false;
                    }
                }
            }
            Some(cmd) = cmd_rx.recv() => {
                let pending_poll_id = pending_poll.as_ref().map(|p| p.id);
                let res = client
                    .call_with(
                        &cmd.method,
                        cmd.params,
                        DEVICE_IO_TIMEOUT,
                        &mut pong_deadline,
                        &mut next_ping,
                        |notif| {
                            apply_notification(
                                status,
                                entities,
                                &mut reload_deadline,
                                &mut changed_keys,
                                notif,
                            )
                        },
                        |frame| {
                            if pending_poll_id.is_some()
                                && frame.get("id").and_then(Value::as_u64) == pending_poll_id
                            {
                                deferred_poll_frame = Some(frame);
                            }
                            Ok(())
                        },
                    )
                    .await;
                match res {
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
            () = tokio::time::sleep_until(next_ping), if !awaiting_pong => {
                if client.send_ping().await.is_err() {
                    tracing::debug!("shelly {}: keepalive ping failed", cfg.title);
                    return false;
                }
                pong_deadline = Some(Instant::now() + WS_PONG_TIMEOUT);
            }
            () = tokio::time::sleep_until(pong_at), if awaiting_pong => {
                tracing::debug!("shelly {}: keepalive pong timed out", cfg.title);
                return false;
            }
            () = tokio::time::sleep_until(next_poll), if poll_enabled && !has_pending_poll => {
                next_poll = Instant::now() + RPC_SENSORS_POLLING_INTERVAL;
                // Send the diagnostic poll without blocking the event loop so
                // device controls (`cmd_rx`) execute immediately even if the
                // poll reply is slow or never arrives.
                match client
                    .send_request("Shelly.GetStatus", None, DEVICE_IO_TIMEOUT, pong_deadline)
                    .await
                {
                    Ok(id) => {
                        pending_poll = Some(PendingPoll {
                            id,
                            deadline: Instant::now() + DEVICE_POLL_TIMEOUT,
                            retried_auth: false,
                        });
                    }
                    Err(_) => return false,
                }
            }
            () = tokio::time::sleep_until(poll_timeout_at), if has_pending_poll => {
                // Isolate a slow poll reply timeout to polling-backed sensors
                // (distinct from a heartbeat/transport failure) while keeping
                // the push session alive, matching HA's polling coordinator.
                pending_poll = None;
                tracing::debug!("shelly {}: polling Shelly.GetStatus timed out", cfg.title);
                entities.write_polling(status, false);
            }
            () = tokio::time::sleep_until(next_cover_tick), if has_moving_cover => {
                next_cover_tick = Instant::now() + RPC_COVER_UPDATE_INTERVAL;
                let pending_poll_id = pending_poll.as_ref().map(|p| p.id);
                for cover_id in moving_covers {
                    let res = client
                        .call_with(
                            "Cover.GetStatus",
                            Some(json!({"id": cover_id})),
                            DEVICE_IO_TIMEOUT,
                            &mut pong_deadline,
                            &mut next_ping,
                            |notif| {
                                apply_notification(
                                    status,
                                    entities,
                                    &mut reload_deadline,
                                    &mut changed_keys,
                                    notif,
                                )
                            },
                            |frame| {
                                if pending_poll_id.is_some()
                                    && frame.get("id").and_then(Value::as_u64) == pending_poll_id
                                {
                                    deferred_poll_frame = Some(frame);
                                }
                                Ok(())
                            },
                        )
                        .await;
                    match res {
                        Ok(Value::Object(cs)) => {
                            let key = format!("cover:{cover_id}");
                            if rpc::merge_component(status, &key, cs).is_err() {
                                return false;
                            }
                            entities.write_changed_push(status, std::slice::from_ref(&key));
                        }
                        Ok(_) | Err(RpcError::Call { .. }) => {}
                        Err(RpcError::InvalidAuth) => return true,
                        Err(_) => return false,
                    }
                }
            }
            () = tokio::time::sleep_until(reload_at), if has_reload => {
                reload_deadline = None;
                pending_poll = None;
                deferred_poll_frame = None;
                tracing::info!("shelly {}: reloading device configuration after config_changed", cfg.title);
                match reload_snapshot(
                    client,
                    status,
                    entities,
                    &mut reload_deadline,
                    &mut pong_deadline,
                    &mut next_ping,
                    &mut changed_keys,
                )
                .await
                {
                    Ok(snap) => {
                        *status = snap.status.clone();
                        entities.on_connect(&cfg.host, cfg.port, &snap);
                        poll_enabled = !cfg.pref_disable_polling && entities.has_polling_sensors();
                        next_poll = Instant::now() + RPC_SENSORS_POLLING_INTERVAL;
                    }
                    Err(RpcError::InvalidAuth) => return true,
                    Err(_) => return false,
                }
            }
        }
    }
}

async fn reload_snapshot(
    client: &mut WsRpc,
    status: &mut Map<String, Value>,
    entities: &mut DeviceEntities,
    reload_deadline: &mut Option<Instant>,
    pong_deadline: &mut Option<Instant>,
    next_ping: &mut Instant,
    changed_keys: &mut Vec<String>,
) -> Result<InitSnapshot, RpcError> {
    let Value::Object(info) = client
        .call_with(
            "Shelly.GetDeviceInfo",
            None,
            DEVICE_INIT_TIMEOUT,
            pong_deadline,
            next_ping,
            |notif| apply_notification(status, entities, reload_deadline, changed_keys, notif),
            |_| Ok(()),
        )
        .await?
    else {
        return Err(RpcError::Connect(
            "GetDeviceInfo did not return object".into(),
        ));
    };
    let Value::Object(config) = client
        .call_with(
            "Shelly.GetConfig",
            None,
            DEVICE_INIT_TIMEOUT,
            pong_deadline,
            next_ping,
            |notif| apply_notification(status, entities, reload_deadline, changed_keys, notif),
            |_| Ok(()),
        )
        .await?
    else {
        return Err(RpcError::Connect("GetConfig did not return object".into()));
    };
    let Value::Object(fresh_status) = client
        .call_with(
            "Shelly.GetStatus",
            None,
            DEVICE_INIT_TIMEOUT,
            pong_deadline,
            next_ping,
            |notif| apply_notification(status, entities, reload_deadline, changed_keys, notif),
            |_| Ok(()),
        )
        .await?
    else {
        return Err(RpcError::Connect("GetStatus did not return object".into()));
    };
    rpc::validate_status_bounds(&fresh_status)?;
    Ok(InitSnapshot {
        info,
        config,
        status: fresh_status,
    })
}
