//! Color Switch CC. HA's ZwaveLight and ZwaveColorOnOffLight distinguish
//! reported channel capabilities, combined color and independent dimming.
use super::EntityCallParams;
use super::entities::{Command, endpoint, value_id};
use crate::light::{
    FEATURE_TRANSITION,
    color::{hs_to_rgb, rgb_to_hs},
};
use crate::plugin::protocol::EntityUpsertParams;
use serde_json::{Map, Value, json};

// ColorComponent indices in zwave-js.
const CHANNELS: [&str; 5] = ["warmWhite", "coldWhite", "red", "green", "blue"];

pub(super) struct Color {
    channels: [Option<u8>; 5],
    combined: [Option<u8>; 5],
    rgb: bool,
    whites: [bool; 2],
    targets: [bool; 2],
    target: Option<Value>,
    transition: bool,
    dimmer: bool,
    binary: bool,
    powered: Option<bool>,
    last: Option<[u8; 3]>,
    last_level: Option<u8>,
}

fn byte(v: &Value) -> Option<u8> {
    u8::try_from(v.as_u64()?).ok()
}
fn combined(v: &Value) -> [Option<u8>; 5] {
    CHANNELS.map(|name| byte(&v[name]))
}
fn rgb([r, g, b]: [u8; 3]) -> Value {
    json!({"red":r,"green":g,"blue":b})
}
fn scaled(c: [u8; 3], scale: f64) -> Value {
    rgb(c.map(|n| (f64::from(n) * scale).round_ties_even() as u8))
}

pub(super) fn transition(v: &Value) -> bool {
    v["metadata"]["valueChangeOptions"]
        .as_array()
        .is_some_and(|a| a.iter().any(|s| s == "transitionDuration"))
}
pub(super) fn duration(call: &EntityCallParams) -> Value {
    let duration = call
        .data
        .get("transition")
        .and_then(Value::as_f64)
        .map_or_else(|| "default".into(), |t| format!("{}s", t as u64));
    json!({"transitionDuration":duration})
}

impl Color {
    pub fn discover(
        values: &[Value],
        primary: &Value,
        params: &mut EntityUpsertParams,
    ) -> Option<Box<Self>> {
        let ep = endpoint(primary)?;
        let mut present = [false; 5];
        let mut channels = [None; 5];
        let mut targets = [false; 2];
        let mut current = None;
        let mut target = None;
        for v in values
            .iter()
            .filter(|x| x["commandClass"] == 51 && endpoint(x) == Some(ep))
        {
            let index = byte(&v["propertyKey"]).map(usize::from);
            match (v["property"].as_str(), index) {
                (Some("currentColor"), Some(i @ 0..=4)) => {
                    present[i] = true;
                    channels[i] = byte(&v["value"]);
                }
                (Some("targetColor"), Some(i @ 0..=1)) => targets[i] = true,
                (Some("currentColor"), _) if v["propertyKey"].is_null() => current = Some(v),
                (Some("targetColor"), _)
                    if v["propertyKey"].is_null() && v["metadata"]["writeable"] != false =>
                {
                    target = Some(v)
                }
                _ => (),
            }
        }
        let rgb = present[2..].iter().all(|&b| b);
        let whites = [present[0], present[1]];
        let temp = whites == [true, true];
        if !rgb && !temp {
            return None;
        }
        params.supported_color_modes.clear();
        if temp {
            params.supported_color_modes.push("color_temp".into());
        }
        if rgb {
            params
                .supported_color_modes
                .push(if whites[0] ^ whites[1] { "rgbw" } else { "hs" }.into());
        }
        let transition = target.is_some_and(transition);
        if transition {
            params.supported_features |= FEATURE_TRANSITION;
        }
        let binary = primary["commandClass"] == 37
            && values.iter().any(|v| {
                endpoint(v) == Some(ep) && v["commandClass"] == 37 && v["property"] == "targetValue"
            });
        Some(Box::new(Self {
            channels,
            combined: current.map_or([None; 5], |v| combined(&v["value"])),
            rgb,
            whites,
            targets,
            transition,
            target: target.map(value_id),
            dimmer: primary["commandClass"] == 38,
            binary,
            powered: primary["value"].as_bool(),
            last: None,
            last_level: None,
        }))
    }
    pub fn report(&mut self, args: &Value, value: &Value) -> bool {
        if args["commandClass"] == 37 && args["property"] == "currentValue" {
            self.powered = value.as_bool();
            return true;
        }
        if args["commandClass"] != 51 || args["property"] != "currentColor" {
            return false;
        }
        if args["propertyKey"].is_null() {
            self.combined = combined(value);
        } else if let Some(i @ 0..=4) = byte(&args["propertyKey"]) {
            self.channels[i as usize] = byte(value);
        } else {
            return false;
        }
        true
    }
    fn channel(&self, i: usize) -> Option<u8> {
        self.combined[i].or(self.channels[i])
    }
    fn hs(&self) -> Option<(f64, f64)> {
        Some(rgb_to_hs(
            self.channel(2)?.into(),
            self.channel(3)?.into(),
            self.channel(4)?.into(),
        ))
    }
    // Only the active HS mode encodes dimming by scaling RGB.
    fn hs_active(&self) -> bool {
        self.rgb
            && (self.whites == [false, false]
                || (self.whites == [true, true]
                    && self.channel(0).unwrap_or_default() == 0
                    && self.channel(1).unwrap_or_default() == 0))
            && self.hs().is_some()
    }
    fn brightness(&self) -> Option<u8> {
        if self.binary && !self.powered? {
            return Some(0);
        }
        Some(self.channels.iter().flatten().copied().max().unwrap_or(0))
    }
    pub fn publish(&self, attrs: &mut Map<String, Value>, level: Option<u8>) -> Option<u16> {
        let warm = self.channel(0).unwrap_or_default();
        let cold = self.channel(1).unwrap_or_default();
        let mode = if self.whites == [true, true] && (warm != 0 || cold != 0) {
            let kelvin = (1_000_000.0 / (370.0 - f64::from(cold) / 255.0 * 217.0)) as u64;
            attrs.insert("color_temp_kelvin".into(), json!(kelvin));
            "color_temp"
        } else if self.rgb && self.whites[0] ^ self.whites[1] {
            attrs.insert(
                "rgbw_color".into(),
                json!([
                    self.channel(2),
                    self.channel(3),
                    self.channel(4),
                    if self.whites[0] { warm } else { cold }
                ]),
            );
            "rgbw"
        } else if self.rgb
            && let Some(hs) = self.hs()
        {
            attrs.insert("hs_color".into(), json!(hs));
            "hs"
        } else {
            "unknown"
        };
        attrs.insert("color_mode".into(), json!(mode));
        if self.dimmer {
            level.map(|n| (u16::from(n) * 255 + 49) / 99)
        } else {
            self.brightness().map(u16::from)
        }
    }
    fn colors(&mut self, call: &EntityCallParams) -> Option<Value> {
        if call.service == "colors_off" {
            if self.dimmer {
                return None;
            }
            self.last_level = self.last_level.or_else(|| self.brightness());
            if let [_, _, Some(r), Some(g), Some(b)] = self.combined
                && r.max(g).max(b) > 0
            {
                self.last = Some([r, g, b]);
            }
            return (!self.binary).then(|| rgb([0; 3]));
        }
        if let Some(k) = call.data.get("color_temp_kelvin") {
            let mired = (1_000_000.0 / k.as_f64()?).floor();
            let cold = ((370.0 - mired) / 217.0 * 255.0)
                .round_ties_even()
                .clamp(0., 255.) as u8;
            let mut v = json!({"warmWhite":255-cold,"coldWhite":cold});
            if self.rgb {
                v["red"] = json!(0);
                v["green"] = json!(0);
                v["blue"] = json!(0);
            }
            return Some(v);
        }
        if let Some(c) = call.data.get("rgbw_color") {
            let mut v = rgb([byte(&c[0])?, byte(&c[1])?, byte(&c[2])?]);
            for (i, enabled) in self.targets.iter().enumerate() {
                if *enabled {
                    v[CHANNELS[i]] = c[3].clone();
                }
            }
            return Some(v);
        }
        let mut hs = call
            .data
            .get("hs_color")
            .and_then(|c| Some((c[0].as_f64()?, c[1].as_f64()?)));
        let mut scale = 1.;
        if !self.dimmer {
            let brightness = call.data.get("brightness").and_then(byte);
            if brightness.is_none() && hs.is_none() {
                if self.last.is_some() && self.binary {
                    return None;
                }
                self.last_level = None;
                return self.rgb.then(|| rgb(self.last.take().unwrap_or([255; 3])));
            }
            let last = self.last.take();
            let last_level = self.last_level.take();
            if let Some(b) = brightness {
                if let Some(c) = last {
                    return Some(scaled(c, f64::from(b) / f64::from(*c.iter().max()?)));
                }
                if self.hs_active() {
                    scale = f64::from(b) / 255.;
                    hs = hs.or_else(|| self.hs());
                }
            } else if let Some(b) = self.brightness() {
                scale = f64::from(if b == 0 { last_level.unwrap_or(0) } else { b }) / 255.;
            }
        }
        let (h, s) = hs?;
        let mut v = scaled(hs_to_rgb(h, s), scale);
        if self.whites == [true, true] {
            v["warmWhite"] = json!(0);
            v["coldWhite"] = json!(0);
        }
        Some(v)
    }
    pub fn prepare(&mut self, call: &EntityCallParams, node: u16, wait: bool) -> Option<Command> {
        let Some(value) = self.colors(call) else {
            return Some(Command::Noop);
        };
        let mut request = json!({"command":"node.set_value","nodeId":node,"valueId":self.target.as_ref()?,"value":value});
        if self.transition {
            request["options"] = duration(call);
        }
        Some(Command::Set {
            node,
            wait,
            request,
        })
    }
}
