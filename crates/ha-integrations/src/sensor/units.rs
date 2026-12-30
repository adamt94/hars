//! What HA's `sensor` component does with a sensor's unit, for the device
//! classes in `units.txt` (`scripts/vectors/sensor_units.py` makes it from
//! HA 2026.6.1, and describes it): which units a class takes, the
//! conversions between them, the unit a new sensor is first shown in, the
//! one the user or HA's options then give it, and its display precision.

use crate::climate::Temp;
use ha_core::Hass;
use ha_registry::Entity;
use serde_json::{Value, json};

const TABLE: &str = include_str!("units.txt");

/// A device class's line of the table.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Class {
    name: &'static str,
    units: &'static str,
    metric: &'static str,
    us: &'static str,
    precision: &'static str,
}

pub(crate) fn class(name: &str) -> Option<Class> {
    TABLE.lines().find_map(|line| {
        let mut cells = line.split('|');
        let mut cell = || cells.next().unwrap_or_default();
        (cell() == name).then(|| Class {
            name: &line[..name.len()],
            units: cell(),
            metric: cell(),
            us: cell(),
            precision: cell(),
        })
    })
}

impl Class {
    /// The class's unit of this name, and its ratio if it has a converter.
    fn find(&self, unit: &str) -> Option<(&'static str, Option<f64>)> {
        self.units.split(',').find_map(|cell| {
            let (name, ratio) = match cell.split_once('=') {
                Some((name, ratio)) => (name, ratio.parse().ok()),
                None => (cell, None),
            };
            (!name.is_empty() && name == unit).then_some((name, ratio))
        })
    }

    /// `DEVICE_CLASS_UNITS`: whether the class takes this unit. Only `ph`
    /// takes none.
    pub fn takes(&self, unit: Option<&str>) -> bool {
        match unit {
            Some(unit) => self.find(unit).is_some(),
            None => self.units.is_empty(),
        }
    }

    /// The unit, if the class's converter knows it.
    fn convertible(&self, unit: &str) -> Option<&'static str> {
        self.find(unit)
            .and_then(|(unit, ratio)| ratio.map(|_| unit))
    }

    /// `UNIT_CONVERTERS[class]`'s conversion, `None` for a unit it has not.
    pub fn convert(&self, v: f64, from: &str, to: &str) -> Option<f64> {
        let ((_, Some(from_ratio)), (_, Some(to_ratio))) = (self.find(from)?, self.find(to)?)
        else {
            return None;
        };
        if from == to {
            return Some(v);
        }
        Some(match (self.name, from, to) {
            ("temperature", ..) => temperature(v, from, to),
            // `round(x ** 1.5)`: HA's scale is in whole numbers.
            ("speed" | "wind_speed", "Beaufort", _) => 0.836 * v.powf(1.5) * to_ratio,
            ("speed" | "wind_speed", _, "Beaufort") => (v / from_ratio / 0.836)
                .powi(2)
                .powf(1.0 / 3.0)
                .round_ties_even(),
            _ => v / from_ratio * to_ratio,
        })
    }

    /// `get_converted_unit`: the unit the unit system shows this one in,
    /// if it is another. (Temperatures follow it by another rule.)
    fn system(&self, hass: &Hass, unit: &str) -> Option<&'static str> {
        let table = match super::system_unit(hass) {
            "°F" => self.us,
            _ => self.metric,
        };
        table
            .split(',')
            .filter_map(|pair| pair.split_once('>'))
            .find_map(|(from, to)| (from == unit).then_some(to))
    }

    /// `_calculate_precision_from_ratio`.
    fn scaled_precision(&self, from: &str, to: &str, digits: i64) -> Option<i64> {
        self.scaled(self.find(from)?.1?, to, digits)
    }

    fn scaled(&self, from: f64, to: &str, digits: i64) -> Option<i64> {
        let to = self.find(to)?.1?;
        let log = (from / to).log10();
        let log = if log > 0.0 { log.floor() } else { log.ceil() };
        Some((digits + log as i64).max(0))
    }

    /// `_get_adjusted_display_precision` of a sensor shown in `unit`:
    /// `suggested` is its integration's, which goes with `native` (the
    /// integration's suggested unit, else the native one).
    pub fn precision(&self, suggested: Option<i64>, native: &str, unit: &str) -> Option<i64> {
        if let Some(digits) = suggested {
            if native == unit {
                return Some(digits);
            }
            // Python's `or`: a precision of 0 leaves the suggested one.
            let scaled = self.scaled_precision(native, unit, digits);
            return Some(scaled.filter(|p| *p != 0).unwrap_or(digits));
        }
        let (base, digits) = self.precision.split_once(',')?;
        let digits: i64 = digits.parse().ok()?;
        let precision = if base == unit {
            digits
        } else if let Some((_, ratio)) = base.split_once('=') {
            // Not a unit of the class.
            self.scaled(ratio.parse().ok()?, unit, digits)?
        } else {
            self.scaled_precision(base, unit, digits)?
        };
        Some(precision.min(digits + 2))
    }
}

/// `TemperatureConverter`'s functions.
fn temperature(v: f64, from: &str, to: &str) -> f64 {
    match (from, to) {
        ("°F", "°C") => (v - 32.0) / 1.8,
        ("K", "°C") => v - 273.15,
        ("°F", _) => (v - 32.0) / 1.8 + 273.15,
        ("K", _) => (v - 273.15) * 1.8 + 32.0,
        (_, "°F") => v * 1.8 + 32.0,
        _ => v + 273.15,
    }
}

/// `AMBIGUOUS_UNITS`, for the units here: the micro sign is HA's Greek mu.
pub(crate) fn unambiguous(unit: &str) -> std::borrow::Cow<'_, str> {
    match unit {
        "\u{b5}S/cm" | "\u{b5}V" | "\u{b5}g/m³" | "\u{b5}g" | "\u{b5}s" => {
            unit.replacen('\u{b5}', "\u{3bc}", 1).into()
        }
        _ => unit.into(),
    }
}

/// What registering a sensor settles about its unit.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Registered {
    /// The row's `unit_of_measurement`.
    pub unit: Option<String>,
    /// The row's options, if they change first (or a new row's).
    pub options: Option<Value>,
}

/// A sensor's class and units, as its integration gives them. The native
/// unit is [`unambiguous`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Units<'a> {
    pub class: Option<Class>,
    pub native: Option<&'a str>,
    /// `suggested_unit_of_measurement`.
    pub suggested: Option<&'a str>,
}

impl Units<'_> {
    /// `_custom_unit_or_undef`, for the user's unit then HA's own.
    fn option(&self, row: &Entity) -> Option<&'static str> {
        let class = self.class?;
        class.convertible(self.native?)?;
        let options = row.options.object();
        let of =
            |domain: &str, key: &str| class.convertible(options.get(domain)?.get(key)?.as_str()?);
        of("sensor", "unit_of_measurement")
            .or_else(|| of("sensor.private", "suggested_unit_of_measurement"))
    }

    /// `_get_initial_suggested_unit`.
    fn initial(&self, hass: &Hass) -> Option<&'static str> {
        let (class, native) = (self.class?, self.native?);
        let unit = match self.suggested {
            Some(unit) => unit,
            None => class.system(hass, native)?,
        };
        // The same unit needs no converter.
        class
            .find(unit)
            .filter(|(_, ratio)| unit == native || ratio.is_some())?;
        (unit == native || class.convertible(native).is_some())
            .then(|| class.find(unit).map(|(unit, _)| unit))
            .flatten()
    }

    /// The unit without a row's options: a temperature's is the unit
    /// system's.
    fn plain(&self, hass: &Hass) -> Option<String> {
        match (self.class, self.native) {
            (Some(class), Some("°C" | "°F")) if class.name == "temperature" => {
                Some(super::system_unit(hass).to_owned())
            }
            (_, native) => native.map(str::to_owned),
        }
    }

    /// The unit of a running sensor's state, once `row` is registered.
    pub fn shown(&self, hass: &Hass, row: Option<&Entity>) -> Option<String> {
        let unit = match row {
            Some(row) => self.option(row),
            None => self.suggested.and_then(|_| self.initial(hass)),
        };
        unit.map(str::to_owned).or_else(|| self.plain(hass))
    }

    /// `add_to_platform_start`, then what the entity is registered with.
    /// `row` is the row there is before, if any.
    pub fn when_registered(&self, hass: &Hass, row: Option<&Entity>) -> Registered {
        let Some(row) = row else {
            let first = self.initial(hass);
            return Registered {
                unit: first.map(str::to_owned).or_else(|| self.plain(hass)),
                options: first
                    .map(|unit| json!({"sensor.private": {"suggested_unit_of_measurement": unit}})),
            };
        };
        let unit = self
            .option(row)
            .map(str::to_owned)
            .or_else(|| self.plain(hass));
        let mut options = row.options.object();
        let users = options
            .get("sensor")
            .is_some_and(|sensor| sensor.get("unit_of_measurement").is_some());
        let kept = users || options.contains_key("sensor.private");
        let was = row.unit_of_measurement.as_deref();
        // A unit the row had stays, in its options, when another would
        // now be shown and the two convert.
        let known = |unit: Option<&str>| self.class?.convertible(unit?);
        match (known(was), known(unit.as_deref())) {
            (Some(was), Some(now)) if !kept && was != now => {
                let keep = json!({"suggested_unit_of_measurement": was});
                options.insert("sensor.private".into(), keep);
                let row = Entity {
                    options: ha_registry::RawJson::new(&Value::Object(options.clone())),
                    ..Default::default()
                };
                Registered {
                    unit: self.option(&row).map(str::to_owned).or(unit),
                    options: Some(Value::Object(options)),
                }
            }
            _ => Registered {
                unit,
                options: None,
            },
        }
    }

    /// `SensorEntity.state` of a number, shown in `unit`.
    pub fn state(&self, mut v: Temp, unit: Option<&str>) -> String {
        if let (Some(class), Some(native), Some(unit)) = (self.class, self.native, unit)
            && native != unit
            && let Some(converted) = class.convert(v.get(), native, unit)
        {
            v = Temp::Float(converted);
        }
        match v {
            Temp::Int(i) => i.to_string(),
            Temp::Float(f) => crate::num::py_format(f, 15),
        }
    }

    /// The display precision of a sensor shown in `unit`.
    pub fn precision(&self, suggested: Option<i64>, unit: Option<&str>) -> Option<i64> {
        match (self.class, self.suggested.or(self.native), unit) {
            (Some(class), Some(native), Some(unit)) => class.precision(suggested, native, unit),
            _ => suggested,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hass(us: bool) -> Hass {
        let hass = Hass::new();
        if us {
            let mut config = (*hass.config()).clone();
            config.unit_system_v2 = "us_customary".into();
            hass.set_config(config);
        }
        hass
    }

    #[test]
    fn units_match_ha() {
        let v: Value = serde_json::from_str(include_str!("units_vectors.json")).unwrap();
        let (metric, us) = (hass(false), hass(true));
        for (name, v) in v.as_object().unwrap() {
            let class = class(name).unwrap();
            for unit in v["units"].as_array().unwrap() {
                let unit = unit.as_str().unwrap();
                assert!(class.takes(Some(unit)), "{name} {unit}");
                let first = |hass: &Hass| class.system(hass, unit);
                assert_eq!(
                    json!(first(&metric)),
                    v["shown"]["metric"][unit],
                    "{name} {unit}"
                );
                assert_eq!(
                    json!(first(&us)),
                    v["shown"]["us_customary"][unit],
                    "{name} {unit}"
                );
            }
            assert!(!class.takes(Some("furlong")));
            for c in v["convert"].as_array().unwrap() {
                let (from, to) = (c[1].as_str().unwrap(), c[2].as_str().unwrap());
                let got = class.convert(c[0].as_f64().unwrap(), from, to).unwrap();
                let want = c[3].as_f64().unwrap();
                assert!((got - want).abs() <= want.abs() * 1e-14, "{name} {c} {got}");
            }
            for p in v["precision"].as_array().unwrap() {
                let (native, unit) = (p[1].as_str().unwrap(), p[2].as_str().unwrap());
                let got = class.precision(p[0].as_i64(), native, unit);
                assert_eq!(json!(got), p[3], "{name} {p}");
            }
        }
    }
}
