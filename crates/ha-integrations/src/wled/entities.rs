//! Home Assistant 2026.6.1 WLED platforms. The Python client enumerates seg
//! in wire order, independently of any id in a segment's payload.
use super::*;
use crate::light::{FEATURE_EFFECT, FEATURE_TRANSITION};
use crate::plugin::{
    entities::DiscoveryDefaults,
    protocol::{DeviceUpsertParams, EntityUpsertParams as Params},
};
use std::collections::{BTreeMap, HashSet};

pub(super) fn modes(bits: u64) -> &'static [&'static str] {
    match bits {
        1 | 5 => &["rgb"],
        2 | 8 | 10 => &["brightness"],
        3 | 9 => &["rgbw"],
        4 | 6 => &["color_temp"],
        7 => &["color_temp", "rgbw"],
        11 => &["rgbw", "white"],
        12 | 14 => &["color_temp", "white"],
        13 | 15 => &["rgbw", "color_temp"],
        _ => &["onoff"],
    }
}
fn number(v: &Value) -> u64 {
    v.as_u64()
        .or_else(|| v.as_str()?.parse().ok())
        .unwrap_or_default()
}
fn on(value: bool) -> String {
    if value { "on" } else { "off" }.into()
}
fn list(v: &Value) -> impl Iterator<Item = (usize, &str)> {
    v.as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, v)| Some((i, v.as_str()?)))
}
fn entity(domain: &str, key: &str, name: &str) -> Params {
    Params {
        domain: domain.into(),
        unique_id: key.into(),
        name: (!name.is_empty()).then(|| name.to_owned()),
        ..Default::default()
    }
}
fn options(map: &BTreeMap<u64, String>) -> Vec<String> {
    let mut names: Vec<_> = map.values().cloned().collect();
    names.sort();
    names
}
fn option(map: &BTreeMap<u64, String>, id: &Value) -> String {
    if map.is_empty() {
        return "unavailable".into();
    }
    id.as_u64()
        .and_then(|n| map.get(&n))
        .cloned()
        .unwrap_or_else(|| "unknown".into())
}
impl Device {
    fn effects(&self) -> impl Iterator<Item = (usize, &str)> {
        list(&self.data["effects"]).filter(|(_, name)| !name.contains("RSVD"))
    }
    fn palettes(&self) -> BTreeMap<u64, String> {
        let mut map: BTreeMap<_, _> = list(&self.data["palettes"])
            .map(|(i, s)| (i as u64, s.to_owned()))
            .collect();
        let info = &self.data["info"];
        let modern = version(info).is_ok_and(|(major, _)| major >= 16);
        let base = if modern { 200 } else { 255 };
        for i in 0..number(&info["cpalcount"]).min(base) {
            map.insert(base - i, format!("Custom {}", i + 1));
        }
        if modern {
            for i in 0..number(&info["umpalcount"]).min(55) {
                map.insert(
                    255 - i,
                    info["umpalnames"][i as usize]
                        .as_str()
                        .map_or_else(|| format!("Usermod {}", i + 1), str::to_owned),
                );
            }
        }
        map
    }
    fn presets(&self, playlists: bool) -> BTreeMap<u64, String> {
        self.data["presets"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(key, v)| {
                let id = key.parse().ok()?;
                let playlist = v["playlist"]["ps"]
                    .as_array()
                    .is_some_and(|ps| !ps.is_empty());
                if id == 0 || playlist != playlists {
                    return None;
                }
                Some((id, v["n"].as_str()?.to_owned()))
            })
            .collect()
    }
    pub(super) fn commands(&self, c: &EntityCallParams) -> Option<Vec<Value>> {
        let key = c.unique_id.strip_prefix(&self.mac)?;
        let on = c.service == "turn_on";
        let option = || c.data.get("option")?.as_str();
        let lookup = |m: BTreeMap<u64, String>| {
            let name = option()?;
            m.into_iter()
                .find(|(_, v)| v.eq_ignore_ascii_case(name))
                .map(|(i, _)| i)
        };
        let mut main = json!({"on":on});
        if let Some(t) = c.data.get("transition") {
            main["tt"] = json!(crate::num::round_int(t.as_f64()? * 10.));
        }
        if let Some(b) = c.data.get("brightness") {
            main["bri"] = b.clone();
        }
        let body = match key {
            "" if self.main() => main,
            "_nightlight" => json!({"nl":{"on":on}}),
            "_sync_receive" => json!({"udpn":{"recv":on}}),
            "_sync_send" => json!({"udpn":{"send":on}}),
            "_live_override" => json!({"lor":option()?.parse::<u8>().ok()?}),
            "_preset" | "_playlist" => json!({"ps":lookup(self.presets(key=="_playlist"))?}),
            _ => {
                let (kind, id) = key.rsplit_once('_')?;
                let id = id.parse::<usize>().ok()?;
                self.segments().get(id)?;
                let mut seg = json!({"id":id});
                match kind {
                    "_reverse" => seg["rev"] = json!(on),
                    "_freeze" => seg["frz"] = json!(on),
                    "_palette" => seg["pal"] = json!(lookup(self.palettes())?),
                    "_speed" | "_intensity" => {
                        seg[if kind == "_speed" { "sx" } else { "ix" }] =
                            json!(c.data.get("value")?.as_f64()? as u8)
                    }
                    "" => {
                        if !on && !self.main() {
                            return Some(vec![main]);
                        }
                        seg["on"] = json!(on);
                        if let Some(b) = main.get("bri") {
                            seg["bri"] = if self.main() { b.clone() } else { json!(255) };
                        }
                        if let Some(rgb) =
                            c.data.get("rgbw_color").or_else(|| c.data.get("rgb_color"))
                        {
                            seg["col"] = json!([rgb]);
                        }
                        if let Some(k) = c.data.get("color_temp_kelvin") {
                            seg["cct"] = json!(((k.as_f64()? - 2000.) / 4535. * 255.) as u8);
                        }
                        if let Some(effect) = c.data.get("effect").and_then(Value::as_str)
                            && let Some((i, _)) =
                                self.effects().find(|(_, n)| n.eq_ignore_ascii_case(effect))
                        {
                            seg["fx"] = json!(i);
                        }
                        if !self.main() {
                            return Some(vec![json!({"seg":[seg]}), main]);
                        }
                    }
                    _ => return None,
                }
                let mut body = json!({"seg":[seg]});
                if let Some(t) = main.get("tt") {
                    body["tt"] = t.clone();
                }
                body
            }
        };
        Some(vec![body])
    }
}

impl Entry {
    pub(super) fn setup(&mut self, d: &Device) -> Result<()> {
        let info = &d.data["info"];
        let field = |key: &str| info[key].as_str().map(str::to_owned);
        let connection = (0..6)
            .map(|i| &d.mac[i * 2..i * 2 + 2])
            .collect::<Vec<_>>()
            .join(":");
        self.store
            .upsert_device(DeviceUpsertParams {
                entry_id: self.id.clone(),
                identifier: d.mac.clone(),
                connections: vec![("mac".into(), connection)],
                name: Some(d.name().into()),
                manufacturer: field("brand"),
                model: field("product"),
                sw_version: field("ver"),
                model_id: None,
                suggested_area: None,
            })
            .map_err(|_| OFFLINE)?;
        self.publish(d, true)
    }
    pub(super) fn publish(&mut self, d: &Device, refresh: bool) -> Result<()> {
        let state = &d.data["state"];
        let info = &d.data["info"];
        let leds = &info["leds"];
        let mut seen = HashSet::new();
        let mut put = |mut p: Params, s: String, attrs: Value, disabled: bool| -> Result<()> {
            let uid = format!("{}{}", d.mac, p.unique_id);
            if refresh || !self.known.contains(&uid) {
                p.unique_id = uid.clone();
                p.entry_id = self.id.clone();
                p.device_identifier = Some(d.mac.clone());
                if matches!(p.domain.as_str(), "switch" | "number" | "button")
                    || (p.domain == "select"
                        && !matches!(p.name.as_deref(), Some("Preset" | "Playlist")))
                {
                    p.entity_category = Some("config".into());
                }
                let sensor_capabilities = (p.domain == "sensor").then(|| {
                    let mut caps = Map::new();
                    if let Some(class) = attrs.get("state_class") {
                        caps.insert("state_class".into(), class.clone());
                    }
                    caps
                });
                self.store
                    .upsert_with_defaults(
                        p,
                        DiscoveryDefaults {
                            disabled,
                            sensor_capabilities,
                            ..Default::default()
                        },
                    )
                    .map_err(|_| OFFLINE)?;
            }
            let attrs = match attrs {
                Value::Object(m) => m,
                _ => Map::new(),
            };
            self.store
                .publish(&self.id, &uid, s, attrs)
                .map_err(|_| OFFLINE)?;
            seen.insert(uid);
            Ok(())
        };
        if d.main() {
            let mut p = entity("light", "", "Main");
            p.supported_features = FEATURE_TRANSITION;
            p.supported_color_modes = vec!["brightness".into()];
            put(
                p,
                on(state["on"] == true),
                json!({"brightness":state["bri"],"color_mode":"brightness"}),
                false,
            )?;
        }
        let palettes = d.palettes();
        for (i, seg) in d.segments().iter().enumerate() {
            let label = |name: &str| {
                if i == 0 {
                    name.to_owned()
                } else {
                    format!("Segment {i} {}", name.to_lowercase())
                        .trim_end()
                        .to_owned()
                }
            };
            let mut p = entity("light", &format!("_{i}"), &label(""));
            let modes = modes(
                leds["seglc"][i]
                    .as_u64()
                    .or_else(|| leds["lc"].as_u64())
                    .unwrap_or(1),
            );
            p.supported_features = FEATURE_TRANSITION | FEATURE_EFFECT;
            p.supported_color_modes = modes.iter().map(|s| s.to_string()).collect();
            if refresh || !self.known.contains(&format!("{}_{i}", d.mac)) {
                p.effect_list = Some(d.effects().map(|(_, name)| name.to_owned()).collect());
            }
            let brightness = number(&seg["bri"]).min(255);
            let b = if d.main() {
                brightness
            } else {
                brightness * number(&state["bri"]).min(255) / 255
            };
            let mut attrs = json!({"color_mode":modes[0],"brightness":b,"effect":d.data["effects"][number(&seg["fx"]) as usize]});
            match modes[0] {
                "rgb" => {
                    if let Some(c) = seg["col"][0].as_array().and_then(|a| a.get(..3)) {
                        attrs["rgb_color"] = json!(c);
                    }
                }
                "rgbw" => attrs["rgbw_color"] = seg["col"][0].clone(),
                "color_temp" => {
                    attrs["color_temp_kelvin"] =
                        json!((number(&seg["cct"]) as f64 / 255. * 4535. + 2000.) as u64)
                }
                _ => (),
            }
            put(
                p,
                on(seg["on"] == true && (d.main() || state["on"] == true)),
                attrs,
                false,
            )?;
            for (kind, name, field) in [("reverse", "Reverse", "rev"), ("freeze", "Freeze", "frz")]
            {
                put(
                    entity("switch", &format!("_{kind}_{i}"), &label(name)),
                    on(seg[field] == true),
                    Value::Null,
                    false,
                )?;
            }
            for (kind, name, field) in [("speed", "Speed", "sx"), ("intensity", "Intensity", "ix")]
            {
                let mut p = entity("number", &format!("_{kind}_{i}"), &label(name));
                p.min_value = Some(0.);
                p.max_value = Some(255.);
                p.step = Some(1.);
                put(p, number(&seg[field]).to_string(), Value::Null, false)?;
            }
            let mut p = entity("select", &format!("_palette_{i}"), &label("Color palette"));
            if refresh || !self.known.contains(&format!("{}_palette_{i}", d.mac)) {
                p.options = Some(options(&palettes));
            }
            put(p, option(&palettes, &seg["pal"]), Value::Null, false)?;
        }
        let mut p = entity("button", "_restart", "Restart");
        p.device_class = Some("restart".into());
        put(p, "unknown".into(), Value::Null, false)?;
        for (key, name, prop) in [
            ("_sync_send", "Sync send", "send"),
            ("_sync_receive", "Sync receive", "recv"),
        ] {
            put(
                entity("switch", key, name),
                on(state["udpn"][prop] == true),
                json!({"udp_port":info["udpport"]}),
                false,
            )?;
        }
        let nl = &state["nl"];
        put(
            entity("switch", "_nightlight", "Nightlight"),
            on(nl["on"] == true),
            json!({"duration":nl["dur"],"target_brightness":nl["tbri"]}),
            false,
        )?;
        let mut p = entity("select", "_live_override", "Live override");
        p.options = Some(vec!["0".into(), "1".into(), "2".into()]);
        put(p, number(&state["lor"]).to_string(), Value::Null, false)?;
        for (key, name, field) in [("_preset", "Preset", "ps"), ("_playlist", "Playlist", "pl")] {
            let map = d.presets(field == "pl");
            let mut p = entity("select", key, name);
            if refresh {
                p.options = Some(options(&map));
            }
            put(p, option(&map, &state[field]), Value::Null, false)?;
        }
        let wifi = &info["wifi"];
        let boot = info["uptime"]
            .as_u64()
            .and_then(|s| {
                self.store
                    .components()
                    .hass()
                    .clock()
                    .now()
                    .checked_sub(Duration::from_secs(s))
                    .ok()
            })
            .map(ha_core::isoformat);
        let uptime = json!(boot);
        for (key, name, value, unit, class, measurement, disabled) in [
            (
                "estimated_current",
                "Estimated current",
                &leds["pwr"],
                "mA",
                "current",
                true,
                false,
            ),
            (
                "info_leds_count",
                "LED count",
                &leds["count"],
                "",
                "",
                false,
                false,
            ),
            (
                "info_leds_max_power",
                "Max current",
                &leds["maxpwr"],
                "mA",
                "current",
                false,
                false,
            ),
            ("ip", "IP", &info["ip"], "", "", false, false),
            ("uptime", "Uptime", &uptime, "", "timestamp", false, true),
            (
                "free_heap",
                "Free memory",
                &info["freeheap"],
                "B",
                "data_size",
                true,
                true,
            ),
            (
                "wifi_signal",
                "Wi-Fi signal",
                &wifi["signal"],
                "%",
                "",
                true,
                true,
            ),
            (
                "wifi_rssi",
                "Wi-Fi RSSI",
                &wifi["rssi"],
                "dBm",
                "signal_strength",
                true,
                true,
            ),
            (
                "wifi_channel",
                "Wi-Fi channel",
                &wifi["channel"],
                "",
                "",
                false,
                true,
            ),
            (
                "wifi_bssid",
                "Wi-Fi BSSID",
                &wifi["bssid"],
                "",
                "",
                false,
                true,
            ),
        ] {
            if class == "current" && number(&leds["maxpwr"]) == 0 {
                continue;
            }
            let mut p = entity("sensor", &format!("_{key}"), name);
            p.entity_category = Some("diagnostic".into());
            p.device_class = (!class.is_empty()).then(|| class.into());
            p.unit_of_measurement = (!unit.is_empty()).then(|| unit.into());
            let s = match value {
                Value::Null => "unknown".into(),
                Value::String(v) => v.to_owned(),
                v => v.to_string(),
            };
            put(
                p,
                s,
                if measurement {
                    json!({"state_class":"measurement"})
                } else {
                    Value::Null
                },
                disabled,
            )?;
        }
        for id in self.known.difference(&seen) {
            self.store
                .publish(&self.id, id, "unavailable".into(), Map::new())
                .map_err(|_| OFFLINE)?;
        }
        self.known.extend(seen);
        Ok(())
    }
}
