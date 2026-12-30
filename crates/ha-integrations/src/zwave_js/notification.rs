//! Notification CC reports a state code. HA exposes the individual events
//! as binary sensors, with a numeric/list fallback for sparse metadata.
use super::entities::{endpoint, endpoint_name};
use crate::plugin::{entities::DiscoveryDefaults, protocol::EntityUpsertParams};
use serde_json::{Map, Value, json};

pub(super) enum Notification {
    Event(u16),
    Opening {
        code: u16,
        mask: u8,
        legacy: bool,
    },
    Door,
    Reading {
        alarm: bool,
        labels: Option<Box<Map<String, Value>>>,
    },
}

impl Notification {
    pub fn suffix(&self) -> Option<u16> {
        match self {
            Self::Event(code) | Self::Opening { code, .. } => Some(*code),
            _ => None,
        }
    }

    pub fn defaults(&self, p: &EntityUpsertParams) -> DiscoveryDefaults {
        let mut defaults = DiscoveryDefaults::default();
        match self {
            Self::Opening { legacy, .. } => defaults.disabled = *legacy,
            Self::Reading { alarm, .. } => {
                defaults.disabled = *alarm;
                defaults.force_update = true;
                let mut caps = Map::new();
                if let Some(options) = &p.options {
                    caps.insert("options".into(), json!(options));
                }
                defaults.sensor_capabilities = Some(caps);
            }
            _ => (),
        }
        defaults
    }

    pub fn state(&self, v: &Value, attrs: &mut Map<String, Value>) -> Option<String> {
        if v.is_null() {
            return None;
        }
        let on = match self {
            Self::Door => v == "open",
            Self::Event(code) => v.as_u64()? == u64::from(*code),
            Self::Opening { mask, .. } => {
                let state = v.as_u64()?;
                if state > 2 {
                    return None;
                }
                mask & (1 << state) != 0
            }
            Self::Reading { alarm, labels } => {
                if !alarm {
                    attrs.insert("value".into(), v.clone());
                }
                let raw = v.as_i64()?.to_string();
                return Some(
                    labels
                        .as_ref()
                        .and_then(|m| m.get(&raw))
                        .and_then(Value::as_str)
                        .map_or(raw, str::to_owned),
                );
            }
        };
        Some(if on { "on" } else { "off" }.into())
    }
}

// HA's NOTIFICATION_SENSOR_MAPPINGS plus the migrated Smoke Alarm schemas.
fn classification(kind: u64, code: u16) -> (&'static str, bool) {
    match (kind, code) {
        (1, 1 | 2) => ("smoke", false),
        (2, 1 | 2) => ("carbon_monoxide", false),
        (3, 1 | 2) | (18, 1..=4) => ("gas", false),
        (4, 1 | 2 | 5 | 6) => ("heat", false),
        (5, 1..=4 | 6..=10) => ("moisture", false),
        (1..=3, 4 | 5 | 7) | (1, 8) | (4, 8 | 10 | 11) | (5, 11) | (9, 1..=4 | 6 | 7) | (18, 6) => {
            ("problem", true)
        }
        (1..=6 | 18, _) => ("", true),
        (7, 1 | 2 | 5 | 6) => ("safety", false),
        (7, 3 | 4 | 9) => ("tamper", true),
        (7, 7 | 8) => ("motion", false),
        (8, 3) => ("plug", true),
        (8, 6..=9) => ("safety", true),
        (8, 10 | 11 | 17) => ("battery", true),
        (10, 1..=3) => ("problem", false),
        (14, 1) => ("sound", false),
        _ => ("", false),
    }
}

type Row<'a> = (Notification, EntityUpsertParams, &'a Value);

pub(super) fn discover<'a>(values: &'a [Value], v: &'a Value) -> Vec<Row<'a>> {
    let mut rows = Vec::new();
    let meta = &v["metadata"];
    let prop = v["property"].as_str().unwrap_or_default();
    let key = v["propertyKey"].as_str().unwrap_or_default();
    let label = |keys: [&'a Value; 3]| {
        keys.into_iter()
            .filter_map(Value::as_str)
            .find(|s| !s.is_empty())
            .unwrap_or_default()
    };
    let default_name = || label([&meta["label"], &v["propertyKeyName"], &v["propertyName"]]);
    if matches!(v["commandClass"].as_u64(), Some(98 | 118))
        && prop == "doorStatus"
        && v["propertyName"] == "doorStatus"
        && meta["type"] == "any"
    {
        rows.push((
            Notification::Door,
            EntityUpsertParams {
                domain: "binary_sensor".into(),
                name: endpoint_name(values, v, default_name()),
                device_class: Some("door".into()),
                ..Default::default()
            },
            v,
        ));
        return rows;
    }
    if v["commandClass"] != 113 || meta["type"] != "number" || endpoint(v).is_none() {
        return rows;
    }
    let kind = meta["ccSpecific"]["notificationType"]
        .as_u64()
        .unwrap_or_default();
    let access = kind == 6 && prop == "Access Control";
    let opening = access && key == "Opening state";
    let states = meta["states"].as_object();
    let multi = states.is_some_and(|s| s.len() > 1);
    let alarm = matches!(prop, "alarmType" | "alarmLevel");
    if alarm || (!multi && !opening) {
        let name = if alarm {
            default_name()
        } else {
            label([&v["propertyKeyName"], &meta["label"], &v["propertyName"]])
        };
        let labels = states.filter(|s| !s.is_empty()).cloned().map(Box::new);
        let mut p = EntityUpsertParams {
            domain: "sensor".into(),
            name: endpoint_name(values, v, name),
            unit_of_measurement: meta["unit"].as_str().map(str::to_owned),
            ..Default::default()
        };
        if !alarm
            && let Some(name) = states
                .and_then(|s| s.values().next())
                .and_then(Value::as_str)
        {
            p.device_class = Some("enum".into());
            p.options = Some(vec![name.into()]);
        }
        rows.push((Notification::Reading { alarm, labels }, p, v));
    }
    let Some(states) = states else { return rows };
    let door = matches!(key, "Door state" | "Door state (simple)");
    let replacement = if access && (door || key == "Door tilt state") {
        values.iter().find(|x| {
            x["commandClass"] == 113
                && endpoint(x) == endpoint(v)
                && x["property"] == "Access Control"
                && x["propertyKey"] == "Opening state"
                && x["metadata"]["type"] == "number"
                && x["metadata"]["ccSpecific"]["notificationType"] == 6
        })
    } else {
        None
    };
    let mut events: Vec<_> = states
        .iter()
        .filter_map(|(k, v)| Some((k.parse::<u16>().ok()?, v.as_str()?)))
        .collect();
    events.sort_by_key(|e| e.0);
    for (code, name) in events {
        let mut source = v;
        let mut event = Notification::Event(code);
        let mut title = name;
        let (class, diagnostic) = if opening || replacement.is_some() {
            // Bit n is the result for OpeningState n (closed, open, tilted).
            let (mask, text, dc) = match (key, code) {
                ("Opening state", 1) => (0b110, "", "door"),
                ("Opening state", 2) => (0b100, "Tilt", ""),
                ("Door state (simple)", 22) => (0b110, "Window/door is open", "door"),
                ("Door state", 22) => (0b010, "Window/door is open", "door"),
                (_, 23) if door => (0b001, "Window/door is closed", ""),
                ("Door state", 5632) => (0b010, "Window/door is open in regular position", ""),
                ("Door state", 5633) => (0b100, "Window/door is open in tilt position", ""),
                ("Door tilt state", 1) => (0b100, "Window/door is tilted", ""),
                _ => continue,
            };
            source = replacement.unwrap_or(v);
            event = Notification::Opening {
                code,
                mask,
                legacy: replacement.is_some(),
            };
            title = text;
            (dc, false)
        } else if !multi {
            continue;
        } else if access && door && states.contains_key("22") {
            (if code == 22 { "door" } else { "" }, false)
        } else if code == 0 {
            continue;
        } else if kind == 6 {
            if !access {
                continue;
            }
            match (key, code) {
                ("Lock state", 1..=4) => ("lock", false),
                ("Lock state", 11) => ("problem", true),
                ("Door tilt state", 1) => ("", false),
                (_, 1..=4 | 11 | 22 | 23 | 5632 | 5633) => continue,
                _ => ("", true),
            }
        } else {
            classification(kind, code)
        };
        rows.push((
            event,
            EntityUpsertParams {
                domain: "binary_sensor".into(),
                name: endpoint_name(values, v, title),
                device_class: (!class.is_empty()).then(|| class.into()),
                entity_category: diagnostic.then(|| "diagnostic".into()),
                ..Default::default()
            },
            source,
        ));
    }
    rows
}
