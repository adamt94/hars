//! Humidifiers and dehumidifiers (`type_humidifiers.py`).

use super::kinds::{Config, Desk, Thing, float, linked, truthy};
use crate::hap::served::{At, Limits, Num, Numbers};
use crate::num::round_int;
use ha_core::py::str_json;
use ha_core::{EntityId, State};
use serde_json::{Value, json};

pub(super) struct Humidifier {
    active: At,
    /// What it does, and what that is when it is on.
    doing: At,
    works: i64,
    humidity: At,
    wanted: At,
    /// The entity that measures the humidity.
    sensor: Option<EntityId>,
}

impl Humidifier {
    /// `None` for one that is neither.
    pub fn new(
        desk: &mut Desk<'_>,
        numbers: &mut dyn Numbers,
        state: &State,
        config: &Config,
    ) -> Option<Self> {
        let class = state.attributes.get("device_class");
        let (wanted, kind) = match class.map(Value::as_str) {
            None | Some(Some("humidifier")) => ("RelativeHumidityHumidifierThreshold", 1),
            Some(Some("dehumidifier")) => ("RelativeHumidityDehumidifierThreshold", 2),
            Some(_) => return None,
        };
        let a = &mut *desk.accessory;
        let service = a.add(numbers, "HumidifierDehumidifier", "", &[wanted]);
        let find = |a: &crate::hap::served::Accessory, name| a.find(service, name);
        let this = Self {
            active: find(a, "Active"),
            doing: find(a, "CurrentHumidifierDehumidifierState"),
            works: kind + 1,
            humidity: find(a, "CurrentRelativeHumidity"),
            wanted: find(a, wanted),
            sensor: linked(config, "linked_humidity_sensor"),
        };
        a.allow(this.doing, &[0, 1, this.works]);
        let target = find(a, "TargetHumidifierDehumidifierState");
        let limits = Limits {
            min: Some(Num::I(kind)),
            max: Some(Num::I(kind)),
            step: None,
        };
        a.allow(target, &[kind]);
        a.limit(target, limits);
        a.init(this.wanted, 45);
        Some(this)
    }
}

impl Thing for Humidifier {
    fn update(&mut self, desk: &mut Desk<'_>, state: &State) {
        let a = &mut *desk.accessory;
        let on = state.state == "on";
        a.set(self.active, on);
        a.set(self.doing, if on { self.works } else { 0 });
        for (key, at) in [
            ("humidity", self.wanted),
            ("current_humidity", self.humidity),
        ] {
            if let Some(humidity) = state.attributes.get(key).and_then(Num::of) {
                a.set(at, humidity.json());
            }
        }
    }

    fn all_written(&mut self, desk: &mut Desk<'_>, sent: &[(At, Value)]) {
        let of = |at: At| {
            let sent = sent.iter().rev().find(|(to, _)| *to == at);
            sent.map(|(_, value)| value)
        };
        if let Some(on) = of(self.active) {
            let data = json!({"entity_id": desk.entity});
            let service = if truthy(on) { "turn_on" } else { "turn_off" };
            let said = format!("Active to {}", str_json(on));
            desk.call("humidifier", service, data, said.into());
        }
        let Some(sent) = of(self.wanted) else { return };
        let Some(state) = desk.hass.states().get(desk.entity) else {
            desk.failed = true;
            return;
        };
        let Some(wanted) = Num::of(sent) else { return };
        let limit = |key: &str, usual: i64| {
            let limit = state.attributes.get(key).and_then(Value::as_f64);
            limit.map_or(usual, round_int)
        };
        let least = limit("min_humidity", 0).max(0);
        let most = limit("max_humidity", 100).min(100);
        let asked = round_int(wanted.float());
        let humidity = asked.max(least).min(most);
        if humidity != asked {
            // Shows that it can't be had.
            desk.accessory.set(self.wanted, humidity);
        }
        let name = desk.accessory.get(self.wanted).name();
        let said = format!("{name} to {}%", str_json(sent));
        let data = json!({"entity_id": desk.entity, "humidity": humidity});
        desk.call("humidifier", "set_humidity", data, said.into());
    }

    fn reshapes(&self) -> &'static [&'static str] {
        &["max_humidity", "min_humidity"]
    }

    fn follows(&self) -> Vec<EntityId> {
        self.sensor.iter().cloned().collect()
    }

    fn linked(&mut self, desk: &mut Desk<'_>, _: Option<&State>, state: &State) {
        if let Some(humidity) = float(&state.state) {
            desk.accessory.set(self.humidity, humidity);
        }
    }
}
