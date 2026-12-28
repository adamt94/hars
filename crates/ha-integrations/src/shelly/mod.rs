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
//! Online single-relay Gen1 switches use HTTP and CoIoT (entity/gen1.rs).
//! Not yet: other Gen1 devices, sleepy/battery outbound WebSocket server
//! (`/api/shelly/ws`), virtual/dynamic components, BLU TRV gateways, Shelly
//! scripts, `update`/`climate`/`media_player`/`valve`/`text`/`number`/`select`
//! platforms, zeroconf/BLE discovery and provisioning, reauth/reconfigure/options
//! flows.

pub mod block;
pub(crate) mod coap;
pub mod coiot;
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
    pub sleep_period: u64,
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
            .field("sleep_period", &self.sleep_period)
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
        let sleep_period = data
            .get("sleep_period")
            .and_then(Value::as_u64)
            .unwrap_or(0);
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
                .filter(|s| generation == 1 || !s.is_empty())
                .map(str::to_owned),
            password: data
                .get("password")
                .and_then(Value::as_str)
                .filter(|s| generation == 1 || !s.is_empty())
                .map(str::to_owned),
            generation,
            sleep_period,
        })
    }
}

/// Whether hars supports running this `shelly` config entry.
/// Online Gen2–4 RPC devices and Gen1 single-relay models.
/// The relay appliance mode is only available from the live device.
pub fn entry_supported(entry: &Map<String, Value>) -> bool {
    let data = entry.get("data");
    let generation = data
        .and_then(|d| d.get("gen"))
        .and_then(Value::as_u64)
        .unwrap_or(1);
    let sleep_period = data
        .and_then(|d| d.get("sleep_period"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if generation == 1 {
        return Config::of(entry).is_ok_and(|cfg| entity::gen1::supported(&cfg, entry));
    }
    (2..=4).contains(&generation) && sleep_period == 0
}

/// Validate live device capabilities before registering entities on startup,
/// reconnect, or live `config_changed` reload so all three paths enforce the
/// exact same rules.
enum LiveSnapshotError {
    UnsupportedDevice(&'static str),
    UnsupportedFirmware,
}

fn validate_live_snapshot(snap: &InitSnapshot) -> Result<(), LiveSnapshotError> {
    if !(2..=4).contains(&snap.generation()) {
        return Err(LiveSnapshotError::UnsupportedDevice(
            "Only Shelly Gen2/Gen3/Gen4 RPC devices are supported",
        ));
    }
    if snap.sleep_period() > 0 {
        return Err(LiveSnapshotError::UnsupportedDevice(
            "Sleeping Shelly devices are not supported yet",
        ));
    }
    if snap.model().is_empty()
        || !models::is_firmware_supported(snap.generation(), snap.model(), snap.firmware_version())
    {
        return Err(LiveSnapshotError::UnsupportedFirmware);
    }
    Ok(())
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

    if entity::gen1::supported(&cfg, &entry) {
        return entity::gen1::run(components, cfg, ready, status).await;
    }
    if !(2..=4).contains(&cfg.generation) {
        tracing::warn!(
            "Shelly entry {} is generation {}; unsupported model or generation",
            cfg.title,
            cfg.generation
        );
        status.set(
            EntryState::SetupError,
            Some("Unsupported Shelly model or generation".into()),
        );
        ready.done();
        return;
    }

    if cfg.sleep_period > 0 {
        tracing::warn!(
            "Shelly entry {} is a sleeping device (sleep_period={}); outbound WebSocket sleeping devices are not supported yet",
            cfg.title,
            cfg.sleep_period
        );
        status.set(
            EntryState::SetupError,
            Some("Sleeping Shelly devices are not supported yet".into()),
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

        let (mut client, snap) = match connect {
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

        match validate_live_snapshot(&snap) {
            Ok(()) => {}
            Err(LiveSnapshotError::UnsupportedDevice(reason)) => {
                tracing::warn!("shelly {}: {reason}", cfg.title);
                client.close().await;
                drop(snap);
                if ever_loaded {
                    entities.mark_unavailable();
                }
                status.set(EntryState::SetupError, Some(reason.into()));
                drop(ready.take());
                std::future::pending::<()>().await;
                return;
            }
            Err(LiveSnapshotError::UnsupportedFirmware) => {
                tracing::error!(
                    "shelly {}: unsupported firmware {}",
                    cfg.title,
                    snap.firmware_version()
                );
                client.close().await;
                drop(snap);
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
        }

        // Use the config entry's `unique_id` as the stable MAC identity
        // (matching HA 2026.6.1 `ShellyCoordinatorBase.mac`) so case-only MAC
        // spelling differences in RPC replies never split entity unique_ids.
        let session_mac = cfg
            .unique_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| snap.mac())
            .to_owned();

        let (cmd_tx, mut cmd_rx) = mpsc::channel::<RpcCommand>(COMMAND_QUEUE);
        entities.link.set_connected(cmd_tx);
        entities.on_connect(&cfg.host, cfg.port, &session_mac, &snap, &[]);

        // Move the live status map out and drop startup `GetDeviceInfo` and
        // `GetConfig` maps immediately so idle sessions retain minimal RAM.
        let mut session_status = snap.status;
        drop(snap.info);
        drop(snap.config);

        ever_loaded = true;
        retry_delay = 5;
        status.set(EntryState::Loaded, None);
        drop(ready.take());

        let auth_failed = run_session(
            &cfg,
            &session_mac,
            &mut client,
            &mut session_status,
            &mut entities,
            &mut cmd_rx,
        )
        .await;
        entities.mark_unavailable();
        client.close().await;
        drop(session_status);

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
            if !entities.link.is_available() {
                entities.restore_push_healthy(status);
            } else {
                entities.write_changed_push(status, changed_keys);
            }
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum CoverMotion {
    Opening,
    Closing,
}

impl CoverMotion {
    fn from_state(state: &str) -> Option<Self> {
        match state {
            "opening" => Some(Self::Opening),
            "closing" => Some(Self::Closing),
            _ => None,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Opening => "opening",
            Self::Closing => "closing",
        }
    }
}

fn cover_motion_in_status(status: &Map<String, Value>, key: &str) -> Option<CoverMotion> {
    status
        .get(key)
        .and_then(|c| c.get("state"))
        .and_then(Value::as_str)
        .and_then(CoverMotion::from_state)
}

fn fill_moving_covers(
    entities: &DeviceEntities,
    status: &Map<String, Value>,
    out: &mut Vec<(u32, CoverMotion)>,
) {
    out.clear();
    entities.for_each_moving_cover(|cid| {
        let key = smol_str::format_smolstr!("cover:{cid}");
        if let Some(m) = cover_motion_in_status(status, key.as_str()) {
            out.push((cid, m));
        }
    });
}

const MAX_STALE_OVERLAY_FIELDS: usize = 128;
const MAX_STALE_OVERLAY_BYTES: usize = 16 * 1024;

/// Cover telemetry/fault fields protected against delayed `Cover.GetStatus`
/// replies via a zero-allocation `u16` bitmask on `PendingCoverPoll`.
const COVER_TELEMETRY_FIELDS: &[&str] = &[
    "apower",
    "voltage",
    "current",
    "pf",
    "freq",
    "aenergy",
    "temperature",
    "errors",
];

fn smol_str_heap_bytes(s: &smol_str::SmolStr) -> usize {
    // `SmolStr` stores up to 23 UTF-8 bytes inline; longer strings allocate an
    // `Arc<str>` (`ArcInner<str>` = 2 * usize refcounts + bytes, rounded up to
    // `usize` alignment).
    if s.len() <= 23 {
        0
    } else {
        let align = std::mem::size_of::<usize>();
        let header = 2 * align;
        header.saturating_add(s.len()).next_multiple_of(align)
    }
}

struct StaleComponent {
    key: smol_str::SmolStr,
    /// `None` marks the whole top-level value stale (non-object scalar);
    /// `Some(fields)` tracks individual pushed object field names while sharing
    /// `key` once across all fields for this component.
    fields: Option<Vec<smol_str::SmolStr>>,
}

/// Bounded record of component fields updated by live `NotifyStatus` /
/// `NotifyFullStatus` pushes while an older `Shelly.GetStatus` (diagnostic poll
/// or reload snapshot) was in flight. Shares each component key across all its
/// fields and bounds total retained bytes to `MAX_STALE_OVERLAY_BYTES`.
#[derive(Default)]
struct StaleOverlay {
    full_snapshot: bool,
    overflowed: bool,
    components: Vec<StaleComponent>,
    field_count: usize,
}

impl StaleOverlay {
    fn mark_full_snapshot(&mut self) {
        self.full_snapshot = true;
        self.overflowed = false;
        self.components = Vec::new();
        self.field_count = 0;
    }

    fn mark_overflowed(&mut self) {
        self.overflowed = true;
        self.components = Vec::new();
        self.field_count = 0;
    }

    fn is_empty(&self) -> bool {
        !self.full_snapshot && !self.overflowed && self.components.is_empty()
    }

    /// Exact allocated byte footprint across outer and inner `Vec` capacities
    /// plus heap-backed `SmolStr` (`Arc<str>` header + bytes + alignment).
    fn allocated_bytes(&self) -> usize {
        let mut total = self
            .components
            .capacity()
            .saturating_mul(std::mem::size_of::<StaleComponent>());
        for c in &self.components {
            total = total.saturating_add(smol_str_heap_bytes(&c.key));
            if let Some(fs) = &c.fields {
                total = total.saturating_add(
                    fs.capacity()
                        .saturating_mul(std::mem::size_of::<smol_str::SmolStr>()),
                );
                for f in fs {
                    total = total.saturating_add(smol_str_heap_bytes(f));
                }
            }
        }
        total
    }

    fn check_bounds(&mut self) -> bool {
        if self.field_count > MAX_STALE_OVERLAY_FIELDS
            || self.allocated_bytes() > MAX_STALE_OVERLAY_BYTES
        {
            self.mark_overflowed();
            return false;
        }
        true
    }

    fn record_status_delta(&mut self, map: &Map<String, Value>) {
        if self.full_snapshot || self.overflowed {
            return;
        }
        for (k, v) in map {
            let idx = match self
                .components
                .iter()
                .position(|c| c.key.as_str() == k.as_str())
            {
                Some(i) => i,
                None => {
                    if k.len() > MAX_STALE_OVERLAY_BYTES {
                        self.mark_overflowed();
                        return;
                    }
                    self.components.push(StaleComponent {
                        key: smol_str::SmolStr::new(k),
                        fields: Some(Vec::new()),
                    });
                    if !self.check_bounds() {
                        return;
                    }
                    self.components.len() - 1
                }
            };
            match v.as_object() {
                Some(obj) => {
                    for fk in obj.keys() {
                        let already_present = match &self.components[idx].fields {
                            None => true,
                            Some(fs) => fs.iter().any(|f| f.as_str() == fk.as_str()),
                        };
                        if already_present {
                            continue;
                        }
                        if fk.len() > MAX_STALE_OVERLAY_BYTES
                            || self.field_count >= MAX_STALE_OVERLAY_FIELDS
                        {
                            self.mark_overflowed();
                            return;
                        }
                        self.field_count += 1;
                        if let Some(fs) = self.components[idx].fields.as_mut() {
                            fs.push(smol_str::SmolStr::new(fk));
                        }
                        if !self.check_bounds() {
                            return;
                        }
                    }
                }
                None => {
                    if self.components[idx].fields.is_some() {
                        if self.field_count >= MAX_STALE_OVERLAY_FIELDS {
                            self.mark_overflowed();
                            return;
                        }
                        self.field_count += 1;
                        self.components[idx].fields = None;
                        if !self.check_bounds() {
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Preserve recorded pushed state from `live_status` inside `fresh`.
    /// - When `full_snapshot` is true (newer `NotifyFullStatus`), older reply
    ///   keys are discarded: reload replaces `fresh` wholesale with `live_status`,
    ///   while diagnostic poll clears `fresh` so `live_status` stays untouched.
    /// - When `overflowed` is true, reload overlays all live keys onto `fresh`
    ///   and diagnostic poll clears `fresh`.
    /// - Otherwise, tracked fields are overlaid into `fresh` at field
    ///   granularity (and on reload, if a partial reply omitted a component
    ///   that received pushed fields, the component is rebuilt from those
    ///   tracked pushed fields).
    fn overlay_onto(
        &self,
        live_status: &Map<String, Value>,
        fresh: &mut Map<String, Value>,
        is_reload: bool,
        mut rebuilt_partial: Option<&mut Vec<smol_str::SmolStr>>,
    ) {
        if self.full_snapshot {
            fresh.clear();
            if is_reload {
                for (k, v) in live_status {
                    fresh.insert(k.clone(), v.clone());
                }
            }
            return;
        }
        if self.overflowed {
            if is_reload {
                for (k, v) in live_status {
                    if !fresh.contains_key(k)
                        && v.as_object().is_some_and(|o| !o.contains_key("errors"))
                        && let Some(partial) = rebuilt_partial.as_mut()
                    {
                        partial.push(smol_str::SmolStr::new(k));
                    }
                    fresh.insert(k.clone(), v.clone());
                }
            } else {
                fresh.clear();
            }
            return;
        }
        for comp in &self.components {
            match &comp.fields {
                None => {
                    if is_reload {
                        match live_status.get(comp.key.as_str()) {
                            Some(cur) => {
                                if !fresh.contains_key(comp.key.as_str())
                                    && cur.as_object().is_some_and(|o| !o.contains_key("errors"))
                                    && let Some(partial) = rebuilt_partial.as_mut()
                                {
                                    partial.push(comp.key.clone());
                                }
                                fresh.insert(comp.key.to_string(), cur.clone());
                            }
                            None => {
                                fresh.remove(comp.key.as_str());
                            }
                        }
                    } else {
                        fresh.remove(comp.key.as_str());
                    }
                }
                Some(fields) => {
                    if let Some(Value::Object(fresh_obj)) = fresh.get_mut(comp.key.as_str()) {
                        for fk in fields {
                            match live_status
                                .get(comp.key.as_str())
                                .and_then(|v| v.get(fk.as_str()))
                            {
                                Some(cur_val) => {
                                    fresh_obj.insert(fk.to_string(), cur_val.clone());
                                }
                                None => {
                                    fresh_obj.remove(fk.as_str());
                                }
                            }
                        }
                    } else if is_reload {
                        let mut rebuilt = Map::new();
                        if let Some(live_obj) = live_status
                            .get(comp.key.as_str())
                            .and_then(Value::as_object)
                        {
                            for fk in fields {
                                if let Some(cur_val) = live_obj.get(fk.as_str()) {
                                    rebuilt.insert(fk.to_string(), cur_val.clone());
                                }
                            }
                        }
                        if !rebuilt.is_empty() {
                            if !rebuilt.contains_key("errors")
                                && let Some(partial) = rebuilt_partial.as_mut()
                            {
                                partial.push(comp.key.clone());
                            }
                            fresh.insert(comp.key.to_string(), Value::Object(rebuilt));
                        }
                    }
                }
            }
        }
    }
}

struct PendingPoll {
    id: u64,
    deadline: Instant,
    retried_auth: bool,
    /// Covers that received a newer push, `Cover.GetStatus`, or `Cover.*`
    /// command while this `Shelly.GetStatus` poll was in flight. Their keys
    /// are stripped from the diagnostic reply so a delayed snapshot cannot roll
    /// back newer cover state or restart polling.
    stale_covers_mask: u64,
    stale_covers_all: bool,
    /// Component fields updated by live pushes while this diagnostic poll was
    /// in flight (including cover faults/telemetry), preserved at field
    /// granularity so non-overlapping polled readings still update.
    overlay: StaleOverlay,
}

impl PendingPoll {
    fn new(id: u64, deadline: Instant, retried_auth: bool) -> Self {
        Self {
            id,
            deadline,
            retried_auth,
            stale_covers_mask: 0,
            stale_covers_all: false,
            overlay: StaleOverlay::default(),
        }
    }

    fn mark_cover_stale(&mut self, cover_id: u32) {
        if cover_id < 64 {
            self.stale_covers_mask |= 1u64 << cover_id;
        } else {
            self.stale_covers_all = true;
        }
    }

    fn mark_all_covers_stale(&mut self) {
        self.stale_covers_all = true;
    }

    fn mark_all_stale(&mut self) {
        self.stale_covers_all = true;
        self.overlay.mark_full_snapshot();
    }

    fn is_cover_stale(&self, cover_id: u32) -> bool {
        self.stale_covers_all
            || (cover_id < 64 && (self.stale_covers_mask & (1u64 << cover_id)) != 0)
    }
}

struct PendingCoverPoll {
    id: u64,
    cover_id: u32,
    key: smol_str::SmolStr,
    expected_state: CoverMotion,
    deadline: Instant,
    retried_auth: bool,
    /// Set when a newer push updates `pos_control` while this `Cover.GetStatus`
    /// is in flight so a delayed reply cannot restore a revoked `SET_POSITION`
    /// capability.
    pos_control_stale: bool,
    /// Set when a newer push updates `current_pos` / `slat_pos` while this
    /// `Cover.GetStatus` is in flight so a delayed in-progress reply with the
    /// same motion cannot roll back the pushed position (while terminal state
    /// transitions like `"open"` / `"closed"` still apply their final position).
    current_pos_stale: bool,
    slat_pos_stale: bool,
    /// Bitmask over `COVER_TELEMETRY_FIELDS` for metering/fault fields updated
    /// by a newer push while this `Cover.GetStatus` is in flight.
    stale_telemetry_mask: u16,
}

struct CoverAuthRetry {
    origin_id: u64,
    cover_id: u32,
    key: smol_str::SmolStr,
    expected_state: CoverMotion,
    deadline: Instant,
}

struct PendingCommand {
    id: u64,
    entity_id: ha_core::EntityId,
    method: String,
    params: Option<Value>,
    required_feature: u32,
    deadline: Instant,
    retried_auth: bool,
    reply: Option<tokio::sync::oneshot::Sender<Result<(), RpcCmdError>>>,
}

impl Drop for PendingCommand {
    fn drop(&mut self) {
        if let Some(tx) = self.reply.take() {
            let _ = tx.send(Err(RpcCmdError::Communication));
        }
    }
}

struct CommandAuthRetry {
    entity_id: ha_core::EntityId,
    method: String,
    params: Option<Value>,
    required_feature: u32,
    deadline: Instant,
    reply: Option<tokio::sync::oneshot::Sender<Result<(), RpcCmdError>>>,
}

impl Drop for CommandAuthRetry {
    fn drop(&mut self) {
        if let Some(tx) = self.reply.take() {
            let _ = tx.send(Err(RpcCmdError::Communication));
        }
    }
}

#[derive(Default)]
struct PendingPolls {
    diagnostic: Option<PendingPoll>,
    /// Original deadline carried across a `401` digest challenge retry so a
    /// challenge never resets the 45-second diagnostic poll budget.
    diagnostic_retry_deadline: Option<Instant>,
    covers: Vec<PendingCoverPoll>,
    cover_retries: Vec<CoverAuthRetry>,
    commands: Vec<PendingCommand>,
    command_retries: Vec<CommandAuthRetry>,
}

/// Compact bitmask covering cover IDs `0..64` with an overflow flag for `>= 64`.
#[derive(Default, Clone, Copy)]
struct CoverFieldMask {
    bits: u64,
    all: bool,
}

impl CoverFieldMask {
    const ALL: Self = Self { bits: 0, all: true };

    fn set(&mut self, cid_opt: Option<u32>) {
        match cid_opt {
            Some(cid) => self.bits |= 1u64 << cid,
            None => self.all = true,
        }
    }

    fn matches(self, cid: u32) -> bool {
        self.all || (cid < 64 && (self.bits & (1u64 << cid)) != 0)
    }

    fn is_any(self) -> bool {
        self.all || self.bits != 0
    }
}

impl PendingPolls {
    fn earliest_deadline(&self) -> Option<Instant> {
        let mut min = self.diagnostic.as_ref().map(|p| p.deadline);
        if let Some(d) = self.diagnostic_retry_deadline {
            min = Some(min.map_or(d, |m| m.min(d)));
        }
        for cp in &self.covers {
            min = Some(min.map_or(cp.deadline, |m| m.min(cp.deadline)));
        }
        for cr in &self.cover_retries {
            min = Some(min.map_or(cr.deadline, |m| m.min(cr.deadline)));
        }
        for cmd in &self.commands {
            min = Some(min.map_or(cmd.deadline, |m| m.min(cmd.deadline)));
        }
        for cr in &self.command_retries {
            min = Some(min.map_or(cr.deadline, |m| m.min(cr.deadline)));
        }
        min
    }

    fn clear(&mut self) {
        self.diagnostic = None;
        self.diagnostic_retry_deadline = None;
        self.covers.clear();
        self.cover_retries.clear();
        self.commands.clear();
        self.command_retries.clear();
    }

    fn has_diagnostic(&self) -> bool {
        self.diagnostic.is_some() || self.diagnostic_retry_deadline.is_some()
    }

    fn has_commands(&self) -> bool {
        !self.commands.is_empty() || !self.command_retries.is_empty()
    }

    fn command_count(&self) -> usize {
        self.commands.len() + self.command_retries.len()
    }

    fn has_cover(&self, cover_id: u32) -> bool {
        self.covers.iter().any(|p| p.cover_id == cover_id)
            || self.cover_retries.iter().any(|r| r.cover_id == cover_id)
    }

    /// Mark `cover_id` as having received a newer state/command so an in-flight
    /// diagnostic `Shelly.GetStatus` reply cannot roll back that cover.
    /// When `newer_rpc_id` is `Some(id)`, the diagnostic poll is marked stale
    /// only if it was dispatched earlier (`poll.id < id`).
    fn mark_diagnostic_cover_stale(&mut self, cover_id: u32, newer_rpc_id: Option<u64>) {
        if let Some(poll) = self.diagnostic.as_mut()
            && newer_rpc_id.is_none_or(|id| id > poll.id)
        {
            poll.mark_cover_stale(cover_id);
        }
    }

    /// Mark all components as stale against an in-flight diagnostic `Shelly.GetStatus`
    /// (e.g. when a newer `NotifyFullStatus` arrives).
    fn mark_diagnostic_all_stale(&mut self) {
        if let Some(poll) = self.diagnostic.as_mut() {
            poll.mark_all_stale();
        }
    }

    /// Invalidate any in-flight `Cover.GetStatus` poll or queued retry for
    /// `cover_id` (e.g., when a cover movement command supersedes earlier polls).
    fn invalidate_cover(&mut self, cover_id: u32) {
        self.covers.retain(|p| p.cover_id != cover_id);
        self.cover_retries.retain(|r| r.cover_id != cover_id);
        self.mark_diagnostic_cover_stale(cover_id, None);
    }

    /// Drop any in-flight `Cover.GetStatus` polls (and pending auth retries) for
    /// covers updated by a newer diagnostic `Shelly.GetStatus` (`poll_id`), so
    /// an older `Cover.GetStatus` reply cannot roll back newer state or position
    /// while preserving any *newer* `Cover.GetStatus` (`id > poll_id`) even if
    /// the older diagnostic snapshot temporarily reported a different motion.
    fn invalidate_older_cover_polls(
        &mut self,
        poll_id: u64,
        updated_covers_mask: u64,
        updated_covers_all: bool,
    ) {
        if !updated_covers_all && updated_covers_mask == 0 {
            return;
        }
        self.covers.retain(|p| {
            let updated = updated_covers_all
                || (p.cover_id < 64 && (updated_covers_mask & (1u64 << p.cover_id)) != 0);
            !(updated && p.id < poll_id)
        });
        self.cover_retries.retain(|r| {
            let updated = updated_covers_all
                || (r.cover_id < 64 && (updated_covers_mask & (1u64 << r.cover_id)) != 0);
            !(updated && r.origin_id < poll_id)
        });
    }

    /// Mark `pos_control`, `current_pos`, `slat_pos`, or telemetry/fault fields
    /// as stale on in-flight `Cover.GetStatus` polls when a newer push reports
    /// them.
    fn mark_cover_fields_stale(
        &mut self,
        pos_control: CoverFieldMask,
        current_pos: CoverFieldMask,
        slat_pos: CoverFieldMask,
        telemetry_all: bool,
    ) {
        for cp in &mut self.covers {
            if pos_control.matches(cp.cover_id) {
                cp.pos_control_stale = true;
            }
            if current_pos.matches(cp.cover_id) {
                cp.current_pos_stale = true;
            }
            if slat_pos.matches(cp.cover_id) {
                cp.slat_pos_stale = true;
            }
            if telemetry_all {
                cp.stale_telemetry_mask = (1u16 << COVER_TELEMETRY_FIELDS.len()) - 1;
            }
        }
    }

    fn mark_cover_telemetry_stale(&mut self, cover_id: u32, fields_mask: u16) {
        if fields_mask == 0 {
            return;
        }
        for cp in &mut self.covers {
            if cp.cover_id == cover_id {
                cp.stale_telemetry_mask |= fields_mask;
            }
        }
    }

    /// Zero-allocation invalidation of in-flight cover polls ONLY for covers
    /// whose `"state"` field was reported by a live notification (`mask` / `all`),
    /// so a telemetry-only delta (e.g. `apower`) never discards a newer
    /// `Cover.GetStatus` based on an older cached diagnostic `"stopped"` state.
    fn reconcile_covers_for(&mut self, status: &Map<String, Value>, mask: u64, all: bool) {
        if !all && mask == 0 {
            return;
        }
        let matches = |cid: u32| all || (cid < 64 && (mask & (1u64 << cid)) != 0);
        self.covers.retain(|cp| {
            !matches(cp.cover_id)
                || status
                    .get(cp.key.as_str())
                    .and_then(|c| c.get("state"))
                    .and_then(Value::as_str)
                    == Some(cp.expected_state.as_str())
        });
        self.cover_retries.retain(|cr| {
            !matches(cr.cover_id)
                || status
                    .get(cr.key.as_str())
                    .and_then(|c| c.get("state"))
                    .and_then(Value::as_str)
                    == Some(cr.expected_state.as_str())
        });
    }

    /// Expire timed-out diagnostic polls, cover polls, and foreground commands.
    /// Individual foreground command timeouts fail only that caller's request
    /// without tearing down a healthy WebSocket session (matching `aioshelly`
    /// and HA). Timed-out cover polls suspend polling for that cover until a
    /// coordinator update re-arms it (matching HA `cover.py::update_position`).
    /// Returns `covers_changed`.
    #[allow(clippy::too_many_arguments)]
    fn expire(
        &mut self,
        cfg: &Config,
        status: &Map<String, Value>,
        entities: &DeviceEntities,
        next_poll: &mut Instant,
        suspended_covers: &mut Vec<u32>,
        known_moving_covers: &mut Vec<(u32, CoverMotion)>,
        cover_next_due: &mut Vec<(u32, CoverMotion, Instant)>,
    ) -> bool {
        let now = Instant::now();
        let mut diagnostic_expired = false;
        if self.diagnostic.as_ref().is_some_and(|p| now >= p.deadline) {
            self.diagnostic = None;
            diagnostic_expired = true;
        }
        if self.diagnostic_retry_deadline.is_some_and(|dl| now >= dl) {
            self.diagnostic_retry_deadline = None;
            diagnostic_expired = true;
        }
        if diagnostic_expired {
            // Isolate a slow poll reply timeout to polling-backed sensors
            // (distinct from a heartbeat/transport failure) while keeping
            // the push session alive, and schedule the next 60 s refresh AFTER
            // this refresh finishes/fails (matching HA's update coordinator).
            tracing::debug!("shelly {}: polling Shelly.GetStatus timed out", cfg.title);
            entities.write_polling(status, false);
            *next_poll = now + RPC_SENSORS_POLLING_INTERVAL;
        }
        let mut covers_changed = false;
        self.covers.retain(|cp| {
            if now >= cp.deadline {
                tracing::debug!(
                    "shelly {}: Cover.GetStatus timed out for {}",
                    cfg.title,
                    cp.key
                );
                suspend_cover_poll(
                    suspended_covers,
                    known_moving_covers,
                    cover_next_due,
                    cp.cover_id,
                );
                covers_changed = true;
                false
            } else {
                true
            }
        });
        self.cover_retries.retain(|cr| {
            if now >= cr.deadline {
                suspend_cover_poll(
                    suspended_covers,
                    known_moving_covers,
                    cover_next_due,
                    cr.cover_id,
                );
                covers_changed = true;
                false
            } else {
                true
            }
        });

        let mut command_timed_out = false;
        let mut i = 0;
        while i < self.commands.len() {
            if now >= self.commands[i].deadline {
                let mut cmd = self.commands.swap_remove(i);
                tracing::debug!("shelly {}: RPC {} timed out", cfg.title, cmd.method);
                if let Some(tx) = cmd.reply.take() {
                    let _ = tx.send(Err(RpcCmdError::Communication));
                }
                command_timed_out = true;
            } else {
                i += 1;
            }
        }
        let mut j = 0;
        while j < self.command_retries.len() {
            if now >= self.command_retries[j].deadline {
                let mut cr = self.command_retries.swap_remove(j);
                tracing::debug!("shelly {}: RPC {} timed out", cfg.title, cr.method);
                if let Some(tx) = cr.reply.take() {
                    let _ = tx.send(Err(RpcCmdError::Communication));
                }
                command_timed_out = true;
            } else {
                j += 1;
            }
        }
        if command_timed_out {
            // Mirror HA 2026.6.1 `entity.py::rpc_call`: mark push coordinator
            // unhealthy (`last_update_success = False`) so fresh actions are
            // filtered out until a status push or scheduled coordinator refresh
            // restores health, while keeping the WebSocket session, already-
            // dispatched RPCs, and moving-cover polling alive.
            entities.mark_push_unhealthy(status);
        }
        covers_changed
    }
}

enum PollOutcome {
    Done {
        poll_id: u64,
        cover_touched: bool,
        updated_covers_mask: u64,
        updated_covers_all: bool,
    },
    RetryAuth(Instant),
    Error(RpcError),
}

enum CoverPollOutcome {
    Updated,
    Ignored,
    RetryAuth(CoverAuthRetry),
    Error,
}

/// Process a response frame belonging to an in-flight pipelined `Shelly.GetStatus` poll
/// immediately in receive order.
#[allow(clippy::too_many_arguments)]
fn handle_poll_response(
    cfg: &Config,
    auth: &mut Option<rpc::AuthData>,
    status: &mut Map<String, Value>,
    entities: &mut DeviceEntities,
    suspended_covers: &[u32],
    deferred_diagnostic_covers: &mut Vec<u32>,
    poll: PendingPoll,
    frame: Map<String, Value>,
) -> PollOutcome {
    let poll_id = poll.id;
    match rpc::decode_response_with_auth(auth, frame, "Shelly.GetStatus", !poll.retried_auth) {
        ResponseAction::Ok(Value::Object(mut fresh)) => {
            // Strip any `cover:<id>` key that received a newer push, cover poll,
            // or cover command while this diagnostic poll was in flight.
            if poll.stale_covers_all || poll.stale_covers_mask != 0 {
                fresh.retain(|k, _| match k.strip_prefix("cover:") {
                    Some(id_str) => match id_str.parse::<u32>() {
                        Ok(cid) => !poll.is_cover_stale(cid),
                        Err(_) => true,
                    },
                    None => true,
                });
            }
            // Preserve individual fields updated by newer `NotifyStatus` pushes
            // (e.g. `switch:0.errors` or `switch:0.apower`) inside `fresh` so
            // delayed diagnostic replies never roll back live push state while
            // still letting unpushed polled fields (e.g. `switch:0.temperature`)
            // update normally.
            if !poll.overlay.is_empty() {
                poll.overlay.overlay_onto(status, &mut fresh, false, None);
            }
            let complete_error_keys: Vec<smol_str::SmolStr> =
                if entities.has_unknown_error_sensors() {
                    fresh
                        .iter()
                        .filter(|(_, v)| v.is_object())
                        .map(|(k, _)| smol_str::SmolStr::new(k))
                        .collect()
                } else {
                    Vec::new()
                };
            let mut cover_touched = false;
            let mut updated_covers_mask = 0u64;
            let mut updated_covers_all = false;
            for (k, new_val) in &fresh {
                if let Some(id_str) = k.strip_prefix("cover:") {
                    cover_touched = true;
                    match id_str.parse::<u32>() {
                        Ok(cid) => {
                            if cid < 64 {
                                updated_covers_mask |= 1u64 << cid;
                            } else {
                                updated_covers_all = true;
                            }
                            let is_active =
                                entities.is_cover_moving(cid) && !suspended_covers.contains(&cid);
                            if !is_active
                                && status.get(k.as_str()) != Some(new_val)
                                && !deferred_diagnostic_covers.contains(&cid)
                            {
                                deferred_diagnostic_covers.push(cid);
                            }
                        }
                        Err(_) => updated_covers_all = true,
                    }
                }
            }
            // Mirror `aioshelly.rpc_device.device.poll`: shallowly replace
            // returned top-level keys (`_status.update`) and refresh polling
            // entities (plus active moving covers whose polling task is live;
            // idle and suspended covers publish from the cache on the next
            // push-coordinator callback, matching HA 2026.6.1).
            if let Err(err) = rpc::replace_top_level(status, fresh) {
                return PollOutcome::Error(err);
            }
            entities.write_polling(status, true);
            if !complete_error_keys.is_empty() {
                entities.resolve_unknown_errors_for_keys(status, &complete_error_keys);
            }
            if cover_touched {
                entities.write_active_covers(status, suspended_covers);
            }
            PollOutcome::Done {
                poll_id,
                cover_touched,
                updated_covers_mask,
                updated_covers_all,
            }
        }
        ResponseAction::Ok(_) => {
            tracing::debug!(
                "shelly {}: polling Shelly.GetStatus returned non-object",
                cfg.title
            );
            entities.write_polling(status, false);
            PollOutcome::Done {
                poll_id,
                cover_touched: false,
                updated_covers_mask: 0,
                updated_covers_all: false,
            }
        }
        ResponseAction::RetryAuth => {
            if Instant::now() >= poll.deadline {
                tracing::debug!("shelly {}: polling Shelly.GetStatus timed out", cfg.title);
                entities.write_polling(status, false);
                PollOutcome::Done {
                    poll_id,
                    cover_touched: false,
                    updated_covers_mask: 0,
                    updated_covers_all: false,
                }
            } else {
                PollOutcome::RetryAuth(poll.deadline)
            }
        }
        ResponseAction::Error(RpcError::Call { method, code }) => {
            tracing::debug!(
                "shelly {}: polling {method} failed with RPC error {code}",
                cfg.title
            );
            entities.write_polling(status, false);
            PollOutcome::Done {
                poll_id,
                cover_touched: false,
                updated_covers_mask: 0,
                updated_covers_all: false,
            }
        }
        ResponseAction::Error(err) => PollOutcome::Error(err),
    }
}

/// Process a response frame belonging to an in-flight pipelined `Cover.GetStatus` poll
/// immediately in receive order.
fn handle_cover_poll_response(
    auth: &mut Option<rpc::AuthData>,
    status: &mut Map<String, Value>,
    entities: &mut DeviceEntities,
    poll: PendingCoverPoll,
    frame: Map<String, Value>,
) -> CoverPollOutcome {
    match rpc::decode_response_with_auth(auth, frame, "Cover.GetStatus", !poll.retried_auth) {
        ResponseAction::Ok(Value::Object(mut cs)) => {
            if poll.pos_control_stale {
                cs.remove("pos_control");
            }
            // When the cover is still reporting the same in-progress motion as
            // when the poll was sent, strip any position fields that a newer
            // push already updated so a delayed reply never rolls them back.
            // Terminal transitions (e.g. `"open"`/`"closed"` at 100/0) still
            // apply their final position.
            let same_motion =
                cs.get("state").and_then(Value::as_str) == Some(poll.expected_state.as_str());
            if same_motion && poll.current_pos_stale {
                cs.remove("current_pos");
            }
            if same_motion && poll.slat_pos_stale {
                cs.remove("slat_pos");
            }
            if poll.stale_telemetry_mask != 0 {
                for (idx, &field) in COVER_TELEMETRY_FIELDS.iter().enumerate() {
                    if (poll.stale_telemetry_mask & (1u16 << idx)) != 0 {
                        cs.remove(field);
                    }
                }
            }
            let key = poll.key.to_string();
            if let Err(_err) = rpc::merge_component(status, &key, cs) {
                return CoverPollOutcome::Error;
            }
            entities.write_changed_push(status, std::slice::from_ref(&key));
            CoverPollOutcome::Updated
        }
        // In HA 2026.6.1, `RpcShellyCover.update_position` is an un-decorated
        // background task: RPC errors, non-object results, and rejected 401s
        // (`InvalidAuthError`) end only the cover polling task (`_update_task = None`)
        // without tearing down the WebSocket session or unrelated entities.
        ResponseAction::Ok(_)
        | ResponseAction::Error(RpcError::Call { .. } | RpcError::InvalidAuth) => {
            CoverPollOutcome::Ignored
        }
        ResponseAction::RetryAuth => {
            if Instant::now() < poll.deadline {
                CoverPollOutcome::RetryAuth(CoverAuthRetry {
                    origin_id: poll.id,
                    cover_id: poll.cover_id,
                    key: poll.key,
                    expected_state: poll.expected_state,
                    deadline: poll.deadline,
                })
            } else {
                CoverPollOutcome::Ignored
            }
        }
        ResponseAction::Error(_) => CoverPollOutcome::Error,
    }
}

/// Process a response frame belonging to an in-flight pipelined foreground command.
fn handle_command_response(
    auth: &mut Option<rpc::AuthData>,
    status: &Map<String, Value>,
    entities: &DeviceEntities,
    mut cmd: PendingCommand,
    frame: Map<String, Value>,
) -> Result<Option<CommandAuthRetry>, RpcError> {
    match rpc::decode_response_with_auth(auth, frame, &cmd.method, !cmd.retried_auth) {
        ResponseAction::Ok(_) => {
            if let Some(tx) = cmd.reply.take() {
                let _ = tx.send(Ok(()));
            }
            Ok(None)
        }
        ResponseAction::RetryAuth => {
            if Instant::now() >= cmd.deadline {
                if let Some(tx) = cmd.reply.take() {
                    let _ = tx.send(Err(RpcCmdError::Communication));
                }
                entities.mark_push_unhealthy(status);
                return Ok(None);
            }
            Ok(Some(CommandAuthRetry {
                entity_id: cmd.entity_id.clone(),
                method: std::mem::take(&mut cmd.method),
                params: cmd.params.take(),
                required_feature: cmd.required_feature,
                deadline: cmd.deadline,
                reply: cmd.reply.take(),
            }))
        }
        ResponseAction::Error(RpcError::Call { .. }) => {
            if let Some(tx) = cmd.reply.take() {
                let _ = tx.send(Err(RpcCmdError::Rpc));
            }
            Ok(None)
        }
        ResponseAction::Error(err) => Err(err),
    }
}

/// Apply one push notification immediately in receive order, invalidate any
/// in-flight `Cover.GetStatus` polls whose cover received a new `"state"` in
/// this notification, and report whether any cover motion state may have
/// changed — without allocating on unrelated or telemetry-only push frames.
fn apply_notification_with_pending(
    status: &mut Map<String, Value>,
    entities: &mut DeviceEntities,
    reload_deadline: &mut Option<Instant>,
    changed_keys: &mut Vec<String>,
    pending: &mut PendingPolls,
    notif: Notification,
) -> Result<bool, RpcError> {
    let check_covers = !pending.covers.is_empty() || !pending.cover_retries.is_empty();
    let is_full = matches!(notif, Notification::FullStatus(_));
    let mut diag_cover = CoverFieldMask::default();
    let mut state_cover = CoverFieldMask::default();
    let mut pos_control = CoverFieldMask::default();
    let mut current_pos = CoverFieldMask::default();
    let mut slat_pos = CoverFieldMask::default();

    match &notif {
        Notification::FullStatus(_) => {
            diag_cover = CoverFieldMask::ALL;
            state_cover = CoverFieldMask::ALL;
            pos_control = CoverFieldMask::ALL;
            current_pos = CoverFieldMask::ALL;
            slat_pos = CoverFieldMask::ALL;
        }
        Notification::Status(map) => {
            if let Some(poll) = pending.diagnostic.as_mut() {
                poll.overlay.record_status_delta(map);
            }
            for (k, v) in map {
                if let Some(id_str) = k.strip_prefix("cover:")
                    && let Some(obj) = v.as_object()
                {
                    let cid_opt = id_str.parse::<u32>().ok().filter(|&cid| cid < 64);
                    let has_state = obj.contains_key("state");
                    let has_pos_control = obj.contains_key("pos_control");
                    let has_current_pos = obj.contains_key("current_pos");
                    let has_slat_pos = obj.contains_key("slat_pos");
                    if has_state || has_pos_control || has_current_pos || has_slat_pos {
                        diag_cover.set(cid_opt);
                    }
                    if has_state {
                        state_cover.set(cid_opt);
                    }
                    if has_pos_control {
                        pos_control.set(cid_opt);
                    }
                    if has_current_pos {
                        current_pos.set(cid_opt);
                    }
                    if has_slat_pos {
                        slat_pos.set(cid_opt);
                    }
                    if check_covers && let Ok(cid) = id_str.parse::<u32>() {
                        let mut tmask = 0u16;
                        for (idx, &field) in COVER_TELEMETRY_FIELDS.iter().enumerate() {
                            if obj.contains_key(field) {
                                tmask |= 1u16 << idx;
                            }
                        }
                        if tmask != 0 {
                            pending.mark_cover_telemetry_stale(cid, tmask);
                        }
                    }
                }
            }
        }
        Notification::Event(_) => {}
    }

    apply_notification(status, entities, reload_deadline, changed_keys, notif)?;

    if is_full {
        pending.mark_diagnostic_all_stale();
    } else if pending.diagnostic.is_some() {
        if diag_cover.all {
            if let Some(poll) = pending.diagnostic.as_mut() {
                poll.mark_all_covers_stale();
            }
        } else if diag_cover.bits != 0 {
            let mut m = diag_cover.bits;
            while m != 0 {
                let cid = m.trailing_zeros();
                pending.mark_diagnostic_cover_stale(cid, None);
                m &= m - 1;
            }
        }
    }
    if check_covers {
        pending.mark_cover_fields_stale(pos_control, current_pos, slat_pos, is_full);
    }
    let state_touched = state_cover.is_any();
    if check_covers && state_touched {
        pending.reconcile_covers_for(status, state_cover.bits, state_cover.all);
    }
    Ok(state_touched)
}

/// Minimal `InterleavedHandler` used only during the 3-RPC `reload_snapshot`
/// sequence (all normal session RPCs are pipelined directly in `run_session`).
/// While `Shelly.GetStatus` is in flight, records pushed fields in `overlay` so
/// a delayed reload snapshot cannot overwrite newer push updates (such as a
/// cover `pos_control: false` revocation).
struct ReloadHandler<'a> {
    status: &'a mut Map<String, Value>,
    entities: &'a mut DeviceEntities,
    reload_deadline: &'a mut Option<Instant>,
    changed_keys: &'a mut Vec<String>,
    track_status_pushes: bool,
    overlay: StaleOverlay,
}

impl rpc::InterleavedHandler for ReloadHandler<'_> {
    fn on_notification(&mut self, notif: Notification) -> Result<(), RpcError> {
        if self.track_status_pushes {
            match &notif {
                Notification::FullStatus(_) => self.overlay.mark_full_snapshot(),
                Notification::Status(map) => self.overlay.record_status_delta(map),
                Notification::Event(_) => {}
            }
        }
        apply_notification(
            self.status,
            self.entities,
            self.reload_deadline,
            self.changed_keys,
            notif,
        )
    }

    fn on_other_response(
        &mut self,
        _auth: &mut Option<rpc::AuthData>,
        _frame: Map<String, Value>,
    ) -> Result<(), RpcError> {
        Ok(())
    }
}

/// Compute the keepalive pong deadline matching `aiohttp`'s
/// `ceil(loop.time() + heartbeat / 2.0)` rounding up to the next whole second
/// relative to the session start (`27.5 s..=28.5 s`).
fn ceil_pong_deadline(session_start: Instant, now: Instant) -> Instant {
    let target = now.saturating_duration_since(session_start) + WS_PONG_TIMEOUT;
    let secs = target.as_secs() + u64::from(target.subsec_nanos() > 0);
    session_start + Duration::from_secs(secs)
}

/// Validate and dispatch one queued foreground command over the open WebSocket.
/// Returns `false` if the transport write itself failed (requiring reconnect).
async fn dispatch_queued_command(
    cmd: RpcCommand,
    client: &mut WsRpc,
    entities: &DeviceEntities,
    pending: &mut PendingPolls,
    cover_next_due: &mut Vec<(u32, CoverMotion, Instant)>,
    cover_schedule_dirty: &mut bool,
    pong_deadline: Option<Instant>,
) -> bool {
    // Discard commands whose admission deadline already expired (e.g., queued
    // behind a slow live reload) or whose caller left, so stale commands are
    // never dispatched late to the device.
    if cmd.reply.is_closed() {
        return true;
    }
    let Some(remaining) = cmd.deadline.checked_duration_since(Instant::now()) else {
        let _ = cmd.reply.send(Err(RpcCmdError::Communication));
        return true;
    };
    if remaining.is_zero() {
        let _ = cmd.reply.send(Err(RpcCmdError::Communication));
        return true;
    }
    // Revalidate that the target entity is still registered, currently
    // available, and still supports the specific feature that admitted this
    // command (e.g., if a live reload retired the entity, marked it
    // unavailable, or disabled slat control).
    if !entities.can_dispatch_command(&cmd) {
        let _ = cmd.reply.send(Err(RpcCmdError::Communication));
        return true;
    }
    // Any Cover.* movement command supersedes earlier in-flight
    // Cover.GetStatus polls for that cover so a delayed poll reply cannot
    // roll back the newer state (e.g., after Cover.Stop).
    if cmd.method.starts_with("Cover.")
        && let Some(cid) = cmd
            .params
            .as_ref()
            .and_then(|p| p.get("id"))
            .and_then(Value::as_u64)
            .and_then(|id| u32::try_from(id).ok())
    {
        pending.invalidate_cover(cid);
        cover_next_due.retain(|(id, _, _)| *id != cid);
        *cover_schedule_dirty = true;
    }
    // Pipeline foreground commands without blocking the event loop so cover
    // movement notifications, keepalives, and concurrent commands continue
    // running immediately while awaiting replies.
    match client
        .send_request(&cmd.method, cmd.params.clone(), remaining, pong_deadline)
        .await
    {
        Ok(id) => {
            pending.commands.push(PendingCommand {
                id,
                entity_id: cmd.entity_id,
                method: cmd.method,
                params: cmd.params,
                required_feature: cmd.required_feature,
                deadline: cmd.deadline,
                retried_auth: false,
                reply: Some(cmd.reply),
            });
            true
        }
        Err(_) => {
            let _ = cmd.reply.send(Err(RpcCmdError::Communication));
            false
        }
    }
}

/// Handle a command dequeued from `cmd_rx`: if `reload_deadline` has already
/// elapsed (same-wake race with the reload timer), defer the command into
/// `deferred_cmds` for post-reload revalidation instead of dispatching it to
/// a retiring entity; otherwise validate and dispatch it immediately.
#[allow(clippy::too_many_arguments)]
async fn handle_dequeued_command(
    cmd: RpcCommand,
    reload_deadline: Option<Instant>,
    deferred_cmds: &mut std::collections::VecDeque<RpcCommand>,
    client: &mut WsRpc,
    entities: &DeviceEntities,
    pending: &mut PendingPolls,
    cover_next_due: &mut Vec<(u32, CoverMotion, Instant)>,
    cover_schedule_dirty: &mut bool,
    pong_deadline: Option<Instant>,
) -> bool {
    if reload_deadline.is_some_and(|dl| Instant::now() >= dl) {
        deferred_cmds.push_back(cmd);
        return true;
    }
    dispatch_queued_command(
        cmd,
        client,
        entities,
        pending,
        cover_next_due,
        cover_schedule_dirty,
        pong_deadline,
    )
    .await
}

/// Suspend `Cover.GetStatus` polling for `cover_id` after an RPC timeout,
/// error, or rejected auth challenge until a push-coordinator update
/// (`NotifyStatus` / `NotifyFullStatus`, 60 s coordinator refresh, or live
/// reload) re-arms it, matching HA 2026.6.1 `cover.py::RpcShellyCover.update_position`.
/// Keyed by `cover_id` (not motion) so a diagnostic `Shelly.GetStatus` motion
/// change never restarts polling before the push coordinator updates.
fn suspend_cover_poll(
    suspended_covers: &mut Vec<u32>,
    known_moving_covers: &mut Vec<(u32, CoverMotion)>,
    cover_next_due: &mut Vec<(u32, CoverMotion, Instant)>,
    cover_id: u32,
) {
    if !suspended_covers.contains(&cover_id) {
        suspended_covers.push(cover_id);
    }
    known_moving_covers.retain(|(id, _)| *id != cover_id);
    cover_next_due.retain(|(id, _, _)| *id != cover_id);
}

/// Next 60-second coordinator refresh deadline relative to `anchor`, matching
/// HA `DataUpdateCoordinator._schedule_refresh()` without waking while healthy.
fn next_coordinator_refresh(anchor: Instant, now: Instant) -> Instant {
    let interval_nanos = RPC_SENSORS_POLLING_INTERVAL.as_nanos();
    let elapsed_nanos = now.saturating_duration_since(anchor).as_nanos();
    let periods = (elapsed_nanos / interval_nanos) + 1;
    let next_nanos = periods.saturating_mul(interval_nanos);
    anchor + Duration::from_nanos(u64::try_from(next_nanos).unwrap_or(u64::MAX))
}

/// Drive one live WebSocket session until disconnect or fatal auth failure.
/// Returns `true` if the device rejected authentication.
async fn run_session(
    cfg: &Config,
    session_mac: &str,
    client: &mut WsRpc,
    status: &mut Map<String, Value>,
    entities: &mut DeviceEntities,
    cmd_rx: &mut mpsc::Receiver<RpcCommand>,
) -> bool {
    let session_start = Instant::now();
    let mut next_ping = session_start + WS_HEARTBEAT;
    let mut pong_deadline: Option<Instant> = None;
    let mut reload_deadline: Option<Instant> = None;
    let mut push_refresh_anchor = session_start;
    let mut push_coordinator_refresh: Option<Instant> = None;
    let mut deferred_cmds: std::collections::VecDeque<RpcCommand> =
        std::collections::VecDeque::new();
    let mut poll_enabled = !cfg.pref_disable_polling && entities.has_polling_sensors();
    let mut next_poll = Instant::now() + RPC_SENSORS_POLLING_INTERVAL;
    let mut pending = PendingPolls::default();
    let mut cover_next_due: Vec<(u32, CoverMotion, Instant)> = Vec::new();
    // Covers whose `Cover.GetStatus` timed out, returned an RPC error, or was
    // auth-rejected; polling stays suspended until a push-coordinator update
    // re-arms it (matching HA `cover.py::RpcShellyCover.update_position`).
    let mut suspended_covers: Vec<u32> = Vec::new();
    // Idle or suspended covers whose cached `status["cover:<id>"]` changed in
    // a diagnostic `Shelly.GetStatus` reply and is waiting for the next
    // push-coordinator callback to publish state and (if moving) start polling.
    let mut deferred_diagnostic_covers: Vec<u32> = Vec::new();
    // Covers already moving in the initial snapshot just received fresh status
    // from `Shelly.GetStatus`, so they wait one interval; covers that start
    // moving (or reverse direction) during the live session poll
    // `Cover.GetStatus` immediately, matching HA's `cover.py::update_position`.
    let mut known_moving_covers: Vec<(u32, CoverMotion)> = Vec::new();
    fill_moving_covers(entities, status, &mut known_moving_covers);
    let mut moving_covers_buf: Vec<(u32, CoverMotion)> = Vec::new();
    let mut due_ids_buf: Vec<u32> = Vec::new();
    let mut cover_schedule_dirty = !known_moving_covers.is_empty();
    let mut changed_keys: Vec<String> = Vec::new();

    loop {
        // Expire any pending poll, command, or queued retry whose original deadline elapsed.
        if pending.expire(
            cfg,
            status,
            entities,
            &mut next_poll,
            &mut suspended_covers,
            &mut known_moving_covers,
            &mut cover_next_due,
        ) {
            cover_schedule_dirty = true;
        }

        // Send a 401 Digest auth retry for a pipelined diagnostic poll,
        // preserving its original 45-second deadline.
        if let Some(deadline) = pending.diagnostic_retry_deadline.take() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                tracing::debug!("shelly {}: polling Shelly.GetStatus timed out", cfg.title);
                entities.write_polling(status, false);
                next_poll = Instant::now() + RPC_SENSORS_POLLING_INTERVAL;
                continue;
            };
            if remaining.is_zero() {
                tracing::debug!("shelly {}: polling Shelly.GetStatus timed out", cfg.title);
                entities.write_polling(status, false);
                next_poll = Instant::now() + RPC_SENSORS_POLLING_INTERVAL;
                continue;
            }
            match client
                .send_request(
                    "Shelly.GetStatus",
                    None,
                    remaining.min(DEVICE_IO_TIMEOUT),
                    pong_deadline,
                )
                .await
            {
                Ok(id) => {
                    pending.diagnostic = Some(PendingPoll::new(id, deadline, true));
                }
                Err(_) => return false,
            }
        }

        // Send any 401 Digest auth retries for pipelined Cover.GetStatus polls,
        // preserving each poll's original deadline.
        while let Some(retry) = pending.cover_retries.pop() {
            let Some(remaining) = retry.deadline.checked_duration_since(Instant::now()) else {
                suspend_cover_poll(
                    &mut suspended_covers,
                    &mut known_moving_covers,
                    &mut cover_next_due,
                    retry.cover_id,
                );
                cover_schedule_dirty = true;
                continue;
            };
            if remaining.is_zero() {
                suspend_cover_poll(
                    &mut suspended_covers,
                    &mut known_moving_covers,
                    &mut cover_next_due,
                    retry.cover_id,
                );
                cover_schedule_dirty = true;
                continue;
            }
            match client
                .send_request(
                    "Cover.GetStatus",
                    Some(json!({"id": retry.cover_id})),
                    remaining.min(DEVICE_IO_TIMEOUT),
                    pong_deadline,
                )
                .await
            {
                Ok(id) => {
                    pending.covers.push(PendingCoverPoll {
                        id,
                        cover_id: retry.cover_id,
                        key: retry.key,
                        expected_state: retry.expected_state,
                        deadline: retry.deadline,
                        retried_auth: true,
                        pos_control_stale: false,
                        current_pos_stale: false,
                        slat_pos_stale: false,
                        stale_telemetry_mask: 0,
                    });
                }
                Err(_) => return false,
            }
        }

        // Send any 401 Digest auth retries for pipelined foreground commands,
        // preserving each command's original 10-second deadline and revalidating
        // that the target entity and required feature are still eligible.
        while let Some(mut retry) = pending.command_retries.pop() {
            let Some(remaining) = retry.deadline.checked_duration_since(Instant::now()) else {
                if let Some(tx) = retry.reply.take() {
                    let _ = tx.send(Err(RpcCmdError::Communication));
                }
                entities.mark_push_unhealthy(status);
                continue;
            };
            if remaining.is_zero() {
                if let Some(tx) = retry.reply.take() {
                    let _ = tx.send(Err(RpcCmdError::Communication));
                }
                entities.mark_push_unhealthy(status);
                continue;
            }
            if !entities.can_retry_action(&retry.entity_id, &retry.method, retry.required_feature) {
                if let Some(tx) = retry.reply.take() {
                    let _ = tx.send(Err(RpcCmdError::Communication));
                }
                continue;
            }
            match client
                .send_request(
                    &retry.method,
                    retry.params.clone(),
                    remaining,
                    pong_deadline,
                )
                .await
            {
                Ok(id) => {
                    pending.commands.push(PendingCommand {
                        id,
                        entity_id: retry.entity_id.clone(),
                        method: std::mem::take(&mut retry.method),
                        params: retry.params.take(),
                        required_feature: retry.required_feature,
                        deadline: retry.deadline,
                        retried_auth: true,
                        reply: retry.reply.take(),
                    });
                }
                Err(_) => return false,
            }
        }

        // Reconcile per-cover poll schedules ONLY when cover state or cover
        // poll bookkeeping changed (zero allocations on unrelated pushes/events
        // even while covers are moving). Keying scheduled timers by
        // `(cid, motion)` ensures a direct reversal (`opening` -> `closing`)
        // drops the old direction's cooldown and polls immediately.
        if cover_schedule_dirty {
            cover_schedule_dirty = false;
            fill_moving_covers(entities, status, &mut moving_covers_buf);
            known_moving_covers.retain(|entry| moving_covers_buf.contains(entry));
            cover_next_due.retain(|(cid, motion, _)| {
                moving_covers_buf.contains(&(*cid, *motion))
                    && !pending.has_cover(*cid)
                    && !suspended_covers.contains(cid)
            });
            for &(cid, motion) in &moving_covers_buf {
                if !pending.has_cover(cid)
                    && !suspended_covers.contains(&cid)
                    && !cover_next_due
                        .iter()
                        .any(|(id, m, _)| *id == cid && *m == motion)
                {
                    let due = if known_moving_covers.contains(&(cid, motion)) {
                        Instant::now() + RPC_COVER_UPDATE_INTERVAL
                    } else {
                        known_moving_covers.push((cid, motion));
                        Instant::now()
                    };
                    cover_next_due.push((cid, motion, due));
                }
            }
        }
        let earliest_cover_due = cover_next_due.iter().map(|(_, _, due)| *due).min();
        let has_cover_due = earliest_cover_due.is_some();
        let cover_due_at = earliest_cover_due.unwrap_or(next_ping);

        let awaiting_pong = pong_deadline.is_some();
        let pong_at = pong_deadline.unwrap_or(next_ping);
        let reload_due = reload_deadline.is_some_and(|dl| Instant::now() >= dl);
        // Drain commands deferred on a same-wake race with a due reload once
        // the reload has completed (revalidating them against the new entity set).
        while !reload_due && pending.command_count() < COMMAND_QUEUE {
            let Some(cmd) = deferred_cmds.pop_front() else {
                break;
            };
            if !dispatch_queued_command(
                cmd,
                client,
                entities,
                &mut pending,
                &mut cover_next_due,
                &mut cover_schedule_dirty,
                pong_deadline,
            )
            .await
            {
                return false;
            }
        }
        // Mirror HA 2026.6.1 `ShellyRpcCoordinator._async_update_data`: when
        // push health is marked unhealthy after a command timeout, a moving
        // cover's poll task exited after an RPC timeout/error, or an idle/
        // suspended cover received a diagnostic status change (and polling is
        // not disabled), arm a wakeup at the coordinator's EXISTING 60-second
        // refresh deadline (anchored at `push_refresh_anchor`) so recovery /
        // publication happens on HA's schedule rather than starting a fresh
        // 60 s wait. Otherwise the timer stays unarmed (zero idle wakeups).
        if entities.link.is_available()
            && suspended_covers.is_empty()
            && deferred_diagnostic_covers.is_empty()
        {
            push_coordinator_refresh = None;
        } else if !cfg.pref_disable_polling && push_coordinator_refresh.is_none() {
            push_coordinator_refresh = Some(next_coordinator_refresh(
                push_refresh_anchor,
                Instant::now(),
            ));
        }
        let has_push_refresh = push_coordinator_refresh.is_some();
        let push_refresh_at = push_coordinator_refresh.unwrap_or(next_ping);

        let has_reload = reload_deadline.is_some() && !pending.has_commands();
        let has_reload_gate = reload_deadline.is_some() && pending.has_commands() && !reload_due;
        let reload_at = reload_deadline.unwrap_or(next_ping);
        let earliest_pending = pending.earliest_deadline();
        let has_pending_deadline = earliest_pending.is_some();
        let pending_timeout_at = earliest_pending.unwrap_or(next_ping);
        // Pause admitting new commands once a configuration reload is due so
        // overlapping callers cannot indefinitely starve the reload; already
        // in-flight commands finish or expire first, then reload runs and
        // queued commands are revalidated against the new entity set.
        let can_accept_cmd = pending.command_count() < COMMAND_QUEUE && !reload_due;

        tokio::select! {
            ev = client.next_event() => {
                match ev {
                    Ok(WsEvent::Activity) => {
                        pong_deadline = None;
                        next_ping = Instant::now() + WS_HEARTBEAT;
                    }
                    Ok(WsEvent::Notification(notif)) => {
                        let now = Instant::now();
                        pong_deadline = None;
                        next_ping = now + WS_HEARTBEAT;
                        if pending.expire(
                            cfg,
                            status,
                            entities,
                            &mut next_poll,
                            &mut suspended_covers,
                            &mut known_moving_covers,
                            &mut cover_next_due,
                        ) {
                            cover_schedule_dirty = true;
                        }
                        let is_status_push = matches!(
                            notif,
                            Notification::Status(_) | Notification::FullStatus(_)
                        );
                        let needs_suspended_cover_publish =
                            matches!(notif, Notification::Status(_)) && entities.link.is_available();
                        if is_status_push {
                            // HA `async_set_updated_data` reschedules the 60 s
                            // coordinator refresh from the status push timestamp
                            // and notifies listeners (publishing any cached cover
                            // state and re-arming any suspended cover task).
                            push_refresh_anchor = now;
                        }
                        let rearm_covers = is_status_push
                            && (!suspended_covers.is_empty()
                                || !deferred_diagnostic_covers.is_empty());
                        match apply_notification_with_pending(
                            status,
                            entities,
                            &mut reload_deadline,
                            &mut changed_keys,
                            &mut pending,
                            notif,
                        ) {
                            Ok(cover_touched) => {
                                if rearm_covers {
                                    if needs_suspended_cover_publish {
                                        for &cid in &suspended_covers {
                                            let key = smol_str::format_smolstr!("cover:{cid}");
                                            if !changed_keys.iter().any(|k| k == key.as_str()) {
                                                entities.write_cover(status, cid);
                                            }
                                        }
                                        for &cid in &deferred_diagnostic_covers {
                                            if suspended_covers.contains(&cid) {
                                                continue;
                                            }
                                            let key = smol_str::format_smolstr!("cover:{cid}");
                                            if !changed_keys.iter().any(|k| k == key.as_str()) {
                                                entities.write_cover(status, cid);
                                            }
                                        }
                                    }
                                    suspended_covers.clear();
                                    deferred_diagnostic_covers.clear();
                                    cover_schedule_dirty = true;
                                } else if cover_touched {
                                    cover_schedule_dirty = true;
                                }
                            }
                            Err(_) => {
                                tracing::warn!("shelly {}: status limit exceeded; reconnecting", cfg.title);
                                return false;
                            }
                        }
                    }
                    Ok(WsEvent::Response(frame)) => {
                        pong_deadline = None;
                        next_ping = Instant::now() + WS_HEARTBEAT;
                        if pending.expire(
                            cfg,
                            status,
                            entities,
                            &mut next_poll,
                            &mut suspended_covers,
                            &mut known_moving_covers,
                            &mut cover_next_due,
                        ) {
                            cover_schedule_dirty = true;
                        }
                        let Some(frame_id) = frame.get("id").and_then(Value::as_u64) else {
                            continue;
                        };
                        if pending.diagnostic.as_ref().is_some_and(|p| p.id == frame_id) {
                            let poll = pending.diagnostic.take().unwrap();
                            match handle_poll_response(
                                cfg,
                                client.auth_mut(),
                                status,
                                entities,
                                &suspended_covers,
                                &mut deferred_diagnostic_covers,
                                poll,
                                frame,
                            ) {
                                PollOutcome::Done {
                                    poll_id,
                                    cover_touched,
                                    updated_covers_mask,
                                    updated_covers_all,
                                } => {
                                    // Schedule the next 60 s refresh AFTER this
                                    // refresh completes/fails, matching HA.
                                    next_poll = Instant::now() + RPC_SENSORS_POLLING_INTERVAL;
                                    if cover_touched {
                                        // Only invalidate cover polls dispatched
                                        // BEFORE this diagnostic poll; keep any
                                        // newer Cover.GetStatus (id > poll_id)
                                        // intact even if this older snapshot
                                        // temporarily reported a different motion.
                                        pending.invalidate_older_cover_polls(
                                            poll_id,
                                            updated_covers_mask,
                                            updated_covers_all,
                                        );
                                        cover_schedule_dirty = true;
                                    }
                                }
                                PollOutcome::RetryAuth(deadline) => {
                                    pending.diagnostic_retry_deadline = Some(deadline);
                                }
                                PollOutcome::Error(RpcError::InvalidAuth) => return true,
                                PollOutcome::Error(_) => return false,
                            }
                        } else if let Some(idx) =
                            pending.covers.iter().position(|p| p.id == frame_id)
                        {
                            cover_schedule_dirty = true;
                            let poll = pending.covers.swap_remove(idx);
                            let cover_rpc_id = poll.id;
                            let cover_id = poll.cover_id;
                            let cover_key = poll.key.clone();
                            match handle_cover_poll_response(
                                client.auth_mut(),
                                status,
                                entities,
                                poll,
                                frame,
                            ) {
                                CoverPollOutcome::Updated => {
                                    pending.mark_diagnostic_cover_stale(
                                        cover_id,
                                        Some(cover_rpc_id),
                                    );
                                    // A fresh Cover.GetStatus reply just updated
                                    // this cover, so record its current motion
                                    // as known to wait one interval before the
                                    // next poll (matching HA's sleep-after-poll).
                                    if let Some(motion) =
                                        cover_motion_in_status(status, cover_key.as_str())
                                        && !known_moving_covers.contains(&(cover_id, motion))
                                    {
                                        known_moving_covers.push((cover_id, motion));
                                    }
                                }
                                CoverPollOutcome::Ignored => {
                                    suspend_cover_poll(
                                        &mut suspended_covers,
                                        &mut known_moving_covers,
                                        &mut cover_next_due,
                                        cover_id,
                                    );
                                }
                                CoverPollOutcome::RetryAuth(retry) => {
                                    pending.cover_retries.push(retry);
                                }
                                CoverPollOutcome::Error => return false,
                            }
                        } else if let Some(idx) =
                            pending.commands.iter().position(|c| c.id == frame_id)
                        {
                            let cmd = pending.commands.swap_remove(idx);
                            match handle_command_response(
                                client.auth_mut(),
                                status,
                                entities,
                                cmd,
                                frame,
                            ) {
                                Ok(Some(retry)) => pending.command_retries.push(retry),
                                Ok(None) => {}
                                Err(RpcError::InvalidAuth) => return true,
                                Err(_) => return false,
                            }
                        }
                    }
                    Err(err) => {
                        tracing::debug!("shelly {}: session ended: {err}", cfg.title);
                        return false;
                    }
                }
            }
            Some(cmd) = cmd_rx.recv(), if can_accept_cmd => {
                if !handle_dequeued_command(
                    cmd,
                    reload_deadline,
                    &mut deferred_cmds,
                    client,
                    entities,
                    &mut pending,
                    &mut cover_next_due,
                    &mut cover_schedule_dirty,
                    pong_deadline,
                )
                .await
                {
                    return false;
                }
            }
            () = tokio::time::sleep_until(next_ping), if !awaiting_pong => {
                if client.send_ping().await.is_err() {
                    tracing::debug!("shelly {}: keepalive ping failed", cfg.title);
                    return false;
                }
                pong_deadline = Some(ceil_pong_deadline(session_start, Instant::now()));
            }
            () = tokio::time::sleep_until(pong_at), if awaiting_pong => {
                tracing::debug!("shelly {}: keepalive pong timed out", cfg.title);
                return false;
            }
            () = tokio::time::sleep_until(next_poll), if poll_enabled && !pending.has_diagnostic() => {
                // Send the diagnostic poll without blocking the event loop;
                // `next_poll` is re-armed when this poll completes or times out.
                match client
                    .send_request("Shelly.GetStatus", None, DEVICE_IO_TIMEOUT, pong_deadline)
                    .await
                {
                    Ok(id) => {
                        pending.diagnostic = Some(PendingPoll::new(
                            id,
                            Instant::now() + DEVICE_POLL_TIMEOUT,
                            false,
                        ));
                    }
                    Err(_) => return false,
                }
            }
            () = tokio::time::sleep_until(pending_timeout_at), if has_pending_deadline => {
                if pending.expire(
                    cfg,
                    status,
                    entities,
                    &mut next_poll,
                    &mut suspended_covers,
                    &mut known_moving_covers,
                    &mut cover_next_due,
                ) {
                    cover_schedule_dirty = true;
                }
            }
            () = tokio::time::sleep_until(cover_due_at), if has_cover_due => {
                let now = Instant::now();
                due_ids_buf.clear();
                cover_next_due.retain(|&(cid, motion, due)| {
                    if due <= now {
                        if cover_motion_in_status(status, smol_str::format_smolstr!("cover:{cid}").as_str())
                            == Some(motion)
                        {
                            due_ids_buf.push(cid);
                        }
                        false
                    } else {
                        true
                    }
                });
                // Pipeline Cover.GetStatus requests without blocking the event
                // loop so Cover.Stop and other commands execute immediately
                // even while a cover position reply is pending or stalled.
                for &cover_id in &due_ids_buf {
                    if pending.has_cover(cover_id) {
                        continue;
                    }
                    let key = smol_str::format_smolstr!("cover:{cover_id}");
                    let Some(expected_state) = cover_motion_in_status(status, key.as_str()) else {
                        continue;
                    };
                    match client
                        .send_request(
                            "Cover.GetStatus",
                            Some(json!({"id": cover_id})),
                            DEVICE_IO_TIMEOUT,
                            pong_deadline,
                        )
                        .await
                    {
                        Ok(id) => {
                            pending.covers.push(PendingCoverPoll {
                                id,
                                cover_id,
                                key,
                                expected_state,
                                deadline: Instant::now() + DEVICE_IO_TIMEOUT,
                                retried_auth: false,
                                pos_control_stale: false,
                                current_pos_stale: false,
                                slat_pos_stale: false,
                                stale_telemetry_mask: 0,
                            });
                        }
                        Err(_) => return false,
                    }
                }
            }
            () = tokio::time::sleep_until(push_refresh_at), if has_push_refresh => {
                push_coordinator_refresh = None;
                push_refresh_anchor = Instant::now();
                let restored_health = !entities.link.is_available();
                if restored_health {
                    entities.restore_push_healthy(status);
                    cover_schedule_dirty = true;
                }
                if !suspended_covers.is_empty() || !deferred_diagnostic_covers.is_empty() {
                    if !restored_health {
                        for &cid in &suspended_covers {
                            entities.write_cover(status, cid);
                        }
                        for &cid in &deferred_diagnostic_covers {
                            if !suspended_covers.contains(&cid) {
                                entities.write_cover(status, cid);
                            }
                        }
                    }
                    suspended_covers.clear();
                    deferred_diagnostic_covers.clear();
                    cover_schedule_dirty = true;
                }
            }
            () = tokio::time::sleep_until(reload_at), if has_reload_gate => {}
            () = tokio::time::sleep_until(reload_at), if has_reload => {
                reload_deadline = None;
                push_coordinator_refresh = None;
                pending.clear();
                cover_next_due.clear();
                suspended_covers.clear();
                deferred_diagnostic_covers.clear();
                tracing::info!("shelly {}: reloading device configuration after config_changed", cfg.title);
                let mut handler = ReloadHandler {
                    status,
                    entities,
                    reload_deadline: &mut reload_deadline,
                    changed_keys: &mut changed_keys,
                    track_status_pushes: false,
                    overlay: StaleOverlay::default(),
                };
                match reload_snapshot(
                    client,
                    session_mac,
                    &mut pong_deadline,
                    &mut next_ping,
                    &mut handler,
                )
                .await
                {
                    Ok((snap, partial_error_components)) => {
                        entities.on_connect(
                            &cfg.host,
                            cfg.port,
                            session_mac,
                            &snap,
                            &partial_error_components,
                        );
                        *status = snap.status;
                        // Reset the 60 s push-coordinator refresh anchor AFTER
                        // reload completes (matching HA creating the new
                        // coordinator after initialization finishes).
                        push_refresh_anchor = Instant::now();
                        suspended_covers.clear();
                        deferred_diagnostic_covers.clear();
                        fill_moving_covers(entities, status, &mut known_moving_covers);
                        cover_schedule_dirty = !known_moving_covers.is_empty();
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
    expected_mac: &str,
    pong_deadline: &mut Option<Instant>,
    next_ping: &mut Instant,
    handler: &mut ReloadHandler<'_>,
) -> Result<(InitSnapshot, Vec<smol_str::SmolStr>), RpcError> {
    let Value::Object(info) = client
        .call_with(
            "Shelly.GetDeviceInfo",
            None,
            DEVICE_INIT_TIMEOUT,
            pong_deadline,
            next_ping,
            handler,
        )
        .await?
    else {
        return Err(RpcError::Connect(
            "GetDeviceInfo did not return object".into(),
        ));
    };
    rpc::validate_device_info_bounds(&info)?;
    let mac = info
        .get("mac")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RpcError::Connect("missing mac in GetDeviceInfo".into()))?;
    if !mac.eq_ignore_ascii_case(expected_mac) {
        return Err(RpcError::MacMismatch {
            expected: expected_mac.to_owned(),
            actual: mac.to_owned(),
        });
    }
    let Value::Object(config) = client
        .call_with(
            "Shelly.GetConfig",
            None,
            DEVICE_INIT_TIMEOUT,
            pong_deadline,
            next_ping,
            handler,
        )
        .await?
    else {
        return Err(RpcError::Connect("GetConfig did not return object".into()));
    };
    handler.track_status_pushes = true;
    let status_res = client
        .call_with(
            "Shelly.GetStatus",
            None,
            DEVICE_INIT_TIMEOUT,
            pong_deadline,
            next_ping,
            handler,
        )
        .await;
    handler.track_status_pushes = false;
    let Value::Object(mut fresh_status) = status_res? else {
        return Err(RpcError::Connect("GetStatus did not return object".into()));
    };
    let mut partial_error_components = Vec::new();
    if !handler.overlay.is_empty() {
        handler.overlay.overlay_onto(
            handler.status,
            &mut fresh_status,
            true,
            Some(&mut partial_error_components),
        );
    }
    rpc::validate_init_snapshot(&info, &config, &fresh_status)?;
    let snap = InitSnapshot {
        info,
        config,
        status: fresh_status,
    };
    if validate_live_snapshot(&snap).is_err() {
        return Err(RpcError::Connect(
            "device reported unsupported generation, sleep_period, or firmware on reload".into(),
        ));
    }
    Ok((snap, partial_error_components))
}
