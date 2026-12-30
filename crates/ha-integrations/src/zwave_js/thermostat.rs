//! HA zwave_js/climate.py. Mode and setpoints belong to one endpoint.
//! Auxiliary observations fall back to the first endpoint offering them.
use super::entities::{Command, endpoint, same_property, value_id};
use super::{EntityCallParams, Entry, Map, OFFLINE, Result, Value, json};
use crate::{
    climate::{Precision, Temp, display_temp, feature},
    plugin::protocol::EntityUpsertParams,
};

struct Field {
    id: Value,
    value: Value,
    writable: bool,
    present: bool,
    bounds: [Option<f64>; 2],
    labels: Vec<(u64, String)>,
    fahrenheit: bool,
}

impl Field {
    fn new(v: &Value) -> Self {
        let meta = &v["metadata"];
        let mut labels: Vec<_> = meta["states"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.parse().ok()?, v.as_str()?.into())))
            .collect();
        labels.sort_by_key(|x| x.0);
        Self {
            id: value_id(v),
            value: v["value"].clone(),
            present: true,
            writable: meta["writeable"] != false,
            bounds: ["min", "max"].map(|k| meta[k].as_f64().filter(|n| *n != 0.0)),
            labels,
            fahrenheit: meta["unit"]
                .as_str()
                .is_some_and(|s| s.contains(['f', 'F'])),
        }
    }
    fn label(&self) -> Option<&str> {
        let raw = self.value.as_u64()?;
        self.labels
            .iter()
            .find(|x| x.0 == raw)
            .map(|x| x.1.as_str())
    }
    fn code(&self, label: &str) -> Option<u64> {
        self.labels.iter().find(|x| x.1 == label).map(|x| x.0)
    }
}

pub(super) struct Thermostat {
    fields: Vec<Field>,
    modes: Vec<(&'static str, u64)>,
    previous: Option<u64>,
    fahrenheit: bool,
    features: u32,
}

fn standard(id: u64) -> Option<&'static str> {
    Some(match id {
        0 => "off",
        1 => "heat",
        2 => "cool",
        3 | 10 => "heat_cool",
        6 => "fan_only",
        8 => "dry",
        _ => return None,
    })
}

fn convert(v: f64, from_f: bool, to_f: bool) -> f64 {
    match (from_f, to_f) {
        (true, false) => (v - 32.) / 1.8,
        (false, true) => v * 1.8 + 32.,
        _ => v,
    }
}

impl Thermostat {
    pub fn discover(values: &[Value], primary: &Value, p: &mut EntityUpsertParams) -> Option<Self> {
        let ep = endpoint(primary)?;
        let matches = |v: &Value, cc: u64, prop: &str| {
            v["commandClass"] == cc && v["property"] == prop && v["propertyKey"].is_null()
        };
        let mode = values.iter().find(|v| {
            endpoint(v) == Some(ep) && matches(v, 64, "mode") && v["metadata"]["type"] == "number"
        });
        if mode.is_some() && primary["commandClass"] == 67 {
            return None;
        }
        let mut fields = Vec::new();
        let mut modes = Vec::new();
        let mut presets = vec!["none".to_owned()];
        if let Some(v) = mode {
            let m = Field::new(v);
            for (id, name) in &m.labels {
                if let Some(key) = standard(*id) {
                    if let Some(i) = modes.iter().position(|&(k, _)| k == key) {
                        modes[i] = (key, *id)
                    } else {
                        modes.push((key, *id));
                    }
                } else {
                    presets.push(name.clone());
                }
            }
            fields.push(m);
        } else {
            modes.push(("heat", 1));
        }
        if presets.len() > 1 {
            p.supported_features |= feature::PRESET_MODE;
            p.preset_modes = Some(presets);
        }
        if modes.iter().any(|m| m.0 == "off") {
            p.supported_features |= feature::TURN_OFF;
            if modes.len() > 1 {
                p.supported_features |= feature::TURN_ON;
            }
        }
        if modes.iter().any(|m| m.0 == "heat_cool") {
            p.supported_features |= feature::TARGET_TEMPERATURE_RANGE;
        }
        p.hvac_modes = Some(modes.iter().map(|m| m.0.to_owned()).collect());
        let mut unit = None;
        for key in [0, 1, 2, 7, 8, 9, 10, 11, 12, 13, 14, 15] {
            if let Some(v) = values.iter().find(|v| {
                endpoint(v) == Some(ep)
                    && v["commandClass"] == 67
                    && v["property"] == "setpoint"
                    && v["propertyKey"] == key
            }) {
                let field = Field::new(v);
                if key != 0 {
                    unit.get_or_insert(field.fahrenheit);
                }
                fields.push(field);
                p.supported_features |= feature::TARGET_TEMPERATURE;
            }
        }
        for (cc, prop) in [
            (49, "Air temperature"),
            (49, "Humidity"),
            (66, "state"),
            (68, "mode"),
            (69, "state"),
        ] {
            if let Some(v) = values
                .iter()
                .filter(|v| matches(v, cc, prop))
                .min_by_key(|v| endpoint(v) != Some(ep))
            {
                let field = Field::new(v);
                if prop == "Air temperature" {
                    unit.get_or_insert(field.fahrenheit);
                }
                if cc == 68 {
                    p.supported_features |= feature::FAN_MODE;
                    p.fan_modes = Some(field.labels.iter().map(|x| x.1.clone()).collect());
                }
                fields.push(field);
            }
        }
        Some(Self {
            fields,
            modes,
            previous: None,
            fahrenheit: unit.unwrap_or(false),
            features: p.supported_features,
        })
    }

    fn field(&self, cc: u64) -> Option<&Field> {
        self.fields.iter().find(|f| f.id["commandClass"] == cc)
    }
    fn raw(&self) -> Option<u64> {
        self.field(64).map_or(Some(1), |m| m.value.as_u64())
    }
    fn mode(&self) -> Option<&'static str> {
        let Some(id) = self.raw() else {
            return Some("heat");
        };
        let key = match id {
            4 | 7 | 11 | 15 => "heat",
            12 => "cool",
            13 => "heat_cool",
            _ => standard(id)?,
        };
        self.modes.iter().any(|m| m.0 == key).then_some(key)
    }
    fn targets(&self) -> (Option<&Field>, Option<&Field>, bool) {
        let (lo, hi) = match self.raw().unwrap_or(1) {
            1 | 4 => (1, None),
            3 => (1, Some(2)),
            13 => (13, Some(14)),
            n @ (2 | 7..=12 | 15) => (n, None),
            _ => return (None, None, false),
        };
        let find = |key: u64| {
            self.fields
                .iter()
                .find(|f| f.id["commandClass"] == 67 && f.id["propertyKey"] == key)
        };
        (find(lo), hi.and_then(find), hi.is_some())
    }
    pub fn report(&mut self, args: &Value, value: &Value, present: bool) -> bool {
        let Some(f) = self
            .fields
            .iter_mut()
            .find(|f| endpoint(&f.id) == endpoint(args) && same_property(&f.id, args))
        else {
            return false;
        };
        f.value = value.clone();
        f.present = present;
        true
    }
    pub fn publish(&self, entry: &Entry, uid: &str) -> Result<()> {
        let us = entry.store.components().hass().config().unit_system_v2 == "us_customary";
        let temp = |f: Option<&Field>| {
            display_temp(
                f.and_then(|f| f.value.as_f64())
                    .map(|n| Temp::Float(convert(n, self.fahrenheit, us))),
                Precision::Tenths,
            )
        };
        let (lo, hi, range) = self.targets();
        let mut attrs = Map::new();
        for (i, k) in ["min_temp", "max_temp"].into_iter().enumerate() {
            let n = lo.and_then(|f| f.bounds[i]).map_or_else(
                || convert([0., 50.][i], false, us),
                |n| convert(n, self.fahrenheit, us),
            );
            attrs.insert(k.into(), json!(n));
        }
        let reading = |prop: &str| self.fields.iter().find(|f| f.id["property"] == prop);
        attrs.insert(
            "current_temperature".into(),
            temp(reading("Air temperature")),
        );
        if let Some(f) = reading("Humidity").filter(|f| !f.value.is_null()) {
            attrs.insert("current_humidity".into(), f.value.clone());
        }
        if self.features & feature::TARGET_TEMPERATURE != 0 {
            attrs.insert(
                "temperature".into(),
                if !range && self.raw().is_some() {
                    temp(lo)
                } else {
                    Value::Null
                },
            );
        }
        if self.features & feature::TARGET_TEMPERATURE_RANGE != 0 {
            attrs.insert(
                "target_temp_low".into(),
                if range { temp(lo) } else { Value::Null },
            );
            attrs.insert("target_temp_high".into(), temp(hi));
        }
        if self.features & feature::PRESET_MODE != 0 {
            let preset = self.raw().and_then(|id| {
                if standard(id).is_some() {
                    Some("none")
                } else {
                    self.field(64)?.label()
                }
            });
            attrs.insert("preset_mode".into(), json!(preset));
        }
        if let Some(f) = self.field(68) {
            attrs.insert("fan_mode".into(), json!(f.label()));
        }
        if let Some(label) = self.field(69).and_then(Field::label) {
            attrs.insert("fan_state".into(), json!(label));
        }
        if let Some(action) = self.field(66).and_then(|f| match f.value.as_u64()? {
            0 | 4 | 5 => Some("idle"),
            1 | 7 | 8 | 10 | 11 => Some("heating"),
            2 | 9 => Some("cooling"),
            3 | 6 => Some("fan"),
            _ => None,
        }) {
            attrs.insert("hvac_action".into(), json!(action));
        }
        entry
            .store
            .publish(
                &entry.id,
                uid,
                self.mode().unwrap_or("unknown").into(),
                attrs,
            )
            .map_err(|_| OFFLINE)
    }

    pub fn prepare(
        &mut self,
        call: &EntityCallParams,
        node: u16,
        wait: bool,
        us: bool,
    ) -> Option<Command> {
        let set = |f: &Field, value: Value| {
            (f.writable && f.present).then(||Command::Set{node,wait,request:json!({"command":"node.set_value","nodeId":node,"valueId":f.id,"value":value})})
        };
        let data = &call.data;
        let mode = |key: &str| self.modes.iter().find(|m| m.0 == key).map(|m| m.1);
        let first = || self.modes.iter().find(|m| m.0 != "off").map(|m| m.1);
        let service = call.service.as_str();
        let id = match service {
            "set_temperature" => {
                if matches!(self.raw(), Some(0 | 5 | 6 | 31)) {
                    return Some(Command::Noop);
                }
                let (lo, hi, range) = self.targets();
                let (key, f) = if range {
                    if !lo?.writable || !hi?.writable || !lo?.present || !hi?.present {
                        return None;
                    }
                    if data.contains_key("target_temp_low") {
                        ("target_temp_low", lo?)
                    } else {
                        ("target_temp_high", hi?)
                    }
                } else {
                    ("temperature", lo?)
                };
                let Some(t) = data.get(key) else {
                    return Some(Command::Noop);
                };
                return set(f, json!(convert(t.as_f64()?, us, self.fahrenheit)));
            }
            "set_fan_mode" => {
                let f = self.field(68)?;
                return set(f, json!(f.code(data.get("fan_mode")?.as_str()?)?));
            }
            "set_preset_mode" => {
                let label = data.get("preset_mode")?.as_str()?;
                if label == "none" {
                    self.mode().and_then(mode).or_else(first)?
                } else {
                    self.field(64)?.code(label)?
                }
            }
            "turn_on" | "toggle" if self.mode() == Some("off") => {
                if self.field(64)?.labels.iter().any(|x| x.0 == 5) {
                    5
                } else if let Some(last) = self.previous.take() {
                    last
                } else {
                    ["heat_cool", "heat", "cool"]
                        .into_iter()
                        .find_map(mode)
                        .or_else(first)?
                }
            }
            "turn_on" => return Some(Command::Noop),
            "toggle" | "turn_off" => mode("off")?,
            "set_hvac_mode" => {
                if self.field(64).is_none() {
                    return Some(Command::Noop);
                }
                mode(data.get("hvac_mode")?.as_str()?)?
            }
            _ => return None,
        };
        let cmd = set(self.field(64)?, json!(id))?;
        if id == 0 && self.raw() != Some(0) {
            self.previous = self.raw();
        }
        Some(cmd)
    }
}
