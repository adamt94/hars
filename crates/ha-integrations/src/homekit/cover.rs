//! Garage doors, windows, doors and blinds (`type_covers.py`).

use super::kinds::{Config, Desk, Thing, features, linked};
use crate::hap::served::{At, Limits, Num, Numbers};
use crate::num::round_int;
use ha_core::{EntityId, State};
use serde_json::{Value, json};

const STOP: u64 = 8;
const SET_POSITION: u64 = 4;
const SET_TILT_POSITION: u64 = 128;

pub(super) struct Garage {
    current: At,
    target: At,
    obstructed: At,
    /// The entity that says whether something is in the way.
    sensor: Option<EntityId>,
}

impl Garage {
    pub fn new(desk: &mut Desk<'_>, numbers: &mut dyn Numbers, config: &Config) -> Self {
        let a = &mut *desk.accessory;
        let service = a.add(numbers, "GarageDoorOpener", "", &[]);
        Self {
            current: a.find(service, "CurrentDoorState"),
            target: a.find(service, "TargetDoorState"),
            obstructed: a.find(service, "ObstructionDetected"),
            sensor: linked(config, "linked_obstruction_sensor"),
        }
    }
}

impl Thing for Garage {
    fn update(&mut self, desk: &mut Desk<'_>, state: &State) {
        let a = &mut *desk.accessory;
        if let Some(obstructed) = state.attributes.get("obstruction-detected") {
            a.set(self.obstructed, *obstructed == true);
        }
        let (target, current) = match state.state.as_str() {
            "open" => (0, 0),
            "closed" => (1, 1),
            "opening" => (0, 2),
            "closing" => (1, 3),
            _ => return,
        };
        a.set(self.target, target);
        a.set(self.current, current);
    }

    fn written(&mut self, desk: &mut Desk<'_>, at: At, value: &Value) {
        if at != self.target {
            return;
        }
        let open = *value == 0;
        if desk.accessory.get(self.current).value() != value {
            desk.accessory.set(self.current, if open { 2 } else { 3 });
        }
        desk.act("cover", if open { "open_cover" } else { "close_cover" });
    }

    fn follows(&self) -> Vec<EntityId> {
        self.sensor.iter().cloned().collect()
    }

    fn linked(&mut self, desk: &mut Desk<'_>, _: Option<&State>, state: &State) {
        desk.accessory.set(self.obstructed, state.state == "on");
    }
}

/// One that opens by degrees, or only fully.
pub(super) struct Opening {
    current: At,
    target: At,
    state: At,
    hold: Option<At>,
    /// The angle it is to have, and has.
    tilt: Option<(At, At)>,
    /// It only opens and closes (`WindowCoveringBasic`).
    basic: bool,
    /// It can be told how far to open.
    to_position: bool,
}

impl Opening {
    pub fn new(
        desk: &mut Desk<'_>,
        numbers: &mut dyn Numbers,
        state: &State,
        service: &str,
        basic: bool,
    ) -> Self {
        let has = |feature| features(state) & feature != 0;
        let mut more = Vec::new();
        if has(STOP) {
            more.push("HoldPosition");
        }
        if has(SET_TILT_POSITION) {
            more.extend(["TargetHorizontalTiltAngle", "CurrentHorizontalTiltAngle"]);
        }
        let a = &mut *desk.accessory;
        let service = a.add(numbers, service, "", &more);
        let this = Self {
            current: a.find(service, "CurrentPosition"),
            target: a.find(service, "TargetPosition"),
            state: a.find(service, "PositionState"),
            hold: has(STOP).then(|| a.find(service, "HoldPosition")),
            tilt: has(SET_TILT_POSITION).then(|| {
                let target = a.find(service, "TargetHorizontalTiltAngle");
                (target, a.find(service, "CurrentHorizontalTiltAngle"))
            }),
            basic,
            to_position: !basic && has(SET_POSITION),
        };
        if !basic && !this.to_position {
            // It only tilts, but HomeKit wants a position.
            let limits = Limits {
                min: Some(Num::I(0)),
                max: Some(Num::I(0)),
                step: None,
            };
            a.limit(this.target, limits);
        }
        a.init(this.state, 2);
        this
    }

    /// `WindowCoveringBasic.move_cover`.
    fn move_fully(&self, desk: &mut Desk<'_>, value: i64) {
        let stops = self.hold.is_some();
        let (service, position) = match value {
            71.. if stops => ("open_cover", 100),
            50.. if !stops => ("open_cover", 100),
            30.. if stops => ("stop_cover", 50),
            _ => ("close_cover", 0),
        };
        desk.act("cover", service);
        desk.accessory.set(self.current, position);
        desk.accessory.set(self.target, position);
    }
}

impl Thing for Opening {
    fn update(&mut self, desk: &mut Desk<'_>, state: &State) {
        let a = &mut *desk.accessory;
        let shown = state.state.as_str();
        let number = |key: &str| {
            let value = state.attributes.get(key)?;
            Num::of(value).map(Num::float)
        };
        let position = match self.basic {
            true => match shown {
                "open" => Some(100),
                "closed" => Some(0),
                _ => None,
            },
            false => number("current_position").map(|p| p as i64),
        };
        if let Some(position) = position {
            a.set(self.current, position);
            // One that moves must keep where it is going.
            if !matches!(shown, "opening" | "closing") {
                a.set(self.target, position);
            }
        }
        let state = match shown {
            "opening" => 1,
            "closing" => 0,
            _ => 2,
        };
        a.set(self.state, state);
        if let Some((target, current)) = self.tilt
            && let Some(tilt) = number("current_tilt_position")
        {
            let angle = (tilt / 100.0 * 180.0 - 90.0) as i64;
            a.set(current, angle);
            a.set(target, angle);
        }
    }

    fn written(&mut self, desk: &mut Desk<'_>, at: At, value: &Value) {
        let whole = value.as_i64().unwrap_or_default();
        if Some(at) == self.hold {
            if *value == true {
                desk.act("cover", "stop_cover");
            }
        } else if self.tilt.is_some_and(|(target, _)| target == at) {
            let tilt = round_int((whole + 90) as f64 / 180.0 * 100.0);
            let data = json!({"entity_id": desk.entity, "tilt_position": tilt});
            desk.call("cover", "set_cover_tilt_position", data, tilt.into());
        } else if at == self.target && self.basic {
            self.move_fully(desk, whole);
        } else if at == self.target && self.to_position {
            let data = json!({"entity_id": desk.entity, "position": value});
            desk.call("cover", "set_cover_position", data, value.clone());
        }
    }
}
