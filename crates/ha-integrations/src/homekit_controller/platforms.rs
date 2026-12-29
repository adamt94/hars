//! The entities with more to them than one value: thermostats, covers,
//! fans, humidifiers, locks, televisions, and the numbers, selects and
//! events (`climate.py`, `cover.py`, `fan.py`, `humidifier.py`, `lock.py`,
//! `media_player.py`, `number.py`, `select.py`).

use super::hub::Entity;
use super::kinds::kind::*;
use super::plan::{Plan, What};
use crate::climate::{self, Precision, SetTemperature, Temp};
use crate::hap::model::{Characteristic, Uuid};
use crate::light::BoxFuture;
use crate::media_player::MediaPlayerState;
use crate::sensor::{system_unit, units};
use crate::{cover, fan, humidifier, media_player, num};
use ha_core::{Clock, Context, EntityId, ServiceError};
use serde_json::{Map, Number, Value, json};

/// What to send, in order. `None` where Home Assistant raises an error.
type Puts = Option<Vec<(Uuid, Value)>>;

/// A thermostat's modes and a heater-cooler's, by their numbers.
const THERMOSTAT: &[&str] = &["off", "heat", "cool", "heat_cool"];
const HEATER: &[&str] = &["heat_cool", "heat", "cool"];
const HEAT: i64 = 1;
const COOL: i64 = 2;
const HEAT_COOL: i64 = 3;
/// `TargetMediaStateValues`, and `RemoteKeyValues.PLAY_PAUSE`.
const PLAY: i64 = 0;
const PAUSE: i64 = 1;
const STOP: i64 = 2;
const PLAY_PAUSE: i64 = 11;

fn int(v: &Value) -> Option<i64> {
    match v {
        Value::Bool(on) => Some(i64::from(*on)),
        v => v.as_i64().or_else(|| {
            let whole = v.as_f64().filter(|f| f.fract() == 0.0);
            whole.map(|f| f as i64)
        }),
    }
}

fn truth(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(on) => *on,
        Value::String(s) => !s.is_empty(),
        v => v.as_f64() != Some(0.0),
    }
}

fn temp(n: &Number) -> Temp {
    match n.as_i64() {
        Some(i) => Temp::Int(i),
        None => Temp::Float(n.as_f64().unwrap_or_default()),
    }
}

/// `limit or None`.
fn some(limit: &Option<Number>) -> Option<&Number> {
    limit.as_ref().filter(|n| n.as_f64() != Some(0.0))
}

/// `clamp_enum_to_char`: those of these values it can have.
pub(super) fn clamp(c: &Characteristic, all: impl IntoIterator<Item = i64>) -> Vec<i64> {
    let limit = |n: &Option<Number>| n.as_ref().and_then(Number::as_f64);
    let (min, max) = (limit(&c.min), limit(&c.max));
    all.into_iter()
        .filter(|v| {
            min.is_none_or(|min| *v as f64 >= min)
                && max.is_none_or(|max| *v as f64 <= max)
                && (c.valid.is_empty() || c.valid.contains(v))
        })
        .collect()
}

/// `ranged_value_to_percentage`, and back.
/// `None` for a range of nothing, which Home Assistant divides by.
fn percentage((low, high): (i64, i64), value: f64) -> Option<i64> {
    let (low, high) = (low as f64, high as f64);
    let steps = high - low + 1.0;
    (steps != 0.0).then(|| ((value - (low - 1.0)) * 100.0 / steps).floor() as i64)
}

fn ranged((low, high): (i64, i64), percentage: f64) -> i64 {
    let (low, high) = (low as f64, high as f64);
    num::round_int(percentage * (high - low + 1.0) / 100.0 + (low - 1.0))
}

/// A temperature in the home's unit: a tenth of °C, or a whole °F.
fn show(t: Option<Temp>, system: &str) -> Value {
    if system != "°F" {
        return climate::display_temp(t, Precision::Tenths);
    }
    let class = units::class("temperature");
    let to = |t: Temp| class?.convert(t.get(), "°C", system).map(Temp::Float);
    climate::display_temp(t.and_then(to), Precision::Whole)
}

fn fahrenheit_to_celsius(v: f64) -> f64 {
    let class = units::class("temperature");
    class.and_then(|c| c.convert(v, "°F", "°C")).unwrap_or(v)
}

impl Plan {
    fn has(&self, kind: Uuid) -> bool {
        self.characteristic(kind).is_some()
    }

    fn int(&self, kind: Uuid) -> Option<i64> {
        int(self.value(kind))
    }

    fn can(&self, kind: Uuid, all: impl IntoIterator<Item = i64>) -> Vec<i64> {
        let c = self.characteristic(kind);
        c.map(|c| clamp(c, all)).unwrap_or_default()
    }

    /// `supported_features`, of a platform that has some.
    pub(super) fn features(&self) -> Option<u32> {
        let any = |of: &[(bool, u32)]| {
            let bits = of.iter().filter(|(has, _)| *has).map(|(_, bit)| bit);
            Some(bits.fold(0, |all, bit| all | bit))
        };
        match &self.what {
            What::Light(_) | What::Lock => Some(0),
            What::Climate { heater } => {
                use climate::feature::*;
                let heating = self.has(TEMPERATURE_HEATING_THRESHOLD);
                let cooling = self.has(TEMPERATURE_COOLING_THRESHOLD);
                let common = [
                    (true, TURN_OFF | TURN_ON),
                    (self.has(FAN_STATE_TARGET), FAN_MODE),
                ];
                let own = match heater {
                    true => [
                        (heating || cooling, TARGET_TEMPERATURE),
                        (self.has(SWING), SWING_MODE),
                        (self.has(ROTATION_SPEED), FAN_MODE),
                    ],
                    false => [
                        (self.has(TEMPERATURE_TARGET), TARGET_TEMPERATURE),
                        (heating && cooling, TARGET_TEMPERATURE_RANGE),
                        (self.has(HUMIDITY_TARGET), TARGET_HUMIDITY),
                    ],
                };
                Some(any(&common)? | any(&own)?)
            }
            What::Garage => Some(cover::feature::OPEN | cover::feature::CLOSE),
            What::Cover { .. } => {
                use cover::feature::*;
                let tilts = self.has(VERTICAL_TILT_CURRENT) || self.has(HORIZONTAL_TILT_CURRENT);
                any(&[
                    (true, OPEN | CLOSE | SET_POSITION),
                    (self.has(POSITION_HOLD), STOP),
                    (tilts, OPEN_TILT | CLOSE_TILT | SET_TILT_POSITION),
                ])
            }
            What::Fan { preset, .. } => {
                use fan::feature::*;
                any(&[
                    (true, TURN_OFF | TURN_ON),
                    (self.has(ROTATION_DIRECTION), DIRECTION),
                    (self.has(ROTATION_SPEED), SET_SPEED),
                    (self.has(SWING), OSCILLATE),
                    (self.has(*preset), PRESET_MODE),
                ])
            }
            What::Humidifier { .. } => Some(humidifier::feature::MODES),
            What::Television => {
                use media_player::feature as f;
                let media = self.can(MEDIA_STATE_TARGET, PLAY..=STOP);
                let key = self.can(REMOTE_KEY, [PLAY_PAUSE]) == [PLAY_PAUSE];
                any(&[
                    (true, f::TURN_OFF | f::TURN_ON),
                    (self.has(ACTIVE_IDENTIFIER), f::SELECT_SOURCE),
                    (key || media.contains(&PAUSE), f::PAUSE),
                    (key || media.contains(&PLAY), f::PLAY),
                    (media.contains(&STOP), f::STOP),
                ])
            }
            _ => None,
        }
    }

    fn feature(&self, bit: u32) -> bool {
        self.features().is_some_and(|all| all & bit != 0)
    }

    /// `capability_attributes`.
    pub(super) fn capabilities(&self, system: &str, a: &mut Map<String, Value>) {
        let mut add = |key: &str, v: Value| _ = a.insert(key.to_owned(), v);
        match &self.what {
            What::Climate { heater } => {
                use climate::feature::*;
                add("hvac_modes", json!(self.modes()));
                let (min, max) = self.temperatures();
                add("min_temp", show(Some(min), system));
                add("max_temp", show(Some(max), system));
                if *heater {
                    add("target_temp_step", self.step());
                }
                if self.feature(TARGET_HUMIDITY) {
                    let (min, max) = self.humidities();
                    add("min_humidity", json!(min));
                    add("max_humidity", json!(max));
                }
                if self.feature(FAN_MODE) {
                    add("fan_modes", json!(self.speeds()));
                }
                if self.feature(SWING_MODE) {
                    add("swing_modes", json!(self.swings()));
                }
            }
            What::Event { types, .. } => add("event_types", json!(types)),
            What::Fan { .. } => {
                if self.feature(fan::feature::SET_SPEED | fan::feature::PRESET_MODE) {
                    add("preset_modes", json!(self.presets()));
                }
            }
            What::Humidifier { .. } => {
                let (min, max) = self.humidities();
                add("min_humidity", json!(min));
                add("max_humidity", json!(max));
                add("available_modes", json!(["normal", "auto"]));
            }
            What::Number(_) => {
                let c = self.one();
                let or = |n: Option<&Number>, default: f64| n.map_or(json!(default), |n| json!(n));
                add("min", or(c.and_then(|c| some(&c.min)), 0.0));
                add("max", or(c.and_then(|c| some(&c.max)), 100.0));
                add("step", or(c.and_then(|c| some(&c.step)), 1.0));
                add("mode", json!("auto"));
            }
            What::Select(of) => {
                let options: Vec<&str> = of.options.iter().map(|(name, _)| *name).collect();
                add("options", json!(options));
            }
            What::Television => {
                let names: Vec<&Value> = self.inputs().into_iter().map(|(_, name)| name).collect();
                if !names.is_empty() && self.feature(media_player::feature::SELECT_SOURCE) {
                    add("source_list", json!(names));
                }
            }
            _ => {}
        }
    }

    /// The state of an entity that is there, and its attributes. `None`
    /// where Home Assistant raises an error: it leaves the last one.
    pub(super) fn state(&self, system: &str, a: &mut Map<String, Value>) -> Option<Option<String>> {
        let mut add = |key: &str, v: Value| _ = a.insert(key.to_owned(), v);
        let named = |name: &str| Some(Some(name.to_owned()));
        match &self.what {
            What::Climate { heater } => {
                use climate::feature::*;
                let degrees = |kind| match self.value(kind) {
                    Value::Number(n) => show(Some(temp(n)), system),
                    _ => Value::Null,
                };
                let mode = self.mode()?;
                let auto = !heater
                    && self.int(HEATING_COOLING_TARGET) == Some(HEAT_COOL)
                    && self.feature(TARGET_TEMPERATURE_RANGE);
                add("current_temperature", degrees(TEMPERATURE_CURRENT));
                if self.feature(TARGET_TEMPERATURE) {
                    let of = match (heater, self.int(HEATER_COOLER_TARGET)) {
                        (true, Some(COOL)) => Some(TEMPERATURE_COOLING_THRESHOLD),
                        (true, Some(HEAT)) => Some(TEMPERATURE_HEATING_THRESHOLD),
                        (true, _) => None,
                        (false, _) => (mode != "off" && !auto).then_some(TEMPERATURE_TARGET),
                    };
                    add("temperature", of.map_or(Value::Null, degrees));
                }
                if self.feature(TARGET_TEMPERATURE_RANGE) {
                    let of = |kind| if auto { degrees(kind) } else { Value::Null };
                    add("target_temp_high", of(TEMPERATURE_COOLING_THRESHOLD));
                    add("target_temp_low", of(TEMPERATURE_HEATING_THRESHOLD));
                }
                if !heater {
                    let now = self.value(HUMIDITY_CURRENT);
                    if !now.is_null() {
                        add("current_humidity", now.clone());
                    }
                }
                if self.feature(TARGET_HUMIDITY) {
                    add("humidity", self.value(HUMIDITY_TARGET).clone());
                }
                if self.feature(FAN_MODE) {
                    add("fan_mode", json!(self.speed()?));
                }
                if let Some(action) = self.action() {
                    add("hvac_action", json!(action));
                }
                if self.feature(SWING_MODE) {
                    let swing = [("off", 0), ("vertical", 1)];
                    let now = self.int(SWING);
                    let now = swing.iter().find(|(_, v)| Some(*v) == now)?.0;
                    add("swing_mode", json!(now));
                }
                named(mode)
            }
            What::Garage => {
                let state = self.door()?;
                let obstructed = truth(self.value(OBSTRUCTION));
                add("is_closed", json!(state == "closed"));
                add("obstruction-detected", json!(obstructed));
                named(if state == "stopped" { "open" } else { state })
            }
            What::Cover { .. } => {
                let moving = self.moving()?;
                let closed = self.int(POSITION_CURRENT) == Some(0);
                add("is_closed", json!(closed));
                let position = self.value(POSITION_CURRENT);
                if !position.is_null() {
                    add("current_position", position.clone());
                }
                if let Some(tilt) = self.tilt() {
                    add("current_tilt_position", json!(tilt));
                }
                let obstructed = self.value(OBSTRUCTION);
                if truth(obstructed) {
                    add("obstruction-detected", obstructed.clone());
                }
                named(match moving {
                    "stopped" if closed => "closed",
                    "stopped" => "open",
                    moving => moving,
                })
            }
            What::Fan { preset, .. } => {
                use fan::feature::*;
                if self.feature(DIRECTION) {
                    let way = usize::try_from(self.int(ROTATION_DIRECTION)?).ok()?;
                    add("direction", json!(["forward", "reverse"].get(way)?));
                }
                if self.feature(OSCILLATE) {
                    add("oscillating", json!(self.int(SWING) == Some(1)));
                }
                if self.feature(SET_SPEED) {
                    add("percentage", json!(self.fan_percentage()?));
                    let steps = Some(self.fan_steps()).filter(|n| *n != 0)?;
                    add("percentage_step", json!(100.0 / steps as f64));
                }
                if self.feature(SET_SPEED | PRESET_MODE) {
                    let auto = self.int(*preset) == Some(1);
                    add("preset_mode", json!(auto.then_some("auto")));
                }
                named(if self.fan_on() { "on" } else { "off" })
            }
            What::Humidifier { dry } => {
                for (key, kind) in [
                    ("current_humidity", HUMIDITY_CURRENT),
                    ("humidity", threshold(*dry)),
                ] {
                    let v = self.value(kind);
                    if !v.is_null() {
                        add(key, v.clone());
                    }
                }
                let auto = self.int(HUMIDIFIER_CURRENT) == Some(1);
                add("mode", json!(if auto { "auto" } else { "normal" }));
                match self.value(ACTIVE) {
                    Value::Null => Some(None),
                    on => named(if truth(on) { "on" } else { "off" }),
                }
            }
            What::Lock => {
                let battery = self.value(BATTERY_LEVEL);
                if truth(battery) {
                    add("battery_level", battery.clone());
                }
                Some(match (self.int(LOCK_CURRENT)?, self.int(LOCK_TARGET)) {
                    (2, _) => Some("jammed".to_owned()),
                    (0, Some(1)) => Some("locking".to_owned()),
                    (1, Some(0)) => Some("unlocking".to_owned()),
                    (0, _) => Some("unlocked".to_owned()),
                    (1, _) => Some("locked".to_owned()),
                    (3, _) => None,
                    _ => return None,
                })
            }
            What::Number(_) => Some(match &self.one()?.value {
                Value::Number(n) => Some(temp(n).py_str()),
                _ => None,
            }),
            What::Select(of) => {
                let now = int(&self.one()?.value);
                let chosen = of.options.iter().find(|(_, v)| Some(*v) == now);
                Some(chosen.map(|(name, _)| (*name).to_owned()))
            }
            What::Television => {
                let state = self.playing();
                if state != "off" && truth(self.value(ACTIVE_IDENTIFIER)) {
                    let now = self.value(ACTIVE_IDENTIFIER);
                    let (_, name) = *self.inputs().iter().find(|(id, _)| *id == now)?;
                    if !name.is_null() {
                        add("source", name.clone());
                    }
                }
                named(state)
            }
            _ => None,
        }
    }

    // ---- climate ----

    fn heater(&self) -> bool {
        matches!(self.what, What::Climate { heater: true })
    }

    fn modes(&self) -> Vec<&'static str> {
        let (kind, names) = match self.heater() {
            true => (HEATER_COOLER_TARGET, HEATER),
            false => (HEATING_COOLING_TARGET, THERMOSTAT),
        };
        let can = self.can(kind, 0..names.len() as i64);
        let mut modes: Vec<_> = can.into_iter().map(|v| names[v as usize]).collect();
        if self.heater() {
            modes.push("off");
        }
        modes
    }

    fn mode(&self) -> Option<&'static str> {
        let (kind, names) = match self.heater() {
            true if self.int(ACTIVE) == Some(0) => return Some("off"),
            true => (HEATER_COOLER_TARGET, HEATER),
            false => (HEATING_COOLING_TARGET, THERMOSTAT),
        };
        let mode = usize::try_from(self.int(kind)?).ok()?;
        names.get(mode).copied()
    }

    fn action(&self) -> Option<&'static str> {
        let of = |kind, names: &[&'static str]| {
            let v = self.int(kind).and_then(|v| usize::try_from(v).ok());
            v.and_then(|v| names.get(v).copied())
        };
        if self.heater() {
            return match self.int(ACTIVE) {
                Some(0) => Some("off"),
                _ => of(
                    HEATER_COOLER_CURRENT,
                    &["off", "idle", "heating", "cooling"],
                ),
            };
        }
        let now = of(HEATING_COOLING_CURRENT, &["idle", "heating", "cooling"]);
        if now == Some("idle") && self.int(FAN_STATE_CURRENT) == Some(2) {
            // An idle one shows its fan.
            return Some("fan");
        }
        match self.int(HEATING_COOLING_TARGET) {
            // Some say they are heating when they are off.
            Some(0) => Some("idle"),
            _ => now,
        }
    }

    /// The threshold a heater-cooler is set by now.
    fn heater_threshold(&self) -> Option<&Characteristic> {
        match self.int(HEATER_COOLER_TARGET) {
            Some(COOL) => self.characteristic(TEMPERATURE_COOLING_THRESHOLD),
            Some(HEAT) => self.characteristic(TEMPERATURE_HEATING_THRESHOLD),
            _ => None,
        }
    }

    fn step(&self) -> Value {
        let step = self.heater_threshold().and_then(|c| some(&c.step));
        step.map_or(json!(1.0), |n| json!(n))
    }

    /// `min_temp` and `max_temp`.
    fn temperatures(&self) -> (Temp, Temp) {
        let (low, high) = if self.heater() {
            let c = self.heater_threshold();
            (
                c.and_then(|c| some(&c.min)).map(temp),
                c.and_then(|c| some(&c.max)).map(temp),
            )
        } else {
            let limits = |kind| {
                let c = self.characteristic(kind);
                let min = c.and_then(|c| c.min.as_ref()).map(temp);
                (min, c.and_then(|c| c.max.as_ref()).map(temp))
            };
            match self.int(HEATING_COOLING_TARGET) {
                Some(HEAT_COOL) if self.feature(climate::feature::TARGET_TEMPERATURE_RANGE) => (
                    limits(TEMPERATURE_HEATING_THRESHOLD).0,
                    limits(TEMPERATURE_COOLING_THRESHOLD).1,
                ),
                Some(HEAT..=HEAT_COOL) => limits(TEMPERATURE_TARGET),
                _ => (None, None),
            }
        };
        (
            low.unwrap_or(Temp::Int(climate::DEFAULT_MIN_TEMP)),
            high.unwrap_or(Temp::Int(climate::DEFAULT_MAX_TEMP)),
        )
    }

    /// `min_humidity` and `max_humidity`.
    fn humidities(&self) -> (i64, i64) {
        let whole = |n: &Number| n.as_f64().unwrap_or_default() as i64;
        match self.what {
            What::Humidifier { dry } => {
                let c = self.characteristic(threshold(dry));
                (
                    c.and_then(|c| some(&c.min)).map_or(0, whole),
                    c.and_then(|c| some(&c.max)).map_or(100, whole),
                )
            }
            _ => {
                let c = self.characteristic(HUMIDITY_TARGET);
                let (min, max) = (climate::DEFAULT_MIN_HUMIDITY, climate::DEFAULT_MAX_HUMIDITY);
                (
                    c.and_then(|c| c.min.as_ref()).map_or(min, whole),
                    c.and_then(|c| c.max.as_ref()).map_or(max, whole),
                )
            }
        }
    }

    /// A climate entity's `fan_modes`.
    fn speeds(&self) -> &'static [&'static str] {
        match self.heater() {
            true => &["off", "low", "medium", "high"],
            false => &["on", "auto"],
        }
    }

    /// Its `fan_mode`.
    fn speed(&self) -> Option<&'static str> {
        if !self.heater() {
            let auto = truth(self.value(FAN_STATE_TARGET));
            return Some(if auto { "auto" } else { "on" });
        }
        let speed = self.value(ROTATION_SPEED).as_f64()?;
        Some(match percentage(self.speed_range()?, speed)? {
            67.. => "high",
            34.. => "medium",
            1.. => "low",
            _ => "off",
        })
    }

    fn swings(&self) -> Vec<&'static str> {
        let can = self.can(SWING, 0..=1);
        can.into_iter()
            .map(|v| ["off", "vertical"][v as usize])
            .collect()
    }

    fn set_mode(&self, mode: &str) -> Puts {
        if self.heater() {
            if mode == "off" {
                return Some(vec![(ACTIVE, 0.into())]);
            }
            let v = HEATER.iter().position(|m| *m == mode)?;
            return Some(vec![(ACTIVE, 1.into()), (HEATER_COOLER_TARGET, v.into())]);
        }
        let v = THERMOSTAT.iter().position(|m| *m == mode)?;
        Some(vec![(HEATING_COOLING_TARGET, v.into())])
    }

    fn set_temperature(&self, args: &SetTemperature) -> Puts {
        if self.heater() {
            let kind = match self.int(HEATER_COOLER_TARGET) {
                Some(COOL) => TEMPERATURE_COOLING_THRESHOLD,
                Some(HEAT) => TEMPERATURE_HEATING_THRESHOLD,
                _ => {
                    tracing::warn!(
                        "HomeKit: setting the temperature of '{}' in this mode is not supported",
                        self.name
                    );
                    return Some(Vec::new());
                }
            };
            return Some(vec![(kind, args.temperature?.into())]);
        }
        let mut puts = Vec::new();
        let mut mode = self.mode()?;
        if let Some(new) = args.hvac_mode.as_deref().filter(|new| *new != mode) {
            let v = THERMOSTAT.iter().position(|m| *m == new)?;
            mode = THERMOSTAT[v];
            puts.push((HEATING_COOLING_TARGET, v.into()));
        }
        let (low, high) = (args.target_temp_low, args.target_temp_high);
        let set = |t: Option<f64>| t.filter(|t| *t != 0.0);
        let mut target = args.temperature;
        if mode == "heat_cool"
            && self.feature(climate::feature::TARGET_TEMPERATURE_RANGE)
            && let (Some(low), Some(high)) = (set(low), set(high))
        {
            target = target.or(Some((high + low) / 2.0));
            puts.push((TEMPERATURE_HEATING_THRESHOLD, low.into()));
            puts.push((TEMPERATURE_COOLING_THRESHOLD, high.into()));
        }
        puts.push((TEMPERATURE_TARGET, target?.into()));
        Some(puts)
    }

    // ---- covers ----

    fn door(&self) -> Option<&'static str> {
        let states = ["open", "closed", "opening", "closing", "stopped"];
        let state = usize::try_from(self.int(DOOR_CURRENT)?).ok()?;
        states.get(state).copied()
    }

    fn moving(&self) -> Option<&'static str> {
        let state = usize::try_from(self.int(POSITION_STATE)?).ok()?;
        ["closing", "opening", "stopped"].get(state).copied()
    }

    /// Whether it opens or closes, if it does either.
    pub(super) fn opens(&self) -> Option<bool> {
        let state = match self.what {
            What::Garage => self.door(),
            What::Cover { .. } => self.moving(),
            _ => None,
        };
        match state {
            Some("opening") => Some(true),
            Some("closing") => Some(false),
            _ => None,
        }
    }

    /// `current_cover_tilt_position`: the arc as a percentage.
    fn tilt(&self) -> Option<i64> {
        let of = |kind| {
            let c = self.characteristic(kind);
            c.filter(|c| !c.value.is_null())
        };
        let c = of(VERTICAL_TILT_CURRENT).or_else(|| of(HORIZONTAL_TILT_CURRENT))?;
        let at = c.value.as_f64()?;
        let (min, max) = (c.min.as_ref()?.as_f64()?, c.max.as_ref()?.as_f64()?);
        let range = (max as i64).saturating_sub(min as i64);
        if range <= 0 {
            return None;
        }
        let from = if (min, max) == (-90.0, 0.0) { max } else { min };
        Some((100.0 / range as f64 * (at - from)).trunc().abs() as i64)
    }

    fn set_tilt(&self, position: u8) -> Puts {
        let there = |kind| !self.value(kind).is_null();
        let kind = if there(VERTICAL_TILT_CURRENT) {
            VERTICAL_TILT_TARGET
        } else if there(HORIZONTAL_TILT_CURRENT) {
            HORIZONTAL_TILT_TARGET
        } else {
            return None;
        };
        let c = self.characteristic(kind)?;
        let (min, max) = (c.min.as_ref()?.as_f64()?, c.max.as_ref()?.as_f64()?);
        let part = f64::from(position) / 100.0;
        let v = match (min, max) == (-90.0, 0.0) {
            true => part * (min - max) + max,
            false => part * (max - min) + min,
        };
        Some(vec![(kind, (v as i64).into())])
    }

    // ---- fans ----

    /// `_speed_range`, `_get_rotation_speed_range`.
    fn speed_range(&self) -> Option<(i64, i64)> {
        let c = self.characteristic(ROTATION_SPEED)?;
        let limit = |n: &Option<Number>, default: f64| {
            let n = some(n).and_then(Number::as_f64);
            num::round_int(n.unwrap_or(default))
        };
        Some((limit(&c.min, 0.0).saturating_add(1), limit(&c.max, 100.0)))
    }

    fn fan_on(&self) -> bool {
        matches!(self.what, What::Fan { on, .. } if self.int(on) == Some(1))
    }

    fn fan_percentage(&self) -> Option<i64> {
        if !self.fan_on() {
            return Some(0);
        }
        let speed = self.value(ROTATION_SPEED).as_f64()?;
        percentage(self.speed_range()?, speed)
    }

    /// `speed_count`.
    fn fan_steps(&self) -> i64 {
        let Some((_, max)) = self.speed_range() else {
            return 100;
        };
        let step = self.characteristic(ROTATION_SPEED);
        let step = step.and_then(|c| c.step.as_ref()?.as_f64()).unwrap_or(0.0);
        num::round_int(max.min(100) as f64 / step.max(1.0))
    }

    fn presets(&self) -> &'static [&'static str] {
        match self.what {
            What::Fan { preset, .. } if self.has(preset) => &["auto"],
            _ => &[],
        }
    }

    /// The speed, by hand.
    fn fan_speed(&self, percentage: u8) -> Puts {
        let speed = ranged(self.speed_range()?, f64::from(percentage));
        let mut puts = vec![(ROTATION_SPEED, speed.into())];
        if let What::Fan { preset, .. } = self.what
            && self.has(preset)
        {
            puts.push((preset, 0.into()));
        }
        Some(puts)
    }

    fn fan_turn_on(&self, percentage: Option<u8>, mode: Option<&str>) -> Puts {
        let What::Fan { on, preset } = self.what else {
            return None;
        };
        let mut puts = Vec::new();
        if !self.fan_on() {
            puts.push((on, 1.into()));
        }
        if mode == Some("auto") {
            puts.push((preset, 1.into()));
        } else if let Some(percentage) = percentage
            && self.feature(fan::feature::SET_SPEED)
        {
            puts.extend(self.fan_speed(percentage)?);
        }
        Some(puts)
    }

    // ---- televisions ----

    fn playing(&self) -> &'static str {
        match (truth(self.value(ACTIVE)), self.int(MEDIA_STATE_CURRENT)) {
            (false, _) => "off",
            (_, Some(0)) => "playing",
            (_, Some(1)) => "paused",
            (_, Some(2)) => "idle",
            _ => "on",
        }
    }

    /// The identifiers and names of the inputs.
    fn inputs(&self) -> Vec<(&Value, &Value)> {
        let mut inputs: Vec<(u64, (&Value, &Value))> = Vec::new();
        for part in self.parts.iter().filter(|p| p.input != 0) {
            if inputs.last().is_none_or(|(of, _)| *of != part.input) {
                inputs.push((part.input, (&Value::Null, &Value::Null)));
            }
            let Some((_, input)) = inputs.last_mut() else {
                continue;
            };
            match part.it.kind {
                IDENTIFIER => input.0 = &part.it.value,
                CONFIGURED_NAME => input.1 = &part.it.value,
                _ => {}
            }
        }
        inputs.into_iter().map(|(_, input)| input).collect()
    }

    /// `async_media_play`, `_pause` and `_stop`.
    fn media(&self, to: i64) -> Puts {
        let already = ["playing", "paused", "idle"][to as usize];
        if self.playing() == already {
            return Some(Vec::new());
        }
        let can = |kind, v| self.can(kind, [v]) == [v];
        Some(if can(MEDIA_STATE_TARGET, to) {
            vec![(MEDIA_STATE_TARGET, to.into())]
        } else if to != STOP && can(REMOTE_KEY, PLAY_PAUSE) {
            vec![(REMOTE_KEY, PLAY_PAUSE.into())]
        } else {
            Vec::new()
        })
    }

    fn select_source(&self, source: &str) -> Puts {
        let inputs = self.inputs();
        let (id, _) = inputs.iter().find(|(_, name)| *name == source)?;
        Some(vec![(ACTIVE_IDENTIFIER, (*id).clone())])
    }
}

/// The humidity a humidifier, or a dehumidifier, aims at.
pub(super) fn threshold(dry: bool) -> Uuid {
    match dry {
        true => DEHUMIDIFIER_THRESHOLD,
        false => HUMIDIFIER_THRESHOLD,
    }
}

// ---- the services ----

impl Entity {
    fn plan<T>(&self, of: impl FnOnce(&Plan) -> T) -> T {
        self.with(|item| of(&item.plan))
    }

    fn send(&self, puts: Puts) -> BoxFuture<'_> {
        Box::pin(async move {
            let puts = puts.ok_or_else(|| {
                let name = self.plan(|p| p.name.clone());
                ServiceError::Unknown(format!("'{name}' can't do that as it is"))
            })?;
            match puts.is_empty() {
                true => Ok(()),
                false => self.put(puts).await,
            }
        })
    }

    fn set(&self, kind: Uuid, value: impl Into<Value>) -> BoxFuture<'_> {
        self.send(Some(vec![(kind, value.into())]))
    }
}

macro_rules! common {
    () => {
        fn entity_id(&self) -> &EntityId {
            &self.id
        }
        fn available(&self) -> bool {
            self.is_available()
        }
        fn set_context(&self, clock: &Clock, context: &Context) {
            self.remember(clock, context);
        }
    };
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

impl climate::Climate for Entity {
    common!();
    fn supported_features(&self) -> u32 {
        self.plan(Plan::features).unwrap_or(0)
    }
    fn hvac_mode(&self) -> Option<String> {
        self.plan(Plan::mode).map(str::to_owned)
    }
    fn hvac_modes(&self) -> &[&'static str] {
        // What it can do is behind a lock: `hvac_modes_vec` has it.
        &[]
    }
    fn hvac_modes_vec(&self) -> Vec<String> {
        self.plan(|p| owned(&p.modes()))
    }
    fn fan_modes_vec(&self) -> Vec<String> {
        self.plan(|p| owned(p.speeds()))
    }
    fn swing_modes_vec(&self) -> Vec<String> {
        self.plan(|p| owned(&p.swings()))
    }
    fn native_temperature(&self, value: f64) -> f64 {
        match system_unit(self.hass()) {
            "°F" => fahrenheit_to_celsius(value),
            _ => value,
        }
    }
    fn temp_bounds(&self) -> (Temp, Temp) {
        self.plan(Plan::temperatures)
    }
    fn humidity_bounds(&self) -> (Temp, Temp) {
        let (min, max) = self.plan(Plan::humidities);
        (Temp::Int(min), Temp::Int(max))
    }
    fn set_hvac_mode(&self, mode: &str) -> BoxFuture<'_> {
        self.send(self.plan(|p| p.set_mode(mode)))
    }
    fn set_temperature(&self, args: SetTemperature) -> BoxFuture<'_> {
        self.send(self.plan(|p| p.set_temperature(&args)))
    }
    fn set_humidity(&self, humidity: i64) -> BoxFuture<'_> {
        self.set(HUMIDITY_TARGET, humidity)
    }
    fn set_fan_mode(&self, mode: &str) -> BoxFuture<'_> {
        self.send(self.plan(|p| match p.heater() {
            false => Some(vec![(FAN_STATE_TARGET, i64::from(mode == "auto").into())]),
            true => {
                let speed = match mode {
                    "low" => 33.0,
                    "medium" => 66.0,
                    "high" => 100.0,
                    _ => 0.0,
                };
                let speed = ranged(p.speed_range()?, speed);
                Some(vec![(ROTATION_SPEED, speed.into())])
            }
        }))
    }
    fn set_swing_mode(&self, mode: &str) -> BoxFuture<'_> {
        self.set(SWING, i64::from(mode == "vertical"))
    }
}

impl cover::Cover for Entity {
    common!();
    fn supported_features(&self) -> u32 {
        self.plan(Plan::features).unwrap_or(0)
    }
    fn is_closed(&self) -> Option<bool> {
        self.plan(|p| match p.what {
            What::Garage => p.door().map(|s| s == "closed"),
            _ => Some(p.int(POSITION_CURRENT) == Some(0)),
        })
    }
    fn is_opening(&self) -> Option<bool> {
        Some(self.plan(Plan::opens) == Some(true))
    }
    fn is_closing(&self) -> Option<bool> {
        Some(self.plan(Plan::opens) == Some(false))
    }
    fn current_position(&self) -> Option<u8> {
        self.plan(|p| p.int(POSITION_CURRENT))?.try_into().ok()
    }
    fn current_tilt_position(&self) -> Option<u8> {
        self.plan(Plan::tilt)?.try_into().ok()
    }
    fn last_toggle_direction_open(&self) -> bool {
        self.with(|item| item.opened)
    }
    fn open_cover(&self) -> BoxFuture<'_> {
        match self.plan(|p| p.what == What::Garage) {
            true => self.set(DOOR_TARGET, 0),
            false => self.set(POSITION_TARGET, 100),
        }
    }
    fn close_cover(&self) -> BoxFuture<'_> {
        match self.plan(|p| p.what == What::Garage) {
            true => self.set(DOOR_TARGET, 1),
            false => self.set(POSITION_TARGET, 0),
        }
    }
    fn stop_cover(&self) -> BoxFuture<'_> {
        self.set(POSITION_HOLD, 1)
    }
    fn set_cover_position(&self, position: u8) -> BoxFuture<'_> {
        self.set(POSITION_TARGET, position)
    }
    // Home Assistant offers these two, and they do nothing.
    fn open_cover_tilt(&self) -> BoxFuture<'_> {
        self.send(Some(Vec::new()))
    }
    fn close_cover_tilt(&self) -> BoxFuture<'_> {
        self.send(Some(Vec::new()))
    }
    fn set_cover_tilt_position(&self, position: u8) -> BoxFuture<'_> {
        self.send(self.plan(|p| p.set_tilt(position)))
    }
}

impl fan::Fan for Entity {
    common!();
    fn supported_features(&self) -> u32 {
        self.plan(Plan::features).unwrap_or(0)
    }
    fn is_on(&self) -> bool {
        self.plan(Plan::fan_on)
    }
    fn percentage(&self) -> Option<u8> {
        self.plan(Plan::fan_percentage)?.try_into().ok()
    }
    fn speed_count(&self) -> u32 {
        self.plan(Plan::fan_steps).try_into().unwrap_or(100)
    }
    fn preset_modes(&self) -> Vec<String> {
        self.plan(|p| owned(p.presets()))
    }
    fn turn_on(&self, percentage: Option<u8>, mode: Option<&str>) -> BoxFuture<'_> {
        self.send(self.plan(|p| p.fan_turn_on(percentage, mode)))
    }
    fn turn_off(&self) -> BoxFuture<'_> {
        self.send(self.plan(|p| match p.what {
            What::Fan { on, .. } => Some(vec![(on, 0.into())]),
            _ => None,
        }))
    }
    fn set_percentage(&self, percentage: u8) -> BoxFuture<'_> {
        match percentage {
            0 => self.turn_off(),
            _ => self.send(self.plan(|p| p.fan_speed(percentage))),
        }
    }
    fn set_preset_mode(&self, mode: &str) -> BoxFuture<'_> {
        self.send(self.plan(|p| match p.what {
            What::Fan { preset, .. } => Some(vec![(preset, i64::from(mode == "auto").into())]),
            _ => None,
        }))
    }
    fn oscillate(&self, on: bool) -> BoxFuture<'_> {
        self.set(SWING, i64::from(on))
    }
    fn set_direction(&self, way: &str) -> BoxFuture<'_> {
        let ways = ["forward", "reverse"];
        let way = ways.iter().position(|w| *w == way);
        self.send(way.map(|v| vec![(ROTATION_DIRECTION, v.into())]))
    }
}

impl humidifier::Humidifier for Entity {
    common!();
    fn supported_features(&self) -> u32 {
        humidifier::feature::MODES
    }
    fn is_on(&self) -> bool {
        self.plan(|p| truth(p.value(ACTIVE)))
    }
    fn min_humidity(&self) -> Temp {
        Temp::Int(self.plan(Plan::humidities).0)
    }
    fn max_humidity(&self) -> Temp {
        Temp::Int(self.plan(Plan::humidities).1)
    }
    fn turn(&self, on: bool) -> BoxFuture<'_> {
        self.set(ACTIVE, i64::from(on))
    }
    fn set_humidity(&self, humidity: i64) -> BoxFuture<'_> {
        let dry = self.plan(|p| p.what == What::Humidifier { dry: true });
        self.set(threshold(dry), humidity)
    }
    fn set_mode(&self, mode: &str) -> BoxFuture<'_> {
        let dry = self.plan(|p| p.what == What::Humidifier { dry: true });
        let target = match (mode, dry) {
            ("auto", _) => 0,
            (_, false) => 1,
            (_, true) => 2,
        };
        self.send(Some(vec![
            (HUMIDIFIER_TARGET, target.into()),
            (ACTIVE, 1.into()),
        ]))
    }
}

impl crate::lock::Lock for Entity {
    common!();
    fn lock(&self, _: Option<&str>) -> BoxFuture<'_> {
        self.turn_lock(1)
    }
    fn unlock(&self, _: Option<&str>) -> BoxFuture<'_> {
        self.turn_lock(0)
    }
}

impl Entity {
    fn turn_lock(&self, to: i64) -> BoxFuture<'_> {
        Box::pin(async move {
            self.put(vec![(LOCK_TARGET, to.into())]).await?;
            // Some say how it went only when they are asked.
            self.ask_soon();
            Ok(())
        })
    }
}

impl crate::number::Number for Entity {
    common!();
    fn min_value(&self) -> f64 {
        self.limit(|c| &c.min).unwrap_or(0.0)
    }
    fn max_value(&self) -> f64 {
        self.limit(|c| &c.max).unwrap_or(100.0)
    }
    fn bounds_text(&self) -> (String, String) {
        self.plan(|p| {
            let text =
                |n: Option<&Number>, default: f64| n.map_or(Temp::Float(default), temp).py_str();
            let c = p.one();
            let min = text(c.and_then(|c| some(&c.min)), 0.0);
            (min, text(c.and_then(|c| some(&c.max)), 100.0))
        })
    }
    fn step(&self) -> f64 {
        self.limit(|c| &c.step).unwrap_or(1.0)
    }
    fn set_value(&self, value: f64) -> BoxFuture<'_> {
        self.send(self.plan(|p| Some(vec![(p.one()?.kind, value.into())])))
    }
}

impl Entity {
    fn limit(&self, of: impl Fn(&Characteristic) -> &Option<Number>) -> Option<f64> {
        self.plan(|p| some(of(p.one()?))?.as_f64())
    }
}

impl crate::select::Select for Entity {
    common!();
    fn options(&self) -> Vec<String> {
        self.plan(|p| match p.what {
            What::Select(of) => of.options.iter().map(|(o, _)| (*o).to_owned()).collect(),
            _ => Vec::new(),
        })
    }
    fn current_option(&self) -> Option<String> {
        self.plan(|p| p.state("", &mut Map::new())).flatten()
    }
    fn select_option(&self, option: &str) -> BoxFuture<'_> {
        self.send(self.plan(|p| {
            let What::Select(of) = p.what else {
                return None;
            };
            let (_, v) = of.options.iter().find(|(o, _)| *o == option)?;
            Some(vec![(of.puts, (*v).into())])
        }))
    }
}

impl media_player::MediaPlayer for Entity {
    common!();
    fn supported_features(&self) -> u32 {
        self.plan(Plan::features).unwrap_or(0)
    }
    fn state(&self) -> Option<MediaPlayerState> {
        Some(MediaPlayerState::parse(self.plan(Plan::playing)))
    }
    fn turn_on(&self) -> BoxFuture<'_> {
        self.set(ACTIVE, 1)
    }
    fn turn_off(&self) -> BoxFuture<'_> {
        self.set(ACTIVE, 0)
    }
    fn media_play(&self) -> BoxFuture<'_> {
        self.send(self.plan(|p| p.media(PLAY)))
    }
    fn media_pause(&self) -> BoxFuture<'_> {
        self.send(self.plan(|p| p.media(PAUSE)))
    }
    fn media_stop(&self) -> BoxFuture<'_> {
        self.send(self.plan(|p| p.media(STOP)))
    }
    fn select_source(&self, source: &str) -> BoxFuture<'_> {
        self.send(self.plan(|p| p.select_source(source)))
    }
}
