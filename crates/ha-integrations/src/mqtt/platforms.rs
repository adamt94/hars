//! What a discovered `switch` (`switch.py`) and JSON `light`
//! (`light/schema_json.py`) do of their own: a state message read as HA
//! reads it, the command a service call publishes (a JSON light's payload
//! byte for byte as HA's `json_dumps` writes it), what an optimistic one
//! assumes after publishing, what it takes back from the last run
//! (`RestoreEntity`), and the handles the `switch` and `light` components
//! call.
//!
//! The client task owns the entities; a handle keeps a copy of what the
//! components ask between calls (available, on, a light's state) and sends
//! each command to the client on the channel `mqtt.publish` uses.
//!
//! Known differences, for payloads no device sends: a JSON state's dict in
//! a warning is written with its keys sorted (HA keeps the payload's
//! order); an `effect` that isn't a string or null is kept as its Python
//! `str()` (HA keeps the value: `5`, not `"5"`); a `color_temp` that isn't
//! an integer on a light with `color_temp_kelvin` is refused with HA's
//! warning (HA keeps it as given).

use super::actuators::{Actuator, Operation, State};
use super::client::Command;
use super::climate::{Command as ClimateCommand, Config as ClimateConfig};
use super::controls::{Number, Reading};
use super::entity::{LightConfig, Platform};
use super::vacuum::Command as VacuumCommand;
use crate::light::{
    BoxFuture, Capabilities, ColorMode, Flash, Light, LightState, Params, TurnOff, White,
};
use crate::switch::Switch;
use ha_core::{EntityId, ServiceError};
use parking_lot::Mutex;
use serde_json::{Map, Value};
use smol_str::SmolStr;
use std::fmt::Write;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

/// An MQTT light's state (`_attr_*`): what its messages and commands set.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LightNative {
    pub on: Option<bool>,
    pub mode: ColorMode,
    pub brightness: Option<i64>,
    pub kelvin: Option<i64>,
    pub hs: Option<(f64, f64)>,
    pub xy: Option<(f64, f64)>,
    pub rgb: Option<[i64; 3]>,
    pub rgbw: Option<[i64; 4]>,
    pub rgbww: Option<[i64; 5]>,
    /// Shared, not copied, when the state is compared or snapshotted.
    pub effect: Option<SmolStr>,
}

impl LightNative {
    pub fn new(l: &LightConfig) -> LightNative {
        LightNative {
            on: None,
            mode: l.initial_mode,
            brightness: None,
            kelvin: None,
            hs: None,
            xy: None,
            rgb: None,
            rgbw: None,
            rgbww: None,
            effect: None,
        }
    }

    /// As the `light` component reads it.
    pub fn state(&self, l: &LightConfig) -> LightState {
        let f = |v: i64| v as f64;
        LightState {
            on: self.on == Some(true),
            color_mode: Some(self.mode),
            brightness: self.brightness,
            color_temp_kelvin: self.kelvin,
            min_color_temp_kelvin: l.min_kelvin,
            max_color_temp_kelvin: l.max_kelvin,
            hs_color: self.hs,
            xy_color: self.xy,
            rgb_color: self.rgb.map(|c| c.map(f)),
            rgbw_color: self.rgbw.map(|c| c.map(f)),
            rgbww_color: self.rgbww.map(|c| c.map(f)),
            effect: self.effect.as_deref().map(str::to_owned),
        }
    }
}

// ---------------------------------------------------------------- messages

/// `_is_on_map` (`{state_on or payload_on: True, state_off or payload_off:
/// False, "None": None}`, later keys winning): `None` for a payload it
/// doesn't have.
pub(crate) fn switch_value(platform: &Platform, payload: &str) -> Option<Option<bool>> {
    let Platform::Switch {
        payload_on,
        payload_off,
        state_on,
        state_off,
        ..
    } = platform
    else {
        return None;
    };
    let on = state_on
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(payload_on);
    let off = state_off
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(payload_off);
    if payload == "None" {
        Some(None)
    } else if payload == off {
        Some(Some(false))
    } else if payload == on {
        Some(Some(true))
    } else {
        None
    }
}

/// Python's truth of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

/// A number arithmetic takes (`TypeError` otherwise): a bool is 0 or 1.
fn arith(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// Python's `float()` of a JSON value.
fn py_float(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => crate::num::py_float_str(s),
        v => arith(v),
    }
}

/// Python's `int()` of a JSON value.
fn py_int(v: &Value) -> Option<i64> {
    match v {
        Value::String(s) => crate::num::py_int_str(s).and_then(|i| i64::try_from(i).ok()),
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite())
                .map(|f| f.trunc() as i64)
        }),
        Value::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

/// Why `_update_color` stopped: a warning (HA's `except`) or an exception
/// that leaves the callback.
enum ColorError {
    Invalid,
    Raised,
}

/// `_update_color`: a colour all read before any is set.
fn update_color(
    n: &mut LightNative,
    l: &LightConfig,
    values: &Map<String, Value>,
    mode: ColorMode,
) -> Result<(), ColorError> {
    let color = |k: &str| values.get("color").and_then(|c| c.get(k));
    let f = |k: &str| color(k).and_then(py_float).ok_or(ColorError::Invalid);
    let i = |k: &str| color(k).and_then(py_int).ok_or(ColorError::Invalid);
    match mode {
        ColorMode::ColorTemp => {
            let ct = values.get("color_temp").ok_or(ColorError::Invalid)?;
            let k = if l.color_temp_kelvin {
                ct.as_i64().ok_or(ColorError::Invalid)?
            } else {
                let mired = arith(ct).ok_or(ColorError::Invalid)?;
                // `ZeroDivisionError` isn't one HA catches.
                if mired == 0.0 {
                    return Err(ColorError::Raised);
                }
                (1_000_000.0 / mired).floor() as i64
            };
            n.kelvin = Some(k);
            n.mode = ColorMode::ColorTemp;
        }
        ColorMode::Hs => {
            let (h, s) = (f("h")?, f("s")?);
            n.mode = ColorMode::Hs;
            n.hs = Some((h, s));
        }
        ColorMode::Rgb => {
            let c = [i("r")?, i("g")?, i("b")?];
            n.mode = ColorMode::Rgb;
            n.rgb = Some(c);
        }
        ColorMode::Rgbw => {
            let c = [i("r")?, i("g")?, i("b")?, i("w")?];
            n.mode = ColorMode::Rgbw;
            n.rgbw = Some(c);
        }
        ColorMode::Rgbww => {
            let c = [i("r")?, i("g")?, i("b")?, i("c")?, i("w")?];
            n.mode = ColorMode::Rgbww;
            n.rgbww = Some(c);
        }
        ColorMode::White => n.mode = ColorMode::White,
        ColorMode::Xy => {
            let (x, y) = (f("x")?, f("y")?);
            n.mode = ColorMode::Xy;
            n.xy = Some((x, y));
        }
        ColorMode::Onoff | ColorMode::Brightness | ColorMode::Unknown => {}
    }
    Ok(())
}

/// `_state_received`: true if what it tracks changed. A message the
/// callback raises on is logged as HA's client logs it, and nothing is
/// written (what it set before raising stays).
pub(crate) fn light_message(
    n: &mut LightNative,
    l: &LightConfig,
    features: u32,
    entity_id: &str,
    topic: &str,
    text: &str,
) -> bool {
    let raised = || {
        tracing::error!("Exception in _state_received when handling msg on '{topic}': '{text}'");
    };
    let values = match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(m)) => m,
        _ => {
            raised();
            return false;
        }
    };
    let Some(state) = values.get("state") else {
        raised();
        return false;
    };
    let before = n.clone();
    match state {
        Value::String(s) if s == "ON" => n.on = Some(true),
        Value::String(s) if s == "OFF" => n.on = Some(false),
        Value::Null => n.on = None,
        _ => {}
    }
    if let Some(mode) = values.get("color_mode") {
        // `color_mode in supported_color_modes`: an unhashable one raises.
        if mode.is_array() || mode.is_object() {
            raised();
            return false;
        }
        let supported = mode
            .as_str()
            .and_then(ColorMode::parse)
            .filter(|m| l.modes.contains(*m));
        match supported {
            None => tracing::warn!(
                "Invalid color mode '{}' received for entity {entity_id}",
                ha_core::py::str_json(mode)
            ),
            Some(m) => match update_color(n, l, &values, m) {
                Ok(()) => {}
                Err(ColorError::Invalid) => {
                    let all = Value::Object(values.clone());
                    let shown = ha_core::py::str_json(&all);
                    tracing::warn!(
                        "Invalid or incomplete color value '{shown}' received for entity \
                         {entity_id}"
                    );
                }
                Err(ColorError::Raised) => {
                    raised();
                    return false;
                }
            },
        }
    }
    if l.modes.brightness()
        && let Some(b) = values.get("brightness")
    {
        if !truthy(b) {
            tracing::debug!("Ignoring zero brightness value for entity {entity_id}");
        } else {
            match arith(b) {
                // `value_to_brightness((1, scale), value)`.
                Some(v) => {
                    let scaled = v * 255.0 / l.brightness_scale as f64;
                    n.brightness = Some(crate::num::round_int(scaled).clamp(1, 255));
                }
                None => tracing::warn!(
                    "Invalid brightness value '{}' received for entity {entity_id}",
                    ha_core::py::str_json(b)
                ),
            }
        }
    }
    // HA tests `supported_features and EFFECT`: any feature will do.
    if features != 0
        && let Some(effect) = values.get("effect")
    {
        let new = match effect {
            Value::Null => None,
            other => Some(ha_core::py::str_json(other)),
        };
        // Replaced only when it differs: an unchanged effect allocates
        // nothing.
        if n.effect.as_deref() != new.as_deref() {
            n.effect = new.map(|e| SmolStr::new(e.as_ref()));
        }
    }
    *n != before
}

// ---------------------------------------------------------------- commands

/// orjson's float: the same shortest digits as Python's `repr`, fixed
/// from `1e-5` (Python switches below `1e-4`) up to `1e16`, otherwise an
/// exponent without leading zeros (`0.00001`, `1e-6`, `1.5e+16`).
fn json_float(out: &mut String, x: f64) {
    let repr = ha_core::py::repr_float(x);
    let Some((m, e)) = repr.split_once('e') else {
        out.push_str(&repr);
        return;
    };
    let exp: i32 = e.parse().unwrap_or(0);
    let (sign, m) = match m.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", m),
    };
    if exp == -5 {
        let digits = m.replace('.', "");
        let _ = write!(out, "{sign}0.0000{digits}");
    } else {
        let _ = write!(
            out,
            "{sign}{m}e{}{}",
            if exp < 0 { '-' } else { '+' },
            exp.unsigned_abs()
        );
    }
}

/// A JSON object written as HA's `json_dumps` writes a `dict`: in the
/// order keys were first set, compact.
#[derive(Default)]
struct Message(Vec<(&'static str, String)>);

impl Message {
    fn set(&mut self, key: &'static str, value: String) {
        match self.0.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            None => self.0.push((key, value)),
        }
    }

    fn int(&mut self, key: &'static str, v: i64) {
        self.set(key, v.to_string());
    }

    fn float(&mut self, key: &'static str, v: f64) {
        let mut s = String::new();
        json_float(&mut s, v);
        self.set(key, s);
    }

    fn finish(self) -> String {
        let mut out = String::from("{");
        for (i, (k, v)) in self.0.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "\"{k}\":{v}");
        }
        out.push('}');
        out
    }
}

fn floats(pairs: &[(&str, f64)]) -> String {
    let mut out = String::from("{");
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{k}\":");
        json_float(&mut out, *v);
    }
    out.push('}');
    out
}

fn ints(pairs: &[(&str, i64)]) -> String {
    let mut out = String::from("{");
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{k}\":{v}");
    }
    out.push('}');
    out
}

/// What an optimistic light takes on after `turn_on` has published, in
/// the order HA sets it.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct LightOn {
    hs: Option<(f64, f64)>,
    rgb: Option<[i64; 3]>,
    rgbw: Option<[i64; 4]>,
    rgbww: Option<[i64; 5]>,
    xy: Option<(f64, f64)>,
    brightness: Option<i64>,
    kelvin: Option<i64>,
    effect: Option<SmolStr>,
    white: Option<i64>,
}

impl LightOn {
    /// The command sets nothing (a bare `turn_on`, or only a transition
    /// or flash).
    pub fn is_empty(&self) -> bool {
        *self == LightOn::default()
    }

    /// What `async_turn_on` sets before it publishes (an optimistic
    /// light's staged attributes; `is_on` waits for the publish).
    pub fn stage(&self, n: &mut LightNative) {
        if let Some(hs) = self.hs {
            n.mode = ColorMode::Hs;
            n.hs = Some(hs);
        }
        if let Some(c) = self.rgb {
            n.mode = ColorMode::Rgb;
            n.rgb = Some(c);
        }
        if let Some(c) = self.rgbw {
            n.mode = ColorMode::Rgbw;
            n.rgbw = Some(c);
        }
        if let Some(c) = self.rgbww {
            n.mode = ColorMode::Rgbww;
            n.rgbww = Some(c);
        }
        if let Some(xy) = self.xy {
            n.mode = ColorMode::Xy;
            n.xy = Some(xy);
        }
        if let Some(b) = self.brightness {
            n.brightness = Some(b);
        }
        if let Some(k) = self.kelvin {
            n.mode = ColorMode::ColorTemp;
            n.kelvin = Some(k);
            n.hs = None;
        }
        if let Some(e) = &self.effect {
            n.effect = Some(e.clone());
        }
        if let Some(w) = self.white {
            n.mode = ColorMode::White;
            n.brightness = Some(w);
        }
    }
}

/// `_set_flash_and_transition`.
fn flash_and_transition(
    m: &mut Message,
    l: &LightConfig,
    transition: Option<f64>,
    flash: Option<Flash>,
) {
    if let Some(t) = transition {
        m.float("transition", t);
    }
    match flash {
        Some(Flash::Long) => m.int("flash", l.flash_time_long as i64),
        Some(Flash::Short) => m.int("flash", l.flash_time_short as i64),
        None => {}
    }
}

/// `async_turn_on`'s payload, and what an optimistic light then assumes.
pub(crate) fn light_on(l: &LightConfig, p: &Params) -> Result<(String, LightOn), ServiceError> {
    let mut m = Message::default();
    let mut patch = LightOn::default();
    m.set("state", "\"ON\"".into());
    let supports = |mode| l.modes.contains(mode);
    // `_scale_rgbxx`: without `brightness` in the config, the call's
    // brightness scales the colour and isn't sent.
    let mut brightness = p.brightness;
    let mut factor = || -> f64 {
        let b = if l.brightness {
            255
        } else {
            brightness.take().unwrap_or(255)
        };
        b as f64
    };
    // `round(i / 255 * brightness)`.
    let scaled = |v: i64, b: f64| crate::num::round_int(v as f64 / 255.0 * b);
    if let Some(hs) = p.hs_color.filter(|_| supports(ColorMode::Hs)) {
        m.set("color", floats(&[("h", hs.0), ("s", hs.1)]));
        patch.hs = Some(hs);
    }
    if let Some(c) = p.rgb_color.filter(|_| supports(ColorMode::Rgb)) {
        let f = factor();
        let c = c.map(|v| scaled(v, f));
        m.set("color", ints(&[("r", c[0]), ("g", c[1]), ("b", c[2])]));
        patch.rgb = Some([c[0], c[1], c[2]]);
    }
    if let Some(c) = p.rgbw_color.filter(|_| supports(ColorMode::Rgbw)) {
        let f = factor();
        let c = c.map(|v| scaled(v, f));
        m.set(
            "color",
            ints(&[("r", c[0]), ("g", c[1]), ("b", c[2]), ("w", c[3])]),
        );
        patch.rgbw = Some([c[0], c[1], c[2], c[3]]);
    }
    if let Some(c) = p.rgbww_color.filter(|_| supports(ColorMode::Rgbww)) {
        let f = factor();
        let c = c.map(|v| scaled(v, f));
        m.set(
            "color",
            ints(&[
                ("r", c[0]),
                ("g", c[1]),
                ("b", c[2]),
                ("c", c[3]),
                ("w", c[4]),
            ]),
        );
        patch.rgbww = Some([c[0], c[1], c[2], c[3], c[4]]);
    }
    if let Some(xy) = p.xy_color.filter(|_| supports(ColorMode::Xy)) {
        m.set("color", floats(&[("x", xy.0), ("y", xy.1)]));
        patch.xy = Some(xy);
    }
    flash_and_transition(&mut m, l, p.transition, p.flash);
    if let Some(b) = brightness.filter(|_| l.modes.brightness()) {
        // `brightness_to_value((1, scale), b)`, never rounded down to 0.
        let device = crate::num::round_int(b as f64 * l.brightness_scale as f64 / 255.0).max(1);
        m.int("brightness", device);
        patch.brightness = Some(b);
    }
    if let Some(k) = p.color_temp_kelvin {
        let ct = if l.color_temp_kelvin {
            k
        } else if k == 0 {
            return Err(ServiceError::Failed("division by zero".into()));
        } else {
            (1_000_000.0 / k as f64).floor() as i64
        };
        m.int("color_temp", ct);
        patch.kelvin = Some(k);
    }
    if let Some(e) = &p.effect {
        m.set(
            "effect",
            serde_json::to_string(e).unwrap_or_else(|_| "null".into()),
        );
        patch.effect = Some(SmolStr::new(e));
    }
    if let Some(White::Level(Some(w))) = p.white.filter(|_| supports(ColorMode::White)) {
        let normalized = w as f64 / 255.0;
        let level = crate::num::round_int(normalized * l.white_scale as f64)
            .min(l.white_scale)
            .max(1);
        m.int("white", level);
        patch.white = Some(w);
    }
    Ok((m.finish(), patch))
}

/// `async_turn_off`'s payload.
pub(crate) fn light_off(l: &LightConfig, p: &TurnOff) -> String {
    let mut m = Message::default();
    m.set("state", "\"OFF\"".into());
    flash_and_transition(&mut m, l, p.transition, p.flash);
    m.finish()
}

// ---------------------------------------------------------------- restore

/// An optimistic switch's last state: on if it was `on`.
pub(crate) fn restore_switch(last: &Value) -> Option<bool> {
    last.get("state")?.as_str().map(|s| s == "on")
}

fn pair(v: &Value) -> Option<(f64, f64)> {
    let a = v.as_array()?;
    match a.as_slice() {
        [x, y] => Some((x.as_f64()?, y.as_f64()?)),
        _ => None,
    }
}

fn int_list<const N: usize>(v: &Value) -> Option<[i64; N]> {
    let a = v.as_array()?;
    let ints: Option<Vec<i64>> = a.iter().map(Value::as_i64).collect();
    <[i64; N]>::try_from(ints?).ok()
}

/// An optimistic light's last state, over what it has: each attribute
/// the last state has replaces it (`last_attributes.get(key, current)`).
pub(crate) fn restore_light(n: &mut LightNative, last: &Value) {
    let Some(state) = last.get("state").and_then(Value::as_str) else {
        return;
    };
    n.on = Some(state == "on");
    let Some(a) = last.get("attributes").and_then(Value::as_object) else {
        return;
    };
    if let Some(v) = a.get("brightness") {
        n.brightness = v.as_i64();
    }
    // `last_attributes.get(ATTR_COLOR_MODE) or self.color_mode`.
    if let Some(m) = a.get("color_mode").and_then(Value::as_str) {
        if m == "unknown" {
            n.mode = ColorMode::Unknown;
        } else if let Some(m) = ColorMode::parse(m) {
            n.mode = m;
        }
    }
    if let Some(v) = a.get("color_temp_kelvin") {
        n.kelvin = v.as_i64();
    }
    if let Some(v) = a.get("effect") {
        n.effect = v.as_str().map(SmolStr::new);
    }
    if let Some(v) = a.get("hs_color") {
        n.hs = pair(v);
    }
    if let Some(v) = a.get("rgb_color") {
        n.rgb = int_list(v);
    }
    if let Some(v) = a.get("rgbw_color") {
        n.rgbw = int_list(v);
    }
    if let Some(v) = a.get("rgbww_color") {
        n.rgbww = int_list(v);
    }
    if let Some(v) = a.get("xy_color") {
        n.xy = pair(v);
    }
}

// ---------------------------------------------------------------- handles

/// What a service call asks of a discovered entity.
#[derive(Debug)]
pub enum Action {
    Climate(ClimateCommand),
    // None finishes an optimistic turn_on with no publishable attributes.
    Basic(Arc<LightConfig>, Option<Box<super::basic::Command>>),
    Notify(Box<(SmolStr, ha_core::Context)>),
    Vacuum(VacuumCommand),
    Record(Box<(Option<String>, ha_core::Context)>),
    Select(SmolStr, Option<Box<ha_core::Context>>),
    SetValue(f64, Option<Box<ha_core::Context>>),
    Operate(Operation, Option<SmolStr>),
    Switch(bool),
    LightOn(Box<Params>),
    LightOff(TurnOff),
}

/// Entity._async_write_ha_state discards expired contexts on the next
/// write. A subsequent wall-clock correction cannot revive one.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Recent(Option<Box<(jiff::Timestamp, ha_core::Context)>>);

impl Recent {
    pub fn new(clock: &ha_core::Clock, context: ha_core::Context) -> Self {
        Self(Some(Box::new((clock.now(), context))))
    }

    pub fn get(&mut self, clock: &ha_core::Clock) -> Option<ha_core::Context> {
        let (set, context) = self.0.as_deref()?;
        if clock.now().as_microsecond() - set.as_microsecond() > 5_000_000 {
            self.0 = None;
            return None;
        }
        Some(context.clone())
    }
}

/// What the components read of an entity between commands.
#[derive(Default)]
struct Live {
    available: bool,
    on: bool,
    details: Details,
    recent: Recent,
}

#[derive(Default)]
enum Details {
    #[default]
    Plain,
    Vacuum(u32),
    Climate(Arc<ClimateConfig>, Option<SmolStr>),
    Actuator(Arc<Actuator>, State, u32),
    Select(Arc<[String]>, Option<SmolStr>),
    Number(Arc<Number>, Option<Reading>),
    Light(Box<(Capabilities, LightState)>, Arc<LightConfig>),
}

/// A discovered entity as its component holds it.
pub(crate) struct Handle {
    serial: u64,
    entity_id: EntityId,
    tx: mpsc::Sender<Command>,
    live: Mutex<Live>,
}

impl Handle {
    pub fn new(entity_id: EntityId, serial: u64, tx: mpsc::Sender<Command>) -> Handle {
        Handle {
            serial,
            entity_id,
            tx,
            live: Mutex::default(),
        }
    }

    /// The entity was written: what the components read now.
    pub fn set(
        &self,
        available: bool,
        on: bool,
        light: Option<(&Capabilities, LightState, &Arc<LightConfig>)>,
    ) {
        let mut live = self.live.lock();
        live.available = available;
        live.on = on;
        if let Some((caps, state, config)) = light {
            if let Details::Light(pair, current) = &mut live.details {
                *current = config.clone();
                if pair.0 != *caps {
                    pair.0 = caps.clone();
                }
                pair.1 = state;
            } else {
                live.details = Details::Light(Box::new((caps.clone(), state)), config.clone());
            }
        }
    }

    /// A light's staged attributes, which the next call reads before they
    /// are written (HA's entity has them).
    pub fn stage(&self, state: LightState) {
        if let Details::Light(pair, _) = &mut self.live.lock().details {
            pair.1 = state;
        }
    }

    pub fn set_select(
        &self,
        available: bool,
        options: Arc<[String]>,
        current: Option<SmolStr>,
        clock: &ha_core::Clock,
    ) -> Option<ha_core::Context> {
        let mut live = self.live.lock();
        live.available = available;
        live.details = Details::Select(options, current);
        live.recent.get(clock)
    }

    pub fn set_number(
        &self,
        available: bool,
        config: Arc<Number>,
        value: Option<Reading>,
        clock: &ha_core::Clock,
    ) -> Option<ha_core::Context> {
        let mut live = self.live.lock();
        live.available = available;
        live.details = Details::Number(config, value);
        live.recent.get(clock)
    }

    pub fn update_reading(&self, value: Option<Reading>) {
        if let Details::Number(_, current) = &mut self.live.lock().details {
            *current = value;
        }
    }

    pub fn extra(&self) -> Option<Value> {
        match &self.live.lock().details {
            Details::Number(n, value) => Some(n.extra(*value)),
            _ => None,
        }
    }

    async fn send(&self, action: Action) -> Result<(), ServiceError> {
        let gone = || ServiceError::Failed("MQTT is not running".into());
        let (reply, rx) = oneshot::channel();
        let cmd = Command::Entity {
            serial: self.serial,
            entity_id: self.entity_id.clone(),
            action,
            reply,
        };
        self.tx.send(cmd).await.map_err(|_| gone())?;
        rx.await.unwrap_or_else(|_| Err(gone()))
    }
}

impl Handle {
    pub fn set_actuator(
        &self,
        available: bool,
        actuator: Arc<Actuator>,
        state: State,
        features: u32,
        clock: &ha_core::Clock,
    ) -> Option<ha_core::Context> {
        let mut live = self.live.lock();
        live.available = available;
        live.on = matches!(state, State::Fan { on: Some(true), .. });
        live.details = Details::Actuator(actuator, state, features);
        live.recent.get(clock)
    }

    fn operate(&self, op: Operation, code: Option<&str>) -> BoxFuture<'_> {
        Box::pin(self.send(Action::Operate(op, code.map(SmolStr::new))))
    }

    pub fn set_vacuum(&self, available: bool, features: u32) {
        let mut live = self.live.lock();
        live.available = available;
        live.details = Details::Vacuum(features);
    }

    fn actuator_features(&self) -> u32 {
        match self.live.lock().details {
            Details::Actuator(_, _, features) | Details::Vacuum(features) => features,
            _ => 0,
        }
    }

    fn actuator_state(&self) -> Option<State> {
        match &self.live.lock().details {
            Details::Actuator(_, state, _) => Some(state.clone()),
            _ => None,
        }
    }
}

impl crate::lock::Lock for Handle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.live.lock().available
    }
    fn set_context(&self, clock: &ha_core::Clock, context: &ha_core::Context) {
        self.live.lock().recent = Recent::new(clock, context.clone());
    }
    fn supported_features(&self) -> u32 {
        self.actuator_features()
    }
    fn code_format(&self) -> Option<String> {
        if let Details::Actuator(a, ..) = &self.live.lock().details
            && let Actuator::Lock { code_format, .. } = a.as_ref()
        {
            return code_format.clone();
        }
        None
    }
    fn lock(&self, code: Option<&str>) -> BoxFuture<'_> {
        self.operate(Operation::Lock, code)
    }
    fn unlock(&self, code: Option<&str>) -> BoxFuture<'_> {
        self.operate(Operation::Unlock, code)
    }
    fn open(&self, code: Option<&str>) -> BoxFuture<'_> {
        self.operate(Operation::Release, code)
    }
}

impl crate::cover::Cover for Handle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.live.lock().available
    }
    fn set_context(&self, clock: &ha_core::Clock, context: &ha_core::Context) {
        self.live.lock().recent = Recent::new(clock, context.clone());
    }
    fn supported_features(&self) -> u32 {
        self.actuator_features()
    }
    fn is_closed(&self) -> Option<bool> {
        self.actuator_state().and_then(|s| s.closed())
    }
    fn is_opening(&self) -> Option<bool> {
        self.actuator_state().map(|s| s.name() == "opening")
    }
    fn is_closing(&self) -> Option<bool> {
        self.actuator_state().map(|s| s.name() == "closing")
    }
    fn current_position(&self) -> Option<u8> {
        match self.actuator_state() {
            Some(State::Cover { position, .. }) => position,
            _ => None,
        }
    }
    fn current_tilt_position(&self) -> Option<u8> {
        match self.actuator_state() {
            Some(State::Cover { tilt, .. }) => tilt,
            _ => None,
        }
    }
    fn last_toggle_direction_open(&self) -> bool {
        !matches!(
            self.actuator_state(),
            Some(State::Cover {
                last_open: false,
                ..
            })
        )
    }
    fn open_cover(&self) -> BoxFuture<'_> {
        self.operate(Operation::Open, None)
    }
    fn close_cover(&self) -> BoxFuture<'_> {
        self.operate(Operation::Close, None)
    }
    fn stop_cover(&self) -> BoxFuture<'_> {
        self.operate(Operation::Stop, None)
    }
    fn set_cover_position(&self, position: u8) -> BoxFuture<'_> {
        self.operate(Operation::SetPosition(position), None)
    }
    fn open_cover_tilt(&self) -> BoxFuture<'_> {
        self.operate(Operation::OpenTilt, None)
    }
    fn close_cover_tilt(&self) -> BoxFuture<'_> {
        self.operate(Operation::CloseTilt, None)
    }
    fn stop_cover_tilt(&self) -> BoxFuture<'_> {
        self.operate(Operation::StopTilt, None)
    }
    fn set_cover_tilt_position(&self, tilt_position: u8) -> BoxFuture<'_> {
        self.operate(Operation::SetTiltPosition(tilt_position), None)
    }
    fn toggle_cover_tilt(&self) -> BoxFuture<'_> {
        let open = match &self.live.lock().details {
            Details::Actuator(a, State::Cover { tilt: Some(t), .. }, _) => {
                matches!(a.as_ref(), Actuator::Cover(c) if *t <= c.tilt_closed_percentage)
            }
            _ => false,
        };
        if open {
            self.open_cover_tilt()
        } else {
            self.close_cover_tilt()
        }
    }
}

impl crate::fan::Fan for Handle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.live.lock().available
    }
    fn set_context(&self, clock: &ha_core::Clock, context: &ha_core::Context) {
        self.live.lock().recent = Recent::new(clock, context.clone());
    }
    fn supported_features(&self) -> u32 {
        self.actuator_features()
    }
    fn is_on(&self) -> bool {
        self.live.lock().on
    }
    fn percentage(&self) -> Option<u8> {
        match &self.live.lock().details {
            Details::Actuator(_, State::Fan { percentage, .. }, _) => *percentage,
            _ => None,
        }
    }
    fn speed_count(&self) -> u32 {
        match &self.live.lock().details {
            Details::Actuator(a, ..) => match a.as_ref() {
                Actuator::Fan(f) => f.speed_count(),
                _ => 100,
            },
            _ => 100,
        }
    }
    fn preset_modes(&self) -> Vec<String> {
        match &self.live.lock().details {
            Details::Actuator(a, ..) => match a.as_ref() {
                Actuator::Fan(f) => f.preset_modes.clone(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }
    fn turn_on(&self, percentage: Option<u8>, preset_mode: Option<&str>) -> BoxFuture<'_> {
        let pct = percentage.filter(|&p| p > 0);
        let preset = preset_mode.filter(|s| !s.is_empty()).map(SmolStr::new);
        if pct.is_none() && preset.is_none() {
            return self.operate(Operation::Power(true), None);
        }
        Box::pin(async move {
            self.send(Action::Operate(Operation::PowerOnRaw, None))
                .await?;
            if let Some(p) = pct {
                self.send(Action::Operate(Operation::SetPercentage(p), None))
                    .await?;
            }
            if let Some(pm) = preset {
                self.send(Action::Operate(Operation::SetPresetMode(pm), None))
                    .await?;
            }
            self.send(Action::Operate(Operation::AssumeFanOn, None))
                .await
        })
    }
    fn turn_off(&self) -> BoxFuture<'_> {
        self.operate(Operation::Power(false), None)
    }
    fn set_percentage(&self, percentage: u8) -> BoxFuture<'_> {
        self.operate(Operation::SetPercentage(percentage), None)
    }
    fn set_preset_mode(&self, preset_mode: &str) -> BoxFuture<'_> {
        self.operate(Operation::SetPresetMode(SmolStr::new(preset_mode)), None)
    }
    fn oscillate(&self, oscillating: bool) -> BoxFuture<'_> {
        self.operate(Operation::Oscillate(oscillating), None)
    }
    fn set_direction(&self, direction: &str) -> BoxFuture<'_> {
        self.operate(Operation::SetDirection(SmolStr::new(direction)), None)
    }
}

impl crate::notify::Notify for Handle {
    fn entity_id(&self) -> Option<EntityId> {
        Some(self.entity_id.clone())
    }
    fn available(&self) -> bool {
        self.live.lock().available
    }
    fn send_message<'a>(
        &'a self,
        message: &'a str,
        _title: Option<&'a str>,
        context: ha_core::Context,
    ) -> BoxFuture<'a> {
        Box::pin(self.send(Action::Notify(Box::new((message.into(), context)))))
    }
}

impl crate::vacuum::Vacuum for Handle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.live.lock().available
    }
    fn supported_features(&self) -> u32 {
        self.actuator_features()
    }
    fn start(&self) -> BoxFuture<'_> {
        Box::pin(self.send(Action::Vacuum(VacuumCommand::Start)))
    }
    fn pause(&self) -> BoxFuture<'_> {
        Box::pin(self.send(Action::Vacuum(VacuumCommand::Pause)))
    }
    fn stop(&self) -> BoxFuture<'_> {
        Box::pin(self.send(Action::Vacuum(VacuumCommand::Stop)))
    }
    fn return_to_base(&self) -> BoxFuture<'_> {
        Box::pin(self.send(Action::Vacuum(VacuumCommand::Return)))
    }
    fn clean_spot(&self) -> BoxFuture<'_> {
        Box::pin(self.send(Action::Vacuum(VacuumCommand::Spot)))
    }
    fn locate(&self) -> BoxFuture<'_> {
        Box::pin(self.send(Action::Vacuum(VacuumCommand::Locate)))
    }

    fn set_fan_speed(&self, speed: &str) -> BoxFuture<'_> {
        Box::pin(self.send(Action::Vacuum(VacuumCommand::Speed(speed.into()))))
    }
    fn send_command(&self, command: &str, params: Option<Value>) -> BoxFuture<'_> {
        Box::pin(self.send(Action::Vacuum(VacuumCommand::custom(command, params))))
    }
}

impl crate::button::Button for Handle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.live.lock().available
    }
    fn press(&self, at: String, context: &ha_core::Context) -> BoxFuture<'_> {
        Box::pin(self.send(Action::Record(Box::new((Some(at), context.clone())))))
    }
}

impl crate::scene::Scene for Handle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.live.lock().available
    }
    fn activate(&self, _transition: Option<f64>, context: &ha_core::Context) -> BoxFuture<'_> {
        Box::pin(self.send(Action::Record(Box::new((None, context.clone())))))
    }
}

impl crate::select::Select for Handle {
    fn set_context(&self, clock: &ha_core::Clock, context: &ha_core::Context) {
        self.live.lock().recent = Recent::new(clock, context.clone());
    }
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.live.lock().available
    }
    fn options(&self) -> Vec<String> {
        match &self.live.lock().details {
            Details::Select(options, _) => options.to_vec(),
            _ => Vec::new(),
        }
    }
    fn current_option(&self) -> Option<String> {
        match &self.live.lock().details {
            Details::Select(_, current) => current.as_deref().map(str::to_owned),
            _ => None,
        }
    }
    fn select_option(&self, option: &str) -> BoxFuture<'_> {
        Box::pin(self.send(Action::Select(option.into(), None)))
    }
    fn select_option_with_context(
        &self,
        option: &str,
        context: &ha_core::Context,
    ) -> BoxFuture<'_> {
        Box::pin(self.send(Action::Select(
            option.into(),
            Some(Box::new(context.clone())),
        )))
    }
}

impl crate::number::Number for Handle {
    fn set_context(&self, clock: &ha_core::Clock, context: &ha_core::Context) {
        self.live.lock().recent = Recent::new(clock, context.clone());
    }
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.live.lock().available
    }
    fn bounds(&self) -> (f64, f64) {
        match &self.live.lock().details {
            Details::Number(n, _) => n.bounds(),
            _ => (f64::NAN, f64::NAN),
        }
    }
    fn set_value(&self, value: f64) -> BoxFuture<'_> {
        Box::pin(self.send(Action::SetValue(value, None)))
    }
    fn set_value_with_context(&self, value: f64, context: &ha_core::Context) -> BoxFuture<'_> {
        Box::pin(self.send(Action::SetValue(value, Some(Box::new(context.clone())))))
    }
}

impl Switch for Handle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.live.lock().available
    }
    fn is_on(&self) -> bool {
        self.live.lock().on
    }
    fn turn(&self, on: bool) -> BoxFuture<'_> {
        Box::pin(self.send(Action::Switch(on)))
    }
}

impl Light for Handle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn capabilities(&self) -> Capabilities {
        match &self.live.lock().details {
            Details::Light(pair, _) => pair.0.clone(),
            _ => Capabilities::default(),
        }
    }
    fn state(&self) -> LightState {
        match &self.live.lock().details {
            Details::Light(pair, _) => pair.1.clone(),
            _ => LightState::default(),
        }
    }
    fn available(&self) -> bool {
        self.live.lock().available
    }
    fn turn_on(&self, params: Params) -> BoxFuture<'_> {
        let live = self.live.lock();
        if let Details::Light(pair, config) = &live.details
            && let Some(basic) = config.basic()
        {
            let config = config.clone();
            let steps = basic.commands(&config, &pair.1, params);
            drop(live);
            return Box::pin(async move {
                if steps.is_empty() {
                    return self.send(Action::Basic(config, None)).await;
                }
                for step in steps {
                    self.send(Action::Basic(config.clone(), Some(Box::new(step))))
                        .await?;
                }
                Ok(())
            });
        }
        Box::pin(self.send(Action::LightOn(Box::new(params))))
    }
    fn turn_off(&self, params: TurnOff) -> BoxFuture<'_> {
        Box::pin(self.send(Action::LightOff(params)))
    }
}

impl Handle {
    pub fn set_climate(&self, available: bool, c: &Arc<ClimateConfig>, mode: Option<SmolStr>) {
        let mut live = self.live.lock();
        live.available = available;
        live.details = Details::Climate(c.clone(), mode);
    }

    fn climate_config(&self) -> Arc<ClimateConfig> {
        let live = self.live.lock();
        let Details::Climate(c, _) = &live.details else {
            unreachable!("climate initialized before registration")
        };
        c.clone()
    }

    fn climate_command(&self, cmd: ClimateCommand) -> BoxFuture<'_> {
        Box::pin(self.send(Action::Climate(cmd)))
    }
}

impl crate::climate::Climate for Handle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.live.lock().available
    }
    fn supported_features(&self) -> u32 {
        self.climate_config().features()
    }
    fn hvac_mode(&self) -> Option<String> {
        match &self.live.lock().details {
            Details::Climate(_, mode) => mode.as_ref().map(ToString::to_string),
            _ => None,
        }
    }
    fn hvac_modes(&self) -> &[&'static str] {
        &[]
    }
    fn hvac_modes_vec(&self) -> Vec<String> {
        self.climate_config().modes.clone()
    }
    fn fan_modes_vec(&self) -> Vec<String> {
        self.climate_config().fans.clone()
    }
    fn temp_bounds(&self) -> (crate::climate::Temp, crate::climate::Temp) {
        self.climate_config().bounds()
    }
    fn native_temperature(&self, t: f64) -> f64 {
        self.climate_config().native(t)
    }
    fn set_hvac_mode(&self, mode: &str) -> BoxFuture<'_> {
        self.climate_command(ClimateCommand::Mode(mode.into()))
    }
    fn set_fan_mode(&self, mode: &str) -> BoxFuture<'_> {
        self.climate_command(ClimateCommand::Fan(mode.into()))
    }
    fn turn_on(&self) -> BoxFuture<'_> {
        if self.climate_config().power.topic.is_some() {
            self.climate_command(ClimateCommand::Power(true))
        } else {
            self.turn_on_by_mode()
        }
    }
    fn turn_off(&self) -> BoxFuture<'_> {
        if self.climate_config().power.topic.is_some() {
            self.climate_command(ClimateCommand::Power(false))
        } else {
            self.turn_off_by_mode()
        }
    }
    fn set_temperature(&self, args: crate::climate::SetTemperature) -> BoxFuture<'_> {
        Box::pin(async move {
            if let Some(mode) = args.hvac_mode {
                self.set_hvac_mode(&mode).await?;
            }
            if let Some(t) = args.temperature {
                self.send(Action::Climate(ClimateCommand::Target(t)))
                    .await?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn light(v: Value) -> Arc<LightConfig> {
        let cfg = super::super::entity::Config::parse(
            super::super::entity::Domain::Light,
            v.as_object().unwrap(),
        )
        .unwrap();
        cfg.light().unwrap().clone()
    }

    #[test]
    fn floats_are_orjsons() {
        let f = |x| {
            let mut s = String::new();
            json_float(&mut s, x);
            s
        };
        // What `orjson.dumps` 3.11 wrote for each (in the mqtt venv).
        for (x, want) in [
            (2.0, "2.0"),
            (0.35, "0.35"),
            (1e-5, "0.00001"),
            (-1e-5, "-0.00001"),
            (1.5e-5, "0.000015"),
            (0.0001, "0.0001"),
            (1e-6, "1e-6"),
            (1.234e-6, "1.234e-6"),
            (1e-7, "1e-7"),
            (1.5e-7, "1.5e-7"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1.5e16, "1.5e+16"),
            (123456789012345680000.0, "1.2345678901234568e+20"),
            (1e23, "1e+23"),
            (5e-324, "5e-324"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (-0.0, "-0.0"),
        ] {
            assert_eq!(f(x), want, "{x:e}");
        }
        let l = light(json!({"schema": "json", "command_topic": "c"}));
        let off = TurnOff {
            transition: Some(0.00001),
            flash: None,
        };
        assert_eq!(
            light_off(&l, &off),
            r#"{"state":"OFF","transition":0.00001}"#
        );
    }

    #[test]
    fn rgb_is_scaled_by_the_brightness_without_brightness_support() {
        let l = light(json!({"schema": "json", "command_topic": "c",
                             "supported_color_modes": ["rgb"]}));
        let p = Params {
            rgb_color: Some([255, 128, 0]),
            brightness: Some(128),
            ..Default::default()
        };
        let (payload, patch) = light_on(&l, &p).unwrap();
        assert_eq!(payload, r#"{"state":"ON","color":{"r":128,"g":64,"b":0}}"#);
        assert_eq!(patch.brightness, None);
        let l = light(
            json!({"schema": "json", "command_topic": "c", "brightness": true,
                             "brightness_scale": 100, "supported_color_modes": ["rgb"]}),
        );
        let (payload, _) = light_on(&l, &p).unwrap();
        assert_eq!(
            payload,
            r#"{"state":"ON","color":{"r":255,"g":128,"b":0},"brightness":50}"#
        );
    }

    #[test]
    fn white_and_kelvin_payloads() {
        let l = light(
            json!({"schema": "json", "command_topic": "c", "white_scale": 100,
                             "color_temp_kelvin": true,
                             "supported_color_modes": ["hs", "white", "color_temp"]}),
        );
        let p = Params {
            white: Some(White::Level(Some(128))),
            ..Default::default()
        };
        assert_eq!(light_on(&l, &p).unwrap().0, r#"{"state":"ON","white":50}"#);
        let p = Params {
            color_temp_kelvin: Some(2700),
            ..Default::default()
        };
        assert_eq!(
            light_on(&l, &p).unwrap().0,
            r#"{"state":"ON","color_temp":2700}"#
        );
        let p = Params {
            hs_color: Some((30.0, 50.5)),
            ..Default::default()
        };
        assert_eq!(
            light_on(&l, &p).unwrap().0,
            r#"{"state":"ON","color":{"h":30.0,"s":50.5}}"#
        );
    }

    #[test]
    fn switch_payloads_map_as_has_dict() {
        let p = Platform::Switch {
            device_class: None,
            payload_on: "ON".into(),
            payload_off: "OFF".into(),
            state_on: Some("on".into()),
            state_off: Some("on".into()),
        };
        // The later key wins.
        assert_eq!(switch_value(&p, "on"), Some(Some(false)));
        assert_eq!(switch_value(&p, "ON"), None);
        assert_eq!(switch_value(&p, "None"), Some(None));
    }

    #[test]
    fn a_rgbww_message_and_a_restored_light() {
        let l = light(
            json!({"schema": "json", "command_topic": "c", "state_topic": "s",
                             "supported_color_modes": ["rgbww"]}),
        );
        let mut n = LightNative::new(&l);
        assert_eq!(n.mode, ColorMode::Rgbww);
        assert!(light_message(
            &mut n,
            &l,
            l.features,
            "light.x",
            "s",
            r#"{"state":"ON","color_mode":"rgbww","color":{"r":"1","g":2.7,"b":3,"c":4,"w":true}}"#
        ));
        assert_eq!(n.rgbww, Some([1, 2, 3, 4, 1]));
        restore_light(
            &mut n,
            &json!({"state": "off", "attributes": {"color_mode": "rgbww",
                    "rgbww_color": [5, 6, 7, 8, 9], "brightness": null}}),
        );
        assert_eq!(n.on, Some(false));
        assert_eq!(n.rgbww, Some([5, 6, 7, 8, 9]));
        assert_eq!(n.brightness, None);
    }
}
