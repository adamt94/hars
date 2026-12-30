//! HA components/govee_light_local/light.py and govee-local-api 2.4.0.
use super::models::{MODELS, SCENES};
use super::*;
use crate::plugin::protocol::EntityUpsertParams;
const RGB: u8 = 1;
const TEMP: u8 = 2;
const DIM: u8 = 4;
const SCENE: u8 = 16;

#[derive(Clone, Copy, Default)]
pub(super) struct State {
    on: bool,
    brightness: u8,
    kelvin: u16,
    rgb: [u8; 3],
    effect: Option<&'static str>,
    saved: Option<(u8, u16, [u8; 3])>,
}
fn message(cmd: &str, data: Value) -> Value {
    json!({"msg":{"cmd":cmd,"data":data}})
}
fn brightness(percent: u8) -> Value {
    message("brightness", json!({"value":percent}))
}
fn color(rgb: [u8; 3], kelvin: u16) -> Value {
    let [r, g, b] = rgb;
    message(
        "colorwc",
        json!({"color":{"r":r,"g":g,"b":b},"colorTemInKelvin":kelvin}),
    )
}
fn percent(b: u8) -> u8 {
    (f64::from(b) / 255. * 100.) as u8
}
impl State {
    fn level(self) -> u8 {
        (f64::from(self.brightness) / 100. * 255.) as u8
    }
    pub(super) fn report(&mut self, data: &Value) -> Option<()> {
        let byte = |v: &Value| u8::try_from(v.as_u64()?).ok();
        let on = match data["onOff"].as_u64()? {
            0 => false,
            1 => true,
            _ => return None,
        };
        let brightness = byte(&data["brightness"]).filter(|v| *v <= 100)?;
        let c = &data["color"];
        let rgb = [byte(&c["r"])?, byte(&c["g"])?, byte(&c["b"])?];
        let kelvin = u16::try_from(data["colorTemInKelvin"].as_u64()?).ok()?;
        *self = Self {
            on,
            brightness,
            kelvin,
            rgb,
            ..*self
        };
        Some(())
    }

    // Stage changes until all datagrams have been accepted locally.
    pub(super) fn command(
        &mut self,
        flags: u8,
        service: &str,
        data: &Map<String, Value>,
    ) -> Option<Vec<Value>> {
        if service == "turn_off" {
            self.on = false;
            return Some(vec![message("turn", json!({"value":0}))]);
        }
        if service != "turn_on" {
            return None;
        }
        let mut out = Vec::new();
        if let Some(b) = data.get("brightness").filter(|_| flags & DIM != 0) {
            self.brightness = percent(u8::try_from(b.as_u64()?).ok()?);
            out.push(brightness(self.brightness));
        }
        if let Some(rgb) = data.get("rgb_color").filter(|_| flags & RGB != 0) {
            self.rgb = serde::Deserialize::deserialize(rgb).ok()?;
            self.effect = None;
            self.saved = None;
            out.push(color(self.rgb, 0));
        } else if let Some(k) = data.get("color_temp_kelvin").filter(|_| flags & TEMP != 0) {
            self.kelvin = k.as_u64()?.clamp(2000, 9000) as u16;
            self.effect = None;
            self.saved = None;
            out.push(color([0; 3], self.kelvin));
        } else if let Some(name) = data
            .get("effect")
            .and_then(Value::as_str)
            .filter(|_| flags & SCENE != 0)
        {
            if name == "none" {
                self.effect = None;
                if let Some((level, k, rgb)) = self.saved.take() {
                    if k > 0 || flags & RGB == 0 {
                        self.kelvin = k;
                        out.push(color([0; 3], k));
                    } else {
                        self.rgb = rgb;
                        out.push(color(rgb, 0));
                    }
                    if level > 0 {
                        self.brightness = percent(level);
                        out.push(brightness(self.brightness));
                    }
                }
            } else if let Some(&(effect, code)) = SCENES.iter().find(|(s, _)| *s == name) {
                self.saved = Some((
                    self.level(),
                    if flags & TEMP != 0 { self.kelvin } else { 0 },
                    self.rgb,
                ));
                self.effect = Some(effect);
                out.push(message("ptReal", json!({"command":[code]})));
            }
        }
        if !self.on || data.is_empty() {
            self.on = true;
            out.push(message("turn", json!({"value":1})));
        }
        Some(out)
    }
}

impl Entry {
    pub(super) fn add(&self, id: &str, sku: &str) -> Result<u8, String> {
        let flags = MODELS
            .binary_search_by_key(&sku, |(model, _)| *model)
            .map_or(0, |i| MODELS[i].1);
        self.store.builtin_device(
            id,
            ha_registry::DeviceInfo {
                config_entry_id: self.id.clone(),
                identifiers: vec![json!([DOMAIN, id])],
                name: Some(sku.into()),
                manufacturer: Some("Govee".into()),
                model_id: Some(sku.into()),
                serial_number: Some(id.into()),
                ..Default::default()
            },
        )?;
        let mut p = EntityUpsertParams {
            entry_id: self.id.clone(),
            unique_id: id.into(),
            domain: "light".into(),
            device_identifier: Some(id.into()),
            ..Default::default()
        };
        if flags & TEMP != 0 {
            p.supported_color_modes.push("color_temp".into());
            p.min_color_temp_kelvin = Some(2000);
            p.max_color_temp_kelvin = Some(9000);
        }
        if flags & RGB != 0 {
            p.supported_color_modes.push("rgb".into());
        }
        if p.supported_color_modes.is_empty() {
            p.supported_color_modes.push(
                if flags & DIM != 0 {
                    "brightness"
                } else {
                    "onoff"
                }
                .into(),
            );
        }
        if flags & SCENE != 0 {
            p.supported_features = crate::light::FEATURE_EFFECT;
            p.effect_list = Some(
                std::iter::once("none")
                    .chain(SCENES.iter().map(|(s, _)| *s))
                    .map(str::to_owned)
                    .collect(),
            );
        }
        self.store.upsert_entity(p)?;
        Ok(flags)
    }
    pub(super) fn publish(&self, id: &str, flags: u8, s: State) {
        let mut attrs = Map::new();
        let mode = if flags & TEMP != 0 && (flags & RGB == 0 || s.kelvin > 0) {
            attrs.insert("color_temp_kelvin".into(), json!(s.kelvin));
            "color_temp"
        } else if flags & RGB != 0 {
            attrs.insert("rgb_color".into(), json!(s.rgb));
            "rgb"
        } else if flags & DIM != 0 {
            "brightness"
        } else {
            "onoff"
        };
        attrs.insert("color_mode".into(), json!(mode));
        if flags & DIM != 0 {
            attrs.insert("brightness".into(), json!(s.level()));
        }
        if flags & SCENE != 0 {
            attrs.insert("effect".into(), json!(s.effect));
        }
        let _ = self
            .store
            .publish(&self.id, id, if s.on { "on" } else { "off" }.into(), attrs);
    }
}
