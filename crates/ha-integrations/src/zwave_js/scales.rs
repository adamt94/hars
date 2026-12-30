//! HA's NumericSensorDataTemplate and sensor discovery schemas.
//! Unknown scales keep the controller's unit and have no inferred class.
use super::sensor::Sensor;
use crate::plugin::protocol::EntityUpsertParams;
use serde_json::Value;

pub(super) fn discover(cc: u64, meta: &Value, p: &mut EntityUpsertParams) -> Sensor {
    let specific = &meta["ccSpecific"];
    let key = match cc {
        49 => "sensorType",
        50 => "meterType",
        _ => "parameter",
    };
    let kind = specific[key].as_u64().unwrap_or(u64::MAX);
    let scale = specific["scale"].as_u64().unwrap_or(u64::MAX);
    let disabled = cc == 49 && kind == 58 && scale <= 1;
    if disabled {
        p.entity_category = Some("diagnostic".into());
    }
    let mut state_class = Some("measurement");
    let total = Some("total_increasing");
    // Meter sensors use the device's metadata unit except for the new
    // electric current schema. Never infer a unit from the property key.
    let (class, unit) = match (cc, kind, scale) {
        (49, 1 | 11 | 23 | 24 | 34 | 62..=65 | 72..=77 | 80, 0..=1) => {
            ("temperature", if scale == 0 { "°C" } else { "°F" })
        }
        (49, 3 | 58, 0) => ("", "%"),
        (49, 3, 1) => ("illuminance", "lx"),
        (49, 4, 0) => ("power", "W"),
        (49, 4, 1) => {
            state_class = None;
            ("", "BTU/h")
        }
        (49, 5, 0) => ("humidity", "%"),
        (49, 5, 1) | (49, 40 | 50, 0) => ("", ""),
        (49, 8 | 9 | 57 | 78 | 79, 0) => ("pressure", "kPa"),
        (49, 8 | 9, 1) => ("pressure", "inHg"),
        (49, 78 | 79, 1) => ("pressure", "psi"),
        (49, 45, 0) => ("pressure", "mmHg"),
        (49, 15, 0) => ("voltage", "V"),
        (49, 15, 1) | (49, 68, 0) => ("voltage", "mV"),
        (49, 16, 0) | (50, 1, 5) => ("current", "A"),
        (49, 16, 1) => {
            state_class = None;
            ("", "mA")
        }
        (49, 17, 0) => ("carbon_dioxide", "ppm"),
        (49, 27, 0) => ("", "UV index"),
        (49, 40, 1) => ("carbon_monoxide", "ppm"),
        (49, 58, 1) => ("signal_strength", "dBm"),
        (50, 1 | 4 | 5, 0) => {
            state_class = total;
            ("energy", "")
        }
        (50, 1..=3, 1 | 3) | (50, 1, 8) => {
            state_class = total;
            ("", "")
        }
        (50, 1, 2) => ("power", ""),
        (50, 1, 4) => ("voltage", ""),
        (50, 1, 6 | 7) => ("", ""),
        (144, 0, 0) => {
            p.name = Some("Energy production power".into());
            ("power", "W")
        }
        (144, 1 | 2, 0) => {
            p.name = Some(
                if kind == 1 {
                    "Energy production total"
                } else {
                    "Energy production today"
                }
                .into(),
            );
            state_class = total;
            ("energy", "Wh")
        }
        (144, 3, 0 | 1) => {
            state_class = None;
            if scale == 0 {
                p.name = Some("Energy production time".into());
            }
            ("duration", if scale == 0 { "s" } else { "h" })
        }
        _ => {
            state_class = None;
            ("", "")
        }
    };
    p.device_class = (!class.is_empty()).then(|| class.into());
    p.unit_of_measurement = (!unit.is_empty()).then(|| unit.into());
    let meter = if cc == 50 {
        u8::try_from(kind).ok().filter(|id| (1..=5).contains(id))
    } else {
        None
    };
    Sensor::Numeric {
        disabled,
        state_class,
        meter,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Map, json};

    #[test]
    fn all_pinned_sensor_scales_match_home_assistant() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("vectors/scales.json")).unwrap();
        for row in cases {
            let key = match row[0].as_u64().unwrap() {
                49 => "sensorType",
                50 => "meterType",
                144 => "parameter",
                _ => unreachable!(),
            };
            let value = json!({"commandClass":row[0],"property":"value","metadata":{"type":"number","label":"Reading","unit":"raw","ccSpecific":{(key):row[1],"scale":row[2]}}});
            let mut p = EntityUpsertParams::default();
            let sensor = Sensor::discover(&Value::Null, &value, 0, &mut p).unwrap();
            p.domain = sensor.domain().into();
            let defaults = sensor.defaults(&p);
            let mut attrs = Map::new();
            sensor.state(&json!(5), &mut attrs);
            let actual = json!([
                row[0],
                row[1],
                row[2],
                p.device_class,
                p.unit_of_measurement,
                defaults.sensor_capabilities.unwrap().get("state_class"),
                p.name.as_deref().unwrap_or("Reading"),
                p.entity_category,
                !defaults.disabled,
                (!attrs.is_empty()).then_some(attrs)
            ]);
            assert_eq!(actual, row);
        }
    }
}
