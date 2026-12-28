//! Runtime entities for one Shelly Gen2/Gen3/Gen4 RPC device, mirroring
//! `components/shelly/{switch,light,cover,button,event,binary_sensor,sensor}.py`.

pub(super) mod gen1;
use super::DOMAIN;
use super::register::{
    EntitySpec, RegisteredDevices, channel_name, custom_name, friendly_name, is_channel_type_light,
    is_exclude_from_relay, is_momentary_input, is_wifi_stations_disabled, key_instances,
    num_channels, register_entity, rpc_key_id, split_rpc_key,
};
use super::rpc::InitSnapshot;
use crate::button::{self, Button};
use crate::components::Components;
use crate::cover::{self, Cover};
use crate::event::LastEvent;
use crate::light::{
    self, BoxFuture, Capabilities, ColorMode, Light, LightState, Modes, Params, TurnOff,
};
use crate::switch::Switch;
use ha_core::{Attributes, Context, EntityId, Hass, ServiceError};
use parking_lot::{Mutex, RwLock};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use tokio::sync::{mpsc, oneshot};

/// `components/shelly/const.py::RPC_INPUTS_EVENTS_TYPES` (sorted).
pub const RPC_INPUT_EVENT_TYPES: &[&str] = &[
    "btn_down",
    "btn_up",
    "double_push",
    "long_push",
    "single_push",
    "triple_push",
];

const KELVIN_MIN: i64 = 2700;
const KELVIN_MAX: i64 = 6500;
const MIN_TRANSITION_SEC: f64 = 0.5;

/// Outbound JSON-RPC command sent from a service handler to the connection loop.
pub struct RpcCommand {
    pub entity_id: EntityId,
    pub method: String,
    pub params: Option<Value>,
    /// Required entity feature bitmask (for cover commands) revalidated before
    /// dispatch so a command queued during a reload cannot outlive its feature.
    pub required_feature: u32,
    /// Admission deadline assigned when the service call was issued so commands
    /// queued behind a slow reload expire cleanly instead of firing late.
    pub deadline: tokio::time::Instant,
    pub reply: oneshot::Sender<Result<(), RpcCmdError>>,
}

#[derive(Debug, Clone, Copy)]
pub enum RpcCmdError {
    Communication,
    Rpc,
}

/// Shared connection state held by command entities (`Switch`, `Light`,
/// `Cover`, `Button`).
pub struct Link {
    device_name: RwLock<String>,
    available: AtomicBool,
    tx: Mutex<Option<mpsc::Sender<RpcCommand>>>,
}

impl Link {
    pub fn new(device_name: String) -> Self {
        Self {
            device_name: RwLock::new(device_name),
            available: AtomicBool::new(false),
            tx: Mutex::new(None),
        }
    }

    pub fn set_device_name(&self, name: String) {
        *self.device_name.write() = name;
    }

    pub fn set_connected(&self, tx: mpsc::Sender<RpcCommand>) {
        *self.tx.lock() = Some(tx);
        self.available.store(true, Ordering::Release);
    }

    pub fn set_disconnected(&self) {
        self.available.store(false, Ordering::Release);
        *self.tx.lock() = None;
    }

    pub fn set_available(&self, available: bool) {
        self.available.store(available, Ordering::Release);
    }

    pub fn is_available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }

    async fn call(
        self: &Arc<Self>,
        entity_id: &EntityId,
        method: &str,
        params: Option<Value>,
    ) -> Result<(), ServiceError> {
        self.call_with_feature(entity_id, method, params, 0).await
    }

    async fn call_with_feature(
        self: &Arc<Self>,
        entity_id: &EntityId,
        method: &str,
        params: Option<Value>,
        required_feature: u32,
    ) -> Result<(), ServiceError> {
        let tx = self.tx.lock().clone();
        let Some(tx) = tx else {
            return Err(self.comm_error(entity_id.as_str()));
        };
        let (reply_tx, reply_rx) = oneshot::channel();
        let deadline = tokio::time::Instant::now() + super::rpc::DEVICE_IO_TIMEOUT;
        let cmd = RpcCommand {
            entity_id: entity_id.clone(),
            method: method.to_owned(),
            params,
            required_feature,
            deadline,
            reply: reply_tx,
        };
        if tx.try_send(cmd).is_err() {
            return Err(self.comm_error(entity_id.as_str()));
        }
        match tokio::time::timeout_at(deadline, reply_rx).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(RpcCmdError::Rpc))) => Err(self.rpc_error(entity_id.as_str())),
            Ok(Ok(Err(RpcCmdError::Communication))) | Ok(Err(_)) | Err(_) => {
                Err(self.comm_error(entity_id.as_str()))
            }
        }
    }

    fn comm_error(&self, entity_id: &str) -> ServiceError {
        let device = self.device_name.read().clone();
        let mut p = Map::new();
        p.insert("entity".into(), json!(entity_id));
        p.insert("device".into(), json!(device));
        ServiceError::translated(
            DOMAIN,
            "device_communication_action_error",
            Some(p),
            format!(
                "Device communication error occurred while calling action for {entity_id} of {device}"
            ),
        )
    }

    fn rpc_error(&self, entity_id: &str) -> ServiceError {
        let device = self.device_name.read().clone();
        let mut p = Map::new();
        p.insert("entity".into(), json!(entity_id));
        p.insert("device".into(), json!(device));
        ServiceError::translated(
            DOMAIN,
            "rpc_call_action_error",
            Some(p),
            format!("RPC call error occurred while calling action for {entity_id} of {device}"),
        )
    }
}

/// `components/shelly/utils.py::brightness_to_percentage`.
pub fn brightness_to_percentage(brightness: i64) -> i64 {
    (100 * (brightness + 1)) / 255
}

/// `components/shelly/utils.py::percentage_to_brightness`.
pub fn percentage_to_brightness(percentage: f64) -> i64 {
    (255.0 * percentage / 100.0).round_ties_even() as i64
}

// ---------------------------------------------------------------------------
// Switch entity
// ---------------------------------------------------------------------------

const WRITTEN_UNSET: u8 = 0;
const WRITTEN_OFF: u8 = 1;
const WRITTEN_ON: u8 = 2;
const WRITTEN_UNAVAILABLE: u8 = 3;

struct SwitchEntity {
    entity_id: EntityId,
    key: String,
    id: u32,
    friendly_name: String,
    link: Arc<Link>,
    is_on: AtomicBool,
    present: AtomicBool,
    last_written: AtomicU8,
}

impl SwitchEntity {
    fn write(&self, hass: &Hass, status: &Map<String, Value>, available: bool) {
        // Require a known boolean `output` in the merged status so a
        // telemetry-only delta (e.g. `apower`) for a recovering relay never
        // publishes a false `off` state.
        let output = status
            .get(&self.key)
            .and_then(|c| c.get("output"))
            .and_then(Value::as_bool);
        self.write_output(hass, output, available);
    }

    fn write_output(&self, hass: &Hass, output: Option<bool>, available: bool) {
        self.present.store(output.is_some(), Ordering::Release);
        if let Some(on) = output {
            self.is_on.store(on, Ordering::Release);
        }
        let (code, state) = if !available {
            (WRITTEN_UNAVAILABLE, "unavailable")
        } else {
            match output {
                Some(true) => (WRITTEN_ON, "on"),
                Some(false) => (WRITTEN_OFF, "off"),
                None => (WRITTEN_UNAVAILABLE, "unavailable"),
            }
        };
        if self.last_written.swap(code, Ordering::AcqRel) == code {
            return;
        }
        let mut a = Attributes::new();
        a.insert("friendly_name".into(), json!(self.friendly_name));
        hass.set_state(self.entity_id.clone(), state, a);
    }
}

impl Switch for SwitchEntity {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.link.is_available() && self.present.load(Ordering::Acquire)
    }
    fn is_on(&self) -> bool {
        self.is_on.load(Ordering::Acquire)
    }
    fn turn(&self, on: bool) -> BoxFuture<'_> {
        let link = self.link.clone();
        let eid = self.entity_id.clone();
        let id = self.id;
        Box::pin(async move {
            link.call(&eid, "Switch.Set", Some(json!({"id": id, "on": on})))
                .await
        })
    }
}

// ---------------------------------------------------------------------------
// Light entities (switch-as-light, dimmer, cct, rgb, rgbw, rgbcct)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LightKind {
    SwitchAsLight,
    Dimmer,
    Cct,
    Rgb,
    Rgbw,
    RgbCct,
}

impl LightKind {
    fn rpc_component(self) -> &'static str {
        match self {
            Self::SwitchAsLight => "Switch",
            Self::Dimmer => "Light",
            Self::Cct => "CCT",
            Self::Rgb => "RGB",
            Self::Rgbw => "RGBW",
            Self::RgbCct => "RGBCCT",
        }
    }

    fn capabilities(self) -> Capabilities {
        match self {
            Self::SwitchAsLight => Capabilities {
                modes: Modes::new([ColorMode::Onoff]),
                features: 0,
                effect_list: None,
            },
            Self::Dimmer => Capabilities {
                modes: Modes::new([ColorMode::Brightness]),
                features: light::FEATURE_TRANSITION,
                effect_list: None,
            },
            Self::Cct => Capabilities {
                modes: Modes::new([ColorMode::ColorTemp]),
                features: light::FEATURE_TRANSITION,
                effect_list: None,
            },
            Self::Rgb => Capabilities {
                modes: Modes::new([ColorMode::Rgb]),
                features: light::FEATURE_TRANSITION,
                effect_list: None,
            },
            Self::Rgbw => Capabilities {
                modes: Modes::new([ColorMode::Rgbw]),
                features: light::FEATURE_TRANSITION,
                effect_list: None,
            },
            Self::RgbCct => Capabilities {
                modes: Modes::new([ColorMode::ColorTemp, ColorMode::Rgb]),
                features: light::FEATURE_TRANSITION,
                effect_list: None,
            },
        }
    }
}

struct LightEntity {
    entity_id: EntityId,
    key: String,
    id: u32,
    kind: LightKind,
    friendly_name: String,
    caps: Capabilities,
    min_kelvin: i64,
    max_kelvin: i64,
    link: Arc<Link>,
    present: AtomicBool,
    state: RwLock<LightState>,
}

impl LightEntity {
    fn compute_state(&self, status: &Map<String, Value>) -> LightState {
        let comp = status.get(&self.key);
        let on = comp
            .and_then(|s| s.get("output"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let brightness = comp
            .and_then(|s| s.get("brightness"))
            .and_then(Value::as_f64)
            .map(percentage_to_brightness);
        let ct = comp.and_then(|s| s.get("ct")).and_then(Value::as_i64);
        let rgb = comp
            .and_then(|s| s.get("rgb"))
            .and_then(Value::as_array)
            .filter(|a| a.len() >= 3)
            .and_then(|a| Some([a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?]));
        let white = comp.and_then(|s| s.get("white")).and_then(Value::as_f64);
        let mode_str = comp.and_then(|s| s.get("mode")).and_then(Value::as_str);

        let color_mode = match self.kind {
            LightKind::SwitchAsLight => Some(ColorMode::Onoff),
            LightKind::Dimmer => Some(ColorMode::Brightness),
            LightKind::Cct => Some(ColorMode::ColorTemp),
            LightKind::Rgb => Some(ColorMode::Rgb),
            LightKind::Rgbw => Some(ColorMode::Rgbw),
            LightKind::RgbCct => Some(if mode_str == Some("cct") {
                ColorMode::ColorTemp
            } else {
                ColorMode::Rgb
            }),
        };

        LightState {
            on,
            color_mode,
            brightness: if self.kind == LightKind::SwitchAsLight {
                None
            } else {
                brightness
            },
            color_temp_kelvin: match self.kind {
                LightKind::Cct => ct,
                LightKind::RgbCct if mode_str == Some("cct") => ct,
                _ => None,
            },
            min_color_temp_kelvin: self.min_kelvin,
            max_color_temp_kelvin: self.max_kelvin,
            rgb_color: match self.kind {
                LightKind::Rgb => rgb,
                LightKind::RgbCct if mode_str != Some("cct") => rgb,
                _ => None,
            },
            rgbw_color: match (self.kind, rgb, white) {
                (LightKind::Rgbw, Some([r, g, b]), Some(w)) => Some([r, g, b, w]),
                _ => None,
            },
            ..Default::default()
        }
    }

    fn write(&self, hass: &Hass, status: &Map<String, Value>, available: bool) {
        // Require a known boolean `output` in the merged status so a
        // telemetry-only delta (e.g. `apower`) for a recovering light never
        // publishes a false `off` state.
        let has_output = status
            .get(&self.key)
            .and_then(|c| c.get("output"))
            .and_then(Value::as_bool)
            .is_some();
        let effective_avail = available && has_output;
        self.present.store(has_output, Ordering::Release);
        let st = self.compute_state(status);
        *self.state.write() = st.clone();
        let mut a = light::attributes(&self.caps, &st, effective_avail);
        a.insert("friendly_name".into(), json!(self.friendly_name));
        a.insert("supported_features".into(), json!(self.caps.features));
        let state = if !effective_avail {
            "unavailable"
        } else if st.on {
            "on"
        } else {
            "off"
        };
        hass.set_state(self.entity_id.clone(), state, a);
    }
}

impl Light for LightEntity {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn capabilities(&self) -> Capabilities {
        self.caps.clone()
    }
    fn state(&self) -> LightState {
        self.state.read().clone()
    }
    fn available(&self) -> bool {
        self.link.is_available() && self.present.load(Ordering::Acquire)
    }
    fn turn_on(&self, params: Params) -> BoxFuture<'_> {
        let mut rpc = Map::new();
        rpc.insert("id".into(), json!(self.id));
        rpc.insert("on".into(), json!(true));

        if let Some(b) = params.brightness {
            rpc.insert("brightness".into(), json!(brightness_to_percentage(b)));
        }
        if let Some(ct) = params.color_temp_kelvin {
            rpc.insert("ct".into(), json!(ct));
        }
        if let Some(t) = params.transition {
            rpc.insert(
                "transition_duration".into(),
                json!(t.max(MIN_TRANSITION_SEC)),
            );
        }
        if let Some([r, g, b]) = params.rgb_color {
            rpc.insert("rgb".into(), json!([r, g, b]));
        }
        if let Some([r, g, b, w]) = params.rgbw_color {
            rpc.insert("rgb".into(), json!([r, g, b]));
            rpc.insert("white".into(), json!(w));
        }
        if self.kind == LightKind::RgbCct {
            if params.color_temp_kelvin.is_some() {
                rpc.insert("mode".into(), json!("cct"));
            } else if params.rgb_color.is_some() {
                rpc.insert("mode".into(), json!("rgb"));
            }
        }

        let method = format!("{}.Set", self.kind.rpc_component());
        let link = self.link.clone();
        let eid = self.entity_id.clone();
        Box::pin(async move { link.call(&eid, &method, Some(Value::Object(rpc))).await })
    }
    fn turn_off(&self, params: TurnOff) -> BoxFuture<'_> {
        let mut rpc = Map::new();
        rpc.insert("id".into(), json!(self.id));
        rpc.insert("on".into(), json!(false));
        if let Some(t) = params.transition {
            rpc.insert(
                "transition_duration".into(),
                json!(t.max(MIN_TRANSITION_SEC)),
            );
        }
        let method = format!("{}.Set", self.kind.rpc_component());
        let link = self.link.clone();
        let eid = self.entity_id.clone();
        Box::pin(async move { link.call(&eid, &method, Some(Value::Object(rpc))).await })
    }
}

// ---------------------------------------------------------------------------
// Cover entity
// ---------------------------------------------------------------------------

#[derive(Default, Clone)]
struct CoverSnapshot {
    state: String,
    pos_control: bool,
    current_pos: Option<u8>,
    slat_pos: Option<u8>,
    last_toggle_open: bool,
}

struct CoverEntity {
    entity_id: EntityId,
    key: String,
    id: u32,
    friendly_name: String,
    features: AtomicU32,
    link: Arc<Link>,
    present: AtomicBool,
    snap: RwLock<CoverSnapshot>,
}

impl CoverEntity {
    fn is_moving(&self) -> bool {
        let s = self.snap.read();
        s.state == "opening" || s.state == "closing"
    }

    fn write(&self, hass: &Hass, status: &Map<String, Value>, available: bool) {
        let comp = status.get(&self.key);
        let raw_state_opt = comp.and_then(|s| s.get("state")).and_then(Value::as_str);
        let raw_state = raw_state_opt.unwrap_or("stopped");
        let pos_control_opt = comp
            .and_then(|s| s.get("pos_control"))
            .and_then(Value::as_bool);
        if let Some(pc) = pos_control_opt {
            if pc {
                self.features
                    .fetch_or(cover::feature::SET_POSITION, Ordering::AcqRel);
            } else {
                self.features
                    .fetch_and(!cover::feature::SET_POSITION, Ordering::AcqRel);
            }
        }
        let pos_control = pos_control_opt.unwrap_or_else(|| {
            (self.features.load(Ordering::Acquire) & cover::feature::SET_POSITION) != 0
        });
        let current_pos = pos_control
            .then(|| {
                comp.and_then(|s| s.get("current_pos"))
                    .and_then(Value::as_u64)
                    .and_then(|p| u8::try_from(p).ok())
            })
            .flatten();
        let slat_pos = comp
            .and_then(|s| s.get("slat_pos"))
            .and_then(Value::as_u64)
            .and_then(|p| u8::try_from(p).ok());

        {
            let mut snap = self.snap.write();
            snap.state = raw_state.to_owned();
            snap.pos_control = pos_control;
            snap.current_pos = current_pos;
            snap.slat_pos = slat_pos;
            if raw_state == "opening" {
                snap.last_toggle_open = true;
            } else if raw_state == "closing" {
                snap.last_toggle_open = false;
            }
        }

        let effective_avail = available && raw_state_opt.is_some();
        self.present
            .store(raw_state_opt.is_some(), Ordering::Release);
        let features = self.features.load(Ordering::Acquire);
        let mut a = Attributes::new();
        if effective_avail {
            let is_closed = raw_state == "closed";
            a.insert("is_closed".into(), json!(is_closed));
            if let Some(pos) = current_pos {
                a.insert("current_position".into(), json!(pos));
            }
            if let Some(slat) = slat_pos {
                a.insert("current_tilt_position".into(), json!(slat));
            }
        }
        a.insert("device_class".into(), json!("shutter"));
        a.insert("friendly_name".into(), json!(self.friendly_name));
        a.insert("supported_features".into(), json!(features));

        let ha_state = if !effective_avail {
            "unavailable"
        } else {
            match raw_state {
                "opening" => "opening",
                "closing" => "closing",
                "closed" => "closed",
                _ => "open",
            }
        };
        hass.set_state(self.entity_id.clone(), ha_state, a);
    }
}

impl Cover for CoverEntity {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.link.is_available() && self.present.load(Ordering::Acquire)
    }
    fn supported_features(&self) -> u32 {
        self.features.load(Ordering::Acquire)
    }
    fn is_closed(&self) -> Option<bool> {
        Some(self.snap.read().state == "closed")
    }
    fn is_opening(&self) -> Option<bool> {
        Some(self.snap.read().state == "opening")
    }
    fn is_closing(&self) -> Option<bool> {
        Some(self.snap.read().state == "closing")
    }
    fn current_position(&self) -> Option<u8> {
        self.snap.read().current_pos
    }
    fn current_tilt_position(&self) -> Option<u8> {
        self.snap.read().slat_pos
    }
    fn last_toggle_direction_open(&self) -> bool {
        self.snap.read().last_toggle_open
    }
    fn open_cover(&self) -> BoxFuture<'_> {
        let link = self.link.clone();
        let eid = self.entity_id.clone();
        let id = self.id;
        Box::pin(async move {
            link.call_with_feature(
                &eid,
                "Cover.Open",
                Some(json!({"id": id})),
                cover::feature::OPEN,
            )
            .await
        })
    }
    fn close_cover(&self) -> BoxFuture<'_> {
        let link = self.link.clone();
        let eid = self.entity_id.clone();
        let id = self.id;
        Box::pin(async move {
            link.call_with_feature(
                &eid,
                "Cover.Close",
                Some(json!({"id": id})),
                cover::feature::CLOSE,
            )
            .await
        })
    }
    fn stop_cover(&self) -> BoxFuture<'_> {
        let link = self.link.clone();
        let eid = self.entity_id.clone();
        let id = self.id;
        Box::pin(async move {
            link.call_with_feature(
                &eid,
                "Cover.Stop",
                Some(json!({"id": id})),
                cover::feature::STOP,
            )
            .await
        })
    }
    fn set_cover_position(&self, position: u8) -> BoxFuture<'_> {
        let link = self.link.clone();
        let eid = self.entity_id.clone();
        let id = self.id;
        Box::pin(async move {
            link.call_with_feature(
                &eid,
                "Cover.GoToPosition",
                Some(json!({"id": id, "pos": position})),
                cover::feature::SET_POSITION,
            )
            .await
        })
    }
    fn open_cover_tilt(&self) -> BoxFuture<'_> {
        let link = self.link.clone();
        let eid = self.entity_id.clone();
        let id = self.id;
        Box::pin(async move {
            link.call_with_feature(
                &eid,
                "Cover.GoToPosition",
                Some(json!({"id": id, "slat_pos": 100})),
                cover::feature::OPEN_TILT,
            )
            .await
        })
    }
    fn close_cover_tilt(&self) -> BoxFuture<'_> {
        let link = self.link.clone();
        let eid = self.entity_id.clone();
        let id = self.id;
        Box::pin(async move {
            link.call_with_feature(
                &eid,
                "Cover.GoToPosition",
                Some(json!({"id": id, "slat_pos": 0})),
                cover::feature::CLOSE_TILT,
            )
            .await
        })
    }
    fn stop_cover_tilt(&self) -> BoxFuture<'_> {
        let link = self.link.clone();
        let eid = self.entity_id.clone();
        let id = self.id;
        Box::pin(async move {
            link.call_with_feature(
                &eid,
                "Cover.Stop",
                Some(json!({"id": id})),
                cover::feature::STOP_TILT,
            )
            .await
        })
    }
    fn set_cover_tilt_position(&self, tilt_position: u8) -> BoxFuture<'_> {
        let link = self.link.clone();
        let eid = self.entity_id.clone();
        let id = self.id;
        Box::pin(async move {
            link.call_with_feature(
                &eid,
                "Cover.GoToPosition",
                Some(json!({"id": id, "slat_pos": tilt_position})),
                cover::feature::SET_TILT_POSITION,
            )
            .await
        })
    }
}

// ---------------------------------------------------------------------------
// Restart Button entity
// ---------------------------------------------------------------------------

struct RebootButton {
    entity_id: EntityId,
    friendly_name: String,
    hass: Hass,
    link: Arc<Link>,
    last_press: Mutex<Option<String>>,
}

impl RebootButton {
    fn write(&self, available: bool, context: Option<Context>) {
        let mut a = Attributes::new();
        a.insert("device_class".into(), json!("restart"));
        a.insert("friendly_name".into(), json!(self.friendly_name));
        let state = if !available {
            "unavailable".to_owned()
        } else {
            self.last_press
                .lock()
                .clone()
                .unwrap_or_else(|| "unknown".to_owned())
        };
        self.hass
            .set_state_with_context(self.entity_id.clone(), state, a, context);
    }
}

impl Button for RebootButton {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.link.is_available()
    }
    fn press(&self, at: String, context: &Context) -> BoxFuture<'_> {
        *self.last_press.lock() = Some(at);
        self.write(true, Some(context.clone()));
        let link = self.link.clone();
        let eid = self.entity_id.clone();
        Box::pin(async move {
            link.call(&eid, "Shelly.Reboot", Some(json!({"delay_ms": 1000})))
                .await
        })
    }
}

// ---------------------------------------------------------------------------
// Input Event entity
// ---------------------------------------------------------------------------

struct InputEventEntity {
    entity_id: EntityId,
    input_id: u32,
    friendly_name: String,
    types: Vec<String>,
    last: LastEvent,
}

impl InputEventEntity {
    fn write(&self, hass: &Hass, available: bool) {
        let mut a = Attributes::new();
        a.insert("event_types".into(), json!(self.types));
        a.insert("device_class".into(), json!("button"));
        a.insert("friendly_name".into(), json!(self.friendly_name));
        let state = if available {
            self.last.attributes(&mut a);
            self.last.state()
        } else {
            "unavailable".into()
        };
        hass.set_state(self.entity_id.clone(), state, a);
    }
}

// ---------------------------------------------------------------------------
// Binary sensor entity
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum BinSensorValue {
    BoolSubKey(&'static str),
    ExternalPower,
    ErrorFlag(&'static str),
}

struct BinarySensorEntity {
    entity_id: EntityId,
    key: String,
    friendly_name: String,
    device_class: Option<&'static str>,
    kind: BinSensorValue,
    /// Set when a partial reload rebuilt `self.key` purely from push deltas
    /// without an explicit `"errors"` field, so `ErrorFlag` sensors stay
    /// `"unavailable"` rather than falsely clearing an active fault to `"off"`.
    errors_unknown: AtomicBool,
    last_written: AtomicU8,
}

impl BinarySensorEntity {
    fn write(&self, hass: &Hass, status: &Map<String, Value>, available: bool) {
        let comp = if available {
            status.get(&self.key)
        } else {
            None
        };
        let (code, state) = match comp {
            None => (WRITTEN_UNAVAILABLE, "unavailable"),
            Some(comp) => {
                // Require an explicit boolean for `BoolSubKey` (e.g. `flood:0.alarm`,
                // `smoke:0.alarm`, `input:0.state`) and `ExternalPower` so a partial
                // component snapshot (such as a `mute`-only push) never falsely
                // clears an active alarm to `off`. For `ErrorFlag`, keep reporting
                // `unavailable` while `errors_unknown` is set (delta-rebuilt
                // component without `errors`), clearing the flag once `errors` is
                // reported or a complete component snapshot arrives.
                let on_opt = match self.kind {
                    BinSensorValue::BoolSubKey(sk) => comp.get(sk).and_then(Value::as_bool),
                    BinSensorValue::ExternalPower => comp
                        .get("external")
                        .and_then(|e| e.get("present"))
                        .and_then(Value::as_bool),
                    BinSensorValue::ErrorFlag(flag) => {
                        if let Some(arr) = comp.get("errors").and_then(Value::as_array) {
                            self.errors_unknown.store(false, Ordering::Release);
                            Some(arr.iter().any(|v| v.as_str() == Some(flag)))
                        } else if self.errors_unknown.load(Ordering::Acquire) {
                            None
                        } else {
                            Some(false)
                        }
                    }
                };
                match on_opt {
                    Some(true) => (WRITTEN_ON, "on"),
                    Some(false) => (WRITTEN_OFF, "off"),
                    None => (WRITTEN_UNAVAILABLE, "unavailable"),
                }
            }
        };
        if self.last_written.swap(code, Ordering::AcqRel) == code {
            return;
        }
        let mut a = Attributes::new();
        if let Some(dc) = self.device_class {
            a.insert("device_class".into(), json!(dc));
        }
        a.insert("friendly_name".into(), json!(self.friendly_name));
        hass.set_state(self.entity_id.clone(), state, a);
    }
}

// ---------------------------------------------------------------------------
// Sensor entity
// ---------------------------------------------------------------------------

/// `components/sensor/const.py::UPTIME_DEFAULT_TOLERANCE_SECONDS`.
const UPTIME_DRIFT_TOLERANCE_SECS: i64 = 60;

#[derive(Clone, Copy)]
enum SensorExtract {
    Number(&'static str),
    Float(&'static str),
    /// Float reading that reports `unavailable` when the JSON field is `null`
    /// or missing (matching HA's `available=lambda status: status is not None`,
    /// used by Shelly Plus Uni `voltmeter`).
    FloatAvailable(&'static str),
    EnergyTotal(&'static str),
    EnergyConsumed,
    EnergyDirect(&'static str),
    NestedNumber(&'static str, &'static str),
    Temperature(&'static str, Option<&'static str>),
    Uptime,
    Enum(&'static str),
}

struct SensorEntity {
    entity_id: EntityId,
    key: String,
    friendly_name: String,
    device_class: Option<&'static str>,
    state_class: Option<&'static str>,
    unit: Option<String>,
    options: Option<&'static [&'static str]>,
    extract: SensorExtract,
    polling: bool,
    last_uptime: Mutex<Option<jiff::Timestamp>>,
}

/// Convert a native Shelly energy reading in Wh into any HA `EnergyConverter`
/// unit (`homeassistant/util/unit_conversion.py::EnergyConverter`).
fn convert_energy_from_wh(wh: f64, unit: &str) -> f64 {
    // Ratios relative to kWh (`EnergyConverter._UNIT_CONVERSION`), applied as
    // `(wh / 1000.0) * ratio` so `Wh -> kWh` matches `wh / 1000.0` exactly.
    let kwh = wh / 1000.0;
    match unit {
        "Wh" => wh,
        "kWh" => kwh,
        "mWh" => kwh * 1_000_000.0,
        "MWh" => kwh * 0.001,
        "GWh" => kwh * 1e-6,
        "TWh" => kwh * 1e-9,
        "J" => kwh * 3_600_000.0,
        "kJ" => kwh * 3600.0,
        "MJ" => kwh * 3.6,
        "GJ" => kwh * 0.0036,
        "cal" => kwh * 860_420.650_095_602_3,
        "kcal" => kwh * 860.420_650_095_602_2,
        "Mcal" => kwh * 0.860_420_650_095_602_2,
        "Gcal" => kwh * 0.000_860_420_650_095_602_2,
        _ => wh,
    }
}

fn format_json_number(v: &Value, force_float: bool) -> Option<String> {
    if force_float {
        return v.as_f64().map(ha_core::py::repr_float);
    }
    if let Some(i) = v.as_i64() {
        return Some(i.to_string());
    }
    if let Some(u) = v.as_u64() {
        return Some(u.to_string());
    }
    v.as_f64().map(ha_core::py::repr_float)
}

impl SensorEntity {
    fn write(&self, hass: &Hass, status: &Map<String, Value>, available: bool, fresh_uptime: bool) {
        let mut a = Attributes::new();
        if let Some(sc) = self.state_class {
            a.insert("state_class".into(), json!(sc));
        }
        if let Some(u) = &self.unit {
            a.insert("unit_of_measurement".into(), json!(u));
        }
        if let Some(opts) = self.options {
            a.insert("options".into(), json!(opts));
        }
        if let Some(dc) = self.device_class {
            a.insert("device_class".into(), json!(dc));
        }
        a.insert("friendly_name".into(), json!(self.friendly_name));

        let state = if !available {
            "unavailable".to_owned()
        } else {
            let comp = status.get(&self.key);
            let val: Option<String> = match self.extract {
                SensorExtract::Number(sk) => comp
                    .and_then(|c| c.get(sk))
                    .and_then(|v| format_json_number(v, false)),
                SensorExtract::Float(sk) => comp
                    .and_then(|c| c.get(sk))
                    .and_then(|v| format_json_number(v, true)),
                SensorExtract::FloatAvailable(sk) => {
                    match comp
                        .and_then(|c| c.get(sk))
                        .and_then(|v| format_json_number(v, true))
                    {
                        Some(v) => Some(v),
                        None => Some("unavailable".to_owned()),
                    }
                }
                SensorExtract::EnergyTotal(sk) => comp
                    .and_then(|c| c.get(sk))
                    .and_then(|o| o.get("total"))
                    .and_then(Value::as_f64)
                    .map(|wh| {
                        let unit = self.unit.as_deref().unwrap_or("Wh");
                        ha_core::py::repr_float(convert_energy_from_wh(wh, unit))
                    }),
                SensorExtract::EnergyConsumed => comp
                    .and_then(|c| {
                        let total = c.get("aenergy")?.get("total")?.as_f64()?;
                        let ret = c.get("ret_aenergy")?.get("total")?.as_f64()?;
                        Some(total - ret)
                    })
                    .map(|wh| {
                        let unit = self.unit.as_deref().unwrap_or("Wh");
                        ha_core::py::repr_float(convert_energy_from_wh(wh, unit))
                    }),
                SensorExtract::EnergyDirect(sk) => comp
                    .and_then(|c| c.get(sk))
                    .and_then(Value::as_f64)
                    .map(|wh| {
                        let unit = self.unit.as_deref().unwrap_or("Wh");
                        ha_core::py::repr_float(convert_energy_from_wh(wh, unit))
                    }),
                SensorExtract::NestedNumber(sk, inner) => comp
                    .and_then(|c| c.get(sk))
                    .and_then(|o| o.get(inner))
                    .and_then(|v| format_json_number(v, false)),
                SensorExtract::Temperature(sk, inner) => {
                    let raw = match inner {
                        Some(sub) => comp
                            .and_then(|c| c.get(sk))
                            .and_then(|o| o.get(sub))
                            .and_then(Value::as_f64),
                        None => comp.and_then(|c| c.get(sk)).and_then(Value::as_f64),
                    };
                    raw.map(|c| {
                        let unit = self.unit.as_deref().unwrap_or("°C");
                        ha_core::py::repr_float(crate::sensor::from_celsius(c, unit))
                    })
                }
                SensorExtract::Uptime => {
                    if fresh_uptime {
                        let candidate = comp
                            .and_then(|c| c.get("uptime"))
                            .and_then(Value::as_i64)
                            .and_then(|secs| {
                                hass.clock()
                                    .now()
                                    .checked_sub(jiff::SignedDuration::from_secs(secs))
                                    .ok()
                            });
                        let mut guard = self.last_uptime.lock();
                        let accepted = match (candidate, *guard) {
                            (Some(cand), Some(prev))
                                if cand.duration_since(prev).abs()
                                    < jiff::SignedDuration::from_secs(
                                        UPTIME_DRIFT_TOLERANCE_SECS,
                                    ) =>
                            {
                                Some(prev)
                            }
                            (Some(cand), _) => {
                                *guard = Some(cand);
                                Some(cand)
                            }
                            (None, _) => None,
                        };
                        accepted.map(ha_core::isoformat)
                    } else {
                        (*self.last_uptime.lock()).map(ha_core::isoformat)
                    }
                }
                SensorExtract::Enum(sk) => comp
                    .and_then(|c| c.get(sk))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            };
            val.unwrap_or_else(|| "unknown".to_owned())
        };
        hass.set_state(self.entity_id.clone(), state, a);
    }
}

// ---------------------------------------------------------------------------
// Sensor / binary sensor descriptor tables (HA 2026.6.1)
// ---------------------------------------------------------------------------

struct RpcSensorDef {
    id: &'static str,
    key: &'static str,
    sub_key: &'static str,
    name: &'static str,
    channel_translation: Option<&'static str>,
    translation_key: Option<&'static str>,
    device_class: Option<&'static str>,
    state_class: Option<&'static str>,
    unit: Option<&'static str>,
    suggested_unit: Option<&'static str>,
    precision: Option<i64>,
    entity_category: Option<&'static str>,
    disabled_by_default: bool,
    polling: bool,
    options: Option<&'static [&'static str]>,
    extract: SensorExtract,
    emeter_phase: Option<&'static str>,
}

const ILLUMINANCE_LEVELS: &[&str] = &["dark", "twilight", "bright"];

const RPC_SENSORS: &[RpcSensorDef] = &[
    // Power
    RpcSensorDef {
        id: "power",
        key: "switch",
        sub_key: "apower",
        name: "Power",
        channel_translation: Some("power"),
        translation_key: None,
        device_class: Some("power"),
        state_class: Some("measurement"),
        unit: Some("W"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("apower"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "power_light",
        key: "light",
        sub_key: "apower",
        name: "Power",
        channel_translation: Some("power"),
        translation_key: None,
        device_class: Some("power"),
        state_class: Some("measurement"),
        unit: Some("W"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("apower"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "power_pm1",
        key: "pm1",
        sub_key: "apower",
        name: "Power",
        channel_translation: Some("power"),
        translation_key: None,
        device_class: Some("power"),
        state_class: Some("measurement"),
        unit: Some("W"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("apower"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "power_em1",
        key: "em1",
        sub_key: "act_power",
        name: "Power",
        channel_translation: Some("power"),
        translation_key: None,
        device_class: Some("power"),
        state_class: Some("measurement"),
        unit: Some("W"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("act_power"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "power_cct",
        key: "cct",
        sub_key: "apower",
        name: "Power",
        channel_translation: Some("power"),
        translation_key: None,
        device_class: Some("power"),
        state_class: Some("measurement"),
        unit: Some("W"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("apower"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "power_rgb",
        key: "rgb",
        sub_key: "apower",
        name: "Power",
        channel_translation: Some("power"),
        translation_key: None,
        device_class: Some("power"),
        state_class: Some("measurement"),
        unit: Some("W"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("apower"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "power_rgbw",
        key: "rgbw",
        sub_key: "apower",
        name: "Power",
        channel_translation: Some("power"),
        translation_key: None,
        device_class: Some("power"),
        state_class: Some("measurement"),
        unit: Some("W"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("apower"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "power_rgbcct",
        key: "rgbcct",
        sub_key: "apower",
        name: "Power",
        channel_translation: Some("power"),
        translation_key: None,
        device_class: Some("power"),
        state_class: Some("measurement"),
        unit: Some("W"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("apower"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "total_act_power",
        key: "em",
        sub_key: "total_act_power",
        name: "Power",
        channel_translation: None,
        translation_key: None,
        device_class: Some("power"),
        state_class: Some("measurement"),
        unit: Some("W"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("total_act_power"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "a_act_power",
        key: "em",
        sub_key: "a_act_power",
        name: "Power",
        channel_translation: None,
        translation_key: None,
        device_class: Some("power"),
        state_class: Some("measurement"),
        unit: Some("W"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("a_act_power"),
        emeter_phase: Some("A"),
    },
    RpcSensorDef {
        id: "b_act_power",
        key: "em",
        sub_key: "b_act_power",
        name: "Power",
        channel_translation: None,
        translation_key: None,
        device_class: Some("power"),
        state_class: Some("measurement"),
        unit: Some("W"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("b_act_power"),
        emeter_phase: Some("B"),
    },
    RpcSensorDef {
        id: "c_act_power",
        key: "em",
        sub_key: "c_act_power",
        name: "Power",
        channel_translation: None,
        translation_key: None,
        device_class: Some("power"),
        state_class: Some("measurement"),
        unit: Some("W"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("c_act_power"),
        emeter_phase: Some("C"),
    },
    // Apparent power (`em`, `em1`)
    RpcSensorDef {
        id: "a_aprt_power",
        key: "em",
        sub_key: "a_aprt_power",
        name: "Apparent power",
        channel_translation: None,
        translation_key: None,
        device_class: Some("apparent_power"),
        state_class: Some("measurement"),
        unit: Some("VA"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("a_aprt_power"),
        emeter_phase: Some("A"),
    },
    RpcSensorDef {
        id: "b_aprt_power",
        key: "em",
        sub_key: "b_aprt_power",
        name: "Apparent power",
        channel_translation: None,
        translation_key: None,
        device_class: Some("apparent_power"),
        state_class: Some("measurement"),
        unit: Some("VA"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("b_aprt_power"),
        emeter_phase: Some("B"),
    },
    RpcSensorDef {
        id: "c_aprt_power",
        key: "em",
        sub_key: "c_aprt_power",
        name: "Apparent power",
        channel_translation: None,
        translation_key: None,
        device_class: Some("apparent_power"),
        state_class: Some("measurement"),
        unit: Some("VA"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("c_aprt_power"),
        emeter_phase: Some("C"),
    },
    RpcSensorDef {
        id: "aprt_power_em1",
        key: "em1",
        sub_key: "aprt_power",
        name: "Apparent power",
        channel_translation: Some("apparent_power"),
        translation_key: None,
        device_class: Some("apparent_power"),
        state_class: Some("measurement"),
        unit: Some("VA"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("aprt_power"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "total_aprt_power",
        key: "em",
        sub_key: "total_aprt_power",
        name: "Apparent power",
        channel_translation: None,
        translation_key: None,
        device_class: Some("apparent_power"),
        state_class: Some("measurement"),
        unit: Some("VA"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("total_aprt_power"),
        emeter_phase: None,
    },
    // Power factor (`em`, `em1`)
    RpcSensorDef {
        id: "pf_em1",
        key: "em1",
        sub_key: "pf",
        name: "Power factor",
        channel_translation: Some("power_factor"),
        translation_key: None,
        device_class: Some("power_factor"),
        state_class: Some("measurement"),
        unit: None,
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("pf"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "a_pf",
        key: "em",
        sub_key: "a_pf",
        name: "Power factor",
        channel_translation: None,
        translation_key: None,
        device_class: Some("power_factor"),
        state_class: Some("measurement"),
        unit: None,
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("a_pf"),
        emeter_phase: Some("A"),
    },
    RpcSensorDef {
        id: "b_pf",
        key: "em",
        sub_key: "b_pf",
        name: "Power factor",
        channel_translation: None,
        translation_key: None,
        device_class: Some("power_factor"),
        state_class: Some("measurement"),
        unit: None,
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("b_pf"),
        emeter_phase: Some("B"),
    },
    RpcSensorDef {
        id: "c_pf",
        key: "em",
        sub_key: "c_pf",
        name: "Power factor",
        channel_translation: None,
        translation_key: None,
        device_class: Some("power_factor"),
        state_class: Some("measurement"),
        unit: None,
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("c_pf"),
        emeter_phase: Some("C"),
    },
    // Energy
    RpcSensorDef {
        id: "energy",
        key: "switch",
        sub_key: "aenergy",
        name: "Energy",
        channel_translation: Some("energy"),
        translation_key: None,
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyTotal("aenergy"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "ret_energy",
        key: "switch",
        sub_key: "ret_aenergy",
        name: "Energy returned",
        channel_translation: Some("energy_returned"),
        translation_key: Some("energy_returned"),
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyTotal("ret_aenergy"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "consumed_energy_switch",
        key: "switch",
        sub_key: "ret_aenergy",
        name: "Energy consumed",
        channel_translation: Some("energy_consumed"),
        translation_key: Some("energy_consumed"),
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyConsumed,
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "energy_light",
        key: "light",
        sub_key: "aenergy",
        name: "Energy",
        channel_translation: Some("energy"),
        translation_key: None,
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyTotal("aenergy"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "energy_pm1",
        key: "pm1",
        sub_key: "aenergy",
        name: "Energy",
        channel_translation: Some("energy"),
        translation_key: None,
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyTotal("aenergy"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "ret_energy_pm1",
        key: "pm1",
        sub_key: "ret_aenergy",
        name: "Energy returned",
        channel_translation: Some("energy_returned"),
        translation_key: Some("energy_returned"),
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyTotal("ret_aenergy"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "consumed_energy_pm1",
        key: "pm1",
        sub_key: "ret_aenergy",
        name: "Energy consumed",
        channel_translation: Some("energy_consumed"),
        translation_key: Some("energy_consumed"),
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyConsumed,
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "energy_cct",
        key: "cct",
        sub_key: "aenergy",
        name: "Energy",
        channel_translation: Some("energy"),
        translation_key: None,
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyTotal("aenergy"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "energy_rgb",
        key: "rgb",
        sub_key: "aenergy",
        name: "Energy",
        channel_translation: Some("energy"),
        translation_key: None,
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyTotal("aenergy"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "energy_rgbw",
        key: "rgbw",
        sub_key: "aenergy",
        name: "Energy",
        channel_translation: Some("energy"),
        translation_key: None,
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyTotal("aenergy"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "energy_rgbcct",
        key: "rgbcct",
        sub_key: "aenergy",
        name: "Energy",
        channel_translation: Some("energy"),
        translation_key: None,
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyTotal("aenergy"),
        emeter_phase: None,
    },
    // Pro 3EM / Pro EM50 energy meters (`emdata` / `em1data`)
    RpcSensorDef {
        id: "total_act",
        key: "emdata",
        sub_key: "total_act",
        name: "Energy",
        channel_translation: None,
        translation_key: None,
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyDirect("total_act"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "total_act_energy",
        key: "em1data",
        sub_key: "total_act_energy",
        name: "Energy",
        channel_translation: None,
        translation_key: None,
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyDirect("total_act_energy"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "a_total_act_energy",
        key: "emdata",
        sub_key: "a_total_act_energy",
        name: "Energy",
        channel_translation: None,
        translation_key: None,
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyDirect("a_total_act_energy"),
        emeter_phase: Some("A"),
    },
    RpcSensorDef {
        id: "b_total_act_energy",
        key: "emdata",
        sub_key: "b_total_act_energy",
        name: "Energy",
        channel_translation: None,
        translation_key: None,
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyDirect("b_total_act_energy"),
        emeter_phase: Some("B"),
    },
    RpcSensorDef {
        id: "c_total_act_energy",
        key: "emdata",
        sub_key: "c_total_act_energy",
        name: "Energy",
        channel_translation: None,
        translation_key: None,
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyDirect("c_total_act_energy"),
        emeter_phase: Some("C"),
    },
    RpcSensorDef {
        id: "total_act_ret",
        key: "emdata",
        sub_key: "total_act_ret",
        name: "Energy returned",
        channel_translation: None,
        translation_key: Some("energy_returned"),
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyDirect("total_act_ret"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "total_act_ret_energy",
        key: "em1data",
        sub_key: "total_act_ret_energy",
        name: "Energy returned",
        channel_translation: None,
        translation_key: Some("energy_returned"),
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyDirect("total_act_ret_energy"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "a_total_act_ret_energy",
        key: "emdata",
        sub_key: "a_total_act_ret_energy",
        name: "Energy returned",
        channel_translation: None,
        translation_key: Some("energy_returned"),
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyDirect("a_total_act_ret_energy"),
        emeter_phase: Some("A"),
    },
    RpcSensorDef {
        id: "b_total_act_ret_energy",
        key: "emdata",
        sub_key: "b_total_act_ret_energy",
        name: "Energy returned",
        channel_translation: None,
        translation_key: Some("energy_returned"),
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyDirect("b_total_act_ret_energy"),
        emeter_phase: Some("B"),
    },
    RpcSensorDef {
        id: "c_total_act_ret_energy",
        key: "emdata",
        sub_key: "c_total_act_ret_energy",
        name: "Energy returned",
        channel_translation: None,
        translation_key: Some("energy_returned"),
        device_class: Some("energy"),
        state_class: Some("total_increasing"),
        unit: Some("Wh"),
        suggested_unit: Some("kWh"),
        precision: Some(2),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::EnergyDirect("c_total_act_ret_energy"),
        emeter_phase: Some("C"),
    },
    // Voltage (disabled by default in HA)
    RpcSensorDef {
        id: "voltage",
        key: "switch",
        sub_key: "voltage",
        name: "Voltage",
        channel_translation: Some("voltage"),
        translation_key: None,
        device_class: Some("voltage"),
        state_class: Some("measurement"),
        unit: Some("V"),
        suggested_unit: None,
        precision: Some(1),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("voltage"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "voltage_light",
        key: "light",
        sub_key: "voltage",
        name: "Voltage",
        channel_translation: Some("voltage"),
        translation_key: None,
        device_class: Some("voltage"),
        state_class: Some("measurement"),
        unit: Some("V"),
        suggested_unit: None,
        precision: Some(1),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("voltage"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "voltage_cct",
        key: "cct",
        sub_key: "voltage",
        name: "Voltage",
        channel_translation: Some("voltage"),
        translation_key: None,
        device_class: Some("voltage"),
        state_class: Some("measurement"),
        unit: Some("V"),
        suggested_unit: None,
        precision: Some(1),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("voltage"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "voltage_rgb",
        key: "rgb",
        sub_key: "voltage",
        name: "Voltage",
        channel_translation: Some("voltage"),
        translation_key: None,
        device_class: Some("voltage"),
        state_class: Some("measurement"),
        unit: Some("V"),
        suggested_unit: None,
        precision: Some(1),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("voltage"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "voltage_rgbw",
        key: "rgbw",
        sub_key: "voltage",
        name: "Voltage",
        channel_translation: Some("voltage"),
        translation_key: None,
        device_class: Some("voltage"),
        state_class: Some("measurement"),
        unit: Some("V"),
        suggested_unit: None,
        precision: Some(1),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("voltage"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "voltage_pm1",
        key: "pm1",
        sub_key: "voltage",
        name: "Voltage",
        channel_translation: Some("voltage"),
        translation_key: None,
        device_class: Some("voltage"),
        state_class: Some("measurement"),
        unit: Some("V"),
        suggested_unit: None,
        precision: Some(1),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("voltage"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "voltage_em1",
        key: "em1",
        sub_key: "voltage",
        name: "Voltage",
        channel_translation: Some("voltage"),
        translation_key: None,
        device_class: Some("voltage"),
        state_class: Some("measurement"),
        unit: Some("V"),
        suggested_unit: None,
        precision: Some(1),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("voltage"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "a_voltage",
        key: "em",
        sub_key: "a_voltage",
        name: "Voltage",
        channel_translation: None,
        translation_key: None,
        device_class: Some("voltage"),
        state_class: Some("measurement"),
        unit: Some("V"),
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("a_voltage"),
        emeter_phase: Some("A"),
    },
    RpcSensorDef {
        id: "b_voltage",
        key: "em",
        sub_key: "b_voltage",
        name: "Voltage",
        channel_translation: None,
        translation_key: None,
        device_class: Some("voltage"),
        state_class: Some("measurement"),
        unit: Some("V"),
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("b_voltage"),
        emeter_phase: Some("B"),
    },
    RpcSensorDef {
        id: "c_voltage",
        key: "em",
        sub_key: "c_voltage",
        name: "Voltage",
        channel_translation: None,
        translation_key: None,
        device_class: Some("voltage"),
        state_class: Some("measurement"),
        unit: Some("V"),
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("c_voltage"),
        emeter_phase: Some("C"),
    },
    // Current (disabled by default in HA)
    RpcSensorDef {
        id: "current",
        key: "switch",
        sub_key: "current",
        name: "Current",
        channel_translation: Some("current"),
        translation_key: None,
        device_class: Some("current"),
        state_class: Some("measurement"),
        unit: Some("A"),
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("current"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "current_light",
        key: "light",
        sub_key: "current",
        name: "Current",
        channel_translation: Some("current"),
        translation_key: None,
        device_class: Some("current"),
        state_class: Some("measurement"),
        unit: Some("A"),
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("current"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "current_cct",
        key: "cct",
        sub_key: "current",
        name: "Current",
        channel_translation: Some("current"),
        translation_key: None,
        device_class: Some("current"),
        state_class: Some("measurement"),
        unit: Some("A"),
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("current"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "current_rgb",
        key: "rgb",
        sub_key: "current",
        name: "Current",
        channel_translation: Some("current"),
        translation_key: None,
        device_class: Some("current"),
        state_class: Some("measurement"),
        unit: Some("A"),
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("current"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "current_rgbw",
        key: "rgbw",
        sub_key: "current",
        name: "Current",
        channel_translation: Some("current"),
        translation_key: None,
        device_class: Some("current"),
        state_class: Some("measurement"),
        unit: Some("A"),
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("current"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "current_pm1",
        key: "pm1",
        sub_key: "current",
        name: "Current",
        channel_translation: Some("current"),
        translation_key: None,
        device_class: Some("current"),
        state_class: Some("measurement"),
        unit: Some("A"),
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("current"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "current_em1",
        key: "em1",
        sub_key: "current",
        name: "Current",
        channel_translation: Some("current"),
        translation_key: None,
        device_class: Some("current"),
        state_class: Some("measurement"),
        unit: Some("A"),
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("current"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "a_current",
        key: "em",
        sub_key: "a_current",
        name: "Current",
        channel_translation: None,
        translation_key: None,
        device_class: Some("current"),
        state_class: Some("measurement"),
        unit: Some("A"),
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("a_current"),
        emeter_phase: Some("A"),
    },
    RpcSensorDef {
        id: "b_current",
        key: "em",
        sub_key: "b_current",
        name: "Current",
        channel_translation: None,
        translation_key: None,
        device_class: Some("current"),
        state_class: Some("measurement"),
        unit: Some("A"),
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("b_current"),
        emeter_phase: Some("B"),
    },
    RpcSensorDef {
        id: "c_current",
        key: "em",
        sub_key: "c_current",
        name: "Current",
        channel_translation: None,
        translation_key: None,
        device_class: Some("current"),
        state_class: Some("measurement"),
        unit: Some("A"),
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("c_current"),
        emeter_phase: Some("C"),
    },
    RpcSensorDef {
        id: "n_current",
        key: "em",
        sub_key: "n_current",
        name: "Neutral current",
        channel_translation: None,
        translation_key: Some("neutral_current"),
        device_class: Some("current"),
        state_class: Some("measurement"),
        unit: Some("A"),
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("n_current"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "total_current",
        key: "em",
        sub_key: "total_current",
        name: "Current",
        channel_translation: None,
        translation_key: None,
        device_class: Some("current"),
        state_class: Some("measurement"),
        unit: Some("A"),
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Float("total_current"),
        emeter_phase: None,
    },
    // Frequency (disabled by default in HA)
    RpcSensorDef {
        id: "freq",
        key: "switch",
        sub_key: "freq",
        name: "Frequency",
        channel_translation: Some("frequency"),
        translation_key: None,
        device_class: Some("frequency"),
        state_class: Some("measurement"),
        unit: Some("Hz"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Number("freq"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "freq_pm1",
        key: "pm1",
        sub_key: "freq",
        name: "Frequency",
        channel_translation: Some("frequency"),
        translation_key: None,
        device_class: Some("frequency"),
        state_class: Some("measurement"),
        unit: Some("Hz"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Number("freq"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "freq_em1",
        key: "em1",
        sub_key: "freq",
        name: "Frequency",
        channel_translation: Some("frequency"),
        translation_key: None,
        device_class: Some("frequency"),
        state_class: Some("measurement"),
        unit: Some("Hz"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Number("freq"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "a_freq",
        key: "em",
        sub_key: "a_freq",
        name: "Frequency",
        channel_translation: None,
        translation_key: None,
        device_class: Some("frequency"),
        state_class: Some("measurement"),
        unit: Some("Hz"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Number("a_freq"),
        emeter_phase: Some("A"),
    },
    RpcSensorDef {
        id: "b_freq",
        key: "em",
        sub_key: "b_freq",
        name: "Frequency",
        channel_translation: None,
        translation_key: None,
        device_class: Some("frequency"),
        state_class: Some("measurement"),
        unit: Some("Hz"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Number("b_freq"),
        emeter_phase: Some("B"),
    },
    RpcSensorDef {
        id: "c_freq",
        key: "em",
        sub_key: "c_freq",
        name: "Frequency",
        channel_translation: None,
        translation_key: None,
        device_class: Some("frequency"),
        state_class: Some("measurement"),
        unit: Some("Hz"),
        suggested_unit: None,
        precision: Some(0),
        entity_category: None,
        disabled_by_default: true,
        polling: false,
        options: None,
        extract: SensorExtract::Number("c_freq"),
        emeter_phase: Some("C"),
    },
    // Internal device temperatures (disabled by default, polling)
    RpcSensorDef {
        id: "temperature",
        key: "switch",
        sub_key: "temperature",
        name: "Temperature",
        channel_translation: Some("temperature"),
        translation_key: None,
        device_class: Some("temperature"),
        state_class: Some("measurement"),
        unit: Some("°C"),
        suggested_unit: None,
        precision: Some(1),
        entity_category: Some("diagnostic"),
        disabled_by_default: true,
        polling: true,
        options: None,
        extract: SensorExtract::Temperature("temperature", Some("tC")),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "temperature_light",
        key: "light",
        sub_key: "temperature",
        name: "Temperature",
        channel_translation: Some("temperature"),
        translation_key: None,
        device_class: Some("temperature"),
        state_class: Some("measurement"),
        unit: Some("°C"),
        suggested_unit: None,
        precision: Some(1),
        entity_category: Some("diagnostic"),
        disabled_by_default: true,
        polling: true,
        options: None,
        extract: SensorExtract::Temperature("temperature", Some("tC")),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "temperature_cct",
        key: "cct",
        sub_key: "temperature",
        name: "Temperature",
        channel_translation: Some("temperature"),
        translation_key: None,
        device_class: Some("temperature"),
        state_class: Some("measurement"),
        unit: Some("°C"),
        suggested_unit: None,
        precision: Some(1),
        entity_category: Some("diagnostic"),
        disabled_by_default: true,
        polling: true,
        options: None,
        extract: SensorExtract::Temperature("temperature", Some("tC")),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "temperature_rgb",
        key: "rgb",
        sub_key: "temperature",
        name: "Temperature",
        channel_translation: Some("temperature"),
        translation_key: None,
        device_class: Some("temperature"),
        state_class: Some("measurement"),
        unit: Some("°C"),
        suggested_unit: None,
        precision: Some(1),
        entity_category: Some("diagnostic"),
        disabled_by_default: true,
        polling: true,
        options: None,
        extract: SensorExtract::Temperature("temperature", Some("tC")),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "temperature_rgbw",
        key: "rgbw",
        sub_key: "temperature",
        name: "Temperature",
        channel_translation: Some("temperature"),
        translation_key: None,
        device_class: Some("temperature"),
        state_class: Some("measurement"),
        unit: Some("°C"),
        suggested_unit: None,
        precision: Some(1),
        entity_category: Some("diagnostic"),
        disabled_by_default: true,
        polling: true,
        options: None,
        extract: SensorExtract::Temperature("temperature", Some("tC")),
        emeter_phase: None,
    },
    // Voltmeter (Shelly Plus Uni / Add-On, enabled by default in HA)
    RpcSensorDef {
        id: "voltmeter",
        key: "voltmeter",
        sub_key: "voltage",
        name: "Voltmeter",
        channel_translation: None,
        translation_key: Some("voltmeter"),
        device_class: Some("voltage"),
        state_class: Some("measurement"),
        unit: Some("V"),
        suggested_unit: None,
        precision: Some(2),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::FloatAvailable("voltage"),
        emeter_phase: None,
    },
    // External / standalone sensors
    RpcSensorDef {
        id: "temperature_tc",
        key: "temperature",
        sub_key: "tC",
        name: "Temperature",
        channel_translation: Some("temperature"),
        translation_key: None,
        device_class: Some("temperature"),
        state_class: Some("measurement"),
        unit: Some("°C"),
        suggested_unit: None,
        precision: Some(1),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Temperature("tC", None),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "humidity_rh",
        key: "humidity",
        sub_key: "rh",
        name: "Humidity",
        channel_translation: Some("humidity"),
        translation_key: None,
        device_class: Some("humidity"),
        state_class: Some("measurement"),
        unit: Some("%"),
        suggested_unit: None,
        precision: Some(1),
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("rh"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "illuminance",
        key: "illuminance",
        sub_key: "lux",
        name: "Illuminance",
        channel_translation: None,
        translation_key: None,
        device_class: Some("illuminance"),
        state_class: Some("measurement"),
        unit: Some("lx"),
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::Number("lux"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "illuminance_illumination",
        key: "illuminance",
        sub_key: "illumination",
        name: "Illuminance level",
        channel_translation: None,
        translation_key: Some("illuminance_level"),
        device_class: Some("enum"),
        state_class: None,
        unit: None,
        suggested_unit: None,
        precision: None,
        entity_category: None,
        disabled_by_default: false,
        polling: false,
        options: Some(ILLUMINANCE_LEVELS),
        extract: SensorExtract::Enum("illumination"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "battery",
        key: "devicepower",
        sub_key: "battery",
        name: "Battery",
        channel_translation: None,
        translation_key: None,
        device_class: Some("battery"),
        state_class: Some("measurement"),
        unit: Some("%"),
        suggested_unit: None,
        precision: None,
        entity_category: Some("diagnostic"),
        disabled_by_default: false,
        polling: false,
        options: None,
        extract: SensorExtract::NestedNumber("battery", "percent"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "rssi",
        key: "wifi",
        sub_key: "rssi",
        name: "Signal strength",
        channel_translation: None,
        translation_key: None,
        device_class: Some("signal_strength"),
        state_class: Some("measurement"),
        unit: Some("dBm"),
        suggested_unit: None,
        precision: None,
        entity_category: Some("diagnostic"),
        disabled_by_default: true,
        polling: true,
        options: None,
        extract: SensorExtract::Number("rssi"),
        emeter_phase: None,
    },
    RpcSensorDef {
        id: "uptime",
        key: "sys",
        sub_key: "uptime",
        name: "Uptime",
        channel_translation: None,
        translation_key: None,
        device_class: Some("uptime"),
        state_class: None,
        unit: None,
        suggested_unit: None,
        precision: None,
        entity_category: Some("diagnostic"),
        disabled_by_default: true,
        polling: true,
        options: None,
        extract: SensorExtract::Uptime,
        emeter_phase: None,
    },
];

// ---------------------------------------------------------------------------
// Container owning all entities for one Shelly config entry
// ---------------------------------------------------------------------------

pub struct DeviceEntities {
    components: Arc<Components>,
    entry_id: String,
    pref_disable_new: bool,
    pub link: Arc<Link>,
    main_device_id: Option<String>,
    hostname: String,
    switches: Vec<Arc<SwitchEntity>>,
    lights: Vec<Arc<LightEntity>>,
    covers: Vec<Arc<CoverEntity>>,
    reboot: Option<Arc<RebootButton>>,
    events: Vec<InputEventEntity>,
    binary_sensors: Vec<BinarySensorEntity>,
    sensors: Vec<SensorEntity>,
    all_ids: Vec<EntityId>,
}

impl DeviceEntities {
    pub fn new(
        components: Arc<Components>,
        entry_id: String,
        title: String,
        pref_disable_new: bool,
    ) -> Self {
        Self {
            components,
            entry_id,
            pref_disable_new,
            link: Arc::new(Link::new(title)),
            main_device_id: None,
            hostname: String::new(),
            switches: Vec::new(),
            lights: Vec::new(),
            covers: Vec::new(),
            reboot: None,
            events: Vec::new(),
            binary_sensors: Vec::new(),
            sensors: Vec::new(),
            all_ids: Vec::new(),
        }
    }

    pub fn has_polling_sensors(&self) -> bool {
        self.sensors.iter().any(|s| s.polling)
    }

    /// Revalidate that a queued or retried RPC action's target entity is still
    /// registered, its component is present, and it still supports the specific
    /// feature that admitted it.
    ///
    /// When `require_push_healthy` is `true` (new command admission), also
    /// requires the shared push-coordinator health (`self.link.is_available()`)
    /// to be healthy. When `false` (in-flight 401 auth retry), allows an
    /// already-dispatched RPC to retry within its original deadline even if a
    /// *different* command's timeout marked push health unhealthy (matching
    /// `aioshelly`).
    pub fn can_dispatch_action(
        &self,
        entity_id: &EntityId,
        method: &str,
        required_feature: u32,
        require_push_healthy: bool,
    ) -> bool {
        if require_push_healthy && !self.link.is_available() {
            return false;
        }
        self.switches.iter().any(|s| {
            s.entity_id == *entity_id && s.present.load(Ordering::Acquire) && method == "Switch.Set"
        }) || self.lights.iter().any(|l| {
            l.entity_id == *entity_id
                && l.present.load(Ordering::Acquire)
                && method.strip_suffix(".Set") == Some(l.kind.rpc_component())
        }) || self.covers.iter().any(|c| {
            c.entity_id == *entity_id
                && c.present.load(Ordering::Acquire)
                && (c.supported_features() & required_feature) == required_feature
        }) || self
            .reboot
            .as_ref()
            .is_some_and(|b| b.entity_id == *entity_id && method == "Shelly.Reboot")
    }

    pub fn can_dispatch_command(&self, cmd: &RpcCommand) -> bool {
        self.can_dispatch_action(&cmd.entity_id, &cmd.method, cmd.required_feature, true)
    }

    pub fn can_retry_action(
        &self,
        entity_id: &EntityId,
        method: &str,
        required_feature: u32,
    ) -> bool {
        self.can_dispatch_action(entity_id, method, required_feature, false)
    }

    pub fn for_each_moving_cover(&self, mut f: impl FnMut(u32)) {
        for c in &self.covers {
            if c.is_moving() {
                f(c.id);
            }
        }
    }

    pub fn is_cover_moving(&self, cover_id: u32) -> bool {
        self.covers
            .iter()
            .any(|c| c.id == cover_id && c.is_moving())
    }

    /// Refresh cover entity states and moving flags directly from `status`
    /// ONLY for covers that currently have an active movement-polling task
    /// (`c.is_moving() && !skip_ids.contains(&c.id)`). Idle and suspended
    /// covers keep diagnostic `Shelly.GetStatus` updates in the shared cache
    /// until the next push-coordinator callback (matching HA 2026.6.1).
    /// Always refreshes cached cover motion/position snapshots for written
    /// covers while gating published availability on `self.link.is_available()`.
    pub fn write_active_covers(&self, status: &Map<String, Value>, skip_ids: &[u32]) {
        let available = self.link.is_available();
        let hass = self.components.hass();
        for c in &self.covers {
            if !c.is_moving() || skip_ids.contains(&c.id) {
                continue;
            }
            c.write(hass, status, available);
        }
    }

    /// Refresh a single cover entity's state and moving flag from `status`
    /// (used when a push-coordinator update re-arms a previously suspended
    /// cover so any diagnostic state cached while suspended is published).
    pub fn write_cover(&self, status: &Map<String, Value>, cover_id: u32) {
        let available = self.link.is_available();
        let hass = self.components.hass();
        for c in &self.covers {
            if c.id == cover_id {
                c.write(hass, status, available);
            }
        }
    }

    fn clear_components(&mut self) {
        let switches = self.components.switches();
        for s in self.switches.drain(..) {
            switches.remove(&s.entity_id);
        }
        let lights = self.components.lights();
        for l in self.lights.drain(..) {
            lights.remove(&l.entity_id);
        }
        let covers = self.components.covers();
        for c in self.covers.drain(..) {
            covers.remove(&c.entity_id);
        }
        let buttons = self.components.buttons();
        if let Some(b) = self.reboot.take() {
            buttons.remove(&b.entity_id);
        }
        self.events.clear();
        self.binary_sensors.clear();
        self.sensors.clear();
    }

    pub fn has_unknown_error_sensors(&self) -> bool {
        self.binary_sensors
            .iter()
            .any(|bs| bs.errors_unknown.load(Ordering::Acquire))
    }

    /// Clear `errors_unknown` and (when push-coordinator health is available)
    /// republish any `ErrorFlag` binary sensors whose component received a
    /// complete object in a diagnostic `Shelly.GetStatus` reply.
    pub fn resolve_unknown_errors_for_keys(
        &self,
        status: &Map<String, Value>,
        complete_keys: &[smol_str::SmolStr],
    ) {
        if complete_keys.is_empty() {
            return;
        }
        let available = self.link.is_available();
        let hass = self.components.hass();
        for bs in &self.binary_sensors {
            if bs.errors_unknown.load(Ordering::Acquire)
                && complete_keys.iter().any(|k| k.as_str() == bs.key)
            {
                bs.errors_unknown.store(false, Ordering::Release);
                if available {
                    bs.write(hass, status, true);
                }
            }
        }
    }

    /// Set up or refresh all devices and entities from an initial RPC snapshot
    /// or live `config_changed` reload. Uses `stable_mac` (from config entry
    /// `unique_id`, matching HA's `ShellyCoordinatorBase.mac`) so case-only MAC
    /// spelling differences in RPC replies never split entity identity.
    /// `partial_error_components` lists component keys rebuilt solely from
    /// delta fields without `"errors"` during a partial reload, so their
    /// `ErrorFlag` binary sensors report `"unavailable"` until fault state is
    /// known. Preserves live button/event state and surviving sensor/binary-sensor
    /// subscriptions for components transiently omitted from a partial snapshot,
    /// and removes/unregisters retired entities.
    pub fn on_connect(
        &mut self,
        host: &str,
        port: u16,
        stable_mac: &str,
        snap: &InitSnapshot,
        partial_error_components: &[smol_str::SmolStr],
    ) {
        let mut prev_reboot = self.reboot.take();
        if let Some(b) = &prev_reboot {
            self.components.buttons().remove(&b.entity_id);
        }
        let mut prev_events: HashMap<EntityId, LastEvent> = self
            .events
            .drain(..)
            .map(|e| (e.entity_id, e.last))
            .collect();
        let prev_covers = std::mem::take(&mut self.covers);
        for c in &prev_covers {
            self.components.covers().remove(&c.entity_id);
        }
        let prev_binary_sensors = std::mem::take(&mut self.binary_sensors);
        let prev_sensors = std::mem::take(&mut self.sensors);
        let old_ids: HashSet<EntityId> = self.all_ids.drain(..).collect();

        self.clear_components();
        self.hostname = snap.hostname().to_owned();
        self.link.set_device_name(snap.device_name());

        let hass = self.components.hass().clone();
        let Some(registry) = self.components.registry().cloned() else {
            if let Some(b) = prev_reboot {
                hass.restore().unregister(&hass, b.entity_id.as_str());
            }
            for eid in prev_events.into_keys() {
                hass.restore().unregister(&hass, eid.as_str());
            }
            for eid in old_ids {
                hass.remove_state(&eid);
            }
            return;
        };

        let mac = stable_mac;
        // Migrate legacy HA Shelly RPC unique_ids before registering entities
        // (matching HA 2026.6.1 `async_migrate_rpc_sensor_description_unique_ids`
        // and `button.py::async_migrate_unique_ids`).
        migrate_rpc_entity_unique_ids(&registry, &self.entry_id, mac);

        let mut devs =
            RegisteredDevices::setup(&registry, &self.entry_id, host, port, stable_mac, snap);
        self.main_device_id = Some(devs.main.id.clone());
        let config = &snap.config;
        let status = &snap.status;

        // 1. Relay switches (`switch:*`, excluded if cover mode, light consumption type, or thermostat relay).
        // Enumerate across both `status` and `config` so a channel declared in
        // config but omitted from a cold-start or partial status snapshot still
        // registers its handler (initially unavailable) and recovers on push.
        for key in config_or_status_keys(config, status, "switch") {
            if !key.starts_with("switch:") {
                continue;
            }
            // Keep configured relay switches registered even when a partial
            // status object has only telemetry (e.g. `apower`) without `output`;
            // `SwitchEntity::write` holds them `unavailable` until `output` arrives.
            if !config.contains_key(&key)
                && status.get(&key).and_then(|s| s.get("output")).is_none()
            {
                continue;
            }
            if is_exclude_from_relay(config, status, &key) {
                remove_shelly_entity(&hass, &registry, "switch", &format!("{mac}-{key}"));
                continue;
            }
            let Some(id) = rpc_key_id(&key) else { continue };
            let dev = devs.for_key(&registry, &self.entry_id, config, status, Some(&key), None);
            let orig_name = channel_name(config, status, &key);
            let row = register_entity(
                &hass,
                &registry,
                &self.entry_id,
                self.pref_disable_new,
                EntitySpec {
                    domain: "switch",
                    unique_id: format!("{mac}-{key}"),
                    device: dev.clone(),
                    original_name: orig_name,
                    device_class: None,
                    entity_category: None,
                    unit: None,
                    suggested_unit: None,
                    precision: None,
                    disabled_by_default: false,
                    translation_key: None,
                    capabilities: None,
                },
            );
            if row.disabled_by.is_some() {
                continue;
            }
            let Ok(eid) = EntityId::parse(&row.entity_id) else {
                continue;
            };
            let ent = Arc::new(SwitchEntity {
                entity_id: eid.clone(),
                key,
                id,
                friendly_name: friendly_name(&dev, &row),
                link: self.link.clone(),
                is_on: AtomicBool::new(false),
                present: AtomicBool::new(false),
                last_written: AtomicU8::new(WRITTEN_UNSET),
            });
            self.components.switches().add(ent.clone());
            self.switches.push(ent);
            self.all_ids.push(eid);
        }

        // 2. Lights (`switch` as light, `light`, `cct`, `rgb`, `rgbw`, `rgbcct`)
        let light_specs: &[(&str, LightKind)] = &[
            ("switch", LightKind::SwitchAsLight),
            ("light", LightKind::Dimmer),
            ("cct", LightKind::Cct),
            ("rgb", LightKind::Rgb),
            ("rgbw", LightKind::Rgbw),
            ("rgbcct", LightKind::RgbCct),
        ];
        for &(comp_key, kind) in light_specs {
            for key in config_or_status_keys(config, status, comp_key) {
                if !key.starts_with(&format!("{comp_key}:")) {
                    continue;
                }
                // Keep configured light controls registered even when a partial
                // status object has only telemetry (e.g. `apower`) without `output`;
                // `LightEntity::write` holds them `unavailable` until `output` arrives.
                if !config.contains_key(&key)
                    && status.get(&key).and_then(|s| s.get("output")).is_none()
                {
                    continue;
                }
                let Some(id) = rpc_key_id(&key) else { continue };
                if kind == LightKind::SwitchAsLight && !is_channel_type_light(config, id) {
                    remove_shelly_entity(&hass, &registry, "light", &format!("{mac}-{key}"));
                    continue;
                }
                let dev = devs.for_key(&registry, &self.entry_id, config, status, Some(&key), None);
                let orig_name = channel_name(config, status, &key);
                let row = register_entity(
                    &hass,
                    &registry,
                    &self.entry_id,
                    self.pref_disable_new,
                    EntitySpec {
                        domain: "light",
                        unique_id: format!("{mac}-{key}"),
                        device: dev.clone(),
                        original_name: orig_name,
                        device_class: None,
                        entity_category: None,
                        unit: None,
                        suggested_unit: None,
                        precision: None,
                        disabled_by_default: false,
                        translation_key: None,
                        capabilities: None,
                    },
                );
                if row.disabled_by.is_some() {
                    continue;
                }
                let Ok(eid) = EntityId::parse(&row.entity_id) else {
                    continue;
                };
                let (min_kelvin, max_kelvin) = if kind == LightKind::Cct {
                    config
                        .get(&key)
                        .and_then(|c| c.get("ct_range"))
                        .and_then(Value::as_array)
                        .filter(|a| a.len() >= 2)
                        .and_then(|a| Some((a[0].as_i64()?, a[1].as_i64()?)))
                        .unwrap_or((KELVIN_MIN, KELVIN_MAX))
                } else {
                    (KELVIN_MIN, KELVIN_MAX)
                };
                let ent = Arc::new(LightEntity {
                    entity_id: eid.clone(),
                    key,
                    id,
                    kind,
                    friendly_name: friendly_name(&dev, &row),
                    caps: kind.capabilities(),
                    min_kelvin,
                    max_kelvin,
                    link: self.link.clone(),
                    present: AtomicBool::new(false),
                    state: RwLock::new(LightState::default()),
                });
                self.components.lights().add(ent.clone());
                self.lights.push(ent);
                self.all_ids.push(eid);
            }
        }

        // 3. Covers (`cover:*`)
        for key in config_or_status_keys(config, status, "cover") {
            let Some(id) = rpc_key_id(&key) else { continue };
            let dev = devs.for_key(&registry, &self.entry_id, config, status, Some(&key), None);
            let orig_name = channel_name(config, status, &key);
            let row = register_entity(
                &hass,
                &registry,
                &self.entry_id,
                self.pref_disable_new,
                EntitySpec {
                    domain: "cover",
                    unique_id: format!("{mac}-{key}"),
                    device: dev.clone(),
                    original_name: orig_name,
                    device_class: Some("shutter"),
                    entity_category: None,
                    unit: None,
                    suggested_unit: None,
                    precision: None,
                    disabled_by_default: false,
                    translation_key: None,
                    capabilities: None,
                },
            );
            if row.disabled_by.is_some() {
                continue;
            }
            let Ok(eid) = EntityId::parse(&row.entity_id) else {
                continue;
            };
            let mut features = cover::feature::OPEN | cover::feature::CLOSE | cover::feature::STOP;
            let has_pos_control = match status
                .get(&key)
                .and_then(|s| s.get("pos_control"))
                .and_then(Value::as_bool)
            {
                Some(pc) => pc,
                None => prev_covers.iter().any(|c| {
                    c.key == key && (c.supported_features() & cover::feature::SET_POSITION) != 0
                }),
            };
            if has_pos_control {
                features |= cover::feature::SET_POSITION;
            }
            if config
                .get(&key)
                .and_then(|c| c.get("slat"))
                .and_then(|s| s.get("enable"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                features |= cover::feature::OPEN_TILT
                    | cover::feature::CLOSE_TILT
                    | cover::feature::STOP_TILT
                    | cover::feature::SET_TILT_POSITION;
            }
            let ent = Arc::new(CoverEntity {
                entity_id: eid.clone(),
                key,
                id,
                friendly_name: friendly_name(&dev, &row),
                features: AtomicU32::new(features),
                link: self.link.clone(),
                present: AtomicBool::new(false),
                snap: RwLock::new(CoverSnapshot::default()),
            });
            self.components.covers().add(ent.clone());
            self.covers.push(ent);
            self.all_ids.push(eid);
        }

        // 4. Restart button (non-sleeping devices)
        if snap.sleep_period() == 0 {
            let dev = devs.main.clone();
            let row = register_entity(
                &hass,
                &registry,
                &self.entry_id,
                self.pref_disable_new,
                EntitySpec {
                    domain: "button",
                    unique_id: format!("{mac}-reboot"),
                    device: dev.clone(),
                    original_name: Some("Restart".to_owned()),
                    device_class: Some("restart"),
                    entity_category: Some("config"),
                    unit: None,
                    suggested_unit: None,
                    precision: None,
                    disabled_by_default: false,
                    translation_key: None,
                    capabilities: None,
                },
            );
            if row.disabled_by.is_none()
                && let Ok(eid) = EntityId::parse(&row.entity_id)
            {
                let live_press = prev_reboot
                    .take_if(|b| b.entity_id == eid)
                    .map(|b| b.last_press.lock().clone());
                let last_press = match live_press {
                    Some(lp) => {
                        hass.restore().register(eid.as_str(), None);
                        lp
                    }
                    None => button::restore(&hass, &eid),
                };
                let btn = Arc::new(RebootButton {
                    entity_id: eid.clone(),
                    friendly_name: friendly_name(&dev, &row),
                    hass: hass.clone(),
                    link: self.link.clone(),
                    last_press: Mutex::new(last_press),
                });
                self.components.buttons().add(btn.clone());
                self.reboot = Some(btn);
                self.all_ids.push(eid);
            }
        }
        if let Some(old_btn) = prev_reboot {
            hass.restore().unregister(&hass, old_btn.entity_id.as_str());
        }

        // 5. Input event entities (`input:*` where `type == "button"`)
        let input_count = num_channels(config, status, "input");
        for key in config_or_status_keys(config, status, "input") {
            if !is_momentary_input(config, &key) {
                remove_shelly_entity(&hass, &registry, "event", &format!("{mac}-{key}"));
                continue;
            }
            let Some(input_id) = rpc_key_id(&key) else {
                continue;
            };
            let dev = devs.main.clone();
            let orig_name = if let Some(custom) = custom_name(config, &key) {
                custom.to_owned()
            } else if input_count > 1 {
                format!("Input {input_id}")
            } else {
                "Input ".to_owned()
            };
            let types: Vec<String> = RPC_INPUT_EVENT_TYPES
                .iter()
                .map(|s| (*s).to_owned())
                .collect();
            let row = register_entity(
                &hass,
                &registry,
                &self.entry_id,
                self.pref_disable_new,
                EntitySpec {
                    domain: "event",
                    unique_id: format!("{mac}-{key}"),
                    device: dev.clone(),
                    original_name: Some(orig_name),
                    device_class: Some("button"),
                    entity_category: None,
                    unit: None,
                    suggested_unit: None,
                    precision: None,
                    disabled_by_default: false,
                    translation_key: Some("input".to_owned()),
                    capabilities: Some(json!({"event_types": types})),
                },
            );
            if row.disabled_by.is_some() {
                continue;
            }
            let Ok(eid) = EntityId::parse(&row.entity_id) else {
                continue;
            };
            let last = prev_events
                .remove(&eid)
                .unwrap_or_else(|| LastEvent::register(&hass, &eid));
            self.events.push(InputEventEntity {
                entity_id: eid.clone(),
                input_id,
                friendly_name: friendly_name(&dev, &row),
                types,
                last,
            });
            self.all_ids.push(eid);
        }
        for retired_eid in prev_events.into_keys() {
            hass.restore().unregister(&hass, retired_eid.as_str());
        }

        // 6. Binary sensors
        self.register_binary_sensors(&hass, &registry, &mut devs, mac, config, status);
        // Preserve live binary-sensor subscriptions for components transiently
        // omitted or carrying only a subset of fields in a partial status
        // snapshot while the component remains declared in config and is not
        // excluded by config-based removal conditions (e.g., input switched to
        // button mode).
        let reg_snap = registry.snapshot();
        for bs in prev_binary_sensors {
            if !self.all_ids.contains(&bs.entity_id)
                && !(bs.key.starts_with("input:") && is_momentary_input(config, &bs.key))
                && component_still_present(config, status, &bs.key)
                && reg_snap
                    .entities
                    .iter()
                    .any(|r| r.entity_id == bs.entity_id.as_str() && r.disabled_by.is_none())
            {
                bs.errors_unknown.store(
                    matches!(bs.kind, BinSensorValue::ErrorFlag(_))
                        && (!status.contains_key(&bs.key)
                            || partial_error_components
                                .iter()
                                .any(|k| k.as_str() == bs.key)),
                    Ordering::Release,
                );
                bs.last_written.store(WRITTEN_UNSET, Ordering::Release);
                self.all_ids.push(bs.entity_id.clone());
                self.binary_sensors.push(bs);
            }
        }
        drop(reg_snap);
        if !partial_error_components.is_empty() {
            for bs in &self.binary_sensors {
                if matches!(bs.kind, BinSensorValue::ErrorFlag(_))
                    && partial_error_components
                        .iter()
                        .any(|k| k.as_str() == bs.key)
                {
                    bs.errors_unknown.store(true, Ordering::Release);
                }
            }
        }

        // 7. Sensors
        self.register_sensors(&hass, &registry, &mut devs, mac, config, status);
        // Preserve live sensor subscriptions for components transiently omitted
        // or carrying only a subset of fields in a partial status snapshot
        // (e.g. `switch:0` rebuilt from an interleaved `output: true` push
        // without `apower`, or `emdata:0` while `em:0` remains present) so
        // subsequent NotifyStatus pushes update the same entity ID immediately.
        let reg_snap = registry.snapshot();
        for sensor in prev_sensors {
            if !self.all_ids.contains(&sensor.entity_id)
                && !(sensor.key == "wifi" && is_wifi_stations_disabled(config, "wifi"))
                && component_still_present(config, status, &sensor.key)
                && reg_snap
                    .entities
                    .iter()
                    .any(|r| r.entity_id == sensor.entity_id.as_str() && r.disabled_by.is_none())
            {
                self.all_ids.push(sensor.entity_id.clone());
                self.sensors.push(sensor);
            }
        }
        drop(reg_snap);

        // Sweep orphaned registry rows whose authoritatively enumerated static
        // component keys disappeared (e.g. profile switch or changing component
        // IDs across reconnects), keeping registry growth strictly bounded
        // while preserving imported dynamic/virtual components.
        for platform in [
            "switch",
            "cover",
            "event",
            "light",
            "binary_sensor",
            "sensor",
        ] {
            remove_orphaned_entities(&hass, &registry, &self.entry_id, platform, config, status);
        }
        // Detach Shelly sub-devices left with no registry entities (counting
        // disabled entities too), matching HA 2026.6.1 `remove_empty_sub_devices`.
        remove_empty_sub_devices(&registry, &self.entry_id);

        // Remove state machine entries for any entities retired on reconnect/reload.
        if !old_ids.is_empty() {
            let new_ids: HashSet<&EntityId> = self.all_ids.iter().collect();
            for retired in old_ids {
                if !new_ids.contains(&retired) {
                    hass.remove_state(&retired);
                }
            }
        }

        self.link.set_available(true);
        self.write_all(status, true);
    }

    fn register_binary_sensors(
        &mut self,
        hass: &Hass,
        registry: &ha_registry::Registry,
        devs: &mut RegisteredDevices,
        mac: &str,
        config: &Map<String, Value>,
        status: &Map<String, Value>,
    ) {
        // Non-button inputs (`input:*` with `state`). Enumerate across both
        // `config` and `status` so an input switched to `type == "button"` in
        // config removes its obsolete switch-mode binary sensor even when
        // `input:*` is omitted from a partial reload status snapshot.
        for key in config_or_status_keys(config, status, "input") {
            if is_momentary_input(config, &key) {
                remove_shelly_entity(
                    hass,
                    registry,
                    "binary_sensor",
                    &format!("{mac}-{key}-input"),
                );
                continue;
            }
            if status.get(&key).and_then(|s| s.get("state")).is_none() {
                continue;
            }
            let (_, _, id_str) = split_rpc_key(&key);
            let dev = devs.main.clone();
            let (orig_name, trans_key) = if let Some(custom) = custom_name(config, &key) {
                (custom.to_owned(), Some("input".to_owned()))
            } else {
                (
                    format!("Input {id_str}"),
                    Some("input_with_number".to_owned()),
                )
            };
            self.add_binary_sensor(
                hass,
                registry,
                EntitySpec {
                    domain: "binary_sensor",
                    unique_id: format!("{mac}-{key}-input"),
                    device: dev,
                    original_name: Some(orig_name),
                    device_class: Some("power"),
                    entity_category: None,
                    unit: None,
                    suggested_unit: None,
                    precision: None,
                    disabled_by_default: false,
                    translation_key: trans_key,
                    capabilities: None,
                },
                key,
                Some("power"),
                BinSensorValue::BoolSubKey("state"),
            );
        }

        // Switch/cover power-monitoring error flags (`overtemp`, `overpower`, `overvoltage`, `overcurrent`)
        let error_defs: &[(&str, &str, &str, &str)] = &[
            ("overcurrent", "overcurrent", "Overcurrent", "overcurrent"),
            ("overtemp", "overheating", "Overheating", "overtemp"),
            ("overpower", "overpowering", "Overpowering", "overpower"),
            ("overvoltage", "overvoltage", "Overvoltage", "overvoltage"),
        ];
        for key in key_instances(status, "switch", false) {
            // Mirror HA 2026.6.1 `entity.py:199-204` + `binary_sensor.py:240-275`:
            // register relay fault sensors whenever `errors` is present in status
            // (sub_key), falling back to `apower is not None` (`supported`).
            let has_errors_or_apower = status.get(&key).is_some_and(|s| {
                s.get("errors").is_some() || s.get("apower").is_some_and(|v| !v.is_null())
            });
            if !has_errors_or_apower {
                continue;
            }
            let dev = devs.for_key(registry, &self.entry_id, config, status, Some(&key), None);
            let ch = channel_name(config, status, &key);
            for &(attr, tkey, base_name, flag) in error_defs {
                let (orig_name, translation_key) = match &ch {
                    Some(c) => (
                        format!("{c} {}", base_name.to_ascii_lowercase()),
                        Some(format!("{tkey}_with_channel_name")),
                    ),
                    None => (base_name.to_owned(), Some(tkey.to_owned())),
                };
                self.add_binary_sensor(
                    hass,
                    registry,
                    EntitySpec {
                        domain: "binary_sensor",
                        unique_id: format!("{mac}-{key}-{attr}"),
                        device: dev.clone(),
                        original_name: Some(orig_name),
                        device_class: Some("problem"),
                        entity_category: Some("diagnostic"),
                        unit: None,
                        suggested_unit: None,
                        precision: None,
                        disabled_by_default: false,
                        translation_key,
                        capabilities: None,
                    },
                    key.clone(),
                    Some("problem"),
                    BinSensorValue::ErrorFlag(flag),
                );
            }
        }

        // Cloud connected (disabled by default)
        if status
            .get("cloud")
            .and_then(|s| s.get("connected"))
            .is_some()
        {
            self.add_binary_sensor(
                hass,
                registry,
                EntitySpec {
                    domain: "binary_sensor",
                    unique_id: format!("{mac}-cloud-cloud"),
                    device: devs.main.clone(),
                    original_name: Some("Cloud".to_owned()),
                    device_class: Some("connectivity"),
                    entity_category: Some("diagnostic"),
                    unit: None,
                    suggested_unit: None,
                    precision: None,
                    disabled_by_default: true,
                    translation_key: Some("cloud".to_owned()),
                    capabilities: None,
                },
                "cloud".to_owned(),
                Some("connectivity"),
                BinSensorValue::BoolSubKey("connected"),
            );
        }

        // Restart required (disabled by default)
        if status
            .get("sys")
            .and_then(|s| s.get("restart_required"))
            .is_some()
        {
            self.add_binary_sensor(
                hass,
                registry,
                EntitySpec {
                    domain: "binary_sensor",
                    unique_id: format!("{mac}-sys-restart"),
                    device: devs.main.clone(),
                    original_name: Some("Restart required".to_owned()),
                    device_class: Some("problem"),
                    entity_category: Some("diagnostic"),
                    unit: None,
                    suggested_unit: None,
                    precision: None,
                    disabled_by_default: true,
                    translation_key: Some("restart_required".to_owned()),
                    capabilities: None,
                },
                "sys".to_owned(),
                Some("problem"),
                BinSensorValue::BoolSubKey("restart_required"),
            );
        }

        // External power (`devicepower:*`)
        for key in key_instances(status, "devicepower", false) {
            if status.get(&key).and_then(|s| s.get("external")).is_some() {
                self.add_binary_sensor(
                    hass,
                    registry,
                    EntitySpec {
                        domain: "binary_sensor",
                        unique_id: format!("{mac}-{key}-external_power"),
                        device: devs.main.clone(),
                        original_name: Some("External power".to_owned()),
                        device_class: Some("power"),
                        entity_category: Some("diagnostic"),
                        unit: None,
                        suggested_unit: None,
                        precision: None,
                        disabled_by_default: false,
                        translation_key: Some("external_power".to_owned()),
                        capabilities: None,
                    },
                    key,
                    Some("power"),
                    BinSensorValue::ExternalPower,
                );
            }
        }

        // Smoke (`smoke:*`)
        for key in key_instances(status, "smoke", false) {
            if status.get(&key).and_then(|s| s.get("alarm")).is_some() {
                let ch = channel_name(config, status, &key);
                let (orig_name, translation_key) = match ch {
                    Some(c) => (
                        format!("{c} smoke"),
                        Some("smoke_with_channel_name".to_owned()),
                    ),
                    None => ("Smoke".to_owned(), None),
                };
                self.add_binary_sensor(
                    hass,
                    registry,
                    EntitySpec {
                        domain: "binary_sensor",
                        unique_id: format!("{mac}-{key}-smoke"),
                        device: devs.main.clone(),
                        original_name: Some(orig_name),
                        device_class: Some("smoke"),
                        entity_category: None,
                        unit: None,
                        suggested_unit: None,
                        precision: None,
                        disabled_by_default: false,
                        translation_key,
                        capabilities: None,
                    },
                    key,
                    Some("smoke"),
                    BinSensorValue::BoolSubKey("alarm"),
                );
            }
        }

        // Flood (`flood:*`)
        for key in key_instances(status, "flood", false) {
            let ch = channel_name(config, status, &key);
            if status.get(&key).and_then(|s| s.get("alarm")).is_some() {
                let (orig_name, translation_key) = match &ch {
                    Some(c) => (
                        format!("{c} flood"),
                        Some("flood_with_channel_name".to_owned()),
                    ),
                    None => ("Flood".to_owned(), Some("flood".to_owned())),
                };
                self.add_binary_sensor(
                    hass,
                    registry,
                    EntitySpec {
                        domain: "binary_sensor",
                        unique_id: format!("{mac}-{key}-flood"),
                        device: devs.main.clone(),
                        original_name: Some(orig_name),
                        device_class: Some("moisture"),
                        entity_category: None,
                        unit: None,
                        suggested_unit: None,
                        precision: None,
                        disabled_by_default: false,
                        translation_key,
                        capabilities: None,
                    },
                    key.clone(),
                    Some("moisture"),
                    BinSensorValue::BoolSubKey("alarm"),
                );
            }
            if status.get(&key).and_then(|s| s.get("mute")).is_some() {
                let (orig_name, translation_key) = match &ch {
                    Some(c) => (
                        format!("{c} mute"),
                        Some("mute_with_channel_name".to_owned()),
                    ),
                    None => ("Mute".to_owned(), Some("mute".to_owned())),
                };
                self.add_binary_sensor(
                    hass,
                    registry,
                    EntitySpec {
                        domain: "binary_sensor",
                        unique_id: format!("{mac}-{key}-mute"),
                        device: devs.main.clone(),
                        original_name: Some(orig_name),
                        device_class: None,
                        entity_category: Some("diagnostic"),
                        unit: None,
                        suggested_unit: None,
                        precision: None,
                        disabled_by_default: false,
                        translation_key,
                        capabilities: None,
                    },
                    key,
                    None,
                    BinSensorValue::BoolSubKey("mute"),
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn add_binary_sensor(
        &mut self,
        hass: &Hass,
        registry: &ha_registry::Registry,
        spec: EntitySpec<'_>,
        key: String,
        device_class: Option<&'static str>,
        kind: BinSensorValue,
    ) {
        let dev = spec.device.clone();
        let row = register_entity(hass, registry, &self.entry_id, self.pref_disable_new, spec);
        if row.disabled_by.is_some() {
            return;
        }
        let Ok(eid) = EntityId::parse(&row.entity_id) else {
            return;
        };
        self.binary_sensors.push(BinarySensorEntity {
            entity_id: eid.clone(),
            key,
            friendly_name: friendly_name(&dev, &row),
            device_class,
            kind,
            errors_unknown: AtomicBool::new(false),
            last_written: AtomicU8::new(WRITTEN_UNSET),
        });
        self.all_ids.push(eid);
    }

    fn register_sensors(
        &mut self,
        hass: &Hass,
        registry: &ha_registry::Registry,
        devs: &mut RegisteredDevices,
        mac: &str,
        config: &Map<String, Value>,
        status: &Map<String, Value>,
    ) {
        for def in RPC_SENSORS {
            for key in key_instances(status, def.key, false) {
                let Some(comp) = status.get(&key).and_then(Value::as_object) else {
                    continue;
                };
                if !comp.contains_key(def.sub_key) {
                    continue;
                }
                // Removal conditions matching HA 2026.6.1
                let remove_uid = || {
                    remove_shelly_entity(
                        hass,
                        registry,
                        "sensor",
                        &format!("{mac}-{key}-{}", def.id),
                    );
                };
                if def.id == "rssi" && is_wifi_stations_disabled(config, &key) {
                    remove_uid();
                    continue;
                }
                if def.id == "battery" && comp.get("battery").is_none_or(Value::is_null) {
                    remove_uid();
                    continue;
                }
                if def.id == "n_current" && comp.get("n_current").is_none_or(Value::is_null) {
                    remove_uid();
                    continue;
                }
                if matches!(def.id, "ret_energy" | "consumed_energy_switch")
                    && comp.get("ret_aenergy").is_none_or(Value::is_null)
                {
                    remove_uid();
                    continue;
                }
                if matches!(def.id, "temperature_tc" | "humidity_rh")
                    && comp
                        .get("errors")
                        .and_then(Value::as_array)
                        .is_some_and(|e| {
                            e.iter()
                                .any(|v| v.as_str() == Some("Sensor driver missing from firmware"))
                        })
                {
                    remove_uid();
                    continue;
                }

                let dev = devs.for_key(
                    registry,
                    &self.entry_id,
                    config,
                    status,
                    Some(&key),
                    def.emeter_phase,
                );
                let ch = channel_name(config, status, &key);
                let (orig_name, translation_key) = match (&ch, def.channel_translation) {
                    (Some(c), Some(ct)) => (
                        format!("{c} {}", def.name.to_ascii_lowercase()),
                        Some(format!("{ct}_with_channel_name")),
                    ),
                    _ => (def.name.to_owned(), def.translation_key.map(str::to_owned)),
                };

                let row = register_entity(
                    hass,
                    registry,
                    &self.entry_id,
                    self.pref_disable_new,
                    EntitySpec {
                        domain: "sensor",
                        unique_id: format!("{mac}-{key}-{}", def.id),
                        device: dev.clone(),
                        original_name: Some(orig_name),
                        device_class: def.device_class,
                        entity_category: def.entity_category,
                        unit: def.unit,
                        suggested_unit: def.suggested_unit,
                        precision: def.precision,
                        disabled_by_default: def.disabled_by_default,
                        translation_key,
                        capabilities: None,
                    },
                );
                if row.disabled_by.is_some() {
                    continue;
                }
                let Ok(eid) = EntityId::parse(&row.entity_id) else {
                    continue;
                };
                let effective_unit =
                    if def.device_class == Some("temperature") && def.unit == Some("°C") {
                        Some(crate::sensor::state_unit(hass, Some(&row)).to_owned())
                    } else {
                        row.unit_of_measurement
                            .clone()
                            .or_else(|| def.suggested_unit.or(def.unit).map(str::to_owned))
                    };
                self.sensors.push(SensorEntity {
                    entity_id: eid.clone(),
                    key,
                    friendly_name: friendly_name(&dev, &row),
                    device_class: def.device_class,
                    state_class: def.state_class,
                    unit: effective_unit,
                    options: def.options,
                    extract: def.extract,
                    polling: def.polling,
                    last_uptime: Mutex::new(None),
                });
                self.all_ids.push(eid);
            }
        }
    }

    /// Write current state of every enabled entity from `status` (used on
    /// connect/reload and disconnect).
    pub fn write_all(&self, status: &Map<String, Value>, available: bool) {
        let hass = self.components.hass();
        for s in &self.switches {
            s.write(hass, status, available);
        }
        for l in &self.lights {
            l.write(hass, status, available);
        }
        for c in &self.covers {
            c.write(hass, status, available);
        }
        if let Some(b) = &self.reboot {
            b.write(available, None);
        }
        for ev in &self.events {
            ev.write(hass, available);
        }
        for bs in &self.binary_sensors {
            bs.write(hass, status, available);
        }
        for s in &self.sensors {
            s.write(hass, status, available, available);
        }
    }

    /// Write all push-coordinator entities from a `NotifyFullStatus` push,
    /// leaving polling-coordinator sensors (`s.polling == true`) managed
    /// solely by the polling path. Also restores push-coordinator availability
    /// if a prior command reply timeout had marked it unhealthy.
    pub fn write_push(&self, status: &Map<String, Value>) {
        let was_available = self.link.is_available();
        self.link.set_available(true);
        let hass = self.components.hass();
        for s in &self.switches {
            s.write(hass, status, true);
        }
        for l in &self.lights {
            l.write(hass, status, true);
        }
        for c in &self.covers {
            c.write(hass, status, true);
        }
        if !was_available {
            if let Some(b) = &self.reboot {
                b.write(true, None);
            }
            for ev in &self.events {
                ev.write(hass, true);
            }
        }
        for bs in &self.binary_sensors {
            // `NotifyFullStatus` carries a complete device snapshot, so any
            // delta-rebuilt partial fault state is now authoritative again.
            bs.errors_unknown.store(false, Ordering::Release);
            bs.write(hass, status, true);
        }
        for s in &self.sensors {
            if !s.polling {
                s.write(hass, status, true, false);
            }
        }
    }

    /// Mark push-coordinator entities unavailable after a foreground RPC reply
    /// timeout (`DeviceConnectionError` -> `coordinator.last_update_success = False`
    /// in HA 2026.6.1 `entity.py::rpc_call`) while keeping the WebSocket session,
    /// already-dispatched RPCs, and cached cover motion snapshots alive until a
    /// status push or scheduled coordinator refresh restores health.
    pub fn mark_push_unhealthy(&self, status: &Map<String, Value>) {
        self.link.set_available(false);
        let hass = self.components.hass();
        let empty = Map::new();
        for s in &self.switches {
            // Preserve component `present` flags from `status` so in-flight
            // 401 retries remain eligible while `available == false` publishes
            // `unavailable` and gates new command admission via `self.link`.
            s.write(hass, status, false);
        }
        for l in &self.lights {
            l.write(hass, status, false);
        }
        for c in &self.covers {
            // Preserve the cached cover motion/position snapshot from `status`
            // so moving covers stay on the polling schedule while unavailable.
            c.write(hass, status, false);
        }
        if let Some(b) = &self.reboot {
            b.write(false, None);
        }
        for ev in &self.events {
            ev.write(hass, false);
        }
        for bs in &self.binary_sensors {
            bs.write(hass, &empty, false);
        }
        for s in &self.sensors {
            if !s.polling {
                s.write(hass, &empty, false, false);
            }
        }
    }

    /// Restore push-coordinator health (`last_update_success = True`) when a
    /// `NotifyStatus` arrives after a foreground command timeout, republishing
    /// all push-backed entities on the same WebSocket connection without
    /// clearing `errors_unknown`.
    pub fn restore_push_healthy(&self, status: &Map<String, Value>) {
        self.link.set_available(true);
        let hass = self.components.hass();
        for s in &self.switches {
            s.write(hass, status, true);
        }
        for l in &self.lights {
            l.write(hass, status, true);
        }
        for c in &self.covers {
            c.write(hass, status, true);
        }
        if let Some(b) = &self.reboot {
            b.write(true, None);
        }
        for ev in &self.events {
            ev.write(hass, true);
        }
        for bs in &self.binary_sensors {
            bs.write(hass, status, true);
        }
        for s in &self.sensors {
            if !s.polling {
                s.write(hass, status, true, false);
            }
        }
    }

    /// Write only push-coordinator entities backed by component keys present
    /// in a `NotifyStatus` delta (or cover poll reply). Polling-backed sensors
    /// are updated exclusively by `write_polling`, matching HA's separate
    /// `ShellyRpcPollingCoordinator`.
    pub fn write_changed_push(&self, status: &Map<String, Value>, changed_keys: &[String]) {
        if changed_keys.is_empty() {
            return;
        }
        let hass = self.components.hass();
        let has_key = |k: &str| changed_keys.iter().any(|c| c == k);
        if !self.link.is_available() {
            // Keep cached cover motion/position snapshots updated while
            // unhealthy (e.g. from Cover.GetStatus) so moving covers stay on
            // the polling schedule while publishing `unavailable`.
            for c in &self.covers {
                if has_key(&c.key) {
                    c.write(hass, status, false);
                }
            }
            return;
        }
        for s in &self.switches {
            if has_key(&s.key) {
                s.write(hass, status, true);
            }
        }
        for l in &self.lights {
            if has_key(&l.key) {
                l.write(hass, status, true);
            }
        }
        for c in &self.covers {
            if has_key(&c.key) {
                c.write(hass, status, true);
            }
        }
        for bs in &self.binary_sensors {
            if has_key(&bs.key) {
                bs.write(hass, status, true);
            }
        }
        for s in &self.sensors {
            if !s.polling && has_key(&s.key) {
                s.write(hass, status, true, false);
            }
        }
    }

    /// Refresh only polling-coordinator sensors (`s.polling == true`) after a
    /// periodic `Shelly.GetStatus` poll succeeds (`available = true`) or fails
    /// (`available = false`).
    pub fn write_polling(&self, status: &Map<String, Value>, available: bool) {
        let hass = self.components.hass();
        for s in &self.sensors {
            if s.polling {
                s.write(hass, status, available, available);
            }
        }
    }

    /// Mark all entities unavailable (e.g. WebSocket disconnected).
    pub fn mark_unavailable(&self) {
        self.link.set_disconnected();
        let empty = Map::new();
        self.write_all(&empty, false);
    }

    /// Handle incoming `NotifyEvent` entries (`input` button presses -> `event.*`
    /// entities + `shelly.click` HA event bus event; `config_changed` /
    /// `component_added` / `component_removed` -> returns `true` so the session
    /// schedules a debounced configuration reload).
    pub fn handle_events(&mut self, events: &[Value]) -> bool {
        let hass = self.components.hass();
        let mut needs_reload = false;
        for ev in events {
            let component = ev.get("component").and_then(Value::as_str);
            if component.is_some_and(|c| c.starts_with("button")) {
                continue;
            }
            let Some(event_type) = ev.get("event").and_then(Value::as_str) else {
                continue;
            };
            if matches!(
                event_type,
                "component_added" | "component_removed" | "config_changed"
            ) {
                needs_reload = true;
                continue;
            }
            if !RPC_INPUT_EVENT_TYPES.contains(&event_type) {
                continue;
            }
            let Some(id) = ev
                .get("id")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
            else {
                continue;
            };
            let Some(channel) = id.checked_add(1) else {
                continue;
            };

            let available = self.link.is_available();
            for ent in &mut self.events {
                if ent.input_id == id
                    && ent.last.trigger(hass, &ent.types, event_type, None)
                    && available
                {
                    ent.write(hass, true);
                }
            }

            let mut data = Map::new();
            if let Some(dev_id) = &self.main_device_id {
                data.insert("device_id".into(), json!(dev_id));
            }
            data.insert("device".into(), json!(self.hostname));
            data.insert("channel".into(), json!(channel));
            data.insert("click_type".into(), json!(event_type));
            data.insert("generation".into(), json!(2));
            hass.bus().fire(ha_core::Event::new(
                ha_core::EventKind::Custom {
                    name: "shelly.click".into(),
                    data: Value::Object(data),
                },
                hass.clock().now(),
                Context::new(),
            ));
        }
        needs_reload
    }
}

impl Drop for DeviceEntities {
    fn drop(&mut self) {
        self.link.set_disconnected();
        let hass = self.components.hass().clone();
        if let Some(b) = &self.reboot {
            hass.restore().unregister(&hass, b.entity_id.as_str());
        }
        for ev in &self.events {
            hass.restore().unregister(&hass, ev.entity_id.as_str());
        }
        self.clear_components();
        for eid in self.all_ids.drain(..) {
            hass.remove_state(&eid);
        }
    }
}

/// Enumerate keys for `comp_key` across both `status` and `config` so a
/// component declared in config but transiently omitted from a cold-start or
/// partial status snapshot still gets registered (starting unavailable) and
/// resumes updates/commands once a push reports it.
fn config_or_status_keys(
    config: &Map<String, Value>,
    status: &Map<String, Value>,
    comp_key: &str,
) -> Vec<String> {
    let mut keys = key_instances(status, comp_key, false);
    if comp_key == "switch" && (status.contains_key("cover:0") || config.contains_key("cover:0")) {
        return keys;
    }
    let prefix = format!("{comp_key}:");
    for k in config.keys() {
        if k.starts_with(&prefix) && !keys.contains(k) {
            keys.push(k.clone());
        }
    }
    keys.sort();
    keys
}

/// Migrate legacy Shelly RPC entity `unique_id`s in place before entity
/// registration so imported disabled or older HA entries retain their
/// `entity_id`, custom name, and settings without creating duplicate rows.
/// Matches HA 2026.6.1 `async_migrate_rpc_sensor_description_unique_ids`
/// (`-temperature_0` -> `-temperature_tc`, `-humidity_0` -> `-humidity_rh`)
/// and `button.py::async_migrate_unique_ids` (`{mac}_reboot` -> `{mac}-reboot`).
fn migrate_rpc_entity_unique_ids(registry: &ha_registry::Registry, entry_id: &str, mac: &str) {
    let migrations: Vec<(String, String)> = {
        let snap = registry.snapshot();
        snap.entities
            .iter()
            .filter(|e| e.config_entry_id.as_deref() == Some(entry_id) && e.platform == DOMAIN)
            .filter_map(|e| {
                let uid = e.unique_id.as_ref().and_then(Value::as_str)?;
                if let Some(prefix) = uid.strip_suffix("-temperature_0") {
                    Some((e.entity_id.clone(), format!("{prefix}-temperature_tc")))
                } else if let Some(prefix) = uid.strip_suffix("-humidity_0") {
                    Some((e.entity_id.clone(), format!("{prefix}-humidity_rh")))
                } else if e.entity_id.starts_with("button.")
                    && uid.len() == mac.len() + "_reboot".len()
                    && uid.is_char_boundary(mac.len())
                    && uid[..mac.len()].eq_ignore_ascii_case(mac)
                    && &uid[mac.len()..] == "_reboot"
                {
                    Some((e.entity_id.clone(), format!("{mac}-reboot")))
                } else {
                    None
                }
            })
            .collect()
    };
    for (entity_id, new_unique_id) in migrations {
        let _ = registry.update_entity(
            &entity_id,
            ha_registry::EntityPatch {
                new_unique_id: Some(new_unique_id),
                ..Default::default()
            },
        );
    }
}

/// Remove an entity row (and its live state / restore registration) when its
/// HA `removal_condition` holds (`components/shelly/utils.py::async_remove_shelly_entity`).
fn remove_shelly_entity(
    hass: &Hass,
    registry: &ha_registry::Registry,
    domain: &str,
    unique_id: &str,
) {
    if let Some(row) = registry.entity_by_unique_id(domain, DOMAIN, unique_id) {
        hass.restore().unregister(hass, &row.entity_id);
        if let Ok(eid) = EntityId::parse(&row.entity_id) {
            hass.remove_state(&eid);
        }
        registry.remove_entity(&row.entity_id);
    }
}

/// Extract the Shelly RPC component key (`[a-z0-9]+:[0-9]+`) from a registry
/// `unique_id`, matching `components/shelly/const.py::COMPONENT_ID_PATTERN`.
fn extract_component_key(unique_id: &str) -> Option<&str> {
    let bytes = unique_id.as_bytes();
    for (colon, &b) in bytes.iter().enumerate() {
        if b != b':' {
            continue;
        }
        let mut start = colon;
        while start > 0
            && (bytes[start - 1].is_ascii_lowercase() || bytes[start - 1].is_ascii_digit())
        {
            start -= 1;
        }
        let mut end = colon + 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if start < colon && end > colon + 1 {
            return Some(&unique_id[start..end]);
        }
    }
    None
}

/// Static component types that hars enumerates authoritatively from
/// `Shelly.GetStatus` for each orphan-swept platform. Dynamic/virtual
/// components (e.g. `number:200`, `boolean:200`, `enum:200`, `text:200`,
/// `bthomesensor:200`, `blutrv:200`) are enumerated via `Shelly.GetComponents`,
/// which hars does not call yet, so imported rows for those types must be
/// preserved rather than deleted.
fn authoritative_orphan_types(platform: &str) -> &'static [&'static str] {
    match platform {
        "switch" => &["switch"],
        "cover" => &["cover"],
        "event" => &["input"],
        "light" => &["switch", "light", "cct", "rgb", "rgbw", "rgbcct"],
        "binary_sensor" => &[
            "input", "switch", "cover", "light", "cct", "rgb", "rgbw", "rgbcct", "pm1", "em",
            "em1", "smoke", "flood",
        ],
        "sensor" => &[
            "switch",
            "cover",
            "light",
            "cct",
            "rgb",
            "rgbw",
            "rgbcct",
            "pm1",
            "em",
            "em1",
            "emdata",
            "em1data",
            "voltmeter",
            "temperature",
            "humidity",
            "illuminance",
        ],
        _ => &[],
    }
}

/// Whether a component key is still present in `status`, declared in `config`,
/// or a status-only companion component (`emdata:<id>` / `em1data:<id>`) whose
/// parent meter (`em:<id>` / `em1:<id>`) remains present or declared.
fn component_still_present(
    config: &Map<String, Value>,
    status: &Map<String, Value>,
    key: &str,
) -> bool {
    if status.contains_key(key) || config.contains_key(key) {
        return true;
    }
    if let Some(id) = key.strip_prefix("emdata:") {
        let parent = smol_str::format_smolstr!("em:{id}");
        return status.contains_key(parent.as_str()) || config.contains_key(parent.as_str());
    }
    if let Some(id) = key.strip_prefix("em1data:") {
        let parent = smol_str::format_smolstr!("em1:{id}");
        return status.contains_key(parent.as_str()) || config.contains_key(parent.as_str());
    }
    false
}

/// Remove registry rows belonging to `entry_id` on `platform` whose
/// authoritatively enumerated static component key is absent from `status` and
/// `config` (including parent meters for `emdata`/`em1data`), matching HA's
/// `components/shelly/utils.py::async_remove_orphaned_entities` while
/// preserving imported dynamic/virtual components and transiently omitted
/// components whose config/meter remains present.
fn remove_orphaned_entities(
    hass: &Hass,
    registry: &ha_registry::Registry,
    entry_id: &str,
    platform: &str,
    config: &Map<String, Value>,
    status: &Map<String, Value>,
) {
    let allowed = authoritative_orphan_types(platform);
    let prefix = format!("{platform}.");
    let orphans: Vec<String> = {
        let snap = registry.snapshot();
        snap.entities
            .iter()
            .filter(|row| {
                row.config_entry_id.as_deref() == Some(entry_id)
                    && row.entity_id.starts_with(&prefix)
                    && row
                        .unique_id
                        .as_ref()
                        .and_then(Value::as_str)
                        .and_then(extract_component_key)
                        .is_some_and(|key| {
                            let comp_type = key.split(':').next().unwrap_or("");
                            allowed.contains(&comp_type)
                                && !component_still_present(config, status, key)
                        })
            })
            .map(|row| row.entity_id.clone())
            .collect()
    };
    for entity_id in orphans {
        hass.restore().unregister(hass, &entity_id);
        if let Ok(eid) = EntityId::parse(&entity_id) {
            hass.remove_state(&eid);
        }
        registry.remove_entity(&entity_id);
    }
}

/// Detach Shelly child sub-devices that no longer have any registry entities
/// (counting disabled entities too), matching HA 2026.6.1
/// `components/shelly/utils.py::remove_empty_sub_devices`.
fn remove_empty_sub_devices(registry: &ha_registry::Registry, entry_id: &str) {
    let empty_sub_device_ids: Vec<String> = {
        let snap = registry.snapshot();
        snap.devices
            .iter()
            .filter(|d| {
                d.config_entries.iter().any(|ce| ce == entry_id)
                    && d.via_device_id.is_some()
                    && d.identifiers.iter().any(|ident| {
                        ident
                            .as_array()
                            .and_then(|arr| arr.first())
                            .and_then(Value::as_str)
                            == Some(DOMAIN)
                    })
                    && !snap
                        .entities
                        .iter()
                        .any(|e| e.device_id.as_deref() == Some(d.id.as_str()))
            })
            .map(|d| d.id.clone())
            .collect()
    };
    for dev_id in empty_sub_device_ids {
        registry.remove_device_entry(&dev_id, entry_id);
    }
}
