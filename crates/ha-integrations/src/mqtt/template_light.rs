//! MQTT template lights (components/mqtt/light/schema_template.py).
//! All fields of a report share one payload, render job and state write.

use super::entity::{LightConfig, template};
use super::platforms::{LightNative, restore_light};
use crate::light::{ColorMode, Flash, Modes, Params, color};
use ha_core::template::{Render, Template, Var, Vars};
use serde_json::{Map, Value};
use smol_str::SmolStr;
use std::sync::Arc;

pub(super) struct TemplateLight {
    pub on: Arc<Template>,
    pub off: Arc<Template>,
    pub state: Option<Arc<Template>>,
    brightness: Option<Arc<Template>>,
    temperature: Option<Arc<Template>>,
    rgb: Option<[Arc<Template>; 3]>,
    effect: Option<Arc<Template>>,
}

impl std::fmt::Debug for TemplateLight {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TemplateLight").finish_non_exhaustive()
    }
}

impl TemplateLight {
    pub fn parse(p: &Map<String, Value>) -> Result<Self, String> {
        let optional = |k: &str| {
            p.get(k)
                .map(template)
                .transpose()
                .map_err(|e| format!("{e} for dictionary value @ data['{k}']"))
        };
        let required = |k: &str| {
            optional(k)?.ok_or_else(|| format!("required key not provided @ data['{k}']"))
        };
        // HA validates even an incomplete set, but reads RGB only as a triple.
        let rgb = match (
            optional("red_template")?,
            optional("green_template")?,
            optional("blue_template")?,
        ) {
            (Some(r), Some(g), Some(b)) => Some([r, g, b]),
            _ => None,
        };
        Ok(Self {
            on: required("command_on_template")?,
            off: required("command_off_template")?,
            state: optional("state_template")?,
            brightness: optional("brightness_template")?,
            temperature: optional("color_temp_template")?,
            rgb,
            effect: optional("effect_template")?,
        })
    }

    pub fn modes(&self) -> Modes {
        Modes::filtered(
            [
                Some(ColorMode::Onoff),
                self.brightness.as_ref().map(|_| ColorMode::Brightness),
                self.temperature.as_ref().map(|_| ColorMode::ColorTemp),
                self.rgb.as_ref().map(|_| ColorMode::Hs),
            ]
            .into_iter()
            .flatten(),
        )
    }

    pub fn fields(&self) -> impl Iterator<Item = &Arc<Template>> {
        self.state
            .iter()
            .chain(&self.brightness)
            .chain(&self.temperature)
            .chain(self.rgb.iter().flatten())
            .chain(&self.effect)
    }

    /// _state_received. Invalid fields leave the previous value in place.
    pub fn report(
        &self,
        light: &LightConfig,
        n: &mut LightNative,
        topic: &str,
        raw: &str,
        rendered: &[Render],
    ) -> bool {
        let mut fields = self.fields().zip(rendered);
        let mut failed = false;
        let mut next = || {
            if failed {
                return None;
            }
            let (t, r) = fields.next()?;
            for (_, line) in &r.log {
                tracing::warn!("{line}");
            }
            match &r.result {
                Ok(out) => out.as_text(),
                Err(err) => {
                    tracing::warn!("{} rendering template '{}' on {topic}", err.0, t.source());
                    // Jinja errors fall back to the payload. Other exceptions
                    // stop HA's callback without writing earlier field changes.
                    failed = !super::client::jinja_error(&err.0);
                    (!failed).then_some(raw)
                }
            }
        };
        let before = n.clone();
        let power = if self.state.is_some() {
            next()
        } else {
            Some(raw)
        };
        match power {
            Some("on") => n.on = Some(true),
            Some("off") => n.on = Some(false),
            Some("None") => n.on = None,
            Some("") | None => (),
            Some(v) => tracing::warn!("Invalid state value '{v}' received from {topic}"),
        }
        // Ordinary device readings need no Unicode digit normalisation.
        let int = |s: &str| {
            s.trim()
                .parse::<i64>()
                .ok()
                .or_else(|| crate::num::py_int_str(s).and_then(|i| i64::try_from(i).ok()))
        };
        if self.brightness.is_some()
            && let Some(v) = next().filter(|v| !v.is_empty())
        {
            match int(v) {
                Some(0) => (),
                Some(b) => n.brightness = Some(b),
                None => tracing::warn!("Invalid brightness value '{v}' received from {topic}"),
            }
        }
        if self.temperature.is_some()
            && let Some(v) = next().filter(|v| !v.is_empty())
        {
            if !light.color_temp_kelvin && v == "None" {
                n.kelvin = None;
                update_mode(n, light);
            } else if let Some(i) = int(v) {
                let k = if light.color_temp_kelvin {
                    i
                } else if let Ok(k) = color::mired_to_kelvin(i as f64) {
                    k
                } else {
                    // Zero mireds raises ZeroDivisionError in HA's callback.
                    tracing::warn!("Zero mireds received from {topic}");
                    return false;
                };
                n.kelvin = Some(k);
                update_mode(n, light);
            } else {
                tracing::warn!("Invalid color temperature value '{v}' received from {topic}");
            }
        }
        if self.rgb.is_some()
            && let [Some(r), Some(g), Some(b)] = [next(), next(), next()]
            && ![r, g, b].contains(&"")
        {
            if [r, g, b] == ["None"; 3] {
                n.hs = None;
                update_mode(n, light);
            } else if let [Some(r), Some(g), Some(b)] = [r, g, b].map(int) {
                n.hs = Some(color::rgb_to_hs(r as f64, g as f64, b as f64));
                update_mode(n, light);
            } else {
                tracing::warn!("Invalid color value received from {topic}");
            }
        }
        if self.effect.is_some()
            && let Some(v) = next().filter(|v| !v.is_empty())
        {
            // HA indexes the list directly, so a missing key aborts the
            // callback. An empty list only makes the effect unsupported.
            let Some(list) = &light.effect_list else {
                tracing::warn!("Effect received from {topic} without an effect list");
                return false;
            };
            if list.iter().any(|e| e == v) {
                if n.effect.as_deref() != Some(v) {
                    n.effect = Some(SmolStr::new(v));
                }
            } else {
                tracing::warn!("Unsupported effect value '{v}' received from {topic}");
            }
        }
        !failed && before != *n
    }

    /// async_turn_on and async_turn_off set assumed attributes before
    /// publishing. A report while awaiting PUBACK can supersede them.
    pub fn command(
        &self,
        light: &LightConfig,
        n: &mut LightNative,
        optimistic: bool,
        on: Option<&Params>,
        transition: Option<f64>,
    ) -> Vars {
        let mut vars = Vars::new();
        vars.insert("state".into(), Var::bool(on.is_some()));
        if optimistic {
            n.on = Some(on.is_some());
        }
        if let Some(v) = transition {
            vars.insert("transition".into(), Var::float(v));
        }
        let Some(p) = on else { return vars };
        if let Some(b) = p.brightness {
            vars.insert("brightness".into(), Var::int(b));
            if optimistic {
                n.brightness = Some(b);
            }
        }
        if let Some(k) = p.color_temp_kelvin {
            let v = if light.color_temp_kelvin {
                k
            } else {
                color::kelvin_to_mired(k as f64).unwrap_or_default()
            };
            vars.insert("color_temp".into(), Var::int(v));
            if optimistic {
                n.kelvin = Some(k);
                n.hs = None;
                update_mode(n, light);
            }
        }
        if let Some((h, s)) = p.hs_color {
            let brightness = if self.brightness.is_some() {
                255
            } else {
                p.brightness.or(n.brightness).unwrap_or(255)
            };
            let rgb = color::hsv_to_rgb(h, s, brightness as f64 / 255.0 * 100.0);
            for (key, v) in ["red", "green", "blue"].into_iter().zip(rgb) {
                vars.insert(key.into(), Var::int(v.into()));
            }
            vars.insert("hue".into(), Var::float(h));
            vars.insert("sat".into(), Var::float(s));
            if optimistic {
                n.hs = Some((h, s));
                n.kelvin = None;
                update_mode(n, light);
            }
        }
        if let Some(v) = &p.effect {
            vars.insert("effect".into(), Var::str(v));
            if optimistic {
                n.effect = Some(SmolStr::new(v));
            }
        }
        if let Some(f) = p.flash {
            vars.insert(
                "flash".into(),
                Var::str(match f {
                    Flash::Short => "short",
                    Flash::Long => "long",
                }),
            );
        }
        vars
    }
}

fn update_mode(n: &mut LightNative, light: &LightConfig) {
    n.mode = light.modes.single().unwrap_or(if n.hs.is_some() {
        ColorMode::Hs
    } else {
        ColorMode::ColorTemp
    });
}

pub(super) fn restore(n: &mut LightNative, light: &LightConfig, last: &Value) {
    let mut old = LightNative::new(light);
    restore_light(&mut old, last);
    n.on = old.on;
    if let Some(b) = old.brightness.filter(|b| *b != 0) {
        n.brightness = Some(b);
    }
    if old.hs.is_some() {
        n.hs = old.hs;
        update_mode(n, light);
    }
    if let Some(k) = old.kelvin.filter(|k| *k != 0) {
        n.kelvin = Some(k);
    }
    if let Some(v) = old.effect.filter(|v| !v.is_empty()) {
        n.effect = Some(v);
    }
}
