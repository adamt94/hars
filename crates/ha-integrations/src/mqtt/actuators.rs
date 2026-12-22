//! MQTT lock, cover and fan entities from HA's
//! `components/mqtt/{lock,cover,fan}.py`.
//! Unlike switches these platforms aren't `RestoreEntity`. Their current state
//! comes from broker reports or an optimistic command after publication.

use crate::{cover, fan, lock};
use ha_core::template::{Template, Var, Vars};
use serde_json::{Map, Value, json};
use smol_str::SmolStr;
use std::sync::Arc;

/// Extra topic roles subscribed by an actuator beyond `state_topic`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Topic {
    Climate(super::climate::Field),
    Light(super::basic::Field),
    CoverPosition,
    CoverTilt,
    FanPercentage,
    FanPresetMode,
    FanOscillation,
    FanDirection,
}

/// Configuration for an MQTT cover (`components/mqtt/cover.py`).
#[derive(Clone)]
pub struct Cover {
    pub device_class: Option<String>,
    pub open: Option<String>,
    pub close: Option<String>,
    pub stop: Option<String>,
    pub states: [String; 5],
    pub has_state_topic: bool,
    pub position_topic: Option<String>,
    pub position_template: Option<Arc<Template>>,
    pub set_position_topic: Option<String>,
    pub set_position_template: Option<Arc<Template>>,
    pub position_open: i64,
    pub position_closed: i64,
    pub tilt_status_topic: Option<String>,
    pub tilt_status_template: Option<Arc<Template>>,
    pub tilt_command_topic: Option<String>,
    pub tilt_command_template: Option<Arc<Template>>,
    pub payload_stop_tilt: Option<String>,
    pub tilt_min: i64,
    pub tilt_max: i64,
    pub tilt_opened_value: i64,
    pub tilt_closed_value: i64,
    pub tilt_optimistic_cfg: bool,
    pub tilt_open_percentage: u8,
    pub tilt_closed_percentage: u8,
}

impl std::fmt::Debug for Cover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cover")
            .field("device_class", &self.device_class)
            .field("position_topic", &self.position_topic)
            .field("set_position_topic", &self.set_position_topic)
            .field("tilt_status_topic", &self.tilt_status_topic)
            .field("tilt_command_topic", &self.tilt_command_topic)
            .finish_non_exhaustive()
    }
}

/// Configuration for an MQTT fan (`components/mqtt/fan.py`).
#[derive(Clone)]
pub struct Fan {
    pub on: String,
    pub off: String,
    pub speed_range_min: u64,
    pub speed_range_max: u64,
    pub percentage_state_topic: Option<String>,
    pub percentage_command_topic: Option<String>,
    pub percentage_value_template: Option<Arc<Template>>,
    pub percentage_command_template: Option<Arc<Template>>,
    pub payload_reset_percentage: String,
    pub preset_modes: Vec<String>,
    pub preset_mode_state_topic: Option<String>,
    pub preset_mode_command_topic: Option<String>,
    pub preset_mode_value_template: Option<Arc<Template>>,
    pub preset_mode_command_template: Option<Arc<Template>>,
    pub payload_reset_preset_mode: String,
    pub oscillation_state_topic: Option<String>,
    pub oscillation_command_topic: Option<String>,
    pub oscillation_value_template: Option<Arc<Template>>,
    pub oscillation_command_template: Option<Arc<Template>>,
    pub payload_oscillation_on: String,
    pub payload_oscillation_off: String,
    pub direction_state_topic: Option<String>,
    pub direction_command_topic: Option<String>,
    pub direction_value_template: Option<Arc<Template>>,
    pub direction_command_template: Option<Arc<Template>>,
}

impl std::fmt::Debug for Fan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fan")
            .field("speed_range_min", &self.speed_range_min)
            .field("speed_range_max", &self.speed_range_max)
            .field("preset_modes", &self.preset_modes)
            .finish_non_exhaustive()
    }
}

impl Fan {
    pub fn speed_count(&self) -> u32 {
        if self.percentage_command_topic.is_some() {
            (self.speed_range_max - self.speed_range_min + 1).min(100) as u32
        } else {
            100
        }
    }

    /// `math.ceil(percentage_to_ranged_value(self._speed_range, percentage))`.
    pub fn percentage_to_ranged(&self, pct: u8) -> i64 {
        let low = (self.speed_range_min - 1) as f64;
        let span = (self.speed_range_max - self.speed_range_min + 1) as f64;
        (f64::from(pct) * span / 100.0 + low).ceil() as i64
    }

    pub fn features(&self, has_command_topic: bool) -> u32 {
        if !has_command_topic {
            return 0;
        }
        let mut flags = fan::feature::TURN_ON | fan::feature::TURN_OFF;
        if self.oscillation_command_topic.is_some() {
            flags |= fan::feature::OSCILLATE;
        }
        if self.direction_command_topic.is_some() {
            flags |= fan::feature::DIRECTION;
        }
        if self.percentage_command_topic.is_some() {
            flags |= fan::feature::SET_SPEED;
        }
        if self.preset_mode_command_topic.is_some() {
            flags |= fan::feature::PRESET_MODE;
        }
        flags
    }

    pub fn capabilities(&self, has_command_topic: bool) -> Map<String, Value> {
        let mut m = Map::new();
        let f = self.features(has_command_topic);
        if (f & (fan::feature::SET_SPEED | fan::feature::PRESET_MODE)) != 0 {
            m.insert("preset_modes".into(), json!(self.preset_modes));
        }
        m
    }
}

impl Cover {
    /// HA's `MqttCover._setup_from_config` auto-optimistic condition (when
    /// `optimistic` itself is false).
    pub fn auto_optimistic(&self, has_command: bool, has_state: bool) -> bool {
        let no_position = self.set_position_topic.is_none() && self.position_topic.is_none();
        let optimistic_position =
            self.set_position_topic.is_some() && self.position_topic.is_none();
        let no_state = !has_command && !has_state;
        let optimistic_state = has_command && !has_state;
        let no_tilt = self.tilt_command_topic.is_none() && self.tilt_status_topic.is_none();
        let optimistic_tilt = self.tilt_command_topic.is_some() && self.tilt_status_topic.is_none();
        (no_position || optimistic_position)
            && (no_state || optimistic_state)
            && (no_tilt || optimistic_tilt)
    }

    /// Initial `_tilt_optimistic` from `_setup_from_config`.
    pub fn initial_tilt_optimistic(&self) -> bool {
        self.tilt_optimistic_cfg || self.tilt_status_topic.is_none()
    }

    /// `template_config_attributes` added to cover templates.
    pub fn template_vars(&self, vars: &mut Vars) {
        vars.insert("position_open".into(), Var::int(self.position_open));
        vars.insert("position_closed".into(), Var::int(self.position_closed));
        vars.insert("tilt_min".into(), Var::int(self.tilt_min));
        vars.insert("tilt_max".into(), Var::int(self.tilt_max));
    }

    /// `round(percentage_to_ranged_value(self._pos_range, pct))`.
    pub fn position_to_ranged(&self, pct: u8) -> i64 {
        percentage_to_ranged_int(self.position_closed, self.position_open, pct)
    }

    /// `round(percentage_to_ranged_value(self._tilt_range, pct))`.
    pub fn tilt_to_ranged(&self, pct: u8) -> i64 {
        percentage_to_ranged_int(self.tilt_min, self.tilt_max, pct)
    }

    fn tilt_payload_received(
        &self,
        current_tilt: &mut Option<u8>,
        raw: &str,
        numeric: Option<f64>,
    ) {
        let Some(v) = numeric else {
            tracing::warn!("Payload '{raw}' is not numeric");
            return;
        };
        let payload = crate::num::round_int(v);
        let lo = self.tilt_min.min(self.tilt_max);
        let hi = self.tilt_min.max(self.tilt_max);
        if (lo..=hi).contains(&payload) {
            if let Some(level) = ranged_int_to_percentage(self.tilt_min, self.tilt_max, payload) {
                *current_tilt = Some(level.clamp(0, 100) as u8);
            }
        } else {
            tracing::warn!(
                "Payload '{payload}' is out of range, must be between '{}' and '{}' inclusive",
                self.tilt_min,
                self.tilt_max
            );
        }
    }
}

/// Python's `a // b` (floor division toward -infinity) for integers.
fn floor_div(a: i128, b: i128) -> i64 {
    let q = a / b;
    let r = a % b;
    if r != 0 && (r < 0) != (b < 0) {
        (q - 1) as i64
    } else {
        q as i64
    }
}

/// `ranged_value_to_percentage((low + 1, high), value)` for an integer `value`.
pub fn ranged_int_to_percentage(low: i64, high: i64, value: i64) -> Option<i64> {
    let span = i128::from(high) - i128::from(low);
    if span == 0 {
        return None;
    }
    Some(floor_div((i128::from(value) - i128::from(low)) * 100, span))
}

/// `ranged_value_to_percentage((low + 1, high), value)` for a float `value`.
fn ranged_float_to_percentage(low: i64, high: i64, value: f64) -> Option<i64> {
    let span = (high - low) as f64;
    if span == 0.0 {
        return None;
    }
    Some(((value - low as f64) * 100.0 / span).floor() as i64)
}

/// `round(percentage_to_ranged_value((low + 1, high), pct))`.
fn percentage_to_ranged_int(low: i64, high: i64, pct: u8) -> i64 {
    let span = (high - low) as f64;
    crate::num::round_int(f64::from(pct) * span / 100.0 + low as f64)
}

/// Allocation-free ASCII float parse with Python fallback (`py_float_str`).
fn parse_py_float(s: &str) -> Option<f64> {
    let trimmed = s.trim();
    if let Ok(v) = trimmed.parse::<f64>() {
        return v.is_finite().then_some(v);
    }
    crate::num::py_float_str(s).filter(|v| v.is_finite())
}

/// Allocation-free ASCII int parse with Python fallback (`py_int_str`).
fn parse_py_int(s: &str) -> Option<i64> {
    let trimmed = s.trim();
    if let Ok(v) = trimmed.parse::<i64>() {
        return Some(v);
    }
    crate::num::py_int_str(s).and_then(|v| i64::try_from(v).ok())
}

fn json_py_float(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::String(s) => parse_py_float(s),
        _ => None,
    }
}

#[derive(Debug)]
pub enum Actuator {
    Lock {
        code_format: Option<String>,
        lock: String,
        unlock: String,
        open: Option<String>,
        reset: String,
        states: Box<[String; 7]>,
    },
    Cover(Box<Cover>),
    Fan(Box<Fan>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Operation {
    Lock,
    Unlock,
    Release,
    Open,
    Close,
    Stop,
    SetPosition(u8),
    OpenTilt,
    CloseTilt,
    StopTilt,
    SetTiltPosition(u8),
    Power(bool),
    /// Publish `payload_on` without yet assuming optimistic `is_on = true`
    /// (used when `fan.turn_on` also passes percentage or preset_mode).
    PowerOnRaw,
    /// Assume optimistic `is_on = true` after `fan.turn_on` sub-commands finish.
    AssumeFanOn,
    SetPercentage(u8),
    SetPresetMode(SmolStr),
    Oscillate(bool),
    SetDirection(SmolStr),
}

/// HA keeps is_locked separately from the higher-priority status flags.
/// In particular, an optimistic lock command doesn't clear a jam or open latch.
#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Lock {
        status: Option<&'static str>,
        locked: Option<bool>,
    },
    Cover {
        state: &'static str,
        last_open: bool,
        position: Option<u8>,
        tilt: Option<u8>,
        tilt_optimistic: bool,
    },
    Fan {
        on: Option<bool>,
        percentage: Option<u8>,
        preset_mode: Option<SmolStr>,
        oscillating: Option<bool>,
        direction: Option<SmolStr>,
    },
}

impl State {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Lock {
                status: Some(s), ..
            } => s,
            Self::Lock {
                locked: Some(true), ..
            } => "locked",
            Self::Lock {
                locked: Some(false),
                ..
            } => "unlocked",
            Self::Cover { state, .. } => state,
            Self::Fan { on: Some(true), .. } => "on",
            Self::Fan {
                on: Some(false), ..
            } => "off",
            _ => "unknown",
        }
    }

    pub fn closed(&self) -> Option<bool> {
        (self.name() != "unknown").then(|| self.name() == "closed")
    }
}

impl Actuator {
    pub fn initial(&self, optimistic: bool) -> State {
        match self {
            Self::Lock { .. } => State::Lock {
                status: None,
                locked: optimistic.then_some(false),
            },
            Self::Cover(c) => State::Cover {
                state: "unknown",
                last_open: true,
                position: None,
                tilt: None,
                tilt_optimistic: c.initial_tilt_optimistic(),
            },
            Self::Fan(f) => State::Fan {
                on: None,
                percentage: None,
                preset_mode: None,
                oscillating: f.oscillation_state_topic.as_ref().map(|_| false),
                direction: None,
            },
        }
    }

    pub fn features(&self, has_command_topic: bool) -> u32 {
        match self {
            Self::Lock { open: Some(_), .. } if has_command_topic => lock::feature::OPEN,
            Self::Lock { .. } => 0,
            Self::Cover(c) => {
                let mut flags = 0;
                if has_command_topic {
                    if c.open.is_some() {
                        flags |= cover::feature::OPEN;
                    }
                    if c.close.is_some() {
                        flags |= cover::feature::CLOSE;
                    }
                    if c.stop.is_some() {
                        flags |= cover::feature::STOP;
                    }
                }
                if c.set_position_topic.is_some() {
                    flags |= cover::feature::SET_POSITION;
                }
                if c.tilt_command_topic.is_some() {
                    flags |= cover::feature::OPEN_TILT
                        | cover::feature::CLOSE_TILT
                        | cover::feature::STOP_TILT
                        | cover::feature::SET_TILT_POSITION;
                }
                flags
            }
            Self::Fan(f) => f.features(has_command_topic),
        }
    }

    pub fn assume(
        &self,
        current: &mut State,
        op: &Operation,
        optimistic: bool,
        cfg_optimistic: bool,
    ) -> bool {
        match (self, current, op) {
            (
                Self::Lock { .. },
                State::Lock { locked, .. },
                Operation::Lock | Operation::Unlock,
            ) if optimistic => {
                *locked = Some(*op == Operation::Lock);
                true
            }
            (Self::Lock { .. }, State::Lock { status, .. }, Operation::Release) if optimistic => {
                if !matches!(*status, Some("jammed" | "opening" | "locking")) {
                    *status = Some("open");
                }
                true
            }
            (
                Self::Cover(c),
                State::Cover {
                    state, position, ..
                },
                Operation::Open,
            ) if optimistic => {
                *state = "open";
                if c.position_topic.is_some() {
                    *position = Some(100);
                }
                true
            }
            (
                Self::Cover(c),
                State::Cover {
                    state, position, ..
                },
                Operation::Close,
            ) if optimistic => {
                *state = "closed";
                if c.position_topic.is_some() {
                    *position = Some(0);
                }
                true
            }
            (
                Self::Cover(c),
                State::Cover {
                    state, position, ..
                },
                Operation::SetPosition(pct),
            ) if optimistic => {
                *state = if i64::from(*pct) <= c.position_closed {
                    "closed"
                } else {
                    "open"
                };
                *position = Some(*pct);
                true
            }
            (
                Self::Cover(c),
                State::Cover {
                    tilt,
                    tilt_optimistic,
                    ..
                },
                Operation::OpenTilt,
            ) if *tilt_optimistic => {
                *tilt = Some(c.tilt_open_percentage);
                true
            }
            (
                Self::Cover(c),
                State::Cover {
                    tilt,
                    tilt_optimistic,
                    ..
                },
                Operation::CloseTilt,
            ) if *tilt_optimistic => {
                *tilt = Some(c.tilt_closed_percentage);
                true
            }
            (
                Self::Cover(_),
                State::Cover {
                    tilt,
                    tilt_optimistic,
                    ..
                },
                Operation::SetTiltPosition(pct),
            ) if *tilt_optimistic => {
                *tilt = Some(*pct);
                true
            }
            (Self::Fan(_), State::Fan { on, .. }, Operation::Power(to)) if optimistic => {
                *on = Some(*to);
                true
            }
            (Self::Fan(_), State::Fan { on, .. }, Operation::AssumeFanOn) if optimistic => {
                *on = Some(true);
                true
            }
            (Self::Fan(f), State::Fan { percentage, .. }, Operation::SetPercentage(pct))
                if cfg_optimistic || f.percentage_state_topic.is_none() =>
            {
                *percentage = Some(*pct);
                true
            }
            (Self::Fan(f), State::Fan { preset_mode, .. }, Operation::SetPresetMode(pm))
                if cfg_optimistic || f.preset_mode_state_topic.is_none() =>
            {
                *preset_mode = Some(pm.clone());
                true
            }
            (Self::Fan(f), State::Fan { oscillating, .. }, Operation::Oscillate(osc))
                if cfg_optimistic || f.oscillation_state_topic.is_none() =>
            {
                *oscillating = Some(*osc);
                true
            }
            (Self::Fan(f), State::Fan { direction, .. }, Operation::SetDirection(dir))
                if cfg_optimistic || f.direction_state_topic.is_none() =>
            {
                *direction = Some(dir.clone());
                true
            }
            _ => false,
        }
    }

    pub fn payload(&self, op: &Operation) -> Option<&str> {
        match (self, op) {
            (Self::Lock { lock, .. }, Operation::Lock) => Some(lock),
            (Self::Lock { unlock, .. }, Operation::Unlock) => Some(unlock),
            (Self::Lock { open, .. }, Operation::Release) => open.as_deref(),
            (Self::Cover(c), Operation::Open) => c.open.as_deref(),
            (Self::Cover(c), Operation::Close) => c.close.as_deref(),
            (Self::Cover(c), Operation::Stop) => c.stop.as_deref(),
            (Self::Fan(f), Operation::Power(true) | Operation::PowerOnRaw) => Some(&f.on),
            (Self::Fan(f), Operation::Power(false)) => Some(&f.off),
            _ => None,
        }
    }

    pub fn attributes(&self, state: &State, features: u32, attrs: &mut Map<String, Value>) {
        match (self, state) {
            (
                Self::Lock {
                    code_format: Some(code),
                    ..
                },
                _,
            ) => {
                attrs.insert("code_format".into(), json!(code));
            }
            (Self::Cover(_), State::Cover { position, tilt, .. }) => {
                attrs.insert("is_closed".into(), json!(state.closed()));
                if let Some(p) = position {
                    attrs.insert("current_position".into(), json!(p));
                }
                if let Some(t) = tilt {
                    attrs.insert("current_tilt_position".into(), json!(t));
                }
            }
            (
                Self::Fan(f),
                State::Fan {
                    percentage,
                    preset_mode,
                    oscillating,
                    direction,
                    ..
                },
            ) => {
                if (features & fan::feature::DIRECTION) != 0 {
                    attrs.insert("direction".into(), json!(direction.as_deref()));
                }
                if (features & fan::feature::OSCILLATE) != 0 {
                    attrs.insert("oscillating".into(), json!(oscillating));
                }
                let has_speed = (features & fan::feature::SET_SPEED) != 0;
                if has_speed {
                    attrs.insert("percentage".into(), json!(percentage));
                    attrs.insert(
                        "percentage_step".into(),
                        json!(100.0_f64 / f64::from(f.speed_count())),
                    );
                }
                if has_speed || (features & fan::feature::PRESET_MODE) != 0 {
                    attrs.insert("preset_mode".into(), json!(preset_mode.as_deref()));
                }
            }
            _ => {}
        }
    }

    pub fn report(&self, current: &mut State, value: &str) -> bool {
        if value.is_empty() {
            return false;
        }
        match (self, current) {
            (Self::Lock { reset, states, .. }, State::Lock { status, locked }) => {
                if value.trim().is_empty() {
                    return false;
                }
                let old = (*status, *locked);
                if value == reset {
                    *status = None;
                    *locked = None;
                } else if let Some(i) = states.iter().position(|s| s == value) {
                    // LockEntity.state checks these flags in priority order.
                    *status = ["jammed", "opening", "locking", "open", "unlocking"]
                        .get(i)
                        .copied();
                    *locked = Some(i == 5);
                }
                (*status, *locked) != old
            }
            (
                Self::Cover(c),
                State::Cover {
                    state,
                    last_open,
                    position,
                    ..
                },
            ) => {
                let [stopped, opening, closing, open, closed] = &c.states;
                let before = *state;
                let before_last = *last_open;
                *state = if value == stopped {
                    if c.position_topic.is_some() {
                        if *position == Some(0) {
                            "closed"
                        } else {
                            "open"
                        }
                    } else if matches!(before, "closed" | "closing") {
                        "closed"
                    } else {
                        "open"
                    }
                } else if value == opening {
                    *last_open = true;
                    "opening"
                } else if value == closing {
                    *last_open = false;
                    "closing"
                } else if value == open {
                    "open"
                } else if value == closed {
                    "closed"
                } else if value == "None" {
                    "unknown"
                } else {
                    tracing::warn!(
                        "Payload is not supported (e.g. open, closed, opening, closing, stopped): {value}"
                    );
                    return false;
                };
                *state != before || *last_open != before_last
            }
            (Self::Fan(f), State::Fan { on, .. }) => {
                let before = *on;
                *on = if value == f.on {
                    Some(true)
                } else if value == f.off {
                    Some(false)
                } else if value == "None" {
                    None
                } else {
                    return false;
                };
                *on != before
            }
            _ => false,
        }
    }

    pub fn report_topic(
        &self,
        current: &mut State,
        kind: Topic,
        topic: &str,
        raw: &str,
        value: &str,
    ) -> bool {
        match (self, current, kind) {
            (
                Self::Cover(c),
                State::Cover {
                    state,
                    position,
                    tilt,
                    tilt_optimistic,
                    ..
                },
                Topic::CoverPosition,
            ) => {
                if value.is_empty() {
                    return false;
                }
                let old = (*state, *position, *tilt);
                let numeric = if value.trim_start().starts_with('{') {
                    match serde_json::from_str::<Value>(value) {
                        Ok(Value::Object(map)) if !map.is_empty() => {
                            let Some(pos_val) = map.get("position") else {
                                tracing::warn!(
                                    "Template (position_template) returned JSON without position attribute"
                                );
                                return false;
                            };
                            if let Some(tilt_val) = map.get("tilt_position") {
                                if !c.tilt_optimistic_cfg {
                                    *tilt_optimistic = false;
                                }
                                let raw_tilt = ha_core::py::str_json(tilt_val);
                                c.tilt_payload_received(tilt, &raw_tilt, json_py_float(tilt_val));
                            }
                            match json_py_float(pos_val) {
                                Some(v) => v,
                                None => {
                                    tracing::warn!(
                                        "Payload '{}' is not numeric",
                                        ha_core::py::str_json(pos_val)
                                    );
                                    return (*state, *position, *tilt) != old;
                                }
                            }
                        }
                        _ => match parse_py_float(value) {
                            Some(v) => v,
                            None => {
                                tracing::warn!("Payload '{value}' is not numeric");
                                return false;
                            }
                        },
                    }
                } else {
                    match parse_py_float(value) {
                        Some(v) => v,
                        None => {
                            tracing::warn!("Payload '{value}' is not numeric");
                            return false;
                        }
                    }
                };
                let Some(pct) =
                    ranged_float_to_percentage(c.position_closed, c.position_open, numeric)
                else {
                    return (*state, *position, *tilt) != old;
                };
                let clamped = pct.clamp(0, 100) as u8;
                *position = Some(clamped);
                if !c.has_state_topic {
                    *state = if clamped == 0 { "closed" } else { "open" };
                }
                (*state, *position, *tilt) != old
            }
            (Self::Cover(c), State::Cover { tilt, .. }, Topic::CoverTilt) => {
                if value.is_empty() {
                    return false;
                }
                let old = *tilt;
                c.tilt_payload_received(tilt, value, parse_py_float(value));
                *tilt != old
            }
            (Self::Fan(f), State::Fan { percentage, .. }, Topic::FanPercentage) => {
                if value.is_empty() {
                    return false;
                }
                let old = *percentage;
                if value == f.payload_reset_percentage {
                    *percentage = None;
                    return *percentage != old;
                }
                let Some(parsed) = parse_py_int(value) else {
                    tracing::warn!(
                        "'{raw}' received on topic {topic}. '{value}' is not a valid speed within the speed range"
                    );
                    return false;
                };
                let low = (f.speed_range_min - 1) as i64;
                let high = f.speed_range_max as i64;
                let Some(pct) = ranged_int_to_percentage(low, high, parsed) else {
                    return false;
                };
                if !(0..=100).contains(&pct) {
                    tracing::warn!(
                        "'{raw}' received on topic {topic}. '{value}' is not a valid speed within the speed range"
                    );
                    return false;
                }
                *percentage = Some(pct as u8);
                *percentage != old
            }
            (Self::Fan(f), State::Fan { preset_mode, .. }, Topic::FanPresetMode) => {
                if value == f.payload_reset_preset_mode {
                    let changed = preset_mode.is_some();
                    *preset_mode = None;
                    return changed;
                }
                if value.is_empty() {
                    return false;
                }
                if !f.preset_modes.iter().any(|m| m == value) {
                    tracing::warn!(
                        "'{raw}' received on topic {topic}. '{value}' is not a valid preset mode"
                    );
                    return false;
                }
                if preset_mode.as_deref() == Some(value) {
                    return false;
                }
                *preset_mode = Some(SmolStr::new(value));
                true
            }
            (Self::Fan(f), State::Fan { oscillating, .. }, Topic::FanOscillation) => {
                if value.is_empty() {
                    return false;
                }
                let old = *oscillating;
                if value == f.payload_oscillation_on {
                    *oscillating = Some(true);
                } else if value == f.payload_oscillation_off {
                    *oscillating = Some(false);
                }
                *oscillating != old
            }
            (Self::Fan(_), State::Fan { direction, .. }, Topic::FanDirection) => {
                if value.is_empty() {
                    return false;
                }
                if direction.as_deref() == Some(value) {
                    return false;
                }
                *direction = Some(SmolStr::new(value));
                true
            }
            _ => false,
        }
    }
}
