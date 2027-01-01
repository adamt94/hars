//! Runtime ESPHome entities for one device connection, mirroring
//! `components/esphome/{entity,sensor,binary_sensor,switch,button,number,select,light,cover,fan,lock,event}.py`
//! (`climate.py` is [`super::climate`], `media_player.py` [`super::media_player`]).

use super::actions::Actions;
use super::client::{Command, Listing};
use super::climate::{ClimateHandle, Spec};
use super::frame::MAX_PAYLOAD;
use super::media_player::MediaPlayerHandle;
use super::proto::{self, ActionResponse, DeviceInfoResponse, EntityInfo, EntityState};
use super::register::{self, RegisteredDevices};
use crate::button::Button;
use crate::components::Components;
use crate::cover::{self, Cover};
use crate::fan::{self, Fan};
use crate::light::{
    self, BoxFuture, Capabilities, ColorMode, Flash, Light, LightState as HaLightState, Modes,
    Params, TurnOff, White,
};
use crate::lock::{self, Lock};
use crate::number::Number;
use crate::select::Select;
use crate::switch::Switch;
use ha_core::{Attributes, Context, EntityId, Hass, ServiceError};
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use tokio::sync::{mpsc, oneshot};

/// Lookup key matching HA's `(device_id, key)` within each platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PlatformKey {
    Sensor(u32, u32),
    TextSensor(u32, u32),
    BinarySensor(u32, u32),
    Switch(u32, u32),
    Button(u32, u32),
    Event(u32, u32),
    Number(u32, u32),
    Select(u32, u32),
    Light(u32, u32),
    Cover(u32, u32),
    Fan(u32, u32),
    Lock(u32, u32),
    Climate(u32, u32),
    MediaPlayer(u32, u32),
}

impl PlatformKey {
    fn same_entity_moved(self, other: Self) -> bool {
        use PlatformKey::*;
        match (self, other) {
            (Sensor(d1, k1), Sensor(d2, k2))
            | (TextSensor(d1, k1), TextSensor(d2, k2))
            | (BinarySensor(d1, k1), BinarySensor(d2, k2))
            | (Switch(d1, k1), Switch(d2, k2))
            | (Event(d1, k1), Event(d2, k2))
            | (Button(d1, k1), Button(d2, k2))
            | (Number(d1, k1), Number(d2, k2))
            | (Select(d1, k1), Select(d2, k2))
            | (Light(d1, k1), Light(d2, k2))
            | (Cover(d1, k1), Cover(d2, k2))
            | (Fan(d1, k1), Fan(d2, k2))
            | (Lock(d1, k1), Lock(d2, k2))
            | (Climate(d1, k1), Climate(d2, k2))
            | (MediaPlayer(d1, k1), MediaPlayer(d2, k2)) => k1 == k2 && d1 != d2,
            _ => false,
        }
    }
}

/// The node a connection belongs to.
#[derive(Debug, Default)]
pub(super) struct Node {
    /// `device_info.name`.
    pub name: String,
    /// `friendly_name`, or `name` without one (HA's logs).
    pub title: String,
    pub host: String,
    pub api_version: (u32, u32),
}

impl Node {
    /// `aioesphomeapi`'s `NotConnectedAPIError`.
    pub fn not_connected(&self) -> String {
        format!("Not connected to {} @ {}!", self.name, self.host)
    }
}

/// Calls of one node's actions that can wait for its answers at once; more
/// are refused (`PERF.md` rule 5).
pub(super) const MAX_UNANSWERED: usize = 64;

// A sleeping node keeps its entities available but cannot accept commands.
#[derive(Default)]
enum Connection {
    #[default]
    Offline,
    Sleeping,
    Connected(mpsc::Sender<Command>),
}

/// Shared connection state held by command entities (`Switch`, `Button`,
/// `Number`, `Select`, `Light`, `Cover`, `Fan`, `Lock`, `Climate`, `MediaPlayer`) and the
/// node's actions, so they can check availability and queue commands on the
/// active session.
#[derive(Default)]
pub(super) struct Link {
    node: RwLock<Arc<Node>>,
    connection: Mutex<Connection>,
    last_call: AtomicU32,
    /// Action calls waiting for the node's answer.
    waiting: Mutex<Vec<(u32, oneshot::Sender<ActionResponse>)>>,
}

impl Link {
    pub(super) fn node(&self) -> Arc<Node> {
        self.node.read().clone()
    }

    pub(super) fn is_available(&self) -> bool {
        !matches!(*self.connection.lock(), Connection::Offline)
    }

    fn connect(&self, node: Node, tx: mpsc::Sender<Command>) {
        *self.node.write() = Arc::new(node);
        *self.connection.lock() = Connection::Connected(tx);
    }

    fn disconnect(&self, sleeping: bool) {
        *self.connection.lock() = if sleeping {
            Connection::Sleeping
        } else {
            Connection::Offline
        };
    }

    /// The connection of now, for an answer that no later one may get.
    pub(super) fn session(&self) -> Option<mpsc::Sender<Command>> {
        match &*self.connection.lock() {
            Connection::Connected(tx) => Some(tx.clone()),
            _ => None,
        }
    }

    /// Queue a message for the node, or say why not.
    pub(super) fn queue(&self, cmd: Command) -> Result<(), String> {
        self.queue_on(self.session(), cmd)
    }

    pub(super) fn queue_on(
        &self,
        session: Option<mpsc::Sender<Command>>,
        cmd: Command,
    ) -> Result<(), String> {
        let len = match &cmd {
            Command::Packet(_, data) => data.len(),
            // The other fields take at most 32 bytes.
            Command::MediaPlayer(c) => c.media_url.as_ref().map_or(0, String::len) + 32,
            _ => 0,
        };
        // Refused here: a frame the node can't be sent ends the connection.
        if len > MAX_PAYLOAD {
            return Err("the message is too long".into());
        }
        let Some(tx) = session else {
            return Err(self.node().not_connected());
        };
        match tx.try_send(cmd) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => Err("the command queue is full".into()),
            Err(mpsc::error::TrySendError::Closed(_)) => Err(self.node().not_connected()),
        }
    }

    pub(super) fn send(&self, cmd: Command) -> Result<(), ServiceError> {
        self.queue(cmd).map_err(|why| self.comm_error(&why))
    }

    /// A new call id, and where the answer to it will arrive. `None` if
    /// [`MAX_UNANSWERED`] wait already.
    pub(super) fn expect_answer(&self) -> Option<(u32, oneshot::Receiver<ActionResponse>)> {
        let mut waiting = self.waiting.lock();
        // Calls that gave up.
        waiting.retain(|(_, tx)| !tx.is_closed());
        if waiting.len() >= MAX_UNANSWERED {
            return None;
        }
        let id = self.last_call.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = oneshot::channel();
        waiting.push((id, tx));
        Some((id, rx))
    }

    pub(super) fn answered(&self, answer: ActionResponse) {
        let mut waiting = self.waiting.lock();
        if let Some(i) = waiting.iter().position(|(id, _)| *id == answer.call_id) {
            let _ = waiting.swap_remove(i).1.send(answer);
        }
    }

    fn comm_error(&self, err: &str) -> ServiceError {
        let name = &self.node().name;
        let mut p = serde_json::Map::new();
        p.insert("device_name".into(), json!(name));
        p.insert("error".into(), json!(err));
        ServiceError::translated(
            super::DOMAIN,
            "error_communicating_with_device",
            Some(p),
            format!("Error communicating with the device {name}: {err}"),
        )
    }
}

pub(super) struct EntityMeta {
    pub entity_id: EntityId,
    pub friendly_name: String,
    pub icon: Option<String>,
    /// The user's device class, over the entity's own.
    pub device_class: Option<String>,
}

struct EventEntry {
    meta: EntityMeta,
    types: Vec<String>,
    device_class: Option<String>,
    last: crate::event::LastEvent,
}

impl EventEntry {
    fn write(&self, hass: &Hass, available: bool) {
        let mut a = Attributes::new();
        a.insert("event_types".into(), json!(self.types));
        if let Some(class) = &self.device_class {
            a.insert("device_class".into(), json!(class));
        }
        if let Some(icon) = &self.meta.icon {
            a.insert("icon".into(), json!(icon));
        }
        a.insert("friendly_name".into(), json!(self.meta.friendly_name));
        let state = if available {
            self.last.attributes(&mut a);
            self.last.state()
        } else {
            "unavailable".into()
        };
        hass.set_state(self.meta.entity_id.clone(), state, a);
    }
}

struct SensorEntry {
    meta: EntityMeta,
    info: proto::SensorInfo,
    unit: Option<String>,
    native_unit: Option<String>,
    state_class: Option<&'static str>,
    last: Option<proto::SensorState>,
}

struct TextSensorEntry {
    meta: EntityMeta,
    info: proto::TextSensorInfo,
    last: Option<proto::TextSensorState>,
}

struct BinarySensorEntry {
    meta: EntityMeta,
    info: proto::BinarySensorInfo,
    last: Option<proto::BinarySensorState>,
}

struct SwitchHandle {
    entity_id: EntityId,
    friendly_name: String,
    icon: Option<String>,
    info: proto::SwitchInfo,
    link: Arc<Link>,
    is_on: AtomicBool,
    has_state: AtomicBool,
}

impl Switch for SwitchHandle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.link.is_available()
    }
    fn is_on(&self) -> bool {
        self.has_state.load(Ordering::Acquire) && self.is_on.load(Ordering::Acquire)
    }
    fn turn(&self, on: bool) -> BoxFuture<'_> {
        let res = self.link.send(Command::Switch {
            key: self.info.key,
            state: on,
            device_id: self.info.device_id,
        });
        Box::pin(async move { res })
    }
}

struct ButtonHandle {
    entity_id: EntityId,
    friendly_name: String,
    icon: Option<String>,
    info: proto::ButtonInfo,
    hass: Hass,
    link: Arc<Link>,
    last_pressed: Mutex<Option<String>>,
}

impl ButtonHandle {
    fn attrs(&self) -> Attributes {
        let mut a = Attributes::new();
        if !self.info.device_class.is_empty() {
            a.insert("device_class".into(), json!(self.info.device_class));
        }
        if let Some(icon) = &self.icon {
            a.insert("icon".into(), json!(icon));
        }
        a.insert("friendly_name".into(), json!(self.friendly_name));
        a
    }

    fn write_state(&self, context: Option<Context>) {
        let state = if !self.link.is_available() {
            "unavailable".to_owned()
        } else {
            self.last_pressed
                .lock()
                .clone()
                .unwrap_or_else(|| "unknown".to_owned())
        };
        self.hass
            .set_state_with_context(self.entity_id.clone(), state, self.attrs(), context);
    }
}

impl Button for ButtonHandle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.link.is_available()
    }
    fn press(&self, at: String, context: &Context) -> BoxFuture<'_> {
        *self.last_pressed.lock() = Some(at);
        self.write_state(Some(context.clone()));
        let res = self.link.send(Command::Button {
            key: self.info.key,
            device_id: self.info.device_id,
        });
        Box::pin(async move { res })
    }
}

struct NumberHandle {
    entity_id: EntityId,
    friendly_name: String,
    icon: Option<String>,
    info: proto::NumberInfo,
    link: Arc<Link>,
    last: Mutex<Option<proto::NumberState>>,
}

/// Port of `aioesphomeapi.util.fix_float_single_double_conversion`: restores
/// decimal precision of an `f32` carried over an `f64` (e.g. `0.7f32` -> `0.7`,
/// `0.9f32` -> `0.9`).
pub(crate) fn fix_f32(v: f32) -> f64 {
    let val = f64::from(v);
    if val == 0.0 || !val.is_finite() {
        return val;
    }
    let l10 = val.abs().log10().ceil() as i32;
    let prec = 7 - l10;
    if prec >= 0 {
        crate::num::round(val, prec as usize)
    } else {
        let scale = 10f64.powi(-prec);
        (val / scale).round_ties_even() * scale
    }
}

impl Number for NumberHandle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.link.is_available()
    }
    fn min_value(&self) -> f64 {
        fix_f32(self.info.min_value)
    }
    fn max_value(&self) -> f64 {
        fix_f32(self.info.max_value)
    }
    fn step(&self) -> f64 {
        let s = fix_f32(self.info.step);
        if s > 0.0 && s.is_finite() {
            s
        } else {
            crate::number::calculate_step(self.min_value(), self.max_value(), None)
        }
    }
    fn mode(&self) -> &str {
        proto::number_mode_str(self.info.mode)
    }
    fn set_value(&self, value: f64) -> BoxFuture<'_> {
        let res = self.link.send(Command::Number {
            key: self.info.key,
            state: value as f32,
            device_id: self.info.device_id,
        });
        Box::pin(async move { res })
    }
}

struct SelectHandle {
    entity_id: EntityId,
    friendly_name: String,
    icon: Option<String>,
    info: proto::SelectInfo,
    link: Arc<Link>,
    last: Mutex<Option<proto::SelectState>>,
}

impl Select for SelectHandle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.link.is_available()
    }
    fn options(&self) -> Vec<String> {
        self.info.options.clone()
    }
    fn current_option(&self) -> Option<String> {
        let guard = self.last.lock();
        guard
            .as_ref()
            .filter(|s| !s.missing_state)
            .map(|s| s.state.clone())
    }
    fn select_option(&self, option: &str) -> BoxFuture<'_> {
        let res = self.link.send(Command::Select {
            key: self.info.key,
            state: option.to_owned(),
            device_id: self.info.device_id,
        });
        Box::pin(async move { res })
    }
}

// --------------------------------------------------------------- light maths

/// `LightColorCapability` bit flags (`aioesphomeapi/model.py`).
mod cap {
    pub const ON_OFF: u32 = 1;
    pub const BRIGHTNESS: u32 = 2;
    pub const WHITE: u32 = 4;
    pub const COLOR_TEMPERATURE: u32 = 8;
    pub const COLD_WARM_WHITE: u32 = 16;
    pub const RGB: u32 = 32;
}

/// `_mired_to_kelvin` in `components/esphome/light.py` (rounds rather than floors).
fn mired_to_kelvin(mired: f32) -> i64 {
    let m = fix_f32(mired);
    if !m.is_finite() {
        return 0;
    }
    if m <= 0.0 {
        crate::num::round_int(m)
    } else {
        crate::num::round_int(1_000_000.0 / m)
    }
}

/// `_color_mode_to_ha` in `components/esphome/light.py`.
fn esphome_mode_to_ha(mode: u32) -> Option<ColorMode> {
    const TABLE: &[(ColorMode, u32)] = &[
        (ColorMode::Onoff, cap::ON_OFF),
        (ColorMode::Brightness, cap::ON_OFF | cap::BRIGHTNESS),
        (ColorMode::Brightness, cap::BRIGHTNESS),
        (
            ColorMode::ColorTemp,
            cap::ON_OFF | cap::BRIGHTNESS | cap::COLOR_TEMPERATURE,
        ),
        (
            ColorMode::ColorTemp,
            cap::ON_OFF | cap::BRIGHTNESS | cap::COLD_WARM_WHITE,
        ),
        (ColorMode::Rgb, cap::ON_OFF | cap::BRIGHTNESS | cap::RGB),
        (
            ColorMode::Rgbw,
            cap::ON_OFF | cap::BRIGHTNESS | cap::RGB | cap::WHITE,
        ),
        (
            ColorMode::Rgbww,
            cap::ON_OFF | cap::BRIGHTNESS | cap::RGB | cap::WHITE | cap::COLOR_TEMPERATURE,
        ),
        (
            ColorMode::Rgbww,
            cap::ON_OFF | cap::BRIGHTNESS | cap::RGB | cap::COLD_WARM_WHITE,
        ),
        (ColorMode::White, cap::ON_OFF | cap::BRIGHTNESS | cap::WHITE),
    ];
    let mut best: Option<(ColorMode, u32)> = None;
    for &(ha_mode, caps) in TABLE {
        if caps == mode {
            return Some(ha_mode);
        }
        if (mode & caps) == caps {
            let bits = caps.count_ones();
            if best.is_none_or(|(_, b)| bits >= b) {
                best = Some((ha_mode, bits));
            }
        }
    }
    best.map(|(m, _)| m)
}

fn filter_modes(modes: &[u32], required: u32) -> Vec<u32> {
    modes
        .iter()
        .copied()
        .filter(|&m| (m & required) == required)
        .collect()
}

fn least_complex_mode(modes: &[u32]) -> Option<u32> {
    modes.iter().copied().min_by_key(|m| m.count_ones())
}

fn color_temp_to_cold_warm(mired: f64, min_mireds: f64, max_mireds: f64) -> (f64, f64) {
    if !mired.is_finite()
        || !min_mireds.is_finite()
        || !max_mireds.is_finite()
        || max_mireds <= min_mireds
    {
        return (1.0, 1.0);
    }
    let clamped = mired.clamp(min_mireds, max_mireds);
    let ww = (clamped - min_mireds) / (max_mireds - min_mireds);
    let cw = 1.0 - ww;
    let max_f = cw.max(ww);
    if max_f == 0.0 {
        (1.0, 1.0)
    } else {
        (cw / max_f, ww / max_f)
    }
}

struct LightHandle {
    entity_id: EntityId,
    friendly_name: String,
    icon: Option<String>,
    info: proto::LightInfo,
    native_modes: Vec<u32>,
    supports_color_mode: bool,
    caps: Capabilities,
    min_kelvin: i64,
    max_kelvin: i64,
    link: Arc<Link>,
    last: Mutex<Option<proto::LightState>>,
}

impl LightHandle {
    fn new(
        entity_id: EntityId,
        friendly_name: String,
        icon: Option<String>,
        info: proto::LightInfo,
        api_version: (u32, u32),
        link: Arc<Link>,
    ) -> Self {
        let supports_color_mode = api_version >= (1, 6);
        let native_modes = info.supported_color_modes_compat(api_version.0, api_version.1);
        let mut features = light::FEATURE_FLASH;
        if native_modes.iter().any(|&m| m != 0 && m != cap::ON_OFF) {
            features |= light::FEATURE_TRANSITION;
        }
        if !info.effects.is_empty() {
            features |= light::FEATURE_EFFECT;
        }
        let mut ha_modes: Vec<ColorMode> = native_modes
            .iter()
            .filter_map(|&m| esphome_mode_to_ha(m))
            .collect();
        light::sort(&mut ha_modes);
        ha_modes.dedup();
        if ha_modes.len() > 1 {
            ha_modes.retain(|&m| m != ColorMode::Onoff);
        }
        if ha_modes.len() > 1 {
            ha_modes.retain(|&m| m != ColorMode::Brightness);
        }
        if ha_modes.len() == 1 && ha_modes[0] == ColorMode::White {
            ha_modes.clear();
        }
        if ha_modes.is_empty() {
            ha_modes.push(ColorMode::Onoff);
        }
        let caps = Capabilities {
            modes: Modes::new(ha_modes),
            features,
            effect_list: (!info.effects.is_empty()).then(|| info.effects.clone()),
        };
        let min_kelvin = mired_to_kelvin(info.max_mireds);
        let max_kelvin = mired_to_kelvin(info.min_mireds);
        Self {
            entity_id,
            friendly_name,
            icon,
            info,
            native_modes,
            supports_color_mode,
            caps,
            min_kelvin,
            max_kelvin,
            link,
            last: Mutex::new(None),
        }
    }

    fn ha_state(&self) -> Option<HaLightState> {
        let guard = self.last.lock();
        let st = guard.as_ref()?;
        let mode = if !self.supports_color_mode {
            self.caps.modes.iter().next()
        } else {
            esphome_mode_to_ha(st.color_mode)
        };
        let brightness = crate::num::round_int(fix_f32(st.brightness) * 255.0);
        let (r_f, g_f, b_f, cb_f, w_f) = (
            fix_f32(st.red),
            fix_f32(st.green),
            fix_f32(st.blue),
            fix_f32(st.color_brightness),
            fix_f32(st.white),
        );
        let rgb = if !self.supports_color_mode {
            [
                crate::num::round_int(r_f * 255.0) as f64,
                crate::num::round_int(g_f * 255.0) as f64,
                crate::num::round_int(b_f * 255.0) as f64,
            ]
        } else {
            [
                crate::num::round_int(r_f * cb_f * 255.0) as f64,
                crate::num::round_int(g_f * cb_f * 255.0) as f64,
                crate::num::round_int(b_f * cb_f * 255.0) as f64,
            ]
        };
        let rgbw = [
            rgb[0],
            rgb[1],
            rgb[2],
            crate::num::round_int(w_f * 255.0) as f64,
        ];
        let rgbww = if mode == Some(ColorMode::Rgbww) {
            Some(
                if filter_modes(&self.native_modes, cap::COLD_WARM_WHITE).is_empty() {
                    let (cw, ww) = color_temp_to_cold_warm(
                        fix_f32(st.color_temperature),
                        fix_f32(self.info.min_mireds),
                        fix_f32(self.info.max_mireds),
                    );
                    [
                        rgb[0],
                        rgb[1],
                        rgb[2],
                        crate::num::round_int(w_f * cw * 255.0) as f64,
                        crate::num::round_int(w_f * ww * 255.0) as f64,
                    ]
                } else {
                    [
                        rgb[0],
                        rgb[1],
                        rgb[2],
                        crate::num::round_int(fix_f32(st.cold_white) * 255.0) as f64,
                        crate::num::round_int(fix_f32(st.warm_white) * 255.0) as f64,
                    ]
                },
            )
        } else {
            None
        };
        let color_temp_kelvin = Some(mired_to_kelvin(st.color_temperature));
        let effect = (!st.effect.is_empty()).then(|| st.effect.clone());
        Some(HaLightState {
            on: st.state,
            color_mode: mode,
            brightness: Some(brightness),
            brightness_part: 0.0,
            color_temp_kelvin,
            min_color_temp_kelvin: self.min_kelvin,
            max_color_temp_kelvin: self.max_kelvin,
            hs_color: None,
            xy_color: None,
            rgb_color: Some(rgb),
            rgbw_color: Some(rgbw),
            rgbww_color: rgbww,
            effect,
        })
    }

    fn write_state(&self, hass: &Hass) {
        let avail = self.link.is_available();
        let (state_str, ha_state) = match (avail, self.ha_state()) {
            (false, s) => (
                "unavailable",
                s.unwrap_or(HaLightState {
                    min_color_temp_kelvin: self.min_kelvin,
                    max_color_temp_kelvin: self.max_kelvin,
                    ..Default::default()
                }),
            ),
            (true, None) => (
                "unknown",
                HaLightState {
                    min_color_temp_kelvin: self.min_kelvin,
                    max_color_temp_kelvin: self.max_kelvin,
                    ..Default::default()
                },
            ),
            (true, Some(s)) => (if s.on { "on" } else { "off" }, s),
        };
        let mut attrs = light::attributes(&self.caps, &ha_state, avail && state_str != "unknown");
        if let Some(icon) = &self.icon {
            attrs.insert("icon".into(), json!(icon));
        }
        attrs.insert("friendly_name".into(), json!(self.friendly_name));
        attrs.insert("supported_features".into(), json!(self.caps.features));
        hass.set_state(self.entity_id.clone(), state_str, attrs);
    }
}

impl Light for LightHandle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.link.is_available()
    }
    fn capabilities(&self) -> Capabilities {
        self.caps.clone()
    }
    fn state(&self) -> HaLightState {
        self.ha_state().unwrap_or(HaLightState {
            min_color_temp_kelvin: self.min_kelvin,
            max_color_temp_kelvin: self.max_kelvin,
            ..Default::default()
        })
    }
    fn turn_on(&self, params: Params) -> BoxFuture<'_> {
        let mut cmd = proto::LightCommand {
            key: self.info.key,
            device_id: self.info.device_id,
            state: Some(true),
            ..Default::default()
        };
        let mut modes = self.native_modes.clone();
        let mut try_keep_current = true;

        if let Some(bri) = params.brightness {
            cmd.brightness = Some((bri as f64 / 255.0) as f32);
            modes = filter_modes(&modes, cap::BRIGHTNESS);
        }
        if let Some(rgb) = params.rgb_color {
            let r = rgb[0] as f64 / 255.0;
            let g = rgb[1] as f64 / 255.0;
            let b = rgb[2] as f64 / 255.0;
            let cb = r.max(g).max(b);
            let denom = if cb == 0.0 { 1.0 } else { cb };
            cmd.rgb = Some([(r / denom) as f32, (g / denom) as f32, (b / denom) as f32]);
            cmd.color_brightness = Some(cb as f32);
            modes = filter_modes(&modes, cap::RGB);
            try_keep_current = false;
        }
        if let Some(rgbw) = params.rgbw_color {
            let r = rgbw[0] as f64 / 255.0;
            let g = rgbw[1] as f64 / 255.0;
            let b = rgbw[2] as f64 / 255.0;
            let w = rgbw[3] as f64 / 255.0;
            let cb = r.max(g).max(b);
            let denom = if cb == 0.0 { 1.0 } else { cb };
            cmd.rgb = Some([(r / denom) as f32, (g / denom) as f32, (b / denom) as f32]);
            cmd.white = Some(w as f32);
            cmd.color_brightness = Some(cb as f32);
            modes = filter_modes(&modes, cap::RGB | cap::WHITE);
            try_keep_current = false;
        }
        if let Some(rgbww) = params.rgbww_color {
            let r = rgbww[0] as f64 / 255.0;
            let g = rgbww[1] as f64 / 255.0;
            let b = rgbww[2] as f64 / 255.0;
            let cw = rgbww[3] as f64 / 255.0;
            let ww = rgbww[4] as f64 / 255.0;
            let cb = r.max(g).max(b);
            let denom = if cb == 0.0 { 1.0 } else { cb };
            cmd.rgb = Some([(r / denom) as f32, (g / denom) as f32, (b / denom) as f32]);
            cmd.color_brightness = Some(cb as f32);
            modes = filter_modes(&modes, cap::RGB);
            let cwww = filter_modes(&modes, cap::COLD_WARM_WHITE);
            if !cwww.is_empty() {
                cmd.cold_white = Some(cw as f32);
                cmd.warm_white = Some(ww as f32);
                modes = cwww;
            } else {
                let white = cw.max(ww);
                cmd.white = Some(white as f32);
                if white != 0.0 {
                    let min_ct = fix_f32(self.info.min_mireds);
                    let max_ct = fix_f32(self.info.max_mireds);
                    let ct_ratio = ww / (cw + ww);
                    cmd.color_temperature = Some((min_ct + ct_ratio * (max_ct - min_ct)) as f32);
                }
                modes = filter_modes(&modes, cap::COLOR_TEMPERATURE | cap::WHITE);
            }
            try_keep_current = false;
        }
        if let Some(flash) = params.flash {
            let secs = match flash {
                Flash::Short => 2u32,
                Flash::Long => 10u32,
            };
            cmd.flash_length_ms = Some(secs * 1000);
        }
        if let Some(transition) = params.transition {
            cmd.transition_length_ms =
                Some(crate::num::round_int(transition * 1000.0).max(0) as u32);
        }
        if let Some(kelvin) = params.color_temp_kelvin
            && kelvin > 0
        {
            let mired = 1_000_000.0 / (kelvin as f64);
            cmd.color_temperature = Some(mired as f32);
            let ct_modes = filter_modes(&modes, cap::COLOR_TEMPERATURE);
            if !ct_modes.is_empty() {
                modes = ct_modes;
            } else {
                let (cw, ww) = color_temp_to_cold_warm(
                    mired,
                    fix_f32(self.info.min_mireds),
                    fix_f32(self.info.max_mireds),
                );
                cmd.cold_white = Some(cw as f32);
                cmd.warm_white = Some(ww as f32);
                modes = filter_modes(&modes, cap::COLD_WARM_WHITE);
            }
            try_keep_current = false;
        }
        if let Some(effect) = params.effect {
            cmd.effect = Some(effect);
        }
        if let Some(white) = params.white {
            let level = match white {
                White::Level(Some(v)) => Some(v),
                White::True | White::Level(None) => self
                    .last
                    .lock()
                    .as_ref()
                    .map(|s| crate::num::round_int(f64::from(s.brightness) * 255.0)),
            };
            if let Some(w) = level {
                cmd.brightness = Some((w as f64 / 255.0) as f32);
            }
            cmd.white = Some(1.0);
            modes = filter_modes(&modes, cap::BRIGHTNESS | cap::WHITE);
            try_keep_current = false;
        }

        if self.supports_color_mode && !modes.is_empty() {
            let current_mode = self.last.lock().as_ref().map(|s| s.color_mode);
            if try_keep_current
                && let Some(cm) = current_mode
                && modes.contains(&cm)
            {
                cmd.color_mode = Some(cm);
            } else {
                cmd.color_mode = least_complex_mode(&modes);
            }
        }

        let res = self.link.send(Command::Light(cmd));
        Box::pin(async move { res })
    }
    fn turn_off(&self, params: TurnOff) -> BoxFuture<'_> {
        let mut cmd = proto::LightCommand {
            key: self.info.key,
            device_id: self.info.device_id,
            state: Some(false),
            ..Default::default()
        };
        if let Some(flash) = params.flash {
            let secs = match flash {
                Flash::Short => 2u32,
                Flash::Long => 10u32,
            };
            cmd.flash_length_ms = Some(secs * 1000);
        }
        if let Some(transition) = params.transition {
            cmd.transition_length_ms =
                Some(crate::num::round_int(transition * 1000.0).max(0) as u32);
        }
        let res = self.link.send(Command::Light(cmd));
        Box::pin(async move { res })
    }
}

// --------------------------------------------------------------- cover, fan, lock

struct CoverHandle {
    entity_id: EntityId,
    friendly_name: String,
    icon: Option<String>,
    device_class: Option<&'static str>,
    info: proto::CoverInfo,
    api_version: (u32, u32),
    features: u32,
    link: Arc<Link>,
    last: Mutex<Option<proto::CoverState>>,
    last_toggle_open: AtomicBool,
}

impl CoverHandle {
    fn new(
        entity_id: EntityId,
        friendly_name: String,
        icon: Option<String>,
        info: proto::CoverInfo,
        api_version: (u32, u32),
        link: Arc<Link>,
    ) -> Self {
        let mut features = cover::feature::OPEN | cover::feature::CLOSE;
        if api_version < (1, 8) || info.supports_stop {
            features |= cover::feature::STOP;
        }
        if info.supports_position {
            features |= cover::feature::SET_POSITION;
        }
        if info.supports_tilt {
            features |= cover::feature::OPEN_TILT
                | cover::feature::CLOSE_TILT
                | cover::feature::SET_TILT_POSITION;
        }
        let device_class = register::valid_cover_device_class(&info.device_class);
        Self {
            entity_id,
            friendly_name,
            icon,
            device_class,
            info,
            api_version,
            features,
            link,
            last: Mutex::new(None),
            last_toggle_open: AtomicBool::new(true),
        }
    }

    fn send_cmd(&self, position: Option<f32>, tilt: Option<f32>, stop: bool) -> BoxFuture<'_> {
        let cmd = if self.api_version >= (1, 1) {
            proto::CoverCommand {
                key: self.info.key,
                device_id: self.info.device_id,
                legacy_command: None,
                position,
                tilt,
                stop,
            }
        } else {
            let legacy_command = if stop {
                Some(2)
            } else if position == Some(1.0) {
                Some(0)
            } else if position == Some(0.0) {
                Some(1)
            } else {
                None
            };
            proto::CoverCommand {
                key: self.info.key,
                device_id: self.info.device_id,
                legacy_command,
                position: None,
                tilt: None,
                stop: false,
            }
        };
        let res = self.link.send(Command::Cover(cmd));
        Box::pin(async move { res })
    }
}

impl Cover for CoverHandle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.link.is_available()
    }
    fn supported_features(&self) -> u32 {
        self.features
    }
    fn is_closed(&self) -> Option<bool> {
        let guard = self.last.lock();
        let st = guard.as_ref()?;
        if self.api_version < (1, 1) {
            Some(st.legacy_state == 1)
        } else {
            Some(fix_f32(st.position) == 0.0)
        }
    }
    fn is_opening(&self) -> Option<bool> {
        self.last.lock().as_ref().map(|s| s.current_operation == 1)
    }
    fn is_closing(&self) -> Option<bool> {
        self.last.lock().as_ref().map(|s| s.current_operation == 2)
    }
    fn current_position(&self) -> Option<u8> {
        if !self.info.supports_position {
            return None;
        }
        let guard = self.last.lock();
        let st = guard.as_ref()?;
        Some(crate::num::round_int(fix_f32(st.position) * 100.0).clamp(0, 100) as u8)
    }
    fn current_tilt_position(&self) -> Option<u8> {
        if !self.info.supports_tilt {
            return None;
        }
        let guard = self.last.lock();
        let st = guard.as_ref()?;
        Some(crate::num::round_int(fix_f32(st.tilt) * 100.0).clamp(0, 100) as u8)
    }
    fn last_toggle_direction_open(&self) -> bool {
        self.last_toggle_open.load(Ordering::Acquire)
    }
    fn open_cover(&self) -> BoxFuture<'_> {
        self.send_cmd(Some(1.0), None, false)
    }
    fn close_cover(&self) -> BoxFuture<'_> {
        self.send_cmd(Some(0.0), None, false)
    }
    fn stop_cover(&self) -> BoxFuture<'_> {
        self.send_cmd(None, None, true)
    }
    fn set_cover_position(&self, position: u8) -> BoxFuture<'_> {
        self.send_cmd(Some(f32::from(position) / 100.0), None, false)
    }
    fn open_cover_tilt(&self) -> BoxFuture<'_> {
        self.send_cmd(None, Some(1.0), false)
    }
    fn close_cover_tilt(&self) -> BoxFuture<'_> {
        self.send_cmd(None, Some(0.0), false)
    }
    fn set_cover_tilt_position(&self, tilt_position: u8) -> BoxFuture<'_> {
        self.send_cmd(None, Some(f32::from(tilt_position) / 100.0), false)
    }
}

struct FanHandle {
    entity_id: EntityId,
    friendly_name: String,
    icon: Option<String>,
    info: proto::FanInfo,
    supports_speed_levels: bool,
    speed_count: u32,
    features: u32,
    link: Arc<Link>,
    last: Mutex<Option<proto::FanState>>,
}

impl FanHandle {
    fn new(
        entity_id: EntityId,
        friendly_name: String,
        icon: Option<String>,
        info: proto::FanInfo,
        api_version: (u32, u32),
        link: Arc<Link>,
    ) -> Self {
        let supports_speed_levels = api_version.0 == 1 && api_version.1 > 3;
        let mut features = fan::feature::TURN_OFF | fan::feature::TURN_ON;
        if info.supports_oscillation {
            features |= fan::feature::OSCILLATE;
        }
        if info.supports_speed {
            features |= fan::feature::SET_SPEED;
        }
        if info.supports_direction {
            features |= fan::feature::DIRECTION;
        }
        if !info.supported_preset_modes.is_empty() {
            features |= fan::feature::PRESET_MODE;
        }
        let speed_count = if supports_speed_levels {
            info.supported_speed_count.max(0) as u32
        } else {
            3
        };
        Self {
            entity_id,
            friendly_name,
            icon,
            info,
            supports_speed_levels,
            speed_count,
            features,
            link,
            last: Mutex::new(None),
        }
    }

    fn percentage_of(&self, st: &proto::FanState) -> Option<u8> {
        if !self.supports_speed_levels {
            match st.speed {
                0 => Some(33),
                1 => Some(66),
                2 => Some(100),
                _ => None,
            }
        } else if self.speed_count > 0 {
            let p = (i64::from(st.speed_level) * 100).div_euclid(i64::from(self.speed_count));
            Some(p.clamp(0, 100) as u8)
        } else {
            None
        }
    }

    fn send_percentage(&self, percentage: Option<u8>) -> BoxFuture<'_> {
        if percentage == Some(0) {
            return self.turn_off();
        }
        let mut cmd = proto::FanCommand {
            key: self.info.key,
            device_id: self.info.device_id,
            state: Some(true),
            ..Default::default()
        };
        if let Some(pct) = percentage {
            if self.supports_speed_levels {
                let sc = f64::from(self.speed_count);
                let level = (f64::from(pct) * sc / 100.0).ceil() as i32;
                cmd.speed_level = Some(level);
            } else {
                let named = if pct <= 33 {
                    0
                } else if pct <= 66 {
                    1
                } else {
                    2
                };
                cmd.speed = Some(named);
            }
        }
        let res = self.link.send(Command::Fan(cmd));
        Box::pin(async move { res })
    }
}

impl Fan for FanHandle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.link.is_available()
    }
    fn supported_features(&self) -> u32 {
        self.features
    }
    fn is_on(&self) -> bool {
        self.last.lock().as_ref().is_some_and(|s| s.state)
    }
    fn percentage(&self) -> Option<u8> {
        let guard = self.last.lock();
        guard.as_ref().and_then(|s| self.percentage_of(s))
    }
    fn speed_count(&self) -> u32 {
        self.speed_count
    }
    fn preset_modes(&self) -> Vec<String> {
        self.info.supported_preset_modes.clone()
    }
    fn turn_on(&self, percentage: Option<u8>, _preset_mode: Option<&str>) -> BoxFuture<'_> {
        self.send_percentage(percentage)
    }
    fn turn_off(&self) -> BoxFuture<'_> {
        let res = self.link.send(Command::Fan(proto::FanCommand {
            key: self.info.key,
            device_id: self.info.device_id,
            state: Some(false),
            ..Default::default()
        }));
        Box::pin(async move { res })
    }
    fn set_percentage(&self, percentage: u8) -> BoxFuture<'_> {
        self.send_percentage(Some(percentage))
    }
    fn set_preset_mode(&self, preset_mode: &str) -> BoxFuture<'_> {
        let res = self.link.send(Command::Fan(proto::FanCommand {
            key: self.info.key,
            device_id: self.info.device_id,
            preset_mode: Some(preset_mode.to_owned()),
            ..Default::default()
        }));
        Box::pin(async move { res })
    }
    fn oscillate(&self, oscillating: bool) -> BoxFuture<'_> {
        let res = self.link.send(Command::Fan(proto::FanCommand {
            key: self.info.key,
            device_id: self.info.device_id,
            oscillating: Some(oscillating),
            ..Default::default()
        }));
        Box::pin(async move { res })
    }
    fn set_direction(&self, direction: &str) -> BoxFuture<'_> {
        let dir = match direction {
            "forward" => 0,
            "reverse" => 1,
            _ => {
                let msg = format!("invalid fan direction: {direction}");
                return Box::pin(async move { Err(ServiceError::Unknown(msg)) });
            }
        };
        let res = self.link.send(Command::Fan(proto::FanCommand {
            key: self.info.key,
            device_id: self.info.device_id,
            direction: Some(dir),
            ..Default::default()
        }));
        Box::pin(async move { res })
    }
}

struct LockHandle {
    entity_id: EntityId,
    friendly_name: String,
    icon: Option<String>,
    info: proto::LockInfo,
    features: u32,
    link: Arc<Link>,
    last: Mutex<Option<proto::LockState>>,
}

impl LockHandle {
    fn new(
        entity_id: EntityId,
        friendly_name: String,
        icon: Option<String>,
        info: proto::LockInfo,
        link: Arc<Link>,
    ) -> Self {
        let features = if info.supports_open {
            lock::feature::OPEN
        } else {
            0
        };
        Self {
            entity_id,
            friendly_name,
            icon,
            info,
            features,
            link,
            last: Mutex::new(None),
        }
    }
}

impl Lock for LockHandle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.link.is_available()
    }
    fn supported_features(&self) -> u32 {
        self.features
    }
    fn code_format(&self) -> Option<String> {
        self.info
            .requires_code
            .then(|| self.info.code_format.clone())
    }
    fn lock(&self, _code: Option<&str>) -> BoxFuture<'_> {
        let res = self.link.send(Command::Lock(proto::LockCommand {
            key: self.info.key,
            command: 1,
            code: None,
            device_id: self.info.device_id,
        }));
        Box::pin(async move { res })
    }
    fn unlock(&self, code: Option<&str>) -> BoxFuture<'_> {
        let res = self.link.send(Command::Lock(proto::LockCommand {
            key: self.info.key,
            command: 0,
            code: code.map(str::to_owned),
            device_id: self.info.device_id,
        }));
        Box::pin(async move { res })
    }
    fn open(&self, _code: Option<&str>) -> BoxFuture<'_> {
        let res = self.link.send(Command::Lock(proto::LockCommand {
            key: self.info.key,
            command: 2,
            code: None,
            device_id: self.info.device_id,
        }));
        Box::pin(async move { res })
    }
}

// --------------------------------------------------------------- store

enum ActiveEntity {
    Sensor(SensorEntry),
    TextSensor(TextSensorEntry),
    BinarySensor(BinarySensorEntry),
    Switch(Arc<SwitchHandle>),
    Button(Arc<ButtonHandle>),
    Event(EventEntry),
    Number(Arc<NumberHandle>),
    Select(Arc<SelectHandle>),
    Light(Arc<LightHandle>),
    Cover(Arc<CoverHandle>),
    Fan(Arc<FanHandle>),
    Lock(Arc<LockHandle>),
    Climate(Arc<ClimateHandle>),
    MediaPlayer(Arc<MediaPlayerHandle>),
}

impl ActiveEntity {
    // A short wake may end before this entity reports. Move its packet
    // into the new handle without copying strings or reusing old metadata.
    fn inherit_reading(&mut self, old: Self) {
        use ActiveEntity::*;
        match (self, old) {
            (Sensor(a), Sensor(b)) => a.last = b.last,
            (TextSensor(a), TextSensor(b)) => a.last = b.last,
            (BinarySensor(a), BinarySensor(b)) => a.last = b.last,
            (Switch(a), Switch(b)) => {
                a.is_on
                    .store(b.is_on.load(Ordering::Acquire), Ordering::Release);
                a.has_state
                    .store(b.has_state.load(Ordering::Acquire), Ordering::Release);
            }
            (Number(a), Number(b)) => *a.last.lock() = b.last.lock().take(),
            (Select(a), Select(b)) => *a.last.lock() = b.last.lock().take(),
            (Light(a), Light(b)) => *a.last.lock() = b.last.lock().take(),
            (Cover(a), Cover(b)) => *a.last.lock() = b.last.lock().take(),
            (Fan(a), Fan(b)) => *a.last.lock() = b.last.lock().take(),
            (Lock(a), Lock(b)) => *a.last.lock() = b.last.lock().take(),
            (Climate(a), Climate(b)) => *a.last.lock() = b.last.lock().take(),
            (MediaPlayer(a), MediaPlayer(b)) => *a.last.lock() = b.last.lock().take(),
            _ => {}
        }
    }

    fn entity_id(&self) -> &EntityId {
        match self {
            Self::Sensor(e) => &e.meta.entity_id,
            Self::TextSensor(e) => &e.meta.entity_id,
            Self::BinarySensor(e) => &e.meta.entity_id,
            Self::Switch(e) => &e.entity_id,
            Self::Event(e) => &e.meta.entity_id,
            Self::Button(e) => &e.entity_id,
            Self::Number(e) => &e.entity_id,
            Self::Select(e) => &e.entity_id,
            Self::Light(e) => &e.entity_id,
            Self::Cover(e) => &e.entity_id,
            Self::Fan(e) => &e.entity_id,
            Self::Lock(e) => &e.entity_id,
            Self::Climate(e) => &e.entity_id,
            Self::MediaPlayer(e) => &e.meta.entity_id,
        }
    }
}

/// Manages all runtime entities for one ESPHome config entry, cleaning up
/// component registrations and states on `Drop` (entry unload/removal).
pub struct NodeEntities {
    hass: Hass,
    components: Arc<Components>,
    entry_id: String,
    pref_disable_new: bool,
    has_deep_sleep: bool,
    // HA indexes the previous packet by platform and key, even across
    // sub-devices. Only shared keys and retained readings need a marker.
    reporters: HashMap<PlatformKey, Option<u32>>,
    link: Arc<Link>,
    device_id: Option<String>,
    entities: HashMap<PlatformKey, ActiveEntity>,
    actions: Actions,
}

impl NodeEntities {
    pub fn new(components: Arc<Components>, entry_id: String, pref_disable_new: bool) -> Self {
        let hass = components.hass().clone();
        Self {
            hass,
            components,
            entry_id,
            pref_disable_new,
            has_deep_sleep: false,
            reporters: HashMap::new(),
            link: Arc::default(),
            device_id: None,
            entities: HashMap::new(),
            actions: Actions::default(),
        }
    }

    pub(super) fn link(&self) -> &Arc<Link> {
        &self.link
    }

    /// The node's own id in the device registry.
    pub fn device_id(&self) -> Option<&str> {
        self.device_id.as_deref()
    }

    /// Attach a newly connected session's command sender and update devices,
    /// entity registrations and actions from `DeviceInfoResponse` and
    /// `ListEntities`.
    pub fn on_connect(
        &mut self,
        host: &str,
        api_version: (u32, u32),
        device_info: &DeviceInfoResponse,
        listing: Listing,
        cmd_tx: mpsc::Sender<Command>,
    ) {
        let infos = listing.entities;
        let title = match device_info.friendly_name.as_str() {
            "" => &device_info.name,
            friendly => friendly,
        };
        let node = Node {
            name: device_info.name.clone(),
            title: title.to_owned(),
            host: host.to_owned(),
            api_version,
        };
        let waking = matches!(*self.link.connection.lock(), Connection::Sleeping);
        self.has_deep_sleep = device_info.has_deep_sleep;
        self.link.connect(node, cmd_tx);

        let devices = self
            .components
            .registry()
            .map(|reg| register::setup_devices(reg, &self.entry_id, host, device_info));
        self.device_id = devices.as_ref().map(|d| d.main.id.clone());

        // Separate previous discovery map from the newly populated map so two
        // listed entities sharing a key across different sub-devices never
        // collide or treat each other as a move candidate.
        let mut prev_entities = std::mem::take(&mut self.entities);
        let incoming_keys: HashSet<PlatformKey> = infos.iter().map(platform_key).collect();
        self.reporters.clear();
        if infos.iter().any(|i| i.device_id() != 0) {
            let mut seen = HashSet::new();
            for info in &infos {
                let group = platform_key_for(info, 0);
                if !seen.insert(group) {
                    self.reporters.insert(group, None);
                }
            }
        }
        let mut seen_entity_ids = HashSet::with_capacity(infos.len());
        let incoming_uids: HashSet<String> = infos
            .iter()
            .map(|i| register::unique_id(&device_info.mac_address, i))
            .collect();
        for info in infos {
            let pkey = platform_key(&info);

            // If this entity moved between the main device and a sub-device
            // (same platform & key, different `device_id`, and its old
            // `(device_id, key)` is no longer in the incoming listing), migrate
            // its existing registry row's `unique_id` and `device_id` before
            // `setup_entity` (HA `esphome/entity.py`).
            let moved_key = prev_entities
                .keys()
                .copied()
                .find(|&k| k.same_entity_moved(pkey) && !incoming_keys.contains(&k));
            let moved_old = moved_key.and_then(|mk| prev_entities.remove(&mk));

            // Register in entity registry when a live registry exists.
            let row = if let (Some(reg), Some(devs)) = (self.components.registry(), &devices) {
                let new_uid = register::unique_id(&device_info.mac_address, &info);
                let target_dev_id = devs.for_entity(info.device_id()).id.clone();
                if reg
                    .entity_by_unique_id(info.ha_domain(), super::DOMAIN, &new_uid)
                    .is_none()
                {
                    let migrate_eid = moved_old
                        .as_ref()
                        .map(|o| o.entity_id().as_str().to_owned())
                        .or_else(|| {
                            // Also migrate across restarts if a stale row for the same
                            // `{mac}-{type}-{object_id}` exists under another `@device_id`.
                            let base = format!(
                                "{}-{}-{}",
                                device_info.mac_address,
                                info.unique_type_name(),
                                info.object_id()
                            );
                            let dom = info.ha_domain();
                            reg.snapshot()
                                .entities
                                .iter()
                                .find(|e| {
                                    e.config_entry_id.as_deref() == Some(self.entry_id.as_str())
                                        && e.platform == super::DOMAIN
                                        && e.entity_id.split('.').next() == Some(dom)
                                        && e.unique_id.as_ref().and_then(Value::as_str).is_some_and(
                                            |u| {
                                                !incoming_uids.contains(u)
                                                    && (u == base
                                                        || u.strip_prefix(&base)
                                                            .is_some_and(|s| s.starts_with('@')))
                                            },
                                        )
                                })
                                .map(|e| e.entity_id.clone())
                        });
                    if let Some(eid) = migrate_eid {
                        reg.update_entity(
                            &eid,
                            ha_registry::EntityPatch {
                                new_unique_id: Some(new_uid),
                                device_id: Some(Some(target_dev_id)),
                                ..Default::default()
                            },
                        );
                    }
                }
                let row = register::setup_entity(
                    &self.hass,
                    reg,
                    &self.entry_id,
                    self.pref_disable_new,
                    device_info,
                    devs,
                    &info,
                    api_version,
                );
                seen_entity_ids.insert(row.entity_id.clone());
                Some(row)
            } else {
                None
            };

            if let Some(old) = &moved_old {
                let keep_state = row.as_ref().is_some_and(|r| {
                    r.disabled_by.is_none() && r.entity_id == old.entity_id().as_str()
                });
                self.unregister_entity(old, !keep_state);
            }

            if row.as_ref().is_some_and(|r| r.disabled_by.is_some()) {
                // Disabled entity: ensure it isn't running if it was before.
                if let Some(old) = prev_entities.remove(&pkey) {
                    self.unregister_entity(&old, true);
                }
                continue;
            }

            let meta = self.resolve_meta(&info, device_info, devices.as_ref(), row.as_deref());
            let Some(meta) = meta else {
                continue;
            };

            // Preserve last button press across reconnects if entity already exists.
            let prev_button_press = match prev_entities.get(&pkey) {
                Some(ActiveEntity::Button(b)) => b.last_pressed.lock().clone(),
                _ => None,
            };

            let previous = prev_entities.remove(&pkey);
            // Not there before this connection, or under another id.
            let added = previous
                .as_ref()
                .is_none_or(|old| old.entity_id() != &meta.entity_id);
            if let Some(old) = &previous {
                self.unregister_entity(old, old.entity_id() != &meta.entity_id);
            }
            // On reconnect an event goes straight back to its last timestamp
            // without waiting for (or synthesising) a new occurrence.
            let (previous_event, retained) = match previous.or(moved_old) {
                Some(ActiveEntity::Event(e)) if e.meta.entity_id == meta.entity_id => {
                    (Some(e.last), None)
                }
                Some(old) if waking && !added => {
                    self.reporters.insert(platform_key_for(&info, 0), None);
                    (None, Some(old))
                }
                _ => (None, None),
            };

            let mut active = self.make_entity(
                info,
                meta,
                row.as_deref(),
                api_version,
                prev_button_press,
                previous_event,
            );
            if let Some(old) = retained {
                active.inherit_reading(old);
            }
            self.register_entity(&active);
            // Status binary sensors, events and buttons write their available state immediately.
            match &active {
                ActiveEntity::Event(e) => e.write(&self.hass, true),
                ActiveEntity::BinarySensor(bs) if bs.info.is_status_binary_sensor => {
                    self.write_binary_sensor(bs);
                }
                ActiveEntity::Button(b) => {
                    b.write_state(None);
                }
                // HA writes it as it is added, before the device reports; after
                // a reconnect it stays `unavailable` until the next report.
                ActiveEntity::Climate(c) if added => c.write(),
                ActiveEntity::MediaPlayer(m) if added => m.write(),
                _ => {}
            }
            if let Some(dup) = self.entities.insert(pkey, active) {
                self.unregister_entity(&dup, false);
            }
        }

        // Remove entities that are no longer listed by the device (both runtime
        // state and entity registry rows for the platforms hars manages,
        // matching HA's `entry_data.async_remove_entities`).
        for (_, old) in prev_entities {
            self.unregister_entity(&old, true);
        }
        if let Some(reg) = self.components.registry() {
            const MANAGED_DOMAINS: &[&str] = &[
                "sensor",
                "binary_sensor",
                "switch",
                "button",
                "event",
                "number",
                "select",
                "light",
                "cover",
                "fan",
                "lock",
                "climate",
                "media_player",
            ];
            let stale_ids: Vec<String> = reg
                .snapshot()
                .entities
                .iter()
                .filter(|e| {
                    e.config_entry_id.as_deref() == Some(self.entry_id.as_str())
                        && e.platform == super::DOMAIN
                        && e.entity_id
                            .split_once('.')
                            .is_some_and(|(d, _)| MANAGED_DOMAINS.contains(&d))
                        && !seen_entity_ids.contains(&e.entity_id)
                })
                .map(|e| e.entity_id.clone())
                .collect();
            for eid in stale_ids {
                reg.remove_entity(&eid);
                if let Ok(parsed) = EntityId::parse(&eid) {
                    self.hass.remove_state(&parsed);
                }
            }
        }
        self.actions
            .update(&self.hass, &self.link, &device_info.name, listing.services);
    }

    /// HA's `EsphomeEntity._on_entry_data_changed` retains the readings on
    /// expected deep sleep. Status sensors always reflect the actual link.
    pub fn on_disconnect(&mut self, stopping: bool, expected: bool) {
        let sleeping = expected && self.has_deep_sleep;
        self.link.disconnect(sleeping);
        if stopping {
            return;
        }
        for ent in self.entities.values_mut() {
            match ent {
                ActiveEntity::Sensor(e) => {
                    if !sleeping {
                        e.last = None;
                    }
                    write_sensor(&self.hass, e, sleeping);
                }
                ActiveEntity::Event(e) => e.write(&self.hass, sleeping),
                ActiveEntity::TextSensor(e) => {
                    if !sleeping {
                        e.last = None;
                    }
                    write_text_sensor(&self.hass, e, sleeping);
                }
                ActiveEntity::BinarySensor(e) => {
                    if !sleeping {
                        e.last = None;
                    }
                    write_binary_sensor(&self.hass, e, sleeping && !e.info.is_status_binary_sensor);
                }
                ActiveEntity::Switch(s) => {
                    if !sleeping {
                        s.has_state.store(false, Ordering::Release);
                    }
                    write_switch(&self.hass, s);
                }
                ActiveEntity::Button(b) => {
                    b.write_state(None);
                }
                ActiveEntity::Number(n) => {
                    if !sleeping {
                        *n.last.lock() = None;
                    }
                    write_number(&self.hass, n);
                }
                ActiveEntity::Select(s) => {
                    if !sleeping {
                        *s.last.lock() = None;
                    }
                    write_select(&self.hass, s);
                }
                ActiveEntity::Light(l) => {
                    if !sleeping {
                        *l.last.lock() = None;
                    }
                    l.write_state(&self.hass);
                }
                ActiveEntity::Cover(c) => {
                    if !sleeping {
                        *c.last.lock() = None;
                    }
                    write_cover(&self.hass, c);
                }
                ActiveEntity::Fan(f) => {
                    if !sleeping {
                        *f.last.lock() = None;
                    }
                    write_fan(&self.hass, f);
                }
                ActiveEntity::Lock(l) => {
                    if !sleeping {
                        *l.last.lock() = None;
                    }
                    write_lock(&self.hass, l);
                }
                ActiveEntity::Climate(c) => {
                    if !sleeping {
                        *c.last.lock() = None;
                    }
                    c.write();
                }
                ActiveEntity::MediaPlayer(m) => {
                    if !sleeping {
                        *m.last.lock() = None;
                    }
                    m.write();
                }
            }
        }
    }

    /// `RuntimeEntryData.async_update_state`: compare the complete packet
    /// before rendering attributes. A retained packet is stale until the
    /// first report. Events are never coalesced.
    pub fn on_state(&mut self, state: EntityState) {
        let mut new_source = |group, id| {
            self.reporters
                .get_mut(&group)
                .is_some_and(|last| last.replace(id) != Some(id))
        };
        match state {
            EntityState::Event(st) => {
                if let Some(ActiveEntity::Event(e)) = self
                    .entities
                    .get_mut(&PlatformKey::Event(st.device_id, st.key))
                    && e.last.trigger(&self.hass, &e.types, &st.event_type, None)
                {
                    e.write(&self.hass, true);
                }
            }
            EntityState::Sensor(st) => {
                if let Some(ActiveEntity::Sensor(e)) = self
                    .entities
                    .get_mut(&PlatformKey::Sensor(st.device_id, st.key))
                    && (new_source(PlatformKey::Sensor(0, st.key), st.device_id)
                        || e.info.force_update
                        || e.last.as_ref() != Some(&st))
                {
                    e.last = Some(st);
                    write_sensor(&self.hass, e, true);
                }
            }
            EntityState::TextSensor(st) => {
                if let Some(ActiveEntity::TextSensor(e)) = self
                    .entities
                    .get_mut(&PlatformKey::TextSensor(st.device_id, st.key))
                    && (new_source(PlatformKey::TextSensor(0, st.key), st.device_id)
                        || e.last.as_ref() != Some(&st))
                {
                    e.last = Some(st);
                    write_text_sensor(&self.hass, e, true);
                }
            }
            EntityState::BinarySensor(st) => {
                if let Some(ActiveEntity::BinarySensor(e)) = self
                    .entities
                    .get_mut(&PlatformKey::BinarySensor(st.device_id, st.key))
                    && (new_source(PlatformKey::BinarySensor(0, st.key), st.device_id)
                        || e.last.as_ref() != Some(&st))
                {
                    e.last = Some(st);
                    write_binary_sensor(&self.hass, e, true);
                }
            }
            EntityState::Switch(st) => {
                if let Some(ActiveEntity::Switch(s)) = self
                    .entities
                    .get(&PlatformKey::Switch(st.device_id, st.key))
                {
                    if !new_source(PlatformKey::Switch(0, st.key), st.device_id)
                        && s.has_state.load(Ordering::Acquire)
                        && s.is_on.load(Ordering::Acquire) == st.state
                    {
                        return;
                    }
                    s.is_on.store(st.state, Ordering::Release);
                    s.has_state.store(true, Ordering::Release);
                    write_switch(&self.hass, s);
                }
            }
            EntityState::Number(st) => {
                if let Some(ActiveEntity::Number(n)) = self
                    .entities
                    .get(&PlatformKey::Number(st.device_id, st.key))
                    && replace_if_changed(
                        &n.last,
                        new_source(PlatformKey::Number(0, st.key), st.device_id),
                        st,
                    )
                {
                    write_number(&self.hass, n);
                }
            }
            EntityState::Select(st) => {
                if let Some(ActiveEntity::Select(s)) = self
                    .entities
                    .get(&PlatformKey::Select(st.device_id, st.key))
                    && replace_if_changed(
                        &s.last,
                        new_source(PlatformKey::Select(0, st.key), st.device_id),
                        st,
                    )
                {
                    write_select(&self.hass, s);
                }
            }
            EntityState::Light(st) => {
                if let Some(ActiveEntity::Light(l)) =
                    self.entities.get(&PlatformKey::Light(st.device_id, st.key))
                    && replace_if_changed(
                        &l.last,
                        new_source(PlatformKey::Light(0, st.key), st.device_id),
                        st,
                    )
                {
                    l.write_state(&self.hass);
                }
            }
            EntityState::Cover(st) => {
                if let Some(ActiveEntity::Cover(c)) =
                    self.entities.get(&PlatformKey::Cover(st.device_id, st.key))
                    && replace_if_changed(
                        &c.last,
                        new_source(PlatformKey::Cover(0, st.key), st.device_id),
                        st,
                    )
                {
                    write_cover(&self.hass, c);
                }
            }
            EntityState::Fan(st) => {
                if let Some(ActiveEntity::Fan(f)) =
                    self.entities.get(&PlatformKey::Fan(st.device_id, st.key))
                    && replace_if_changed(
                        &f.last,
                        new_source(PlatformKey::Fan(0, st.key), st.device_id),
                        st,
                    )
                {
                    write_fan(&self.hass, f);
                }
            }
            EntityState::Lock(st) => {
                if let Some(ActiveEntity::Lock(l)) =
                    self.entities.get(&PlatformKey::Lock(st.device_id, st.key))
                    && replace_if_changed(
                        &l.last,
                        new_source(PlatformKey::Lock(0, st.key), st.device_id),
                        st,
                    )
                {
                    write_lock(&self.hass, l);
                }
            }
            EntityState::Climate(st) => {
                if let Some(ActiveEntity::Climate(c)) = self
                    .entities
                    .get(&PlatformKey::Climate(st.device_id, st.key))
                    && replace_if_changed(
                        &c.last,
                        new_source(PlatformKey::Climate(0, st.key), st.device_id),
                        st,
                    )
                {
                    c.write();
                }
            }
            EntityState::MediaPlayer(st) => {
                if let Some(ActiveEntity::MediaPlayer(m)) = self
                    .entities
                    .get(&PlatformKey::MediaPlayer(st.device_id, st.key))
                    && replace_if_changed(
                        &m.last,
                        new_source(PlatformKey::MediaPlayer(0, st.key), st.device_id),
                        st,
                    )
                {
                    m.write();
                }
            }
        }
    }

    fn resolve_meta(
        &self,
        info: &EntityInfo,
        device_info: &DeviceInfoResponse,
        devices: Option<&RegisteredDevices>,
        row: Option<&ha_registry::Entity>,
    ) -> Option<EntityMeta> {
        let dev_name = match devices {
            Some(d) => d.display_name(info.device_id()).to_owned(),
            None => {
                if info.device_id() != 0 {
                    device_info
                        .devices
                        .iter()
                        .find(|d| d.device_id == info.device_id())
                        .map(|d| d.name.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| {
                            if !device_info.friendly_name.is_empty() {
                                &device_info.friendly_name
                            } else {
                                &device_info.name
                            }
                        })
                        .to_owned()
                } else if !device_info.friendly_name.is_empty() {
                    device_info.friendly_name.clone()
                } else {
                    device_info.name.clone()
                }
            }
        };
        let entity_id = match row {
            Some(r) => EntityId::parse(&r.entity_id).ok()?,
            None => {
                let obj = if info.name().is_empty() {
                    ha_components::slugify(&dev_name)
                } else {
                    ha_components::slugify(&format!("{dev_name} {}", info.name()))
                };
                EntityId::parse(&format!("{}.{obj}", info.ha_domain())).ok()?
            }
        };
        let friendly_name = match (row.and_then(|r| r.name.as_deref()), info.name()) {
            (Some(user), _) => user.to_owned(),
            (None, "") => dev_name,
            (None, n) => format!("{dev_name} {n}"),
        };
        let icon = row
            .and_then(|r| r.icon.clone())
            .or_else(|| register::valid_icon(info.icon()));
        Some(EntityMeta {
            entity_id,
            friendly_name,
            icon,
            device_class: row.and_then(|r| r.device_class.clone()),
        })
    }

    fn make_entity(
        &self,
        info: EntityInfo,
        meta: EntityMeta,
        row: Option<&ha_registry::Entity>,
        api_version: (u32, u32),
        prev_button_press: Option<String>,
        previous_event: Option<crate::event::LastEvent>,
    ) -> ActiveEntity {
        match info {
            EntityInfo::Sensor(s) => {
                let native_unit =
                    (!s.unit_of_measurement.is_empty()).then(|| s.unit_of_measurement.clone());
                let unit = if s.device_class == "temperature"
                    && matches!(native_unit.as_deref(), Some("°C" | "°F" | "K"))
                {
                    Some(crate::sensor::state_unit(&self.hass, row).to_owned())
                } else {
                    native_unit.clone()
                };
                let state_class =
                    proto::sensor_state_class_str(s.state_class, s.legacy_last_reset_type);
                ActiveEntity::Sensor(SensorEntry {
                    meta,
                    info: s,
                    unit,
                    native_unit,
                    state_class,
                    last: None,
                })
            }
            EntityInfo::TextSensor(s) => ActiveEntity::TextSensor(TextSensorEntry {
                meta,
                info: s,
                last: None,
            }),
            EntityInfo::BinarySensor(s) => ActiveEntity::BinarySensor(BinarySensorEntry {
                meta,
                info: s,
                last: None,
            }),
            EntityInfo::Switch(s) => ActiveEntity::Switch(Arc::new(SwitchHandle {
                entity_id: meta.entity_id,
                friendly_name: meta.friendly_name,
                icon: meta.icon,
                info: s,
                link: self.link.clone(),
                is_on: AtomicBool::new(false),
                has_state: AtomicBool::new(false),
            })),
            EntityInfo::Event(s) => ActiveEntity::Event(EventEntry {
                last: previous_event.unwrap_or_else(|| {
                    crate::event::LastEvent::register(&self.hass, &meta.entity_id)
                }),
                types: s.event_types,
                device_class: crate::event::DEVICE_CLASSES
                    .contains(&s.device_class.as_str())
                    .then_some(s.device_class),
                meta,
            }),
            EntityInfo::Button(s) => {
                let restored = prev_button_press
                    .or_else(|| crate::button::restore(&self.hass, &meta.entity_id));
                ActiveEntity::Button(Arc::new(ButtonHandle {
                    entity_id: meta.entity_id,
                    friendly_name: meta.friendly_name,
                    icon: meta.icon,
                    info: s,
                    hass: self.hass.clone(),
                    link: self.link.clone(),
                    last_pressed: Mutex::new(restored),
                }))
            }
            EntityInfo::Number(s) => ActiveEntity::Number(Arc::new(NumberHandle {
                entity_id: meta.entity_id,
                friendly_name: meta.friendly_name,
                icon: meta.icon,
                info: s,
                link: self.link.clone(),
                last: Mutex::new(None),
            })),
            EntityInfo::Select(s) => ActiveEntity::Select(Arc::new(SelectHandle {
                entity_id: meta.entity_id,
                friendly_name: meta.friendly_name,
                icon: meta.icon,
                info: s,
                link: self.link.clone(),
                last: Mutex::new(None),
            })),
            EntityInfo::Light(s) => ActiveEntity::Light(Arc::new(LightHandle::new(
                meta.entity_id,
                meta.friendly_name,
                meta.icon,
                s,
                api_version,
                self.link.clone(),
            ))),
            EntityInfo::Cover(s) => ActiveEntity::Cover(Arc::new(CoverHandle::new(
                meta.entity_id,
                meta.friendly_name,
                meta.icon,
                s,
                api_version,
                self.link.clone(),
            ))),
            EntityInfo::Fan(s) => ActiveEntity::Fan(Arc::new(FanHandle::new(
                meta.entity_id,
                meta.friendly_name,
                meta.icon,
                s,
                api_version,
                self.link.clone(),
            ))),
            EntityInfo::Lock(s) => ActiveEntity::Lock(Arc::new(LockHandle::new(
                meta.entity_id,
                meta.friendly_name,
                meta.icon,
                s,
                self.link.clone(),
            ))),
            EntityInfo::Climate(s) => ActiveEntity::Climate(Arc::new(ClimateHandle::new(
                meta.entity_id,
                meta.friendly_name,
                meta.icon,
                Spec::new(s, api_version),
                self.hass.clone(),
                self.link.clone(),
            ))),
            EntityInfo::MediaPlayer(s) => {
                ActiveEntity::MediaPlayer(Arc::new(MediaPlayerHandle::new(
                    meta,
                    &s,
                    api_version,
                    (self.hass.clone(), self.components.served_at()),
                    self.link.clone(),
                )))
            }
        }
    }

    fn register_entity(&self, ent: &ActiveEntity) {
        match ent {
            ActiveEntity::Switch(s) => self.components.switches().add(s.clone()),
            ActiveEntity::Button(b) => self.components.buttons().add(b.clone()),
            ActiveEntity::Number(n) => self.components.numbers().add(n.clone()),
            ActiveEntity::Select(s) => self.components.selects().add(s.clone()),
            ActiveEntity::Light(l) => self.components.lights().add(l.clone()),
            ActiveEntity::Cover(c) => self.components.covers().add(c.clone()),
            ActiveEntity::Fan(f) => self.components.fans().add(f.clone()),
            ActiveEntity::Lock(l) => self.components.locks().add(l.clone()),
            ActiveEntity::Climate(c) => self.components.climates().add(c.clone()),
            ActiveEntity::MediaPlayer(m) => self.components.media_players().add(m.clone()),
            ActiveEntity::Event(_)
            | ActiveEntity::Sensor(_)
            | ActiveEntity::TextSensor(_)
            | ActiveEntity::BinarySensor(_) => {}
        }
    }

    fn unregister_entity(&self, ent: &ActiveEntity, remove_state: bool) {
        match ent {
            ActiveEntity::Switch(s) => self.components.switches().remove(&s.entity_id),
            ActiveEntity::Button(b) => self.components.buttons().remove(&b.entity_id),
            ActiveEntity::Number(n) => self.components.numbers().remove(&n.entity_id),
            ActiveEntity::Select(s) => self.components.selects().remove(&s.entity_id),
            ActiveEntity::Light(l) => self.components.lights().remove(&l.entity_id),
            ActiveEntity::Cover(c) => self.components.covers().remove(&c.entity_id),
            ActiveEntity::Fan(f) => self.components.fans().remove(&f.entity_id),
            ActiveEntity::Lock(l) => self.components.locks().remove(&l.entity_id),
            ActiveEntity::Climate(c) => self.components.climates().remove(&c.entity_id),
            ActiveEntity::MediaPlayer(m) => {
                self.components.media_players().remove(&m.meta.entity_id)
            }
            ActiveEntity::Event(_)
            | ActiveEntity::Sensor(_)
            | ActiveEntity::TextSensor(_)
            | ActiveEntity::BinarySensor(_) => {}
        }
        if remove_state {
            if let ActiveEntity::Event(e) = ent {
                self.hass
                    .restore()
                    .unregister(&self.hass, e.meta.entity_id.as_str());
            }
            self.hass.remove_state(ent.entity_id());
        }
    }

    fn write_binary_sensor(&self, entry: &BinarySensorEntry) {
        write_binary_sensor(&self.hass, entry, self.link.is_available());
    }
}

impl Drop for NodeEntities {
    fn drop(&mut self) {
        self.link.disconnect(false);
        self.actions.clear(&self.hass);
        let remove_states = !super::is_stopping(&self.hass);
        let drained: Vec<ActiveEntity> = self.entities.drain().map(|(_, e)| e).collect();
        for ent in drained {
            self.unregister_entity(&ent, remove_states);
        }
    }
}

// Release the guard before the entity reads its state again to publish it.
fn replace_if_changed<T: PartialEq>(last: &Mutex<Option<T>>, new_source: bool, state: T) -> bool {
    let mut last = last.lock();
    if !new_source && last.as_ref() == Some(&state) {
        return false;
    }
    *last = Some(state);
    true
}

fn platform_key(info: &EntityInfo) -> PlatformKey {
    platform_key_for(info, info.device_id())
}

fn platform_key_for(info: &EntityInfo, d: u32) -> PlatformKey {
    let k = info.key();
    match info {
        EntityInfo::Sensor(_) => PlatformKey::Sensor(d, k),
        EntityInfo::TextSensor(_) => PlatformKey::TextSensor(d, k),
        EntityInfo::BinarySensor(_) => PlatformKey::BinarySensor(d, k),
        EntityInfo::Switch(_) => PlatformKey::Switch(d, k),
        EntityInfo::Event(_) => PlatformKey::Event(d, k),
        EntityInfo::Button(_) => PlatformKey::Button(d, k),
        EntityInfo::Number(_) => PlatformKey::Number(d, k),
        EntityInfo::Select(_) => PlatformKey::Select(d, k),
        EntityInfo::Light(_) => PlatformKey::Light(d, k),
        EntityInfo::Cover(_) => PlatformKey::Cover(d, k),
        EntityInfo::Fan(_) => PlatformKey::Fan(d, k),
        EntityInfo::Lock(_) => PlatformKey::Lock(d, k),
        EntityInfo::Climate(_) => PlatformKey::Climate(d, k),
        EntityInfo::MediaPlayer(_) => PlatformKey::MediaPlayer(d, k),
    }
}

fn convert_temperature(val: f64, from: &str, to: &str) -> f64 {
    if from == to {
        return val;
    }
    let celsius = match from {
        "°F" => (val - 32.0) / 1.8,
        "K" => val - 273.15,
        _ => val,
    };
    crate::sensor::from_celsius(celsius, to)
}

fn write_sensor(hass: &Hass, e: &SensorEntry, available: bool) {
    let mut a = Attributes::new();
    if let Some(sc) = e.state_class {
        a.insert("state_class".into(), json!(sc));
    }
    if let Some(u) = &e.unit {
        a.insert("unit_of_measurement".into(), json!(u));
    }
    if !e.info.device_class.is_empty() {
        a.insert("device_class".into(), json!(e.info.device_class));
    }
    if let Some(icon) = &e.meta.icon {
        a.insert("icon".into(), json!(icon));
    }
    a.insert("friendly_name".into(), json!(e.meta.friendly_name));

    let state = if !available {
        "unavailable".to_owned()
    } else if let Some(st) = e.last
        && !st.missing_state
        && st.state.is_finite()
    {
        let raw = f64::from(st.state);
        if e.info.device_class == "timestamp" {
            if let Ok(ts) = jiff::Timestamp::from_second(raw as i64) {
                ts.strftime("%Y-%m-%dT%H:%M:%S+00:00").to_string()
            } else {
                "unknown".to_owned()
            }
        } else {
            let val = match (&e.native_unit, &e.unit) {
                (Some(from), Some(to)) if e.info.device_class == "temperature" && from != to => {
                    convert_temperature(raw, from, to)
                }
                _ => raw,
            };
            crate::num::py_format(val, 15)
        }
    } else {
        "unknown".to_owned()
    };

    if e.info.force_update {
        hass.set_state_forced(e.meta.entity_id.clone(), state, a, None);
    } else {
        hass.set_state(e.meta.entity_id.clone(), state, a);
    }
}

/// `dt_util.parse_datetime` for `EsphomeTextSensor` (`timestamp` / `date` device classes).
fn parse_datetime(s: &str) -> Option<(jiff::civil::DateTime, Option<jiff::tz::Offset>)> {
    let pieces = jiff::fmt::temporal::Pieces::parse(s.trim()).ok()?;
    let time = pieces.time().unwrap_or(jiff::civil::Time::midnight());
    Some((
        pieces.date().to_datetime(time),
        pieces.offset().map(|o| o.to_numeric_offset()),
    ))
}

fn write_text_sensor(hass: &Hass, e: &TextSensorEntry, available: bool) {
    let mut a = Attributes::new();
    if !e.info.device_class.is_empty() {
        a.insert("device_class".into(), json!(e.info.device_class));
    }
    if let Some(icon) = &e.meta.icon {
        a.insert("icon".into(), json!(icon));
    }
    a.insert("friendly_name".into(), json!(e.meta.friendly_name));

    let state = if !available {
        "unavailable".to_owned()
    } else if let Some(st) = &e.last
        && !st.missing_state
    {
        match e.info.device_class.as_str() {
            "timestamp" => match parse_datetime(&st.state) {
                Some((local, Some(offset))) => offset
                    .to_timestamp(local)
                    .map(|t| t.strftime("%Y-%m-%dT%H:%M:%S+00:00").to_string())
                    .unwrap_or_else(|_| "unknown".to_owned()),
                _ => "unknown".to_owned(),
            },
            "date" => match parse_datetime(&st.state) {
                Some((local, _)) => local.date().to_string(),
                None => "unknown".to_owned(),
            },
            _ => st.state.clone(),
        }
    } else {
        "unknown".to_owned()
    };
    hass.set_state(e.meta.entity_id.clone(), state, a);
}

fn write_binary_sensor(hass: &Hass, e: &BinarySensorEntry, available: bool) {
    let mut a = Attributes::new();
    if !e.info.device_class.is_empty() {
        a.insert("device_class".into(), json!(e.info.device_class));
    }
    if let Some(icon) = &e.meta.icon {
        a.insert("icon".into(), json!(icon));
    }
    a.insert("friendly_name".into(), json!(e.meta.friendly_name));

    let state = if e.info.is_status_binary_sensor {
        if available { "on" } else { "off" }
    } else if !available {
        "unavailable"
    } else if let Some(st) = e.last
        && !st.missing_state
    {
        if st.state { "on" } else { "off" }
    } else {
        "unknown"
    };
    hass.set_state(e.meta.entity_id.clone(), state, a);
}

fn write_switch(hass: &Hass, s: &SwitchHandle) {
    let mut a = Attributes::new();
    if s.info.assumed_state {
        a.insert("assumed_state".into(), Value::Bool(true));
    }
    if !s.info.device_class.is_empty() {
        a.insert("device_class".into(), json!(s.info.device_class));
    }
    if let Some(icon) = &s.icon {
        a.insert("icon".into(), json!(icon));
    }
    a.insert("friendly_name".into(), json!(s.friendly_name));

    let state = if !s.link.is_available() {
        "unavailable"
    } else if !s.has_state.load(Ordering::Acquire) {
        "unknown"
    } else if s.is_on.load(Ordering::Acquire) {
        "on"
    } else {
        "off"
    };
    hass.set_state(s.entity_id.clone(), state, a);
}

fn write_number(hass: &Hass, n: &NumberHandle) {
    let mut a = Attributes::new();
    a.insert("min".into(), json!(n.min_value()));
    a.insert("max".into(), json!(n.max_value()));
    a.insert("step".into(), json!(n.step()));
    a.insert("mode".into(), json!(n.mode()));
    if !n.info.unit_of_measurement.is_empty() {
        a.insert(
            "unit_of_measurement".into(),
            json!(n.info.unit_of_measurement),
        );
    }
    if !n.info.device_class.is_empty() {
        a.insert("device_class".into(), json!(n.info.device_class));
    }
    if let Some(icon) = &n.icon {
        a.insert("icon".into(), json!(icon));
    }
    a.insert("friendly_name".into(), json!(n.friendly_name));

    let state = if !n.link.is_available() {
        "unavailable".to_owned()
    } else if let Some(st) = *n.last.lock()
        && !st.missing_state
        && st.state.is_finite()
    {
        crate::num::py_format(fix_f32(st.state), 15)
    } else {
        "unknown".to_owned()
    };
    hass.set_state(n.entity_id.clone(), state, a);
}

fn write_select(hass: &Hass, s: &SelectHandle) {
    let mut a = Attributes::new();
    a.insert("options".into(), json!(s.info.options));
    if let Some(icon) = &s.icon {
        a.insert("icon".into(), json!(icon));
    }
    a.insert("friendly_name".into(), json!(s.friendly_name));

    let state = if !s.link.is_available() {
        "unavailable".to_owned()
    } else if let Some(st) = s.last.lock().as_ref()
        && !st.missing_state
    {
        st.state.clone()
    } else {
        "unknown".to_owned()
    };
    hass.set_state(s.entity_id.clone(), state, a);
}

fn write_cover(hass: &Hass, c: &CoverHandle) {
    let avail = c.link.is_available();
    let mut a = Attributes::new();
    let state = if !avail {
        "unavailable"
    } else {
        let is_opening = c.is_opening();
        let is_closing = c.is_closing();
        let is_closed = c.is_closed();
        if is_opening == Some(true) {
            c.last_toggle_open.store(true, Ordering::Release);
        } else if is_closing == Some(true) {
            c.last_toggle_open.store(false, Ordering::Release);
        }
        a.insert(
            "is_closed".into(),
            is_closed.map_or(Value::Null, Value::Bool),
        );
        if let Some(pos) = c.current_position() {
            a.insert("current_position".into(), json!(pos));
        }
        if let Some(tilt) = c.current_tilt_position() {
            a.insert("current_tilt_position".into(), json!(tilt));
        }
        if is_opening == Some(true) {
            "opening"
        } else if is_closing == Some(true) {
            "closing"
        } else {
            match is_closed {
                Some(true) => "closed",
                Some(false) => "open",
                None => "unknown",
            }
        }
    };
    if c.info.assumed_state {
        a.insert("assumed_state".into(), Value::Bool(true));
    }
    if let Some(dc) = c.device_class {
        a.insert("device_class".into(), json!(dc));
    }
    if let Some(icon) = &c.icon {
        a.insert("icon".into(), json!(icon));
    }
    a.insert("friendly_name".into(), json!(c.friendly_name));
    a.insert("supported_features".into(), json!(c.features));
    hass.set_state(c.entity_id.clone(), state, a);
}

fn write_fan(hass: &Hass, f: &FanHandle) {
    let avail = f.link.is_available();
    let mut a = Attributes::new();
    let has_speed = (f.features & fan::feature::SET_SPEED) != 0;
    let has_preset = (f.features & fan::feature::PRESET_MODE) != 0;
    if has_speed || has_preset {
        a.insert("preset_modes".into(), json!(f.info.supported_preset_modes));
    }
    let state = if !avail {
        "unavailable"
    } else {
        let guard = f.last.lock();
        let st = guard.as_ref();
        if (f.features & fan::feature::DIRECTION) != 0 {
            let dir = match st.map(|s| s.direction) {
                Some(0) => json!("forward"),
                Some(1) => json!("reverse"),
                _ => Value::Null,
            };
            a.insert("direction".into(), dir);
        }
        if (f.features & fan::feature::OSCILLATE) != 0 {
            a.insert(
                "oscillating".into(),
                st.map_or(Value::Null, |s| Value::Bool(s.oscillating)),
            );
        }
        if has_speed {
            a.insert(
                "percentage".into(),
                st.and_then(|s| f.percentage_of(s))
                    .map_or(Value::Null, |p| json!(p)),
            );
            a.insert(
                "percentage_step".into(),
                if f.speed_count > 0 {
                    json!(100.0 / f64::from(f.speed_count))
                } else {
                    Value::Null
                },
            );
        }
        if has_speed || has_preset {
            a.insert(
                "preset_mode".into(),
                st.map_or(Value::Null, |s| json!(s.preset_mode)),
            );
        }
        match st {
            Some(s) if s.state => "on",
            Some(_) => "off",
            None => "unknown",
        }
    };
    if let Some(icon) = &f.icon {
        a.insert("icon".into(), json!(icon));
    }
    a.insert("friendly_name".into(), json!(f.friendly_name));
    a.insert("supported_features".into(), json!(f.features));
    hass.set_state(f.entity_id.clone(), state, a);
}

fn write_lock(hass: &Hass, l: &LockHandle) {
    let avail = l.link.is_available();
    let mut a = Attributes::new();
    let state = if !avail {
        "unavailable"
    } else {
        if l.info.requires_code {
            a.insert("code_format".into(), json!(l.info.code_format));
        }
        match l.last.lock().as_ref().map(|s| s.state) {
            None | Some(0) => "unknown",
            Some(1) => "locked",
            Some(3) => "jammed",
            Some(4) => "locking",
            Some(5) => "unlocking",
            Some(_) => "unlocked",
        }
    };
    if l.info.assumed_state {
        a.insert("assumed_state".into(), Value::Bool(true));
    }
    if let Some(icon) = &l.icon {
        a.insert("icon".into(), json!(icon));
    }
    a.insert("friendly_name".into(), json!(l.friendly_name));
    a.insert("supported_features".into(), json!(l.features));
    hass.set_state(l.entity_id.clone(), state, a);
}
