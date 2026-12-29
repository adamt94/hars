//! Lights (`type_lights.py`): what a controller changes in quick succession
//! becomes one action.

use super::kinds::{Desk, Later, Thing};
use crate::hap::served::{At, Limits, Num, Numbers};
use crate::light::color::{
    kelvin_to_mired, mired_to_kelvin, temperature_to_hs, temperature_to_rgbww,
};
use ha_core::State;
use ha_core::py::str_json;
use serde_json::{Map, Value, json};
use std::time::Duration;

/// `CHANGE_COALESCE_TIME_WINDOW`.
const TOGETHER: Duration = Duration::from_millis(10);

pub(super) struct Light {
    on: At,
    brightness: Option<At>,
    /// Hue and saturation.
    color: Option<(At, At)>,
    temperature: Option<At>,
    /// In mireds.
    range: (i64, i64),
    /// The modes that say how a temperature is sent, the first it has.
    tunable: bool,
    rgbww: bool,
    rgbw: bool,
    white: bool,
    mode: Value,
    /// What was written and isn't sent yet.
    waiting: Map<String, Value>,
}

fn number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

fn mireds(kelvin: f64) -> Option<i64> {
    kelvin_to_mired(kelvin).ok()
}

fn kelvin(mireds: f64) -> Option<f64> {
    mired_to_kelvin(mireds).ok().map(|k| k as f64)
}

impl Light {
    pub fn new(desk: &mut Desk<'_>, numbers: &mut dyn Numbers, state: &State) -> Option<Self> {
        let modes = state.attributes.get("supported_color_modes");
        let modes: Vec<&str> = modes
            .and_then(Value::as_array)
            .map(|all| all.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let any = |of: &[&str]| modes.iter().any(|m| of.contains(m));
        let colors = ["hs", "rgb", "rgbw", "rgbww", "xy"];
        let color = any(&colors);
        let tunable = any(&["color_temp"]);
        let whites = any(&["rgbw", "rgbww", "white"]);
        let bright = color || tunable || whites || any(&["brightness"]);
        let mut more = Vec::new();
        if bright {
            more.push("Brightness");
        }
        if color {
            more.extend(["Hue", "Saturation"]);
        }
        if tunable || whites {
            more.push("ColorTemperature");
        }
        let a = &mut *desk.accessory;
        let service = a.add(numbers, "Lightbulb", "", &more);
        let find = |a: &crate::hap::served::Accessory, name| a.find(service, name);
        let mut this = Self {
            on: find(a, "On"),
            brightness: bright.then(|| find(a, "Brightness")),
            color: color.then(|| (find(a, "Hue"), find(a, "Saturation"))),
            temperature: (tunable || whites).then(|| find(a, "ColorTemperature")),
            range: (0, 0),
            tunable,
            rgbww: any(&["rgbww"]),
            rgbw: any(&["rgbw"]),
            white: any(&["white"]),
            mode: state
                .attributes
                .get("color_mode")
                .cloned()
                .unwrap_or_default(),
            waiting: Map::new(),
        };
        if let Some(brightness) = this.brightness {
            a.init(brightness, 100);
        }
        if let Some(temperature) = this.temperature {
            let limit = |key: &str, usual: f64| match state.attributes.get(key) {
                None => mireds(usual),
                Some(kelvin) => mireds(kelvin.as_f64()?),
            };
            let one = limit("max_color_temp_kelvin", 6500.0)?;
            let other = limit("min_color_temp_kelvin", 2000.0)?;
            let (least, mut most) = (one.min(other), one.max(other));
            if !tunable && !this.rgbww {
                // Its white is of one temperature.
                most = least;
            }
            this.range = (least, most);
            let limits = Limits {
                min: Some(Num::I(least)),
                max: Some(Num::I(most)),
                step: None,
            };
            a.limit(temperature, limits);
            a.init(temperature, least);
        }
        if let Some((_, saturation)) = this.color {
            a.init(saturation, 75);
        }
        Some(this)
    }

    /// `_async_send_events`.
    fn send(&mut self, desk: &mut Desk<'_>) -> Option<()> {
        let sent = std::mem::take(&mut self.waiting);
        if sent.is_empty() {
            return None;
        }
        let entity = json!(desk.entity);
        let mut said = Vec::new();
        let mut off = false;
        if let Some(on) = sent.get("On") {
            off = !truthy(on);
            said.push(format!("Set state to {}", str_json(on)));
        }
        let mut percent = None;
        if let Some(brightness) = sent.get("Brightness") {
            if number(Some(brightness)) == Some(0.0) {
                said = vec!["Set state to 0".to_owned()];
                off = true;
            } else {
                percent = Some(brightness.clone());
            }
            said.push(format!("brightness at {}%", str_json(brightness)));
        }
        if off {
            let data = json!({"entity_id": entity});
            desk.call("light", "turn_off", data, said.join(", ").into());
            return Some(());
        }
        let mut data = json!({"entity_id": entity});
        let mut whole = false;
        if let Some(mired) = sent.get("ColorTemperature") {
            said.push(format!("color temperature at {}", str_json(mired)));
            let mired = number(Some(mired))?;
            let shown = self.brightness.map(|b| desk.accessory.get(b).number());
            let percent = number(percent.as_ref()).or(shown).unwrap_or(0.0);
            let bright = (percent * 255.0 / 100.0).round_ties_even();
            if self.tunable {
                data["color_temp_kelvin"] = (kelvin(mired)? as i64).into();
            } else if self.rgbww {
                let (least, most) = (self.range.0 as f64, self.range.1 as f64);
                let color =
                    temperature_to_rgbww(kelvin(mired)?, bright, kelvin(most)?, kelvin(least)?);
                data["rgbww_color"] = json!(color.ok()?);
                whole = true;
            } else if self.rgbw {
                data["rgbw_color"] = json!([0, 0, 0, bright as i64]);
                whole = true;
            } else if self.white {
                data["white"] = (bright as i64).into();
            }
        } else if let Some((hue, saturation)) = self
            .color
            .filter(|_| sent.contains_key("Hue") || sent.contains_key("Saturation"))
        {
            let of = |name: &str, at: At| {
                let shown = || desk.accessory.get(at).value().clone();
                sent.get(name).cloned().unwrap_or_else(shown)
            };
            let (hue, saturation) = (of("Hue", hue), of("Saturation", saturation));
            said.push(format!(
                "set color at ({}, {})",
                str_json(&hue),
                str_json(&saturation)
            ));
            data["hs_color"] = json!([hue, saturation]);
        }
        if let Some(percent) = percent.filter(|_| !whole) {
            data["brightness_pct"] = percent;
        }
        desk.call("light", "turn_on", data, said.join(", ").into());
        Some(())
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Bool(b) => *b,
        value => number(Some(value)) != Some(0.0),
    }
}

impl Thing for Light {
    fn reshapes(&self) -> &'static [&'static str] {
        &[
            "supported_color_modes",
            "max_color_temp_kelvin",
            "min_color_temp_kelvin",
        ]
    }

    fn update(&mut self, desk: &mut Desk<'_>, state: &State) {
        let a = &mut *desk.accessory;
        let get = |key: &str| state.attributes.get(key).filter(|v| !v.is_null());
        let mode = get("color_mode").cloned().unwrap_or_default();
        a.set(self.on, state.state == "on");
        // Apple Home is told again of all that belongs to a new mode.
        let moved = std::mem::replace(&mut self.mode, mode) != self.mode;
        let white = self.mode == "white";
        if let Some(at) = self.brightness
            && let Some(brightness) = number(get("brightness"))
        {
            let percent = (brightness / 255.0 * 100.0).round_ties_even();
            // Zero would be off.
            let dim = percent == 0.0 && state.state == "on";
            a.set(at, if dim { 1.0 } else { percent });
            if moved {
                a.tell(at);
            }
        }
        let temperature = number(get("color_temp_kelvin"));
        if let Some((hue_at, saturation_at)) = self.color {
            let color = match temperature.filter(|t| *t != 0.0) {
                Some(kelvin) => Some(temperature_to_hs(kelvin)),
                None if white => Some((0.0, 0.0)),
                None => match get("hs_color").and_then(Value::as_array).map(Vec::as_slice) {
                    Some([hue, saturation]) => number(Some(hue)).zip(number(Some(saturation))),
                    _ => None,
                },
            };
            if let Some((hue, saturation)) = color {
                a.set(hue_at, hue.round_ties_even());
                a.set(saturation_at, saturation.round_ties_even());
                if moved {
                    a.tell(hue_at);
                    a.tell(saturation_at);
                }
            }
        }
        if let Some(at) = self.temperature {
            let shown = match self.tunable {
                true => temperature.and_then(mireds),
                false => white.then_some(self.range.0),
            };
            if let Some(shown) = shown {
                a.set(at, shown);
                if moved {
                    a.tell(at);
                }
            }
        }
    }

    /// `_set_chars`.
    fn all_written(&mut self, desk: &mut Desk<'_>, all: &[(At, Value)]) {
        let name = |at: &At| desk.accessory.get(*at).name();
        // A color and a temperature don't go together: the last counts.
        for (at, _) in all {
            match name(at) {
                "Hue" | "Saturation" => _ = self.waiting.remove("ColorTemperature"),
                "ColorTemperature" => {
                    self.waiting.remove("Hue");
                    self.waiting.remove("Saturation");
                }
                _ => {}
            }
        }
        for (at, value) in all {
            self.waiting.insert(name(at).to_owned(), value.clone());
        }
        desk.later.push(Later::Instead(TOGETHER));
    }

    fn due(&mut self, desk: &mut Desk<'_>) {
        self.send(desk);
    }
}
