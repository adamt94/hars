//! Entities that only show or set a value: sensors, binary sensors,
//! numbers and events (`sensor.py`, `binary_sensor.py`, `number.py`,
//! `event.py`, and what `tuya_device_handlers` reads for them).

use super::model::{Boolean, Dev, Enum, Integer, Kind, Status, truth, whole};
use super::table::{self, Row};
use crate::climate::Temp;
use crate::sensor::units::{self, Units, unambiguous};
use base64::Engine;
use ha_core::{Attributes, Hass};
use ha_registry::Entity;
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use smol_str::SmolStr;

fn base64(v: &Value) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(v.as_str()?)
        .ok()
}

/// `get_device_temp_unit_convert`: the unit the device is set to.
pub(super) fn temp_unit_convert(s: &Status) -> Option<&'static str> {
    match s.get("temp_unit_convert")?.as_str()? {
        "c" => Some("°C"),
        "f" => Some("°F"),
        _ => None,
    }
}

/// `_validate_device_class_unit`: the class and native unit of an entity,
/// from its description's and the unit Tuya gives. A class that doesn't
/// take Tuya's unit is dropped, unless the description has its own unit.
fn class_and_unit(
    row: &Row,
    given: Option<&str>,
    status: &Status,
) -> (Option<&'static str>, Option<SmolStr>) {
    let Some(class) = row.device_class() else {
        return (None, given.map(|u| unambiguous(u).into()));
    };
    if units::class(class).is_some_and(|c| c.takes(given)) {
        return (Some(class), given.map(SmolStr::new));
    }
    if class == "temperature"
        && given.is_none_or(str::is_empty)
        && let Some(unit) = temp_unit_convert(status)
    {
        return (Some(class), Some(SmolStr::new_static(unit)));
    }
    if let Some(unit) = given.and_then(|u| table::unit(class, u)) {
        return (Some(class), Some(SmolStr::new_static(unit)));
    }
    if let Some(unit) = row.get('u') {
        return (Some(class), Some(SmolStr::new_static(unit)));
    }
    (None, given.map(|u| unambiguous(u).into()))
}

/// `WindDirectionEnumWrapper`: sixteen points from the north.
const WIND: [&str; 16] = [
    "north",
    "north_north_east",
    "north_east",
    "east_north_east",
    "east",
    "east_south_east",
    "south_east",
    "south_south_east",
    "south",
    "south_south_west",
    "south_west",
    "west_south_west",
    "west",
    "west_north_west",
    "north_west",
    "north_north_west",
];

/// What a sensor of one phase of a meter shows.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Current,
    Power,
    Voltage,
}

impl Phase {
    /// `ElectricityData.from_bytes`: mA, W and V.
    fn of(self, raw: &[u8]) -> Option<Temp> {
        let signed = raw.len() == 18 && raw.starts_with(&[2, 15]);
        let data = match signed || (raw.len() == 17 && raw.starts_with(&[1, 15])) {
            true => &raw[2..],
            false => raw,
        };
        let part = |at: usize, n: usize| {
            let bytes = data.get(at..at + n)?;
            Some(bytes.iter().fold(0i64, |all, b| all << 8 | i64::from(*b)))
        };
        // Eight bytes at least.
        part(0, 8)?;
        let sign = |bit: u8| match signed && raw[17] & bit != 0 {
            true => -1,
            false => 1,
        };
        Some(match self {
            Phase::Voltage => Temp::Float(part(0, 2)? as f64 / 10.0),
            Phase::Current => Temp::Int(sign(1) * part(2, 3)?),
            Phase::Power => Temp::Int(sign(2) * part(5, 3)?),
        })
    }

    /// Its name in the JSON some devices send, in A, kW and V.
    fn key(self) -> &'static str {
        match self {
            Phase::Current => "electricCurrent",
            Phase::Power => "power",
            Phase::Voltage => "voltage",
        }
    }
}

/// `DeltaIntegerWrapper`: what the pushes since set-up add up to.
#[derive(Debug, Default)]
struct Total {
    sum: f64,
    /// The last report's timestamp.
    at: Option<i64>,
}

#[derive(Debug)]
enum Read {
    Integer(Integer),
    Total(Integer, Mutex<Total>),
    Enum(Enum),
    Wind(Enum),
    Raw(&'static str, Phase),
    Json(&'static str, Phase),
}

enum Shown<'a> {
    Number(Temp),
    Text(&'a str),
}

#[derive(Debug)]
pub(super) struct Sensor {
    read: Read,
    pub class: Option<&'static str>,
    native: Option<SmolStr>,
    suggested: Option<&'static str>,
    state_class: Option<&'static str>,
    precision: Option<i64>,
    /// The unit its state is in ([`Sensor::settle`]).
    pub unit: Option<String>,
}

impl Sensor {
    pub fn new(dev: &Dev, row: &Row) -> Option<Self> {
        let codes = row.dpcodes();
        // The unit Tuya or the kind of value gives, and the one it is
        // better shown in.
        let (read, given, better): (Read, Option<SmolStr>, _) = match row.get('w') {
            Some("wind") => (Read::Wind(dev.enumeration(&codes, false)?), None, None),
            Some(phase) => {
                let phase = match phase {
                    "current" => Phase::Current,
                    "power" => Phase::Power,
                    _ => Phase::Voltage,
                };
                if let Some((code, _)) = dev.plain(&codes, false, Kind::Raw) {
                    let (unit, better) = match phase {
                        Phase::Current => ("mA", Some("A")),
                        Phase::Power => ("W", Some("kW")),
                        Phase::Voltage => ("V", None),
                    };
                    (Read::Raw(code, phase), Some(unit.into()), better)
                } else {
                    let (code, _) = dev.plain(&codes, false, Kind::Json)?;
                    let unit = match phase {
                        Phase::Current => "A",
                        Phase::Power => "kW",
                        Phase::Voltage => "V",
                    };
                    (Read::Json(code, phase), Some(unit.into()), None)
                }
            }
            None => match dev.integer(&codes, false) {
                Some(int) if int.sum => {
                    let unit = int.unit.clone();
                    (Read::Total(int, Mutex::default()), unit, None)
                }
                Some(int) => {
                    let unit = int.unit.clone();
                    (Read::Integer(int), unit, None)
                }
                None => (Read::Enum(dev.enumeration(&codes, false)?), None, None),
            },
        };
        let (mut class, native) = class_and_unit(row, given.as_deref(), &dev.status);
        let mut suggested = row.get('g').or(better);
        if class.is_none() {
            suggested = None;
        }
        if row.device_class().is_none() && matches!(read, Read::Enum(_)) {
            class = Some("enum");
        }
        let state_class = match row.get('s') {
            Some("m") => Some("measurement"),
            Some("t") => Some("total"),
            Some(_) => Some("total_increasing"),
            // What Tuya sums only grows.
            None => matches!(read, Read::Total(..)).then_some("total_increasing"),
        };
        Some(Self {
            read,
            class,
            native,
            suggested,
            state_class,
            precision: row.get('p').and_then(|p| p.parse().ok()),
            unit: None,
        })
    }

    pub fn units(&self) -> Units<'_> {
        Units {
            class: self.class.and_then(units::class),
            native: self.native.as_deref(),
            suggested: self.suggested,
        }
    }

    /// Takes the unit to show from the entity's row.
    pub fn settle(&mut self, hass: &Hass, row: Option<&Entity>) {
        self.unit = self.units().shown(hass, row);
    }

    /// `suggested_display_precision`, for the row's options.
    pub fn precision(&self) -> Option<i64> {
        self.units().precision(self.precision, self.unit.as_deref())
    }

    pub fn code(&self) -> &'static str {
        match &self.read {
            Read::Integer(int) | Read::Total(int, _) => int.code,
            Read::Enum(e) | Read::Wind(e) => e.code,
            Read::Raw(code, _) | Read::Json(code, _) => code,
        }
    }

    pub fn capabilities(&self, a: &mut Attributes) {
        // `capability_attributes`: one or the other.
        if let Some(class) = self.state_class {
            a.insert("state_class".into(), json!(class));
        } else if let (Some("enum"), Read::Enum(e)) = (self.class, &self.read) {
            a.insert("options".into(), json!(e.range));
        }
    }

    /// `skip_update` for a push that has the sensor's code, reported at
    /// `at`: a total only moves with a report it has not counted.
    pub fn counts(&self, s: &Status, at: Option<i64>) -> bool {
        let Read::Total(int, total) = &self.read else {
            return true;
        };
        let mut total = total.lock();
        match (at, int.read(s)) {
            (Some(_), Some(delta)) if at != total.at => {
                total.sum += delta;
                total.at = at;
                true
            }
            _ => false,
        }
    }

    fn value<'a>(&self, s: &'a Status) -> Option<Shown<'a>> {
        Some(Shown::Number(match &self.read {
            Read::Integer(int) => Temp::Float(int.read(s)?),
            Read::Total(_, total) => match *total.lock() {
                // Nothing added yet: Python's int 0.
                Total { at: None, .. } => Temp::Int(0),
                Total { sum, .. } => Temp::Float(sum),
            },
            Read::Enum(e) => return e.read(s).map(Shown::Text),
            Read::Wind(e) => {
                let from = e.read(s)?;
                Temp::Float(WIND.iter().position(|w| *w == from)? as f64 * 22.5)
            }
            Read::Raw(code, phase) => phase.of(&base64(s.get(code)?)?)?,
            Read::Json(code, phase) => {
                let v: Value = serde_json::from_str(s.get(code)?.as_str()?).ok()?;
                let v = v.get(phase.key())?;
                v.as_i64()
                    .map(Temp::Int)
                    .or_else(|| v.as_f64().map(Temp::Float))?
            }
        }))
    }

    /// The sensor component's `state`: a number where one is expected, in
    /// the unit shown.
    pub fn state(&self, s: &Status) -> Option<String> {
        let mut v = match self.value(s)? {
            Shown::Text(text) if self.class == Some("enum") => return Some(text.to_owned()),
            Shown::Text(text) if self.class.is_none() && self.state_class.is_none() => {
                return Some(text.to_owned());
            }
            // HA refuses to write a state that isn't one.
            Shown::Text(text) => match crate::num::py_int_str(text) {
                Some(int) => Temp::Int(int as i64),
                None => Temp::Float(crate::num::py_float_str(text).filter(|f| f.is_finite())?),
            },
            Shown::Number(v) => v,
        };
        if let (Some(native), Some(unit)) = (&self.native, &self.unit)
            && *native != unit.as_str()
            && let Some(class) = self.units().class
            && let Some(converted) = class.convert(v.get(), native, unit)
        {
            v = Temp::Float(converted);
        }
        Some(match v {
            Temp::Int(i) => i.to_string(),
            Temp::Float(f) => crate::num::py_format(f, 15),
        })
    }
}

/// `binary_sensor.get_default_definition`.
#[derive(Debug)]
pub(super) enum Binary {
    Boolean(Boolean),
    /// A bit of a bitmap.
    Bit(&'static str, u32),
    /// Whether the value is one of these.
    In(&'static str, &'static str),
}

impl Binary {
    pub fn new(dev: &Dev, row: &Row) -> Option<Self> {
        let codes = row.dpcodes();
        if let Some(label) = row.get('b') {
            return dev
                .bit(&codes, label)
                .map(|(code, bit)| Binary::Bit(code, bit as u32));
        }
        if let Some(boolean) = dev.boolean(&codes, false) {
            return Some(Binary::Boolean(boolean));
        }
        let code = *codes.first()?;
        dev.status.get(code)?;
        Some(Binary::In(code, row.get('o').unwrap_or_default()))
    }

    pub fn code(&self) -> &'static str {
        match self {
            Binary::Boolean(b) => b.code,
            Binary::Bit(code, _) | Binary::In(code, _) => code,
        }
    }

    pub fn read(&self, s: &Status) -> Option<bool> {
        match self {
            Binary::Boolean(b) => b.read(s),
            Binary::Bit(code, bit) => Some(whole(s.get(code)?)?.checked_shr(*bit)? & 1 == 1),
            // Without values, it is `True` that means on.
            Binary::In(code, "") => {
                let v = s.get(code).filter(|v| !v.is_null())?;
                Some(truth(v) == Some(true))
            }
            Binary::In(code, on) => {
                let v = s.get(code).filter(|v| !v.is_null())?;
                Some(v.as_str().is_some_and(|v| on.split(',').any(|on| on == v)))
            }
        }
    }
}

/// `TuyaNumberEntity` and what the number component makes of its unit.
#[derive(Debug)]
pub(super) struct Number {
    int: Integer,
    pub class: Option<&'static str>,
    native: Option<SmolStr>,
    /// The unit its state is in ([`Number::settle`]).
    pub unit: Option<String>,
}

impl Number {
    pub fn new(dev: &Dev, row: &Row) -> Option<Self> {
        let int = dev.integer(&[row.key], true)?;
        let (class, native) = class_and_unit(row, int.unit.as_deref(), &dev.status);
        Some(Self {
            int,
            class,
            native,
            unit: None,
        })
    }

    pub fn code(&self) -> &'static str {
        self.int.code
    }

    /// `unit_of_measurement`: the user's, a temperature's the unit
    /// system's, else its own.
    pub fn settle(&mut self, hass: &Hass, row: Option<&Entity>) {
        let class = self.class.and_then(units::class);
        let native = self.native.as_deref();
        let users = || {
            let options = row?.options.object();
            let unit = options
                .get("number")?
                .get("unit_of_measurement")?
                .as_str()?;
            class?.convert(0.0, native?, unit)?;
            Some(unit.to_owned())
        };
        self.unit = users().or_else(|| match (self.class, native) {
            (Some("temperature"), Some("°C" | "°F")) => {
                Some(crate::sensor::system_unit(hass).to_owned())
            }
            _ => native.map(str::to_owned),
        });
    }

    /// The class to convert with, if the unit shown is another.
    fn converts(&self) -> Option<(units::Class, &str, &str)> {
        let (native, unit) = (self.native.as_deref()?, self.unit.as_deref()?);
        (native != unit).then_some((units::class(self.class?)?, native, unit))
    }

    /// `_convert_to_state_value`: rounded by `method` to as many decimals
    /// as the native value has.
    fn shown(&self, v: f64, method: fn(f64) -> f64) -> f64 {
        let converted = self
            .converts()
            .and_then(|(class, native, unit)| class.convert(v, native, unit));
        let Some(converted) = converted else {
            return v;
        };
        let text = crate::sun::py_float(v);
        let digits = text.split_once('.').map_or(0, |(_, d)| d.len());
        let factor = 10f64.powi(digits as i32);
        method(converted * factor) / factor
    }

    pub fn bounds(&self) -> (f64, f64) {
        (
            self.shown(self.int.min(), f64::floor),
            self.shown(self.int.max(), f64::ceil),
        )
    }

    pub fn step(&self) -> f64 {
        self.int.step()
    }

    pub fn capabilities(&self, a: &mut Attributes) {
        let (min, max) = self.bounds();
        a.insert("min".into(), json!(min));
        a.insert("max".into(), json!(max));
        a.insert("step".into(), json!(self.step()));
        a.insert("mode".into(), json!("auto"));
    }

    pub fn state(&self, s: &Status) -> Option<String> {
        let v = self.shown(self.int.read(s)?, f64::round_ties_even);
        Some(crate::num::py_format(v, 15))
    }

    /// `async_set_value`: in the native unit, within its range.
    pub fn set(&self, v: f64) -> Result<Vec<Value>, String> {
        let native = self
            .converts()
            .and_then(|(class, native, unit)| class.convert(v, unit, native))
            .unwrap_or(v);
        let native = native.max(self.int.min()).min(self.int.max());
        Ok(vec![self.int.command(native, "float")?])
    }
}

/// `event.py`'s definitions: a value as the event's type, or a message.
#[derive(Debug)]
pub(super) struct Event {
    code: &'static str,
    /// The types a value names; none for a message.
    named: Option<Enum>,
    pub types: Vec<String>,
}

impl Event {
    pub fn new(dev: &Dev, row: &Row) -> Option<Self> {
        let codes = [row.key];
        let kind = match row.get('w') {
            Some("raw") => Kind::Raw,
            Some("string") => Kind::String,
            _ => {
                let named = dev.enumeration(&codes, false)?;
                return Some(Self {
                    code: named.code,
                    types: named.range.iter().map(SmolStr::to_string).collect(),
                    named: Some(named),
                });
            }
        };
        Some(Self {
            code: dev.plain(&codes, false, kind)?.0,
            named: None,
            types: vec!["triggered".into()],
        })
    }

    pub fn code(&self) -> &'static str {
        self.code
    }

    /// The event a push that has the code reports.
    pub fn read(&self, s: &Status) -> Option<(String, Option<Attributes>)> {
        if let Some(named) = &self.named {
            return Some((named.read(s)?.to_owned(), None));
        }
        let message = String::from_utf8(base64(s.get(self.code)?)?).ok()?;
        let mut a = Map::new();
        a.insert("message".into(), json!(message));
        Some(("triggered".into(), Some(a)))
    }
}
