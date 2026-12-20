//! MQTT lock, cover and fan entities from HA's
//! `components/mqtt/{lock,cover,fan}.py`.
//! Unlike switches these platforms aren't `RestoreEntity`. Their current state
//! comes from broker reports or an optimistic command after publication.

use crate::{cover, fan, lock};
use ha_core::template::{Template, Var, Vars};
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// Extra topic roles subscribed by an actuator beyond `state_topic`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Topic {
    CoverPosition,
    CoverTilt,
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
    Fan {
        on: String,
        off: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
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
}

/// HA keeps is_locked separately from the higher-priority status flags.
/// In particular, an optimistic lock command doesn't clear a jam or open latch.
#[derive(Debug, Clone, Copy, PartialEq)]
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
    Fan(Option<bool>),
}

impl State {
    pub fn name(self) -> &'static str {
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
            Self::Fan(Some(true)) => "on",
            Self::Fan(Some(false)) => "off",
            _ => "unknown",
        }
    }

    pub fn closed(self) -> Option<bool> {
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
            Self::Fan { .. } => State::Fan(None),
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
            Self::Fan { .. } if has_command_topic => fan::feature::TURN_ON | fan::feature::TURN_OFF,
            Self::Fan { .. } => 0,
        }
    }

    pub fn assume(&self, current: &mut State, op: Operation, optimistic: bool) -> bool {
        match (self, current, op) {
            (
                Self::Lock { .. },
                State::Lock { locked, .. },
                Operation::Lock | Operation::Unlock,
            ) if optimistic => {
                *locked = Some(op == Operation::Lock);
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
                *state = if i64::from(pct) <= c.position_closed {
                    "closed"
                } else {
                    "open"
                };
                *position = Some(pct);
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
                *tilt = Some(pct);
                true
            }
            (Self::Fan { .. }, State::Fan(on), Operation::Power(to)) if optimistic => {
                *on = Some(to);
                true
            }
            _ => false,
        }
    }

    pub fn payload(&self, op: Operation) -> Option<&str> {
        match (self, op) {
            (Self::Lock { lock, .. }, Operation::Lock) => Some(lock),
            (Self::Lock { unlock, .. }, Operation::Unlock) => Some(unlock),
            (Self::Lock { open, .. }, Operation::Release) => open.as_deref(),
            (Self::Cover(c), Operation::Open) => c.open.as_deref(),
            (Self::Cover(c), Operation::Close) => c.close.as_deref(),
            (Self::Cover(c), Operation::Stop) => c.stop.as_deref(),
            (Self::Fan { on, .. }, Operation::Power(true)) => Some(on),
            (Self::Fan { off, .. }, Operation::Power(false)) => Some(off),
            _ => None,
        }
    }

    pub fn attributes(&self, state: State, attrs: &mut Map<String, Value>) {
        match self {
            Self::Lock {
                code_format: Some(code),
                ..
            } => {
                attrs.insert("code_format".into(), json!(code));
            }
            Self::Cover(_) => {
                attrs.insert("is_closed".into(), json!(state.closed()));
                if let State::Cover { position, tilt, .. } = state {
                    if let Some(p) = position {
                        attrs.insert("current_position".into(), json!(p));
                    }
                    if let Some(t) = tilt {
                        attrs.insert("current_tilt_position".into(), json!(t));
                    }
                }
            }
            _ => {}
        }
    }

    pub fn report(&self, current: &mut State, value: &str) -> bool {
        if value.is_empty() {
            return false;
        }
        let old = *current;
        match (self, &mut *current) {
            (Self::Lock { reset, states, .. }, State::Lock { status, locked }) => {
                if value.trim().is_empty() {
                    return false;
                }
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
            }
            (Self::Fan { on, off }, State::Fan(power)) => {
                *power = if value == on {
                    Some(true)
                } else if value == off {
                    Some(false)
                } else if value == "None" {
                    None
                } else {
                    return false;
                };
            }
            _ => return false,
        }
        *current != old
    }

    pub fn report_topic(&self, current: &mut State, topic: Topic, value: &str) -> bool {
        if value.is_empty() {
            return false;
        }
        let visible = |s: State| match s {
            State::Cover {
                state,
                position,
                tilt,
                ..
            } => Some((state, position, tilt)),
            _ => None,
        };
        let old = visible(*current);
        match (self, &mut *current, topic) {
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
                                let raw = ha_core::py::str_json(tilt_val);
                                c.tilt_payload_received(tilt, &raw, json_py_float(tilt_val));
                            }
                            match json_py_float(pos_val) {
                                Some(v) => v,
                                None => {
                                    tracing::warn!(
                                        "Payload '{}' is not numeric",
                                        ha_core::py::str_json(pos_val)
                                    );
                                    return visible(*current) != old;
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
                    return visible(*current) != old;
                };
                let clamped = pct.clamp(0, 100) as u8;
                *position = Some(clamped);
                if !c.has_state_topic {
                    *state = if clamped == 0 { "closed" } else { "open" };
                }
            }
            (Self::Cover(c), State::Cover { tilt, .. }, Topic::CoverTilt) => {
                c.tilt_payload_received(tilt, value, parse_py_float(value));
            }
            _ => return false,
        }
        visible(*current) != old
    }
}
