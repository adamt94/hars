//! MQTT number values (`components/mqtt/number.py`, `components/number/__init__.py`).
//! Reports, command templates and RestoreNumber use native units. The state,
//! service bounds and registry capabilities use the installation's temperature unit.

use ha_core::py::repr_float;
use ha_core::template::Var;
use serde_json::{Map, Value, json};

#[derive(Debug, Clone)]
pub struct Number {
    pub device_class: Option<String>,
    pub unit: Option<String>,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub mode: String,
    pub reset: String,
    pub convert_to: Option<&'static str>,
}

/// Python preserves the difference between an integer and a float in
/// templates and in the text published to the broker.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reading {
    Int(i128),
    Float(f64),
}

impl Reading {
    pub fn text(self) -> String {
        match self {
            Self::Int(i) => i.to_string(),
            Self::Float(f) => repr_float(f),
        }
    }

    fn json(self) -> Value {
        match self {
            Self::Int(i) => serde_json::Number::from_i128(i)
                .map(Value::Number)
                .unwrap_or_else(|| json!(i as f64)),
            Self::Float(f) => json!(f),
        }
    }

    pub fn var(self) -> Var {
        match self {
            Self::Int(_) => Var::json(&self.json()),
            Self::Float(f) => Var::float(f),
        }
    }

    /// MQTT compares the tracked attribute with Python equality. A new
    /// type alone (4 then 4.0) changes restore data but causes no state write.
    pub fn same_value(self, other: Self) -> bool {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => a == b,
            _ => self.value() == other.value(),
        }
    }

    fn value(self) -> f64 {
        match self {
            Self::Int(i) => i as f64,
            Self::Float(f) => f,
        }
    }

    pub fn restored(extra: &Value) -> Option<Option<Self>> {
        for key in [
            "native_min_value",
            "native_max_value",
            "native_step",
            "native_unit_of_measurement",
        ] {
            extra.get(key)?;
        }
        let v = extra.get("native_value")?;
        Some(if v.is_null() {
            None
        } else if let Some(i) = v.as_number()?.as_i128() {
            Some(Self::Int(i))
        } else {
            Some(Self::Float(v.as_f64()?))
        })
    }
}

pub(super) fn convert(value: f64, to: &str) -> f64 {
    if to == "°F" {
        value * 1.8 + 32.0
    } else {
        (value - 32.0) / 1.8
    }
}

fn decimals(s: &str) -> usize {
    s.split_once('.').map_or(0, |(_, digits)| digits.len())
}

impl Number {
    pub fn bounds(&self) -> (f64, f64) {
        let Some(to) = self.convert_to else {
            return (self.min, self.max);
        };
        let bound = |v: f64, round: fn(f64) -> f64| {
            let factor = 10f64.powi(decimals(&repr_float(v)) as i32);
            round(convert(v, to) * factor) / factor
        };
        (bound(self.min, f64::floor), bound(self.max, f64::ceil))
    }

    pub fn capabilities(&self) -> Map<String, Value> {
        let (min, max) = self.bounds();
        Map::from_iter([
            ("min".into(), json!(min)),
            ("max".into(), json!(max)),
            ("step".into(), json!(self.step)),
            ("mode".into(), json!(self.mode)),
        ])
    }

    pub fn state(&self, reading: Reading) -> String {
        let Some(to) = self.convert_to else {
            return reading.text();
        };
        repr_float(crate::num::round(
            convert(reading.value(), to),
            decimals(&reading.text()),
        ))
    }

    pub fn command(&self, value: f64) -> Reading {
        let native = match self.convert_to {
            Some(_) => {
                convert(value, self.unit.as_deref().unwrap_or_default()).clamp(self.min, self.max)
            }
            None => value,
        };
        if native.fract() == 0.0 && native.abs() < -(i128::MIN as f64) {
            Reading::Int(native as i128)
        } else {
            Reading::Float(native)
        }
    }

    /// No change for empty, malformed or out-of-range reports. Only
    /// payload_reset clears the last accepted value.
    pub fn report(&self, id: &ha_core::EntityId, payload: &str) -> Option<Option<Reading>> {
        if payload.trim().is_empty() {
            return None;
        }
        if payload == self.reset {
            return Some(None);
        }
        let value = if payload.chars().all(char::is_numeric) {
            payload
                .parse()
                .ok()
                .or_else(|| crate::num::py_int_str(payload))
                .map(Reading::Int)
        } else {
            payload
                .trim()
                .parse()
                .ok()
                .or_else(|| crate::num::py_float_str(payload))
                .map(Reading::Float)
        };
        let Some(value) = value else {
            tracing::warn!("Payload '{payload}' is not a Number");
            return None;
        };
        if value.value() < self.min || value.value() > self.max {
            tracing::error!(
                "Invalid value for {id}: {} (range {} - {})",
                value.text(),
                repr_float(self.min),
                repr_float(self.max)
            );
            return None;
        }
        Some(Some(value))
    }

    pub fn extra(&self, reading: Option<Reading>) -> Value {
        let value = reading.map(Reading::json);
        json!({"native_min_value": self.min, "native_max_value": self.max,
            "native_step": self.step, "native_unit_of_measurement": self.unit, "native_value": value})
    }
}
