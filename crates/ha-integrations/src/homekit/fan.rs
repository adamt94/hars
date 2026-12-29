//! Fans (`type_fans.py`) and air purifiers (`type_air_purifiers.py`).

use super::about::clean;
use super::kinds::{Air, Config, Desk, Thing, air_quality, celsius, features, float, linked};
use super::kinds::{is, truthy};
use crate::hap::served::{At, Limits, Num, Numbers};
use ha_core::{EntityId, State};
use serde_json::{Value, json};

const SET_SPEED: u64 = 1;
const OSCILLATE: u64 = 2;
const DIRECTION: u64 = 4;

/// What stands in for one of an air purifier's sensors.
#[derive(Debug, Clone, Copy)]
enum Shows {
    Humidity(At),
    /// The density, and the quality of the air.
    Particles(At, At),
    Temperature(At),
    /// Whether the filter has to be changed.
    Change(At),
    /// How much of the filter is left, and the same, if nothing else says
    /// so.
    Life(At, Option<At>),
}

/// The states of an air purifier.
struct Purifier {
    current: At,
    target: At,
    /// The mode in which it decides for itself.
    auto: Option<String>,
    sensors: Vec<(EntityId, Shows)>,
}

pub(super) struct Fan {
    active: At,
    direction: Option<At>,
    speed: Option<At>,
    /// The least it turns at.
    step: Num,
    swing: Option<At>,
    /// The only mode, as "auto".
    only: Option<(String, At)>,
    /// The modes, each with a switch.
    modes: Vec<(String, At)>,
    purifier: Option<Purifier>,
}

impl Fan {
    pub fn new(
        desk: &mut Desk<'_>,
        numbers: &mut dyn Numbers,
        state: &State,
        config: &Config,
        purifies: bool,
    ) -> Self {
        let has = |feature| features(state) & feature != 0;
        let modes = state
            .attributes
            .get("preset_modes")
            .and_then(Value::as_array);
        let modes: Vec<&str> = modes
            .map(|all| all.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let only = !purifies && modes.len() == 1;
        let mut more = Vec::new();
        for (feature, name) in [
            (DIRECTION, "RotationDirection"),
            (OSCILLATE, "SwingMode"),
            (SET_SPEED, "RotationSpeed"),
        ] {
            if has(feature) {
                more.push(name);
            }
        }
        if only {
            more.push("TargetFanState");
        }
        let a = &mut *desk.accessory;
        let kind = if purifies { "AirPurifier" } else { "Fanv2" };
        let service = a.add(numbers, kind, "", &more);
        a.lead(service);
        let find = |a: &crate::hap::served::Accessory, feature, name| {
            has(feature).then(|| a.find(service, name))
        };
        let mut this = Self {
            active: a.find(service, "Active"),
            direction: find(a, DIRECTION, "RotationDirection"),
            speed: find(a, SET_SPEED, "RotationSpeed"),
            step: Num::I(1),
            swing: find(a, OSCILLATE, "SwingMode"),
            only: only.then(|| (modes[0].to_owned(), a.find(service, "TargetFanState"))),
            modes: Vec::new(),
            purifier: None,
        };
        if purifies {
            let is_auto = |mode: &&&str| mode.to_lowercase() == "auto";
            this.purifier = Some(Purifier {
                current: a.find(service, "CurrentAirPurifierState"),
                target: a.find(service, "TargetAirPurifierState"),
                auto: modes.iter().find(is_auto).map(|&m| m.to_owned()),
                sensors: sensors(desk, numbers, service, config),
            });
        }
        let a = &mut *desk.accessory;
        if let Some(speed) = this.speed {
            let step = state.attributes.get("percentage_step").and_then(Num::of);
            this.step = step.unwrap_or(this.step);
            let limits = Limits {
                step: Some(this.step),
                ..Limits::default()
            };
            a.limit(speed, limits);
            // Not 0, which is off.
            a.init(speed, 100);
        }
        if !only {
            for mode in modes {
                if purifies && mode.to_lowercase() == "auto" {
                    continue;
                }
                let switch = a.add(numbers, "Switch", mode, &["Name", "ConfiguredName"]);
                a.link(service, switch);
                let name = clean(&format!("{} {mode}", a.name));
                a.init(a.find(switch, "Name"), name);
                a.init(a.find(switch, "ConfiguredName"), clean(mode));
                this.modes.push((mode.to_owned(), a.find(switch, "On")));
            }
        }
        this
    }

    /// `set_chars`.
    fn set(&self, desk: &mut Desk<'_>, sent: &[(At, Value)]) {
        let of = |at: Option<At>| {
            let sent = sent.iter().rev().find(|(to, _)| Some(*to) == at);
            sent.map(|(_, value)| value)
        };
        let speed = of(self.speed);
        match of(Some(self.active)) {
            Some(on) if !truthy(on) => {
                // The rest would turn it on again.
                desk.act("fan", "turn_off");
                return;
            }
            // Its speed turns it on, without going to 100% first.
            Some(on) if speed.is_none() => {
                desk.act("fan", if is(on, 1) { "turn_on" } else { "turn_off" });
            }
            _ => {}
        }
        if let Some(swing) = of(self.swing) {
            let on = is(swing, 1);
            let data = json!({"entity_id": desk.entity, "oscillating": on});
            desk.call("fan", "oscillate", data, on.into());
        }
        if let Some(direction) = of(self.direction) {
            let to = if is(direction, 1) {
                "reverse"
            } else {
                "forward"
            };
            let data = json!({"entity_id": desk.entity, "direction": to});
            desk.call("fan", "set_direction", data, to.into());
        }
        if let Some(speed) = speed {
            set_speed(desk, speed);
        }
        if let Some((mode, at)) = &self.only
            && let Some(on) = of(Some(*at))
        {
            if truthy(on) {
                set_mode(desk, mode);
            } else if let Some(state) = desk.hass.states().get(desk.entity) {
                let percentage = state.attributes.get("percentage");
                let percentage = percentage.filter(|p| truthy(p)).cloned();
                let percentage = percentage.unwrap_or_else(|| 50.0.into());
                let data = json!({"entity_id": desk.entity, "percentage": percentage});
                desk.call("fan", "turn_on", data, Value::Null);
            }
        }
    }
}

fn set_speed(desk: &mut Desk<'_>, speed: &Value) {
    let data = json!({"entity_id": desk.entity, "percentage": speed});
    desk.call("fan", "set_percentage", data, speed.clone());
}

fn set_mode(desk: &mut Desk<'_>, mode: &str) {
    let data = json!({"entity_id": desk.entity, "preset_mode": mode});
    desk.call("fan", "set_preset_mode", data, Value::Null);
}

/// The services for the sensors an air purifier is linked with.
fn sensors(
    desk: &mut Desk<'_>,
    numbers: &mut dyn Numbers,
    to: u16,
    config: &Config,
) -> Vec<(EntityId, Shows)> {
    let a = &mut *desk.accessory;
    let mut all = Vec::new();
    let mut add = |a: &mut crate::hap::served::Accessory, kind: &str, more: &[&str]| {
        let service = a.add(numbers, kind, "", more);
        a.link(to, service);
        service
    };
    if let Some(entity) = linked(config, "linked_humidity_sensor") {
        let service = add(a, "HumiditySensor", &["Name"]);
        let at = a.find(service, "CurrentRelativeHumidity");
        all.push((entity, Shows::Humidity(at)));
    }
    if let Some(entity) = linked(config, "linked_pm25_sensor") {
        let service = add(a, "AirQualitySensor", &["Name", "PM2.5Density"]);
        let density = a.find(service, "PM2.5Density");
        let quality = a.find(service, "AirQuality");
        all.push((entity, Shows::Particles(density, quality)));
    }
    if let Some(entity) = linked(config, "linked_temperature_sensor") {
        let service = add(a, "TemperatureSensor", &["Name"]);
        let at = a.find(service, "CurrentTemperature");
        all.push((entity, Shows::Temperature(at)));
    }
    let change = linked(config, "linked_filter_change_indication_binary_sensor");
    let life = linked(config, "linked_filter_life_level_sensor");
    if change.is_none() && life.is_none() {
        return all;
    }
    let mut more = vec!["Name"];
    if life.is_some() {
        more.push("FilterLifeLevel");
    }
    let service = add(a, "FilterMaintenance", &more);
    a.init(
        a.find(service, "Name"),
        clean(&format!("{} Filter", a.name)),
    );
    let at = a.find(service, "FilterChangeIndication");
    let alone = change.is_none().then_some(at);
    all.extend(change.map(|entity| (entity, Shows::Change(at))));
    if let Some(entity) = life {
        let level = a.find(service, "FilterLifeLevel");
        all.push((entity, Shows::Life(level, alone)));
    }
    all
}

impl Shows {
    fn update(self, desk: &mut Desk<'_>, state: &State) {
        let a = &mut *desk.accessory;
        let number = float(&state.state);
        // What it was before, without a unit: Home Assistant looks at that.
        let changed = |a: &crate::hap::served::Accessory, at: At| {
            number.filter(|number| a.get(at).number() != *number)
        };
        match self {
            Self::Humidity(at) => {
                if let Some(humidity) = changed(a, at) {
                    a.set(at, humidity);
                }
            }
            Self::Particles(at, quality) => {
                if let Some(density) = changed(a, at) {
                    a.set(at, density);
                    a.set(quality, air_quality(Air::Pm25, density));
                }
            }
            Self::Temperature(at) => {
                if let Some(temperature) = changed(a, at).and_then(|t| celsius(t, state)) {
                    a.set(at, temperature);
                }
            }
            Self::Change(at) => {
                a.set(at, i64::from(state.state == "on"));
            }
            Self::Life(at, change) => {
                let Some(life) = number else { return };
                a.set(at, life);
                // Home Assistant says nothing of one at 0.
                if let Some(change) = change.filter(|_| life != 0.0) {
                    a.set(change, i64::from(life < 10.0));
                }
            }
        }
    }
}

impl Thing for Fan {
    fn update(&mut self, desk: &mut Desk<'_>, state: &State) {
        let a = &mut *desk.accessory;
        let shown = state.state.as_str();
        let attribute = |key: &str| state.attributes.get(key);
        if matches!(shown, "on" | "off") {
            a.set(self.active, i64::from(shown == "on"));
        }
        if let Some(at) = self.direction {
            match attribute("direction").and_then(Value::as_str) {
                Some("forward") => _ = a.set(at, 0),
                Some("reverse") => _ = a.set(at, 1),
                _ => {}
            }
        }
        // Turning it off keeps the speed that it is to have again.
        if let Some(at) = self.speed.filter(|_| shown != "off") {
            let speed = attribute("percentage").and_then(Num::of);
            let speed = speed.map(|speed| match speed.float() == 0.0 && shown == "on" {
                // HomeKit takes 0 for off, and goes to 100% after it.
                true if self.step.float() > 1.0 => self.step,
                true => Num::I(1),
                false => speed,
            });
            if let Some(speed) = speed {
                a.set(at, speed.json());
            }
        }
        if let Some(at) = self.swing
            && let Some(Value::Bool(on)) = attribute("oscillating")
        {
            a.set(at, i64::from(*on));
        }
        let mode = attribute("preset_mode").filter(|mode| !mode.is_null());
        if let Some((_, at)) = &self.only {
            a.set(*at, i64::from(mode.is_some()));
        }
        for (name, at) in &self.modes {
            a.set(*at, mode.is_some_and(|mode| mode == name));
        }
        if let Some(purifier) = &self.purifier {
            a.set(purifier.current, if shown == "on" { 2 } else { 0 });
            if attribute("preset_mode").is_some() {
                let mode = mode.and_then(Value::as_str);
                let auto = mode.is_some_and(|mode| mode.to_lowercase() == "auto");
                a.set(purifier.target, i64::from(auto));
            }
        }
    }

    fn written(&mut self, desk: &mut Desk<'_>, at: At, value: &Value) {
        if let Some((mode, _)) = self.modes.iter().find(|(_, on)| *on == at) {
            match truthy(value) {
                true => set_mode(desk, mode),
                false => desk.act("fan", "turn_on"),
            }
        }
    }

    fn all_written(&mut self, desk: &mut Desk<'_>, sent: &[(At, Value)]) {
        self.set(desk, sent);
        let Some(purifier) = &self.purifier else {
            return;
        };
        let target = sent.iter().rev().find(|(at, _)| *at == purifier.target);
        let Some(((_, target), auto)) = target.zip(purifier.auto.as_ref()) else {
            return;
        };
        if is(target, 1) {
            set_mode(desk, auto);
        } else if let Some(speed) = self.speed {
            let speed = desk.accessory.get(speed).value().clone();
            set_speed(desk, &speed);
        }
    }

    fn reshapes(&self) -> &'static [&'static str] {
        &["percentage_step", "preset_modes"]
    }

    fn follows(&self) -> Vec<EntityId> {
        let sensors = self.purifier.iter().flat_map(|p| &p.sensors);
        sensors.map(|(entity, _)| entity.clone()).collect()
    }

    fn linked(&mut self, desk: &mut Desk<'_>, _: Option<&State>, state: &State) {
        if matches!(state.state.as_str(), "unavailable" | "unknown") {
            return;
        }
        let sensors = self.purifier.iter().flat_map(|p| &p.sensors);
        for (_, shows) in sensors.filter(|(entity, _)| *entity == state.entity_id) {
            shows.update(desk, state);
        }
    }
}
