//! Alarm control panels (`type_security_systems.py`).

use super::kinds::{Config, Desk, Thing, features, truthy};
use crate::hap::served::{At, Numbers};
use ha_core::State;
use serde_json::{Value, json};

/// Armed at home, away and for the night, disarmed, and triggered.
const HOME: i64 = 0;
const AWAY: i64 = 1;
const NIGHT: i64 = 2;
const DISARMED: i64 = 3;
const TRIGGERED: i64 = 4;

pub(super) struct Alarm {
    current: At,
    target: At,
    code: Option<Value>,
}

impl Alarm {
    pub fn new(
        desk: &mut Desk<'_>,
        numbers: &mut dyn Numbers,
        state: &State,
        config: &Config,
    ) -> Self {
        let has = |feature| match state.attributes.contains_key("supported_features") {
            true => features(state) & feature != 0,
            false => true,
        };
        let a = &mut *desk.accessory;
        let service = a.add(numbers, "SecuritySystem", "", &[]);
        let current = a.find(service, "SecuritySystemCurrentState");
        let target = a.find(service, "SecuritySystemTargetState");
        let mut can = vec![DISARMED];
        // `ARM_HOME`, `ARM_AWAY` or `ARM_VACATION`, and `ARM_NIGHT`.
        for (feature, state) in [(1, HOME), (2 | 32, AWAY), (4, NIGHT)] {
            if has(feature) {
                can.push(state);
            }
        }
        a.allow(target, &can);
        a.init(target, DISARMED);
        can.push(TRIGGERED);
        a.allow(current, &can);
        a.init(current, DISARMED);
        Self {
            current,
            target,
            code: config.get("code").filter(|code| truthy(code)).cloned(),
        }
    }
}

impl Thing for Alarm {
    fn update(&mut self, desk: &mut Desk<'_>, state: &State) {
        let (current, target) = match state.state.as_str() {
            "armed_home" => (HOME, Some(HOME)),
            "armed_away" | "armed_vacation" => (AWAY, Some(AWAY)),
            "armed_night" => (NIGHT, Some(NIGHT)),
            "arming" => (DISARMED, Some(AWAY)),
            "disarmed" => (DISARMED, Some(DISARMED)),
            "triggered" => (TRIGGERED, None),
            _ => return,
        };
        desk.accessory.set(self.current, current);
        if let Some(target) = target {
            desk.accessory.set(self.target, target);
        }
    }

    fn written(&mut self, desk: &mut Desk<'_>, at: At, value: &Value) {
        let service = match value.as_i64() {
            _ if at != self.target => return,
            Some(HOME) => "alarm_arm_home",
            Some(AWAY) => "alarm_arm_away",
            Some(NIGHT) => "alarm_arm_night",
            Some(DISARMED) => "alarm_disarm",
            _ => return,
        };
        let mut data = json!({"entity_id": desk.entity});
        if let Some(code) = &self.code {
            data["code"] = code.clone();
        }
        desk.call("alarm_control_panel", service, data, Value::Null);
    }
}
