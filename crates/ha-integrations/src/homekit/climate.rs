//! Thermostats and water heaters (`type_thermostats.py`).

use super::kinds::{Desk, Thing, features, is, truthy};
use crate::hap::served::{Accessory, At, Limits, Num, Numbers};
use crate::sensor::system_unit;
use ha_core::State;
use ha_core::py::str_json;
use serde_json::{Map, Value, json};

const TARGET_TEMPERATURE: u64 = 1;
const TARGET_RANGE: u64 = 2;
const TARGET_HUMIDITY: u64 = 4;
const FAN_MODE: u64 = 8;
const SWING_MODE: u64 = 32;

const OFF: i64 = 0;
const HEAT: i64 = 1;
const COOL: i64 = 2;
const AUTO: i64 = 3;

/// `HC_HASS_TO_HOMEKIT`.
const MODES: [(&str, i64); 7] = [
    ("off", OFF),
    ("heat", HEAT),
    ("cool", COOL),
    ("auto", AUTO),
    ("heat_cool", AUTO),
    ("dry", COOL),
    ("fan_only", COOL),
];
const SPEEDS: [&str; 4] = ["low", "middle", "medium", "high"];
const SWINGS: [&str; 4] = ["on", "both", "horizontal", "vertical"];

fn number(state: &State, key: &str) -> Option<f64> {
    let value = state.attributes.get(key)?;
    Num::of(value).map(Num::float)
}

fn texts<'a>(state: &'a State, key: &str) -> Vec<&'a str> {
    let all = state.attributes.get(key).and_then(Value::as_array);
    let all = all.into_iter().flatten();
    all.filter_map(Value::as_str).collect()
}

/// The unit of the house's temperatures; a controller's are in °C.
#[derive(Clone, Copy, PartialEq)]
struct Unit(bool);

impl Unit {
    fn of(desk: &Desk<'_>) -> Self {
        Self(system_unit(desk.hass) == "°F")
    }

    /// `temperature_to_homekit`.
    fn celsius(self, temperature: f64) -> f64 {
        match self.0 {
            true => (temperature - 32.0) / 1.8,
            false => temperature,
        }
    }

    /// `temperature_to_states`.
    fn states(self, temperature: f64) -> f64 {
        match self.0 {
            true => temperature * 1.8 + 32.0,
            false => temperature,
        }
    }

    fn name(self) -> &'static str {
        if self.0 { "°F" } else { "°C" }
    }

    /// `_get_temperature_range_from_state`.
    fn range(self, state: &State, usual: (i64, i64)) -> (Num, Num) {
        let limit = |key: &str, usual: i64| match number(state, key) {
            Some(limit) if limit != 0.0 => {
                Num::F((self.celsius(limit) * 2.0).round_ties_even() / 2.0)
            }
            _ => Num::I(usual),
        };
        let (one, other) = (limit("min_temp", usual.0), limit("max_temp", usual.1));
        let least = greater(lesser(one, other), Num::I(0));
        (least, greater(greater(one, other), least))
    }

    fn current(self, state: &State) -> Option<f64> {
        number(state, "current_temperature").map(|t| self.celsius(t))
    }

    fn target(self, state: &State) -> Option<f64> {
        number(state, "temperature").map(|t| self.celsius(t))
    }
}

/// Python's `min`: of equals, the first. A bridge that writes `7.0` for a
/// `7` is another one to a controller.
fn lesser(one: Num, other: Num) -> Num {
    if other.float() < one.float() {
        other
    } else {
        one
    }
}

/// Python's `max`.
fn greater(one: Num, other: Num) -> Num {
    if other.float() > one.float() {
        other
    } else {
        one
    }
}

fn between((least, most): (Num, Num)) -> Limits {
    Limits {
        min: Some(least),
        max: Some(most),
        step: None,
    }
}

/// `_hk_hvac_mode_from_state`.
fn mode_of(state: &State) -> Option<i64> {
    let found = MODES.iter().find(|(name, _)| *name == state.state);
    found.map(|(_, mode)| *mode)
}

/// `ordered_list_item_to_percentage`, of the place in the list.
fn percentage(place: usize, all: usize) -> i64 {
    ((place + 1) * 100 / all) as i64
}

/// The fan of a thermostat.
struct Blower {
    active: At,
    swing: Option<At>,
    /// The mode that swings.
    swings: &'static str,
    speed: Option<At>,
    current: Option<At>,
    auto: Option<At>,
    /// The speeds it has, slowest first.
    speeds: Vec<&'static str>,
    /// Its modes, by their name in lower case.
    modes: Vec<(String, String)>,
}

impl Blower {
    fn new(a: &mut Accessory, numbers: &mut dyn Numbers, state: &State, to: u16) -> Option<Self> {
        let has = |feature| features(state) & feature != 0;
        let mut modes: Vec<(String, String)> = Vec::new();
        if has(FAN_MODE) {
            for mode in texts(state, "fan_modes") {
                let low = mode.to_lowercase();
                match modes.iter_mut().find(|(name, _)| *name == low) {
                    Some((_, last)) => mode.clone_into(last),
                    None => modes.push((low, mode.to_owned())),
                }
            }
        }
        let knows = |mode: &str| modes.iter().any(|(name, _)| name == mode);
        let speeds: Vec<&str> = SPEEDS.into_iter().filter(|s| knows(s)).collect();
        let auto = knows("auto") && (knows("on") || !speeds.is_empty());
        let swing_modes = texts(state, "swing_modes");
        let swings = SWINGS.into_iter().find(|s| swing_modes.contains(s));
        let swings = swings.filter(|_| has(SWING_MODE));
        let mut more = Vec::new();
        if !speeds.is_empty() {
            more.push("RotationSpeed");
        }
        if auto {
            more.push("TargetFanState");
        }
        if swings.is_some() {
            more.push("SwingMode");
        }
        if more.is_empty() {
            return None;
        }
        let action = state.attributes.get("hvac_action");
        let acts = action.is_some_and(|a| !a.is_null());
        if acts {
            more.push("CurrentFanState");
        }
        let service = a.add(numbers, "Fanv2", "", &more);
        a.link(to, service);
        let speed = (!speeds.is_empty()).then(|| a.find(service, "RotationSpeed"));
        let this = Self {
            active: a.find(service, "Active"),
            swing: swings.map(|_| a.find(service, "SwingMode")),
            swings: swings.unwrap_or_default(),
            speed,
            current: acts.then(|| a.find(service, "CurrentFanState")),
            auto: auto.then(|| a.find(service, "TargetFanState")),
            speeds,
            modes,
        };
        a.init(this.active, 1);
        for (at, title) in [
            (this.swing, "Swing Mode"),
            (this.speed, "Fan Mode"),
            (this.current, "Fan State"),
            (this.auto, "Fan Auto"),
        ] {
            if let Some(at) = at {
                a.title(at, title);
            }
        }
        if let Some(speed) = speed {
            let step = 100.0 / this.speeds.len() as f64;
            let limits = Limits {
                step: Some(Num::F(step)),
                ..Limits::default()
            };
            a.limit(speed, limits);
            a.init(speed, 100);
        }
        Some(this)
    }

    /// `_async_update_fan_state`.
    fn update(&self, a: &mut Accessory, state: &State) {
        let text = |key: &str| state.attributes.get(key).and_then(Value::as_str);
        if let Some(at) = self.swing
            && let Some(mode) = text("swing_mode").filter(|mode| !mode.is_empty())
        {
            a.set(at, i64::from(SWINGS.contains(&mode)));
        }
        let mode = text("fan_mode").map(str::to_lowercase);
        let mode = mode.as_deref();
        if let Some(at) = self.speed
            && let Some(place) = self.speeds.iter().position(|s| Some(*s) == mode)
        {
            a.set(at, percentage(place, self.speeds.len()));
        }
        if let Some(at) = self.auto {
            a.set(at, i64::from(mode == Some("auto")));
        }
        if let Some(at) = self.current {
            match text("hvac_action") {
                Some("off") => _ = a.set(at, 0),
                Some("idle" | "preheating" | "defrosting") => _ = a.set(at, 1),
                Some("heating" | "cooling" | "drying" | "fan") => _ = a.set(at, 2),
                None | Some("") => {}
                // Home Assistant stops here.
                Some(_) => return,
            }
        }
        let on = state.state != "off" && mode != Some("off");
        a.set(self.active, i64::from(on));
    }

    fn named(&self, mode: &str) -> Option<&str> {
        let found = self.modes.iter().find(|(name, _)| name == mode);
        found.map(|(_, name)| name.as_str())
    }

    /// `percentage_to_ordered_list_item`.
    fn speed_at(&self, at: f64) -> Option<&'static str> {
        let all = self.speeds.len();
        let mut there = self.speeds.iter().enumerate();
        let found = there.find(|(place, _)| at <= percentage(*place, all) as f64);
        found
            .map(|(_, speed)| *speed)
            .or(self.speeds.last().copied())
    }

    /// `_get_on_mode`.
    fn on_mode(&self) -> Option<&str> {
        self.speed_at(50.0).or_else(|| self.named("on"))
    }

    fn written(&self, desk: &mut Desk<'_>, at: At, value: &Value) {
        let on = truthy(value);
        if Some(at) == self.swing {
            let mode = if on { self.swings } else { "off" };
            let data = json!({"entity_id": desk.entity, "swing_mode": mode});
            desk.call("climate", "set_swing_mode", data, Value::Null);
            return;
        }
        let mode = if Some(at) == self.speed {
            self.speed_at(Num::of(value).map_or(0.0, Num::float) - 1.0)
        } else if Some(at) == self.auto {
            if on {
                self.named("auto")
            } else {
                self.on_mode()
            }
        } else if at == self.active {
            let off = self.named("off");
            if off.is_none() {
                // It can't be turned off: shows that it is on.
                desk.accessory.quietly(at, 1);
                desk.accessory.tell(at);
                return;
            }
            if on { self.on_mode() } else { off }
        } else {
            return;
        };
        if let Some(mode) = mode {
            let data = json!({"entity_id": desk.entity, "fan_mode": mode});
            desk.call("climate", "set_fan_mode", data, Value::Null);
        }
    }
}

pub(super) struct Thermostat {
    unit: Unit,
    doing: At,
    mode: At,
    current: At,
    target: At,
    units: At,
    /// The least and most of a range: when it heats and when it cools.
    range: Option<(At, At)>,
    humidity: Option<At>,
    wanted_humidity: Option<At>,
    /// HomeKit's modes it has, with the house's name for each.
    modes: Vec<(i64, &'static str)>,
    fan: Option<Blower>,
}

const USUAL: (i64, i64) = (7, 35);

impl Thermostat {
    /// `None` for one without a mode that HomeKit knows.
    pub fn new(desk: &mut Desk<'_>, numbers: &mut dyn Numbers, state: &State) -> Option<Self> {
        let has = |feature| features(state) & feature != 0;
        let modes = modes(state);
        let unit = Unit::of(desk);
        let limits = between(unit.range(state, USUAL));
        let measures = state.attributes.contains_key("current_humidity") || has(TARGET_HUMIDITY);
        let mut more = Vec::new();
        if has(TARGET_RANGE) {
            more.extend(["CoolingThresholdTemperature", "HeatingThresholdTemperature"]);
        }
        if measures {
            more.push("CurrentRelativeHumidity");
        }
        if has(TARGET_HUMIDITY) {
            more.push("TargetRelativeHumidity");
        }
        let a = &mut *desk.accessory;
        let service = a.add(numbers, "Thermostat", "", &more);
        a.lead(service);
        // Its numbers are given by now, as in Home Assistant.
        let first = modes.first()?.0;
        let find = |a: &Accessory, there: bool, name| there.then(|| a.find(service, name));
        let range = find(a, has(TARGET_RANGE), "HeatingThresholdTemperature");
        let range = range.map(|low| (low, a.find(service, "CoolingThresholdTemperature")));
        let mut this = Self {
            unit,
            doing: a.find(service, "CurrentHeatingCoolingState"),
            mode: a.find(service, "TargetHeatingCoolingState"),
            current: a.find(service, "CurrentTemperature"),
            target: a.find(service, "TargetTemperature"),
            units: a.find(service, "TemperatureDisplayUnits"),
            range,
            humidity: find(a, measures, "CurrentRelativeHumidity"),
            wanted_humidity: find(a, has(TARGET_HUMIDITY), "TargetRelativeHumidity"),
            modes,
            fan: None,
        };
        a.init(this.mode, first);
        let valid: Vec<i64> = this.modes.iter().map(|(mode, _)| *mode).collect();
        a.allow(this.mode, &valid);
        // Siri asks for "auto" whether or not there is one.
        a.take_any(this.mode);
        a.init(this.current, 21.0);
        a.limit(this.target, limits);
        a.init(this.target, 21.0);
        if let Some((low, high)) = this.range {
            a.limit(high, limits);
            a.init(high, 23.0);
            a.limit(low, limits);
            a.init(low, 19.0);
        }
        if let Some(at) = this.wanted_humidity {
            let limit = |key: &str, usual: i64| {
                let limit = state.attributes.get(key).and_then(Num::of);
                limit.unwrap_or(Num::I(usual))
            };
            let least = lesser(limit("min_humidity", 30), limit("max_humidity", 99));
            // Not the most, which HomeKit shows wrongly.
            let limits = Limits {
                min: Some(least),
                ..Limits::default()
            };
            a.limit(at, limits);
            a.init(at, 50);
        }
        if let Some(at) = this.humidity {
            a.init(at, 50);
        }
        this.fan = Blower::new(a, numbers, state, service);
        Some(this)
    }

    fn named(&self, mode: i64) -> Option<&'static str> {
        let found = self.modes.iter().find(|(there, _)| *there == mode);
        found.map(|(_, name)| *name)
    }
}

/// `_configure_hvac_modes`.
fn modes(state: &State) -> Vec<(i64, &'static str)> {
    let mut there = texts(state, "hvac_modes");
    if there.is_empty() {
        there = vec!["heat", "cool", "heat_cool", "off"];
    }
    let mut modes: Vec<(i64, &str)> = Vec::new();
    for (name, mode) in MODES {
        let better = match name {
            "auto" => there.contains(&"heat_cool"),
            "dry" | "fan_only" => there.contains(&"cool"),
            _ => false,
        };
        if better || !there.contains(&name) {
            continue;
        }
        match modes.iter_mut().find(|(there, _)| *there == mode) {
            Some((_, last)) => *last = name,
            None => modes.push((mode, name)),
        }
    }
    modes
}

impl Thing for Thermostat {
    fn reshapes(&self) -> &'static [&'static str] {
        &[
            "min_humidity",
            "max_temp",
            "min_temp",
            "fan_modes",
            "hvac_modes",
        ]
    }

    fn update(&mut self, desk: &mut Desk<'_>, state: &State) {
        let a = &mut *desk.accessory;
        if let Some(mode) = mode_of(state) {
            if self.named(mode).is_some() {
                a.set(self.mode, mode);
            } else {
                tracing::debug!("{}: no such mode: {}", state.entity_id, state.state);
            }
        }
        let action = state.attributes.get("hvac_action").and_then(Value::as_str);
        if let Some(action) = action.filter(|a| !a.is_empty()) {
            let doing = match action {
                "heating" | "preheating" | "defrosting" => HEAT,
                "cooling" | "drying" | "fan" => COOL,
                _ => OFF,
            };
            a.set(self.doing, doing);
        }
        if let Some(current) = self.unit.current(state) {
            a.set(self.current, current);
        }
        for (at, key) in [
            (self.humidity, "current_humidity"),
            (self.wanted_humidity, "humidity"),
        ] {
            if let Some((at, humidity)) = at.zip(number(state, key)) {
                a.set(at, humidity);
            }
        }
        let range = |key: &str| number(state, key).map(|t| self.unit.celsius(t));
        let (low, high) = (range("target_temp_low"), range("target_temp_high"));
        if let Some((heats, cools)) = self.range {
            if let Some(high) = high {
                a.set(cools, high);
            }
            if let Some(low) = low {
                a.set(heats, low);
            }
        }
        let target = self.unit.target(state).or_else(|| {
            // One with a range is to have a target, too.
            let mode = a.get(self.mode).number() as i64;
            match mode {
                _ if features(state) & TARGET_RANGE == 0 => None,
                HEAT => low,
                COOL => high,
                _ => None,
            }
        });
        if let Some(target) = target.filter(|t| *t != 0.0) {
            a.set(self.target, target);
        }
        a.set(self.units, i64::from(self.unit.0));
        if let Some(fan) = &self.fan {
            fan.update(a, state);
        }
    }

    fn written(&mut self, desk: &mut Desk<'_>, at: At, value: &Value) {
        if let Some(fan) = &self.fan {
            fan.written(desk, at, value);
        }
    }

    /// `_set_chars`.
    fn all_written(&mut self, desk: &mut Desk<'_>, sent: &[(At, Value)]) {
        // Its fan's are another service's.
        if sent.iter().all(|(at, _)| at.0 != self.target.0) {
            return;
        }
        let of = |at: Option<At>| {
            let sent = sent.iter().rev().find(|(to, _)| Some(*to) == at);
            sent.map(|(_, value)| value)
        };
        let of_target = of(Some(self.target));
        let target = of_target.and_then(Num::of).map(Num::float);
        let Some(state) = desk.hass.states().get(desk.entity) else {
            desk.failed = true;
            return;
        };
        let has = |feature| features(&state) & feature != 0;
        let now = mode_of(&state);
        let mut said = Vec::new();
        let mut data = Map::new();
        data.insert("entity_id".into(), json!(desk.entity));
        // It is also sent when somebody only looks at the temperature.
        let mode = of(Some(self.mode));
        if let Some(sent) = mode.filter(|mode| now.is_none_or(|now| !is(mode, now))) {
            let known = self.modes.iter().find(|(mode, _)| is(sent, *mode));
            let name = known.map(|(_, name)| *name).or_else(|| {
                let current = self.unit.current(&state);
                let cools = target.zip(current).is_some_and(|(t, c)| t < c);
                let order = match cools {
                    false => [AUTO, HEAT, COOL, OFF],
                    true => [AUTO, COOL, HEAT, OFF],
                };
                let mode = order.into_iter().find(|m| self.named(*m).is_some())?;
                desk.accessory.quietly(self.mode, mode);
                self.named(mode)
            });
            data.insert("hvac_mode".into(), name.into());
            said.push(format!("TargetHeatingCoolingState to {}", str_json(sent)));
            let data = Value::Object(data.clone());
            desk.call("climate", "set_hvac_mode", data, said[0].clone().into());
        }
        let (low, high) = self.range.unzip();
        let (mut low, mut high) = (of(low), of(high));
        let mut sets = false;
        if let Some((sent, target)) = of_target.zip(target) {
            if has(TARGET_TEMPERATURE) {
                sets = true;
                said.push(format!("TargetTemperature to {}°C", str_json(sent)));
                data.insert("temperature".into(), self.unit.states(target).into());
            } else if has(TARGET_RANGE) {
                match now {
                    Some(HEAT) => low = low.or(Some(sent)),
                    Some(COOL) => high = high.or(Some(sent)),
                    _ => {}
                }
            }
        }
        if let Some((heats, cools)) = self.range.filter(|_| low.is_some() || high.is_some()) {
            sets = true;
            let a = &*desk.accessory;
            let (least, most) = self.unit.range(&state, USUAL);
            let mut from = a.get(heats).number();
            let mut to = a.get(cools).number();
            if let Some(sent) = high {
                said.push(format!(
                    "CoolingThresholdTemperature to {}°C",
                    str_json(sent)
                ));
                to = Num::of(sent).map_or(to, Num::float);
                if to < from {
                    from = to - 5.0;
                }
            }
            if let Some(sent) = low {
                said.push(format!(
                    "HeatingThresholdTemperature to {}°C",
                    str_json(sent)
                ));
                from = Num::of(sent).map_or(from, Num::float);
                if from > to {
                    to = from + 5.0;
                }
            }
            let (from, to) = (from.max(least.float()), to.min(most.float()));
            data.insert("target_temp_high".into(), self.unit.states(to).into());
            data.insert("target_temp_low".into(), self.unit.states(from).into());
        }
        if sets {
            let data = Value::Object(data);
            desk.call("climate", "set_temperature", data, said.join(", ").into());
        }
        if let Some(humidity) = of(self.wanted_humidity) {
            let data = json!({"entity_id": desk.entity, "humidity": humidity});
            let said = format!("{}%", str_json(humidity));
            desk.call("climate", "set_humidity", data, said.into());
        }
    }
}

pub(super) struct WaterHeater {
    unit: Unit,
    doing: At,
    mode: At,
    current: At,
    target: At,
    units: At,
    /// It can be turned on and off, or has a mode for that.
    switches: bool,
    turns_off: bool,
}

impl WaterHeater {
    pub fn new(desk: &mut Desk<'_>, numbers: &mut dyn Numbers, state: &State) -> Self {
        // `ON_OFF` and `OPERATION_MODE`.
        let switches = features(state) & 8 != 0;
        let modes = features(state) & 2 != 0;
        let unit = Unit::of(desk);
        let a = &mut *desk.accessory;
        let service = a.add(numbers, "Thermostat", "", &[]);
        let this = Self {
            unit,
            doing: a.find(service, "CurrentHeatingCoolingState"),
            mode: a.find(service, "TargetHeatingCoolingState"),
            current: a.find(service, "CurrentTemperature"),
            target: a.find(service, "TargetTemperature"),
            units: a.find(service, "TemperatureDisplayUnits"),
            switches,
            turns_off: switches || modes && texts(state, "operation_list").contains(&"off"),
        };
        a.init(this.doing, HEAT);
        let valid: &[i64] = if this.turns_off {
            &[OFF, HEAT]
        } else {
            &[HEAT]
        };
        a.allow(this.mode, valid);
        a.init(this.mode, HEAT);
        a.init(this.current, 50.0);
        a.limit(this.target, between(unit.range(state, (40, 60))));
        a.init(this.target, 50.0);
        this
    }
}

impl Thing for WaterHeater {
    fn reshapes(&self) -> &'static [&'static str] {
        &["max_temp", "min_temp", "operation_list"]
    }

    fn update(&mut self, desk: &mut Desk<'_>, state: &State) {
        let a = &mut *desk.accessory;
        if let Some(target) = self.unit.target(state) {
            a.set(self.target, target);
        }
        if let Some(current) = self.unit.current(state) {
            a.set(self.current, current);
        }
        a.set(self.units, i64::from(self.unit.0));
        if !state.state.is_empty() {
            let off = state.state == "off" && self.turns_off;
            let mode = if off { OFF } else { HEAT };
            a.set(self.mode, mode);
            a.set(self.doing, mode);
        }
    }

    fn written(&mut self, desk: &mut Desk<'_>, at: At, value: &Value) {
        let mut data = json!({"entity_id": desk.entity});
        if at == self.target {
            let Some(target) = Num::of(value) else { return };
            let target = self.unit.states(target.float());
            data["temperature"] = target.into();
            let said = format!("{}{}", str_json(&target.into()), self.unit.name());
            desk.call("water_heater", "set_temperature", data, said.into());
            return;
        }
        if at != self.mode || !self.turns_off {
            return;
        }
        let off = is(value, OFF);
        if self.switches {
            let (service, said) = if off {
                ("turn_off", "off")
            } else {
                ("turn_on", "on")
            };
            desk.call("water_heater", service, data, said.into());
            return;
        }
        let mode = if off {
            "off".to_owned()
        } else {
            let Some(state) = desk.hass.states().get(desk.entity) else {
                return;
            };
            let now = state.attributes.get("operation_mode");
            if now.is_some_and(|now| truthy(now) && *now != "off") {
                return;
            }
            let modes = texts(&state, "operation_list");
            match modes.iter().find(|mode| **mode != "off") {
                Some(mode) => (*mode).to_owned(),
                None => return,
            }
        };
        data["operation_mode"] = mode.clone().into();
        desk.call("water_heater", "set_operation_mode", data, mode.into());
    }
}
