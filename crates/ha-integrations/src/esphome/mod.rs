//! The `esphome` integration (`components/esphome`), as HA 2026.6.1 runs it on
//! `aioesphomeapi` 45.3.1: native TCP protocol (plaintext and
//! `Noise_NNpsk0_25519_ChaChaPoly_SHA256`), UI config flow (`user`,
//! `encryption_key`, `authenticate`; reauth, reconfigure and options), device and sub-device registration,
//! entity platforms (`sensor`, `text_sensor`, `binary_sensor`, `switch`,
//! `button`, `number`, `select`, `light`, `cover`, `fan`, `lock`, `event`,
//! `climate`, `media_player`), the node's own actions, its Home Assistant actions, events and
//! state subscriptions, its log, its Bluetooth proxy (advertisements),  keepalive pings, `GetTimeResponse`, and HA's reconnect
//! backoff.
//!
//! Not yet: connections through the Bluetooth proxy, Assist satellite / voice assistant, Z-Wave /
//! serial proxies, ESPHome dashboard key lookup, dynamic encryption key
//! provisioning, HA's stored listing (an offline node's actions and entities
//! at startup), repair issues, zeroconf/mDNS-triggered fast reconnect, and
//! the remaining entity platforms
//! (`camera`, `update`, `text`, `date`, `time`,
//! `datetime`, `valve`, `siren`, `water_heater`, `alarm_control_panel`).

mod actions;
pub mod client;
mod climate;
pub mod config_flow;
pub mod entity;
pub mod frame;
mod logs;
mod media_player;
pub mod noise;
pub mod proto;
mod proxy;
pub mod register;
mod requests;
#[cfg(test)]
mod tests;

use crate::components::Components;
use crate::config_entries::{ConfigEntries, EntryState, Status};
use client::{
    ApiError, Command, ConnectParams, Dial, EXPECTED_DISCONNECT_COOLDOWN, Incoming,
    KEEP_ALIVE_INTERVAL, KEEP_ALIVE_TIMEOUT, Session,
};
use entity::NodeEntities;
use frame::FrameError;
use ha_core::{CoreState, Hass, SetupGuard};
use proxy::Proxy;
use requests::Requests;
use serde_json::{Map, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

pub const DOMAIN: &str = "esphome";
pub const DEFAULT_PORT: u16 = 6053;

/// What a running `esphome` entry adds to `get_config`'s `components`.
pub const COMPONENTS: &[&str] = &[
    "esphome",
    "sensor",
    "binary_sensor",
    "switch",
    "button",
    "event",
    "light",
    "number",
    "select",
    "cover",
    "fan",
    "lock",
    "climate",
    "media_player",
];

/// Bounded outbound command queue per ESPHome device (`PERF.md` rule 5).
const COMMAND_QUEUE: usize = 64;

/// Settings parsed from an `esphome` config entry (`core.config_entries`).
#[derive(Debug, Clone)]
pub struct Config {
    pub entry_id: String,
    pub title: String,
    pub unique_id: Option<String>,
    pub pref_disable_new: bool,
    pub host: String,
    pub port: u16,
    pub password: String,
    pub noise_psk: String,
    pub device_name: Option<String>,
    pub bluetooth_mac: Option<String>,
    /// Whether the node may call Home Assistant's actions.
    pub allow_service_calls: bool,
    /// Whether the node's log goes to that of hars.
    pub subscribe_logs: bool,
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
            password: data
                .get("password")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            noise_psk: data
                .get("noise_psk")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            device_name: data
                .get("device_name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            bluetooth_mac: data
                .get("bluetooth_mac_address")
                .and_then(Value::as_str)
                .map(str::to_owned),
            // `DEFAULT_ALLOW_SERVICE_CALLS`: an entry from before the option
            // existed may. New ones are made with `false`.
            allow_service_calls: match entry
                .get("options")
                .and_then(|o| o.get("allow_service_calls"))
            {
                None => true,
                Some(v) => v == true,
            },
            subscribe_logs: entry
                .get("options")
                .and_then(|o| o.get("subscribe_logs"))
                .is_some_and(|v| v == true),
        })
    }
}

pub(crate) fn is_stopping(hass: &Hass) -> bool {
    hass.is_stopping()
        || matches!(
            hass.core_state(),
            CoreState::Stopping | CoreState::FinalWrite | CoreState::Stopped
        )
}

/// `ReconnectLogic` backoff: `round(min(1.8 ** tries, 60.0))` seconds.
pub fn reconnect_delay(tries: u32) -> Duration {
    let exp = tries.min(10) as i32;
    let secs = (1.8_f64.powi(exp)).min(60.0).round() as u64;
    Duration::from_secs(secs)
}

/// Run an `esphome` entry until the runtime stops or the task is aborted
/// (entry removal).
pub async fn run(
    components: Arc<Components>,
    entry: Map<String, Value>,
    entries: Option<Arc<ConfigEntries>>,
    dial: Dial,
    ready: SetupGuard,
    status: Status,
) {
    let hass = components.hass().clone();
    status.set(EntryState::SetupInProgress, None);
    let mut cfg = match Config::of(&entry) {
        Ok(c) => c,
        Err(why) => {
            tracing::error!("Invalid ESPHome entry: {why}");
            status.set(EntryState::SetupError, None);
            ready.done();
            return;
        }
    };

    let mut nodes = NodeEntities::new(
        components.clone(),
        cfg.entry_id.clone(),
        cfg.pref_disable_new,
    );
    let mut requests = Requests::new(
        hass.clone(),
        nodes.link().clone(),
        components.registry().cloned(),
        cfg.allow_service_calls,
    );

    // HA's `async_setup_entry` returns `True` right after starting `ReconnectLogic`,
    // marking the entry `Loaded` while the background task connects and reconnects
    // so an offline node never stalls server startup or automations.
    status.set(EntryState::Loaded, None);
    ready.done();
    let mut tries: u32 = 0;

    loop {
        let params = ConnectParams {
            host: &cfg.host,
            port: cfg.port,
            password: (!cfg.password.is_empty()).then_some(cfg.password.as_str()),
            noise_psk: (!cfg.noise_psk.is_empty()).then_some(cfg.noise_psk.as_str()),
            expected_name: None,
            expected_mac: None,
        };

        let mut session = match Session::connect(&dial, &params, true).await {
            Ok(s) => s,
            Err(err) => {
                tracing::info!(
                    "esphome {}: connection failed: {err}",
                    cfg.device_name.as_deref().unwrap_or(&cfg.host)
                );
                if err.is_auth_or_encryption_fatal() {
                    refused(&hass, &cfg, entries.as_deref(), &err).await;
                }
                tries = tries.saturating_add(1);
                let wait = reconnect_delay(tries);
                tokio::time::sleep_until(Instant::now() + wait).await;
                continue;
            }
        };

        if cfg.subscribe_logs {
            session.log_as(&cfg.title);
        }
        let (device_info, listing) = match session.device_info_and_list_entities(Some(&hass)).await
        {
            Ok(v) => v,
            Err(err) => {
                tracing::warn!("esphome {}: setup failed: {err}", cfg.host);
                // After hello, a transport loss ends the sleeping node's
                // availability. HA closes a timed-out listing gracefully.
                if nodes.link().is_available()
                    && !matches!(
                        err,
                        ApiError::ExpectedDisconnect
                            | ApiError::Timeout("device_info_and_list_entities")
                    )
                {
                    nodes.on_disconnect(is_stopping(&hass), false);
                }
                session.disconnect_gracefully().await;
                drop(session);
                if err.is_auth_or_encryption_fatal() {
                    refused(&hass, &cfg, entries.as_deref(), &err).await;
                }
                tries = tries.saturating_add(1);
                let wait = reconnect_delay(tries);
                tokio::time::sleep_until(Instant::now() + wait).await;
                continue;
            }
        };

        // Check MAC identity against config entry's unique_id (manager.py lines 559-625).
        let device_mac = ha_registry::format_mac(&device_info.mac_address);
        if let Some(uid) = cfg.unique_id.as_deref()
            && uid.contains(':')
            && ha_registry::format_mac(uid) != device_mac
        {
            unexpected(&cfg, uid, &device_info.name, &device_mac);
            session.disconnect_gracefully().await;
            drop(session);
            std::future::pending::<()>().await;
            return;
        }

        // Persist an updated device_name, and the MAC address if the entry
        // had something else or nothing for a unique_id, as HA's manager
        // does: from here on no other node is let in, or gets the entry's
        // permission to call actions.
        let claims = device_mac.contains(':')
            && !cfg.unique_id.as_deref().is_some_and(|id| id.contains(':'));
        if claims {
            cfg.unique_id = Some(device_mac);
        }
        let bluetooth = Some(device_info.bluetooth_mac_address.as_str())
            .filter(|mac| !mac.is_empty() && cfg.bluetooth_mac.as_deref() != Some(*mac));
        if claims
            || bluetooth.is_some()
            || cfg.device_name.as_deref() != Some(device_info.name.as_str())
        {
            if bluetooth.is_some() {
                cfg.bluetooth_mac = bluetooth.map(str::to_owned);
            }
            cfg.device_name = Some(device_info.name.clone());
            if let Some(store) = &entries {
                store.update(&cfg.entry_id, |e| {
                    let mut changed = false;
                    if let Some(data) = e.get_mut("data").and_then(Value::as_object_mut)
                        && data.get("device_name").and_then(Value::as_str)
                            != Some(device_info.name.as_str())
                    {
                        data.insert(
                            "device_name".into(),
                            Value::String(device_info.name.clone()),
                        );
                        changed = true;
                    }
                    if let Some(mac) = bluetooth
                        && let Some(data) = e.get_mut("data").and_then(Value::as_object_mut)
                    {
                        data.insert("bluetooth_mac_address".into(), mac.into());
                        changed = true;
                    }
                    if claims {
                        e.insert("unique_id".into(), cfg.unique_id.clone().into());
                        changed = true;
                    }
                    changed
                });
            }
        }

        tries = 0;
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<Command>(COMMAND_QUEUE);
        nodes.on_connect(
            &cfg.host,
            session.api_version,
            &device_info,
            listing,
            cmd_tx,
        );

        if let Err(err) = session.subscribe(!hass.is_shadow()).await {
            tracing::warn!("esphome {}: subscribing failed: {err}", cfg.host);
            nodes.on_disconnect(is_stopping(&hass), false);
            session.disconnect_gracefully().await;
            drop(session);
            tries = 1;
            tokio::time::sleep_until(Instant::now() + reconnect_delay(tries)).await;
            continue;
        }

        // A node sends what it hears to one client: not to a shadow.
        let bluetooth = (!hass.is_shadow()).then_some(&components.bluetooth);
        let proxy = bluetooth.and_then(|bluetooth| {
            let api = session.api_version;
            Proxy::new(
                bluetooth,
                entries.as_ref(),
                &cfg.entry_id,
                api,
                &device_info,
            )
        });

        // Steady-state event & keepalive loop (zero polling; sleeps until next
        // socket frame, command, or 20 s keepalive deadline).
        let disconnect_reason = run_session_loop(
            &hass,
            &mut session,
            &mut nodes,
            &mut requests,
            &mut cmd_rx,
            proxy,
        )
        .await;
        let expected = matches!(disconnect_reason, Err(ApiError::ExpectedDisconnect));

        requests.on_disconnect();
        nodes.on_disconnect(is_stopping(&hass), expected);
        if !expected && !matches!(disconnect_reason, Err(ApiError::Timeout(_))) {
            session.disconnect_gracefully().await;
        }
        drop(session);

        if is_stopping(&hass) {
            return;
        }
        if let Err(err) = &disconnect_reason
            && err.is_auth_or_encryption_fatal()
        {
            refused(&hass, &cfg, entries.as_deref(), err).await;
        }

        let wait = if expected {
            EXPECTED_DISCONNECT_COOLDOWN
        } else {
            Duration::ZERO
        };
        if !wait.is_zero() {
            tokio::time::sleep_until(Instant::now() + wait).await;
        }
    }
}

/// `on_connect_error`: the node wants another key or password. Ask the user
/// for it, unless another node answers at the address, and wait for the
/// entry to be reloaded or removed.
async fn refused(hass: &Hass, cfg: &Config, entries: Option<&ConfigEntries>, err: &ApiError) {
    let expected = cfg.unique_id.as_deref().filter(|id| id.contains(':'));
    if let ApiError::Frame(FrameError::InvalidEncryptionKey {
        server_name: Some(name),
        server_mac: Some(mac),
    }) = err
        && let (Some(expected), found) = (expected, ha_registry::format_mac(mac))
        && ha_registry::format_mac(expected) != found
    {
        unexpected(cfg, expected, name, &found);
    } else {
        tracing::error!(
            "esphome {}: {err}; it needs a new key or password",
            cfg.host
        );
        if let Some(entries) = entries
            && !hass.is_shadow()
        {
            entries.reauth.lock().request(cfg.entry_id.clone());
        }
    }
    std::future::pending().await
}

fn unexpected(cfg: &Config, expected: &str, name: &str, mac: &str) {
    tracing::error!(
        "Unexpected device found at {}; expected `{}` with mac address `{expected}`, \
         found `{name}` with mac address `{mac}`",
        cfg.host,
        cfg.device_name.as_deref().unwrap_or_default(),
    );
}

async fn run_session_loop(
    hass: &ha_core::Hass,
    session: &mut Session,
    nodes: &mut NodeEntities,
    requests: &mut Requests,
    cmd_rx: &mut mpsc::Receiver<Command>,
    mut proxy: Option<Proxy>,
) -> Result<(), ApiError> {
    if let Some(proxy) = &mut proxy {
        for cmd in proxy.settle(Instant::now()) {
            session.send_command(&cmd).await?;
        }
    }
    let mut ping_due = Instant::now() + KEEP_ALIVE_INTERVAL;
    let mut send_pending_ping = true;
    let mut pong_deadline: Option<Instant> = None;

    loop {
        let sweep = proxy.as_ref().and_then(|p| p.timer);
        let timers = [pong_deadline, sweep].into_iter().flatten();
        let next_timer = timers.fold(ping_due, Instant::min);
        let sleep = tokio::time::sleep_until(next_timer);
        tokio::pin!(sleep);

        enum LoopEvent {
            Packet(Result<u32, ApiError>),
            Cmd(Command),
            States(Result<Vec<Vec<u8>>, ApiError>),
            Bluetooth,
            Timer,
        }
        let bluetooth = async {
            match &mut proxy {
                Some(proxy) => proxy.changed().await,
                None => std::future::pending().await,
            }
        };

        let ev = tokio::select! {
            res = session.read_packet() => LoopEvent::Packet(res),
            Some(cmd) = cmd_rx.recv() => LoopEvent::Cmd(cmd),
            states = requests.next_states() => LoopEvent::States(states),
            () = bluetooth => LoopEvent::Bluetooth,
            () = &mut sleep => LoopEvent::Timer,
        };
        let sweep = sweep.is_some_and(|at| at <= Instant::now());
        let mut told = sweep || matches!(ev, LoopEvent::Bluetooth);

        match ev {
            LoopEvent::Packet(Ok(mid)) => {
                // Any valid message from the device resets keepalive timers,
                // matching `aioesphomeapi/connection.py` lines 1102-1110.
                pong_deadline = None;
                send_pending_ping = false;
                if let Some(proxy) = &mut proxy
                    && proxy.takes(mid, session.packet())?
                {
                    // Its mode may be another.
                    told |= mid == proto::msg::BLUETOOTH_SCANNER_STATE;
                } else {
                    match session.handle_packet(mid, hass).await? {
                        Some(Incoming::State(state)) => nodes.on_state(state),
                        Some(Incoming::Executed(answer)) => nodes.link().answered(answer),
                        // Not subscribed to, and answered neither: the node
                        // acts on the answers.
                        Some(Incoming::Action(_) | Incoming::StateRequest(_))
                            if hass.is_shadow() => {}
                        Some(Incoming::Action(request)) => {
                            requests.on_action(*request, nodes.device_id()).await;
                        }
                        Some(Incoming::StateRequest(request)) => {
                            if let Some(state) = requests.on_state_request(&request) {
                                session.send_state(&state).await?;
                            }
                        }
                        None => {}
                    }
                }
            }
            LoopEvent::Packet(Err(err)) => return Err(err),
            LoopEvent::Cmd(cmd) => {
                session.send_command(&cmd).await?;
            }
            LoopEvent::States(states) => {
                for state in &states? {
                    session.send_state(state).await?;
                }
            }
            LoopEvent::Timer => {
                let now = Instant::now();
                if pong_deadline.is_some_and(|d| now >= d) {
                    return Err(ApiError::Timeout("PingResponse"));
                }
                if now >= ping_due {
                    if send_pending_ping {
                        session.send_ping().await?;
                        if pong_deadline.is_none() {
                            pong_deadline = Some(now + KEEP_ALIVE_TIMEOUT);
                        }
                    }
                    send_pending_ping = true;
                    ping_due = now + KEEP_ALIVE_INTERVAL;
                }
            }
            LoopEvent::Bluetooth => {}
        }
        if told && let Some(proxy) = &mut proxy {
            for cmd in proxy.settle(Instant::now()) {
                session.send_command(&cmd).await?;
            }
        }
    }
}
