//! HA wiz/{light,number,sensor,switch,utils}.py and pywizlight.bulblibrary.
use super::*;
use crate::num::round_int;
use crate::plugin::protocol::EntityUpsertParams as Params;

impl Device {
    pub(super) fn new(config: &Value, model: &Value) -> Result<Self> {
        let mac = valid_mac(&config["mac"]).ok_or(INVALID)?.to_owned();
        let module = config["moduleName"].as_str();
        let name = match module {
            Some(name) => Some(name.split('_').nth(1).ok_or(INVALID)?),
            None if !config["typeId"].is_null() => None,
            _ => return Err(INVALID),
        };
        let id = name.unwrap_or_default();
        let kind = if id.contains("RGB") {
            match model["nowc"]
                .as_u64()
                .or_else(|| config["drvConf"][1].as_u64())
            {
                Some(2) => "rgbww",
                Some(1) => "rgbw",
                _ => return Err(INVALID),
            }
        } else if id.contains("TW") {
            "color_temp"
        } else if id.contains("SOCKET") {
            "socket"
        } else if id.contains("FANDIM") {
            "fan"
        } else {
            "brightness"
        };
        let kelvin = if matches!(kind, "color_temp" | "rgbw" | "rgbww") {
            let range = model["extRange"]
                .as_array()
                .or_else(|| model["cctRange"].as_array())
                .ok_or(INVALID)?;
            let values = range.iter().filter_map(|v| v.as_f64().map(|n| n as i64));
            let low = values.clone().min().ok_or(INVALID)?;
            let high = values.max().ok_or(INVALID)?;
            if low <= 0 || high < low {
                return Err(INVALID);
            }
            Some((low, high))
        } else {
            None
        };
        Ok(Self {
            mac,
            kind,
            model: name.map(str::to_owned),
            hardware: module.map(|s| {
                let mut fields = s.split('_');
                let board = fields.next().unwrap_or_default();
                fields
                    .nth(1)
                    .map_or_else(|| board.to_owned(), |hw| format!("{board} {hw}"))
            }),
            firmware: config["fwVersion"].as_str().map(str::to_owned),
            kelvin,
            effects: kelvin.is_some()
                || name.is_none()
                || (kind == "brightness" && (id.contains("DH") || id.contains("SH"))),
            dual: id.contains("DH"),
        })
    }
    pub(super) fn title(&self) -> String {
        let desc = match self.kind {
            "rgbww" => "RGBWW Tunable",
            "rgbw" => "RGBW Tunable",
            "socket" => "Socket",
            "color_temp" => "Tunable White",
            "fan" => "Fan Dimmable",
            _ => "Dimmable White",
        };
        format!("WiZ {desc} {}", short(&self.mac))
    }
    fn effects(&self) -> Vec<String> {
        let ids = match self.kind {
            "color_temp" => scenes::TW,
            "brightness" => scenes::DW,
            "rgbw" | "rgbww" => return scenes::SCENES.iter().map(|(_, s)| s.to_string()).collect(),
            _ => return Vec::new(),
        };
        ids.iter()
            .filter_map(|id| scene(*id).map(str::to_owned))
            .collect()
    }
    pub(super) fn command(&self, c: &EntityCallParams) -> Option<Value> {
        match c.service.as_str() {
            "turn_off" => return Some(json!({"state":false})),
            "set_value" => {
                let v = c.data.get("value")?.as_f64()? as i64;
                return match c.unique_id.strip_prefix(&self.mac)? {
                    "_effect_speed" if self.effects && (10..=200).contains(&v) => {
                        Some(json!({"speed":v}))
                    }
                    "_dual_head_ratio" if self.dual && (0..=100).contains(&v) => {
                        Some(json!({"ratio":v}))
                    }
                    _ => None,
                };
            }
            "turn_on" => (),
            _ => return None,
        }
        let mut params = json!({"state":true});
        if let Some(color) = c
            .data
            .get("rgbww_color")
            .or_else(|| c.data.get("rgbw_color"))
        {
            let keys: &[&str] = if color.as_array()?.len() == 5 {
                &["r", "g", "b", "c", "w"]
            } else {
                &["r", "g", "b", "w"]
            };
            for (i, key) in keys.iter().enumerate() {
                params[*key] = color[i].clone();
            }
        } else if let Some(k) = c.data.get("color_temp_kelvin") {
            params["temp"] = json!(k.as_i64()?.clamp(1000, 10000));
        } else if let Some(name) = c.data.get("effect") {
            let (id, _) = scenes::SCENES.iter().find(|(_, s)| name == s)?;
            if *id == 1000 {
                return Some(params);
            }
            params["sceneId"] = json!(id);
        }
        if let Some(b) = c.data.get("brightness") {
            params["dimming"] = json!(round_int(b.as_f64()? / 255. * 100.).max(10));
        }
        Some(params)
    }
}
fn scene(id: u16) -> Option<&'static str> {
    scenes::SCENES
        .iter()
        .find(|(n, _)| *n == id)
        .map(|(_, s)| *s)
}
fn int(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}

impl Entry {
    pub(super) fn setup(&self, d: &Device, title: Option<&str>, power: bool) -> Result<()> {
        let mac = &d.mac;
        self.store
            .builtin_device(
                mac,
                ha_registry::DeviceInfo {
                    config_entry_id: self.id.clone(),
                    connections: vec![json!(["mac", mac])],
                    name: Some(title.map_or_else(|| d.title(), str::to_owned)),
                    manufacturer: Some("WiZ".into()),
                    model: d.model.clone(),
                    sw_version: d.firmware.clone(),
                    hw_version: d.hardware.clone(),
                    ..Default::default()
                },
            )
            .map_err(|_| OFFLINE)?;
        let params = |domain: &str, suffix: &str, name: &str| Params {
            entry_id: self.id.clone(),
            unique_id: format!("{mac}{suffix}"),
            domain: domain.into(),
            device_identifier: Some(mac.clone()),
            name: (!name.is_empty()).then(|| name.into()),
            ..Default::default()
        };
        let p = if d.kind == "socket" {
            params("switch", "", "")
        } else {
            let mut p = params("light", "", "");
            if let Some((low, high)) = d.kelvin {
                p.min_color_temp_kelvin = Some(low);
                p.max_color_temp_kelvin = Some(high);
                p.supported_color_modes.push("color_temp".into());
            }
            if d.kind != "color_temp" {
                p.supported_color_modes.push(
                    if d.kind == "fan" {
                        "brightness"
                    } else {
                        d.kind
                    }
                    .into(),
                );
            }
            if d.effects {
                p.supported_features = crate::light::FEATURE_EFFECT;
                p.effect_list = Some(d.effects());
            }
            p
        };
        self.store.upsert_entity(p).map_err(|_| OFFLINE)?;
        for (enabled, key, name, min, max) in [
            (d.effects, "_effect_speed", "Effect speed", 10., 200.),
            (d.dual, "_dual_head_ratio", "Dual head ratio", 0., 100.),
        ] {
            if !enabled {
                continue;
            }
            let mut p = params("number", key, name);
            p.mode = Some("slider".into());
            p.step = Some(1.);
            p.min_value = Some(min);
            p.max_value = Some(max);
            p.entity_category = Some("config".into());
            self.store.upsert_entity(p).map_err(|_| OFFLINE)?;
        }
        for (key, name, class, unit) in [
            ("_rssi", "Signal strength", "signal_strength", "dBm"),
            ("_power", "Power", "power", "W"),
        ] {
            if key == "_power" && !power {
                continue;
            }
            let mut p = params("sensor", key, name);
            p.state_class = Some("measurement".into());
            p.device_class = Some(class.into());
            p.unit_of_measurement = Some(unit.into());
            if key == "_rssi" {
                p.disabled_by_default = true;
                p.entity_category = Some("diagnostic".into());
            }
            self.store.upsert_entity(p).map_err(|_| OFFLINE)?;
        }
        Ok(())
    }
    pub(super) fn publish(&self, d: &Device, pilot: &Value, power: Option<f64>) -> Result<()> {
        let mut attrs = Map::new();
        if d.kind != "socket" {
            let brightness =
                int(&pilot["dimming"]).map(|n| round_int(n as f64 / 100. * 255.).clamp(0, 255));
            if let Some(b) = brightness {
                attrs.insert("brightness".into(), json!(b));
            }
            let effect = if pilot.get("schdPsetId").is_some() {
                scene(1000)
            } else {
                int(&pilot["sceneId"]).and_then(|n| scene(n.try_into().ok()?))
            };
            if d.effects {
                attrs.insert("effect".into(), json!(effect));
            }
            let mode = if effect.is_some() {
                Some(if brightness.is_some() {
                    "brightness"
                } else {
                    "onoff"
                })
            } else if let Some(k) = int(&pilot["temp"]).filter(|k| *k != 0 && d.kelvin.is_some()) {
                attrs.insert("color_temp_kelvin".into(), json!(k));
                Some("color_temp")
            } else if matches!(d.kind, "rgbww" | "rgbw") {
                let keys: &[&str] = if d.kind == "rgbww" {
                    &["r", "g", "b", "c", "w"]
                } else {
                    &["r", "g", "b", "w"]
                };
                if let Some(color) = keys
                    .iter()
                    .map(|k| int(&pilot[*k]))
                    .collect::<Option<Vec<_>>>()
                {
                    attrs.insert(format!("{}_color", d.kind), json!(color));
                    Some(d.kind)
                } else {
                    None
                }
            } else if d.kind == "color_temp" {
                Some("color_temp")
            } else {
                Some("brightness")
            };
            if let Some(mode) = mode {
                attrs.insert("color_mode".into(), json!(mode));
            }
        }
        let state = if pilot["state"] == true { "on" } else { "off" };
        self.store
            .publish(&self.id, &d.mac, state.into(), attrs)
            .map_err(|_| OFFLINE)?;
        for (enabled, key, field) in [
            (d.effects, "effect_speed", "speed"),
            (d.dual, "dual_head_ratio", "ratio"),
        ] {
            if enabled {
                let value =
                    int(&pilot[field]).map_or_else(|| "unavailable".into(), |n| format!("{n}.0"));
                self.store
                    .publish(&self.id, &format!("{}_{key}", d.mac), value, Map::new())
                    .map_err(|_| OFFLINE)?;
            }
        }
        let sensor = |key: &str, value: String| {
            self.store
                .publish(
                    &self.id,
                    &format!("{}_{key}", d.mac),
                    value,
                    Map::from_iter([("state_class".into(), json!("measurement"))]),
                )
                .map_err(|_| OFFLINE)
        };
        sensor(
            "rssi",
            int(&pilot["rssi"]).map_or_else(|| "unknown".into(), |n| n.to_string()),
        )?;
        if let Some(watts) = power {
            let watts = int(&pilot["pc"]).map_or(watts, |mw| mw as f64 / 1000.);
            sensor("power", json!(watts).to_string())?;
        }
        Ok(())
    }
}
