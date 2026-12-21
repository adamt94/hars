//! The default MQTT light schema (components/mqtt/light/schema_basic.py).
//! Each attribute can have its own state topic, command topic and templates.
//! The service waits for each publication before sending the next one.

use super::entity::{LightConfig, cv_string, template, valid_publish_topic, valid_subscribe_topic};
use super::platforms::{LightNative, restore_light};
use crate::light::{ColorMode, LightState, Modes, Params, White, color};
use crate::num::round_int;
use ha_core::template::{Template, Var, Vars};
use serde_json::{Map, Value};
use smol_str::SmolStr;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Power,
    Brightness,
    Mode,
    Effect,
    Color(ColorMode),
}

use ColorMode::{ColorTemp, Hs, Rgb, Rgbw, Rgbww, Xy};
use Field::{Brightness, Color, Effect, Mode, Power};

fn number(value: &str) -> Option<f64> {
    value
        .trim()
        .parse()
        .ok()
        .or_else(|| crate::num::py_float_str(value))
}

impl Field {
    fn key(self) -> &'static str {
        match self {
            Power => "power",
            Brightness => "brightness",
            Mode => "color_mode",
            Effect => "effect",
            Color(mode) => mode.as_str(),
        }
    }
}

// Only allocate entries for the channels a device actually uses.
pub struct Channel {
    pub field: Field,
    pub state: Option<String>,
    pub value_template: Option<Arc<Template>>,
    pub command: Option<String>,
    pub command_template: Option<Arc<Template>>,
}

#[derive(Debug, PartialEq, Eq)]
enum Order {
    First,
    Last,
    Brightness,
}

pub struct Basic {
    pub channels: Vec<Channel>,
    on: String,
    off: String,
    order: Order,
    optimistic: bool,
}

impl std::fmt::Debug for Basic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Basic")
            .field("order", &self.order)
            .finish_non_exhaustive()
    }
}

impl Basic {
    pub(super) fn parse(p: &Map<String, Value>, optimistic: bool) -> Result<Self, String> {
        let string = |key: &str| p.get(key).map(cv_string).transpose();
        let order = match string("on_command_type")?.as_deref().unwrap_or("last") {
            "first" => Order::First,
            "last" => Order::Last,
            "brightness" => Order::Brightness,
            _ => return Err("invalid on_command_type".into()),
        };
        let mut channels = Vec::new();
        // HA's subscription order, after state_topic.
        for field in [
            Brightness,
            Color(Rgb),
            Color(Rgbw),
            Color(Rgbww),
            Mode,
            Color(ColorTemp),
            Effect,
            Color(Hs),
            Color(Xy),
            Color(ColorMode::White),
        ] {
            let key = field.key();
            let read = field != Color(ColorMode::White);
            let write = field != Mode;
            let state = if read {
                string(&format!("{key}_state_topic"))?
            } else {
                None
            };
            let command = if write {
                string(&format!("{key}_command_topic"))?
            } else {
                None
            };
            if let Some(s) = &state {
                valid_subscribe_topic(s)?;
            }
            if let Some(s) = &command {
                valid_publish_topic(s)?;
            }
            let tpl = |kind: &str| {
                p.get(&format!("{key}_{kind}_template"))
                    .map(template)
                    .transpose()
            };
            let value_template = if read { tpl("value")? } else { None };
            let command_template = if read && write { tpl("command")? } else { None };
            if state.is_some() || command.is_some() {
                channels.push(Channel {
                    field,
                    state,
                    value_template,
                    command,
                    command_template,
                });
            }
        }
        Ok(Self {
            channels,
            order,
            optimistic,
            on: string("payload_on")?.unwrap_or_else(|| "ON".into()),
            off: string("payload_off")?.unwrap_or_else(|| "OFF".into()),
        })
    }

    pub(super) fn channel(&self, field: Field) -> Option<&Channel> {
        self.channels.iter().find(|c| c.field == field)
    }

    pub(super) fn sends(&self, field: Field) -> bool {
        self.channel(field).is_some_and(|c| c.command.is_some())
    }

    fn reads(&self, field: Field) -> bool {
        self.channel(field).is_some_and(|c| c.state.is_some())
    }

    fn assumes(&self, field: Field) -> bool {
        // With no brightness command, HA specifically checks rgb_state_topic,
        // even for RGBW and RGBWW devices.
        self.optimistic
            || if field == Brightness && !self.sends(Brightness) {
                !self.reads(Color(Rgb))
            } else {
                !self.reads(field)
            }
    }

    pub(super) fn modes(&self) -> Result<Modes, String> {
        let mut modes = Vec::new();
        for c in &self.channels {
            if let Color(m) = c.field
                && c.command.is_some()
            {
                modes.push(m);
            }
        }
        if modes.contains(&ColorMode::White)
            && !modes
                .iter()
                .any(|m| matches!(m, Rgb | Rgbw | Rgbww | Hs | Xy))
        {
            return Err("white requires a color command topic".into());
        }
        if modes.is_empty() {
            modes.push(if self.sends(Brightness) {
                ColorMode::Brightness
            } else {
                ColorMode::Onoff
            });
        }
        Ok(Modes::new(modes))
    }

    pub(super) fn power(&self, n: &mut LightNative, value: &str) -> bool {
        let next = if value.is_empty() {
            return false;
        } else if value == self.on {
            Some(true)
        } else if value == self.off {
            Some(false)
        } else if value == "None" {
            None
        } else {
            return false;
        };
        let changed = n.on != next;
        n.on = next;
        changed
    }

    pub(super) fn report(
        &self,
        n: &mut LightNative,
        light: &LightConfig,
        field: Field,
        value: &str,
    ) -> bool {
        if value.is_empty() {
            return false;
        }
        let before = n.clone();
        match field {
            Brightness => {
                let Some(v) = number(value).filter(|v| v.is_finite() && *v != 0.0) else {
                    return false;
                };
                n.brightness = Some(round_int(v / light.brightness_scale as f64 * 255.0).min(255));
            }
            Mode if value == "unknown" => n.mode = ColorMode::Unknown,
            Mode => {
                let Some(m) = ColorMode::parse(value) else {
                    return false;
                };
                n.mode = m;
            }
            Effect => n.effect = Some(value.into()),
            Color(mode) => {
                match mode {
                    Hs | Xy => {
                        let Some((a, b)) = value.split_once(',') else {
                            return false;
                        };
                        let (Some(a), Some(b)) = (number(a), number(b)) else {
                            return false;
                        };
                        if !a.is_finite() || !b.is_finite() {
                            return false;
                        }
                        if mode == Hs {
                            n.hs = Some((a, b));
                        } else {
                            n.xy = Some((a, b));
                        }
                    }
                    ColorTemp => {
                        let Ok(v) = value.trim().parse::<i64>() else {
                            return false;
                        };
                        n.kelvin = Some(if light.color_temp_kelvin {
                            v
                        } else if v != 0 {
                            (1_000_000.0 / v as f64).floor() as i64
                        } else {
                            return false;
                        });
                    }
                    Rgb | Rgbw | Rgbww => {
                        let count = match mode {
                            Rgb => 3,
                            Rgbw => 4,
                            _ => 5,
                        };
                        let mut c = [0_i64; 5];
                        let mut parts = value.split(',');
                        for channel in &mut c[..count] {
                            let Some(v) = parts.next().and_then(|s| s.trim().parse::<i64>().ok())
                            else {
                                return false;
                            };
                            *channel = v;
                        }
                        if parts.next().is_some() {
                            return false;
                        }
                        if !self.reads(Brightness) {
                            let [r, g, b, cw, ww] = c.map(|v| v as f64);
                            let rgb = match mode {
                                Rgb => [c[0], c[1], c[2]],
                                Rgbw => color::rgbw_to_rgb(r, g, b, cw),
                                _ => {
                                    let Ok(rgb) = color::rgbww_to_rgb(
                                        r,
                                        g,
                                        b,
                                        cw,
                                        ww,
                                        light.min_kelvin as f64,
                                        light.max_kelvin as f64,
                                    ) else {
                                        return false;
                                    };
                                    rgb
                                }
                            };
                            let level = rgb[0].max(rgb[1]).max(rgb[2]);
                            if level == 0 {
                                if self.assumes(Mode) {
                                    n.mode = mode;
                                }
                                return *n != before;
                            }
                            n.brightness = Some(level);
                            c = c.map(|v| round_int(v as f64 / level as f64 * 255.0).min(255));
                        }
                        match mode {
                            Rgb => n.rgb = Some([c[0], c[1], c[2]]),
                            Rgbw => n.rgbw = Some([c[0], c[1], c[2], c[3]]),
                            _ => n.rgbww = Some(c),
                        }
                    }
                    _ => return false,
                }
                if self.assumes(Mode) {
                    n.mode = mode;
                }
            }
            Power => return false,
        }
        *n != before
    }

    pub(super) fn restore(&self, n: &mut LightNative, last: &Value, no_power_topic: bool) {
        let mut old = n.clone();
        restore_light(&mut old, last);
        if no_power_topic {
            n.on = old.on;
        }
        if self.assumes(Brightness) && old.brightness.is_some_and(|v| v != 0) {
            n.brightness = old.brightness;
        }
        if self.assumes(Mode) && last["attributes"]["color_mode"].is_string() {
            n.mode = old.mode;
        }
        if self.assumes(Color(ColorTemp)) && old.kelvin.is_some_and(|v| v != 0) {
            n.kelvin = old.kelvin;
        }
        if self.assumes(Effect) && old.effect.as_ref().is_some_and(|v| !v.is_empty()) {
            n.effect = old.effect;
        }
        if self.assumes(Color(Rgb)) && old.rgb.is_some() {
            n.rgb = old.rgb;
        }
        if self.assumes(Color(Rgbw)) && old.rgbw.is_some() {
            n.rgbw = old.rgbw;
        }
        if self.assumes(Color(Rgbww)) && old.rgbww.is_some() {
            n.rgbww = old.rgbww;
        }
        if self.assumes(Color(Xy)) && old.xy.is_some() {
            n.xy = old.xy;
        }
        if [Hs, Rgb, Xy].iter().any(|&m| self.assumes(Color(m))) && old.hs.is_some() {
            n.hs = old.hs;
        }
    }
}

/// What a successful publish can change. Only the final command commits
/// power and writes the combined state. A report may arrive between acks.
#[derive(Debug, Clone, PartialEq)]
pub enum Setting {
    Power,
    Brightness(i64),
    White(i64),
    Temperature(i64),
    Effect(SmolStr),
    Pair(ColorMode, (f64, f64)),
    Rgb([i64; 3]),
    Rgbw([i64; 4]),
    Rgbww([i64; 5]),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    setting: Setting,
    finish: bool,
}

#[derive(Debug)]
pub struct Command {
    pub field: Field,
    pub payload: String,
    pub number: Option<i64>,
    pub extra: Option<Vars>,
    pub update: Update,
}

impl Command {
    fn new(field: Field, payload: String, setting: Setting) -> Self {
        Self {
            field,
            payload,
            number: None,
            extra: None,
            update: Update {
                setting,
                finish: false,
            },
        }
    }
    fn number(field: Field, value: i64, setting: Setting) -> Self {
        let mut cmd = Self::new(field, value.to_string(), setting);
        cmd.number = Some(value);
        cmd
    }
}

impl Basic {
    fn templated(&self, field: Field) -> bool {
        self.channel(field)
            .is_some_and(|c| c.command_template.is_some())
    }

    fn pair(&self, mode: ColorMode, (a, b): (f64, f64)) -> Command {
        let payload = format!(
            "{},{}",
            ha_core::py::repr_float(a),
            ha_core::py::repr_float(b)
        );
        let mut cmd = Command::new(Color(mode), payload, Setting::Pair(mode, (a, b)));
        if self.templated(cmd.field) {
            let (x, y) = if mode == Hs {
                ("hue", "sat")
            } else {
                ("x", "y")
            };
            cmd.extra = Some(Vars::from([
                (x.into(), Var::float(a)),
                (y.into(), Var::float(b)),
            ]));
        }
        cmd
    }

    fn rgb(&self, mode: ColorMode, channels: &[i64], level: i64, setting: Setting) -> Command {
        use std::fmt::Write;
        let mut extra = self.templated(Color(mode)).then(Vars::new);
        let mut payload = String::with_capacity(20);
        let names = [
            "red",
            "green",
            "blue",
            if mode == Rgbw { "white" } else { "cold_white" },
            "warm_white",
        ];
        for (i, &v) in channels.iter().enumerate() {
            let scaled = (v as f64 * level as f64 / 255.0) as i64;
            if i > 0 {
                payload.push(',');
            }
            let _ = write!(payload, "{scaled}");
            if let Some(vars) = &mut extra {
                vars.insert(names[i].into(), Var::int(scaled));
            }
        }
        let mut cmd = Command::new(Color(mode), payload, setting);
        cmd.extra = extra;
        cmd
    }

    pub(super) fn commands(
        &self,
        l: &LightConfig,
        state: &LightState,
        mut p: Params,
    ) -> Vec<Command> {
        let mut out = Vec::new();
        let power = || Command::new(Power, self.on.clone(), Setting::Power);
        if self.order == Order::First {
            out.push(power());
        }
        let previous = state.brightness.filter(|v| *v != 0).unwrap_or(255);
        if self.order == Order::Brightness && p.brightness.is_none() && p.white.is_none() {
            p.brightness = Some(previous);
        }
        let separate = self.sends(Brightness);
        let scale = if separate {
            255
        } else {
            p.brightness.filter(|v| *v != 0).unwrap_or(previous)
        };
        if let Some(v) = p.hs_color
            && self.sends(Color(Hs))
        {
            out.push(self.pair(Hs, v));
        }
        if let Some(v) = p.rgb_color
            && self.sends(Color(Rgb))
        {
            out.push(self.rgb(Rgb, &v, scale, Setting::Rgb(v)));
        }
        if let Some(v) = p.rgbw_color
            && self.sends(Color(Rgbw))
        {
            out.push(self.rgb(Rgbw, &v, scale, Setting::Rgbw(v)));
        }
        if let Some(v) = p.rgbww_color
            && self.sends(Color(Rgbww))
        {
            out.push(self.rgb(Rgbww, &v, scale, Setting::Rgbww(v)));
        }
        if let Some(v) = p.xy_color
            && self.sends(Color(Xy))
        {
            out.push(self.pair(Xy, v));
        }
        if let Some(b) = p.brightness {
            let setting = Setting::Brightness(b);
            if separate {
                let device = round_int(b as f64 / 255.0 * l.brightness_scale as f64)
                    .clamp(1, l.brightness_scale);
                out.push(Command::number(Brightness, device, setting));
            } else if self.sends(Color(Rgb)) && p.rgb_color.is_none() {
                let v = state.rgb_color.unwrap_or([255.; 3]).map(|v| v as i64);
                out.push(self.rgb(Rgb, &v, b, setting));
            } else if self.sends(Color(Rgbw)) && p.rgbw_color.is_none() {
                let v = state.rgbw_color.unwrap_or([255.; 4]).map(|v| v as i64);
                out.push(self.rgb(Rgbw, &v, b, setting));
            } else if self.sends(Color(Rgbww)) && p.rgbww_color.is_none() {
                let v = state.rgbww_color.unwrap_or([255.; 5]).map(|v| v as i64);
                out.push(self.rgb(Rgbww, &v, b, setting));
            }
        }
        if let Some(k) = p.color_temp_kelvin
            && self.sends(Color(ColorTemp))
        {
            let device = if l.color_temp_kelvin {
                k
            } else {
                (1_000_000.0 / k as f64).floor() as i64
            };
            out.push(Command::number(
                Color(ColorTemp),
                device,
                Setting::Temperature(k),
            ));
        }
        if let Some(effect) = p.effect
            && self.sends(Effect)
            && l.effect_list
                .as_ref()
                .is_some_and(|list| list.contains(&effect))
        {
            let setting = Setting::Effect(SmolStr::new(&effect));
            out.push(Command::new(Effect, effect, setting));
        }
        if let Some(White::Level(Some(w))) = p.white
            && self.sends(Color(ColorMode::White))
        {
            let device = round_int(w as f64 / 255.0 * l.white_scale as f64).min(l.white_scale);
            out.push(Command::number(
                Color(ColorMode::White),
                device,
                Setting::White(w),
            ));
        }
        if self.order == Order::Last {
            out.push(power());
        }
        if let Some(last) = out.last_mut() {
            last.update.finish = true;
        }
        out
    }

    pub(super) fn off(&self) -> &str {
        &self.off
    }

    pub(super) fn apply(&self, n: &mut LightNative, update: Update, optimistic: bool) -> bool {
        let mode = match update.setting {
            Setting::Brightness(b) if self.assumes(Brightness) => {
                n.brightness = Some(b);
                None
            }
            Setting::White(b) if self.assumes(Brightness) => {
                n.brightness = Some(b);
                Some(ColorMode::White)
            }
            Setting::Temperature(k) if self.assumes(Color(ColorTemp)) => {
                n.kelvin = Some(k);
                Some(ColorTemp)
            }
            Setting::Effect(e) if self.assumes(Effect) => {
                n.effect = Some(e);
                None
            }
            Setting::Pair(m, v) if self.assumes(Color(m)) => {
                if m == Hs {
                    n.hs = Some(v);
                } else {
                    n.xy = Some(v);
                }
                Some(m)
            }
            Setting::Rgb(v) if self.assumes(Color(Rgb)) => {
                n.rgb = Some(v);
                Some(Rgb)
            }
            Setting::Rgbw(v) if self.assumes(Color(Rgbw)) => {
                n.rgbw = Some(v);
                Some(Rgbw)
            }
            Setting::Rgbww(v) if self.assumes(Color(Rgbww)) => {
                n.rgbww = Some(v);
                Some(Rgbww)
            }
            _ => None,
        };
        if let Some(m) = mode
            && self.assumes(Mode)
        {
            n.mode = m;
        }
        if optimistic && update.finish {
            n.on = Some(true);
        }
        update.finish
    }
}
