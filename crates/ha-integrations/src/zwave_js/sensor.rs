//! HA zwave_js/{discovery,binary_sensor,sensor}.py.
use crate::plugin::{entities::DiscoveryDefaults, protocol::EntityUpsertParams};
use serde_json::{Map, Value, json};

pub(super) enum Sensor {
    Binary {
        disabled: bool,
    },
    Numeric {
        disabled: bool,
        state_class: Option<&'static str>,
        meter: Option<u8>,
    },
    Text(Option<Box<Map<String, Value>>>),
    List(Box<Map<String, Value>>),
}

impl Sensor {
    pub fn discover(node: &Value, v: &Value, ep: u8, p: &mut EntityUpsertParams) -> Option<Self> {
        let meta = &v["metadata"];
        let cc = v["commandClass"].as_u64()?;
        let prop = v["property"].as_str().unwrap_or_default();
        let kind = meta["type"].as_str()?;
        let mut diagnostic = false;
        let sensor = match (cc, kind) {
            (48, "boolean") => {
                let binary = |n: &Value| n["deviceClass"]["generic"]["label"] == "Binary Sensor";
                Self::Binary {
                    disabled: !binary(node)
                        && !node["endpoints"]
                            .as_array()
                            .is_some_and(|eps| eps.iter().any(|e| e["index"] == ep && binary(e))),
                }
            }
            (49 | 144, "number") => super::scales::discover(cc, meta, p),
            (50, "number") if prop == "value" => super::scales::discover(cc, meta, p),
            (128, "boolean") => {
                diagnostic = matches!(
                    prop,
                    "isLow"
                        | "backup"
                        | "disconnected"
                        | "lowFluid"
                        | "overheating"
                        | "rechargeable"
                );
                if prop == "isLow" {
                    p.device_class = Some("battery".into());
                }
                Self::Binary {
                    disabled: diagnostic && prop != "isLow",
                }
            }
            (128, "number") => {
                diagnostic = true;
                match prop {
                    "chargingStatus" | "rechargeOrReplace" => {
                        let states = meta["states"].as_object().cloned().unwrap_or_default();
                        p.device_class = Some("enum".into());
                        if !states.is_empty() {
                            let mut options: Vec<_> = states.iter().collect();
                            options.sort_by_key(|(key, _)| key.parse::<u32>().unwrap_or(u32::MAX));
                            p.options = Some(
                                options
                                    .into_iter()
                                    .filter_map(|(_, v)| v.as_str().map(str::to_owned))
                                    .collect(),
                            );
                        }
                        p.name = Some(
                            format!(
                                "{} {}",
                                v["propertyName"].as_str().unwrap_or(prop),
                                v["propertyKeyName"].as_str().unwrap_or_default()
                            )
                            .trim()
                            .into(),
                        );
                        Self::List(Box::new(states))
                    }
                    "level" | "maximumCapacity" | "temperature" => {
                        p.device_class = match prop {
                            "level" => Some("battery".into()),
                            "temperature" => Some("temperature".into()),
                            _ => None,
                        };
                        p.unit_of_measurement =
                            Some(if prop == "temperature" { "°C" } else { "%" }.into());
                        Self::Numeric {
                            disabled: prop != "level",
                            state_class: Some("measurement"),
                            meter: None,
                        }
                    }
                    _ => return None,
                }
            }
            (156, "boolean") => Self::Binary { disabled: false },
            (156, "string") => Self::Text(meta["states"].as_object().cloned().map(Box::new)),
            (156, "number") => Self::Numeric {
                disabled: false,
                state_class: None,
                meter: None,
            },
            (135, "boolean" | "number")
                if meta["readable"] == true && meta["writeable"] == false =>
            {
                diagnostic = true;
                if kind == "boolean" {
                    Self::Binary { disabled: true }
                } else {
                    Self::Numeric {
                        disabled: true,
                        state_class: None,
                        meter: None,
                    }
                }
            }
            _ => return None,
        };
        if diagnostic {
            p.entity_category = Some("diagnostic".into());
        }
        if sensor.domain() == "sensor" && p.unit_of_measurement.is_none() {
            p.unit_of_measurement = meta["unit"].as_str().map(str::to_owned);
        }
        Some(sensor)
    }

    pub fn domain(&self) -> &'static str {
        if matches!(self, Self::Binary { .. }) {
            "binary_sensor"
        } else {
            "sensor"
        }
    }

    pub fn defaults(&self, p: &EntityUpsertParams) -> DiscoveryDefaults {
        DiscoveryDefaults {
            disabled: match self {
                Self::Binary { disabled } | Self::Numeric { disabled, .. } => *disabled,
                Self::List(_) => true,
                Self::Text(_) => false,
            },
            climate_precision: None,
            force_update: p.domain == "sensor",
            sensor_capabilities: (p.domain == "sensor").then(|| {
                let mut caps = Map::new();
                if let Self::Numeric {
                    state_class: Some(class),
                    ..
                } = self
                {
                    caps.insert("state_class".into(), json!(class));
                } else if let Some(options) = &p.options {
                    caps.insert("options".into(), json!(options));
                }
                caps
            }),
        }
    }

    pub fn state(&self, value: &Value, attrs: &mut Map<String, Value>) -> Option<String> {
        match self {
            Self::Binary { .. } => Some(if value.as_bool()? { "on" } else { "off" }.into()),
            Self::Numeric { meter, .. } => {
                if let Some(id) = meter {
                    let name =
                        ["ELECTRIC", "GAS", "WATER", "HEATING", "COOLING"][usize::from(*id) - 1];
                    attrs.insert("meter_type".into(), json!(id));
                    attrs.insert("meter_type_name".into(), json!(name));
                }
                Some(json!(value.as_f64()?).to_string())
            }
            Self::Text(states) => {
                let text = value.as_str()?;
                Some(
                    states
                        .as_ref()
                        .and_then(|s| s.get(text))
                        .and_then(Value::as_str)
                        .unwrap_or(text)
                        .into(),
                )
            }
            Self::List(states) => {
                let raw = value.as_i64()?.to_string();
                attrs.insert("value".into(), value.clone());
                Some(
                    states
                        .get(&raw)
                        .and_then(Value::as_str)
                        .map_or(raw, str::to_owned),
                )
            }
        }
    }
}
