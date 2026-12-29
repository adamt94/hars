//! An accessory's database: accessories (a bridge has one for each thing
//! behind it), their services, and the services' characteristics.

use serde_json::{Map, Number, Value};
use std::collections::HashMap;
use std::fmt;

/// A characteristic's accessory and its own number.
pub(crate) type Id = (u64, u64);

/// The type of a service or characteristic.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Uuid(pub u128);

impl fmt::Debug for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 & (u128::MAX >> 32) == Self::hap(0).0 {
            true => write!(f, "{:X}", self.0 >> 96),
            false => write!(f, "{:032X}", self.0),
        }
    }
}

impl Uuid {
    /// One of Apple's, which are written short.
    pub const fn hap(short: u32) -> Self {
        Self((short as u128) << 96 | 0x0000_1000_8000_0026_BB76_5291)
    }

    /// `normalize_uuid`.
    pub fn parse(text: &str) -> Option<Self> {
        if text.len() <= 8 {
            return u32::from_str_radix(text, 16).ok().map(Self::hap);
        }
        let digits: String = text.chars().filter(|c| *c != '-').collect();
        (digits.len() <= 32).then_some(())?;
        u128::from_str_radix(&digits, 16).ok().map(Self)
    }
}

/// `CharacteristicFormats`, as far as they are told apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Bool,
    Int,
    Float,
    String,
    Other,
}

impl Format {
    fn parse(name: &str) -> Self {
        match name {
            "bool" => Self::Bool,
            "uint8" | "uint16" | "uint32" | "uint64" | "int" => Self::Int,
            "float" => Self::Float,
            "string" => Self::String,
            _ => Self::Other,
        }
    }

    fn default(self) -> Value {
        match self {
            Self::Bool => false.into(),
            Self::Int => 0.into(),
            Self::Float => 0.0.into(),
            Self::String => "".into(),
            Self::Other => Value::Null,
        }
    }
}

/// `HapStatusCode.UNABLE_TO_COMMUNICATE`.
const UNREACHABLE: i64 = -70402;

/// `to_status_code`: some accessories leave the sign out.
fn status(code: i64) -> i64 {
    match -code.saturating_abs() {
        code @ (0 | -70412..=-70401) => code,
        _ => -1,
    }
}

fn truth(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// The longest text there can be, in bytes: the specification's.
const LONGEST: usize = 256;

/// A value as it is kept, by each entity of it: a text no longer than one
/// can be, and none of data's structures, which no entity is about.
fn kept(value: &Value) -> Value {
    match value {
        Value::String(text) => {
            let mut ends = (0..=LONGEST.min(text.len())).rev();
            let end = ends.find(|i| text.is_char_boundary(*i));
            text[..end.unwrap_or(0)].into()
        }
        Value::Array(_) | Value::Object(_) => Value::Null,
        value => value.clone(),
    }
}

/// Python's `==`.
fn same(a: &Value, b: &Value) -> bool {
    let number = |v: &Value| match v {
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        v => v.as_f64(),
    };
    match (number(a), number(b)) {
        (Some(a), Some(b)) => a == b,
        _ => a == b,
    }
}

/// aiohomekit's table of what the known types are like, for accessories
/// that leave it out (`scripts/vectors/homekit.py`): the type, and its
/// format, smallest and largest value and step.
const KNOWN: &str = include_str!("characteristics.txt");

/// The table by type, for as long as a database is read.
struct Known(HashMap<Uuid, &'static str>);

impl Known {
    fn new() -> Self {
        let one = |line: &'static str| {
            let (kind, rest) = line.split_once('|')?;
            Some((Uuid::parse(kind)?, rest))
        };
        Self(KNOWN.lines().filter_map(one).collect())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Characteristic {
    pub iid: u64,
    pub kind: Uuid,
    pub format: Format,
    pub min: Option<Number>,
    pub max: Option<Number>,
    pub step: Option<Number>,
    pub valid: Box<[i64]>,
    pub value: Value,
    status: i64,
    pub readable: bool,
    /// Whether it tells of its changes.
    pub events: bool,
}

impl Characteristic {
    fn parse(data: &Value, known: &Known) -> Option<Self> {
        let kind = Uuid::parse(data.get("type")?.as_str()?)?;
        let perms = data.get("perms")?.as_array()?;
        let has = |perm: &str| perms.iter().any(|p| p == perm);
        let known = known.0.get(&kind).copied().unwrap_or_default();
        let known: Vec<&str> = known.split('|').collect();
        let known = |i: usize| known.get(i).copied().filter(|v| !v.is_empty());
        let number = |key: &str, i: usize| match data.get(key) {
            Some(Value::Number(n)) => Some(n.clone()),
            Some(_) => None,
            None => known(i).and_then(|v| v.parse().ok()),
        };
        let format = data.get("format").and_then(Value::as_str);
        let format = format.or(known(0)).map_or(Format::Other, Format::parse);
        let valid = data.get("valid-values").and_then(Value::as_array);
        let mut this = Self {
            iid: data.get("iid")?.as_u64()?,
            kind,
            format,
            min: number("minValue", 1),
            max: number("maxValue", 2),
            step: number("minStep", 3),
            valid: valid
                .into_iter()
                .flatten()
                .filter_map(Value::as_i64)
                .collect(),
            value: Value::Null,
            status: 0,
            readable: has("pr"),
            events: has("ev"),
        };
        match data.get("value") {
            Some(value) if !value.is_null() => _ = this.set(value),
            _ if this.readable => this.value = this.first(),
            _ => {}
        }
        Some(this)
    }

    /// The value of one that came without.
    fn first(&self) -> Value {
        if let Some(first) = self.valid.first() {
            return (*first).into();
        }
        let mut value = self.format.default();
        for (limit, over) in [(&self.min, false), (&self.max, true)] {
            let Some(limit) = limit else { continue };
            let Some(bound) = limit.as_f64().filter(|l| *l != 0.0) else {
                continue;
            };
            let past = value.as_f64().is_none_or(|v| match over {
                true => v == 0.0 || v > bound,
                false => v < bound || v == 0.0,
            });
            if past && matches!(self.format, Format::Int | Format::Float | Format::Other) {
                value = Value::Number(limit.clone());
            }
        }
        value
    }

    /// Whether it changed.
    fn set(&mut self, value: &Value) -> bool {
        let value = match self.format {
            // Some say 1 and 0.
            Format::Bool => truth(value).into(),
            _ => kept(value),
        };
        let changed = !same(&self.value, &value);
        self.value = value;
        changed
    }

    /// What a reply or an event says of it (`process_changes`): whether
    /// that is news.
    pub fn change(&mut self, said: &Map<String, Value>) -> bool {
        let changed = said.get("value").is_some_and(|v| self.set(v));
        let code = said.get("status").and_then(Value::as_i64);
        let was = std::mem::replace(&mut self.status, status(code.unwrap_or(0)));
        changed || was != self.status
    }

    /// Is as another of itself is.
    pub fn keep(&mut self, was: &Self) {
        if self.format == was.format && self.kind == was.kind {
            self.value = was.value.clone();
            self.status = was.status;
        }
    }

    pub fn available(&self) -> bool {
        self.status != UNREACHABLE
    }

    /// `check_convert_value`: a number or a boolean (1 and 0) within the
    /// limits, on a step, in the format it takes; anything else as it is.
    pub fn convert(&self, given: Value) -> Value {
        let Some(value) = given.as_f64() else {
            return given;
        };
        if self.format == Format::Bool {
            return i64::from(value != 0.0).into();
        }
        if !matches!(self.format, Format::Int | Format::Float) {
            return given;
        }
        let of = |n: &Option<Number>| n.as_ref().and_then(Number::as_f64);
        let mut value = value;
        if let Some(min) = of(&self.min) {
            value = value.max(min);
        }
        if let Some(max) = of(&self.max) {
            value = value.min(max);
        }
        if let Some(step) = of(&self.step).filter(|s| *s != 0.0) {
            let offset = of(&self.min).unwrap_or(0.0);
            let steps = six(six(value - offset) / step).round();
            value = six(offset + six(steps * step));
        }
        match self.format {
            Format::Int => (value.round_ties_even() as i64).into(),
            _ => value.into(),
        }
    }
}

/// To six digits, as aiohomekit's decimals are.
fn six(v: f64) -> f64 {
    format!("{v:.5e}").parse().unwrap_or(v)
}

#[derive(Debug, Clone)]
pub(crate) struct Service {
    pub iid: u64,
    pub kind: Uuid,
    pub linked: Vec<u64>,
    pub characteristics: Vec<Characteristic>,
}

impl Service {
    fn parse(data: &Value, known: &Known) -> Option<Self> {
        let linked = data.get("linked").and_then(Value::as_array);
        Some(Self {
            iid: data.get("iid")?.as_u64()?,
            kind: Uuid::parse(data.get("type")?.as_str()?)?,
            // Some have a 0 among them.
            linked: linked
                .into_iter()
                .flatten()
                .filter_map(Value::as_u64)
                .filter(|iid| *iid != 0)
                .collect(),
            characteristics: data
                .get("characteristics")?
                .as_array()?
                .iter()
                .map(|c| Characteristic::parse(c, known))
                .collect::<Option<_>>()?,
        })
    }

    /// Of several of a type, the last.
    pub fn get(&self, kind: Uuid) -> Option<&Characteristic> {
        self.characteristics.iter().rev().find(|c| c.kind == kind)
    }

    pub fn has(&self, kind: Uuid) -> bool {
        self.get(kind).is_some()
    }
}

/// The accessory-information service.
const INFORMATION: Uuid = Uuid::hap(0x3E);

#[derive(Debug, Clone)]
pub(crate) struct Accessory {
    pub aid: u64,
    pub services: Vec<Service>,
}

impl Accessory {
    fn parse(data: &Value, known: &Known) -> Option<Self> {
        let services = data.get("services")?.as_array()?.iter();
        Some(Self {
            aid: data.get("aid")?.as_u64()?,
            services: services
                .map(|s| Service::parse(s, known))
                .collect::<Option<_>>()?,
        })
    }

    /// A value of its information service, "" if it has none.
    pub fn info(&self, kind: Uuid) -> String {
        let service = self.services.iter().find(|s| s.kind == INFORMATION);
        let value = service.and_then(|s| s.get(kind)).map(|c| &c.value);
        match value {
            Some(Value::String(text)) => text.clone(),
            None | Some(Value::Null) => String::new(),
            Some(other) => other.to_string(),
        }
    }
}

/// The most accessories, services and characteristics in a database: many
/// times what the specification's 150 accessories have.
const MOST_ACCESSORIES: usize = 1_000;
const MOST_SERVICES: usize = 10_000;
const MOST_CHARACTERISTICS: usize = 40_000;

/// `GET /accessories`' reply. One that is cut short is none: rows go by
/// what is not in it. Every accessory says what it is.
pub(crate) fn parse(body: &[u8]) -> Option<Vec<Accessory>> {
    let data: Value = serde_json::from_slice(body).ok()?;
    let all = data.get("accessories")?.as_array()?;
    let known = Known::new();
    let all = all.iter().map(|a| Accessory::parse(a, &known));
    let all: Vec<Accessory> = all.collect::<Option<_>>()?;
    let services = || all.iter().flat_map(|a| &a.services);
    let whole = !all.is_empty()
        && all
            .iter()
            .all(|a| a.services.iter().any(|s| s.kind == INFORMATION));
    let fits = all.len() <= MOST_ACCESSORIES
        && services().count() <= MOST_SERVICES
        && services().map(|s| s.characteristics.len()).sum::<usize>() <= MOST_CHARACTERISTICS;
    (whole && fits).then_some(all)
}

/// `format_characteristic_list`: what a reply or an event says, by
/// characteristic. A reply with a status for all of it says that of every
/// one that was `asked` for. Of one that is said twice, the last counts.
pub(crate) fn changes(data: Value, asked: &[Id]) -> Vec<(Id, Map<String, Value>)> {
    let mut out: Vec<(Id, Map<String, Value>)> = Vec::new();
    let mut at: HashMap<Id, usize> = HashMap::new();
    let status = data.get("status").and_then(Value::as_i64);
    if let Some(status) = status.filter(|s| *s != 0) {
        let said = Map::from_iter([("status".to_owned(), status.into())]);
        out.extend(asked.iter().map(|id| (*id, said.clone())));
        at.extend(asked.iter().enumerate().map(|(i, id)| (*id, i)));
    }
    let Value::Object(mut data) = data else {
        return out;
    };
    let Some(Value::Array(all)) = data.remove("characteristics") else {
        return out;
    };
    for said in all {
        let Value::Object(said) = said else { continue };
        let number = |key: &str| said.get(key).and_then(Value::as_u64);
        let (Some(aid), Some(iid)) = (number("aid"), number("iid")) else {
            continue;
        };
        let id = (aid, iid);
        match *at.entry(id).or_insert(out.len()) {
            i if i < out.len() => out[i].1 = said,
            _ => out.push((id, said)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// What aiohomekit makes of made-up characteristics.
    #[test]
    fn characteristics_match_aiohomekit() {
        let v: Value = serde_json::from_str(include_str!("vectors/model.json")).unwrap();
        for case in v["characteristics"].as_array().unwrap() {
            let c = Characteristic::parse(&case["data"], &Known::new()).unwrap();
            assert_eq!(c.value, case["value"], "{case}");
            for set in case["convert"].as_array().unwrap() {
                assert_eq!(c.convert(set[0].clone()), set[1], "{case} {set}");
            }
        }
        for case in v["uuids"].as_array().unwrap() {
            let digits = case[1].as_str().unwrap().replace('-', "");
            let whole = u128::from_str_radix(&digits, 16).unwrap();
            let got = Uuid::parse(case[0].as_str().unwrap());
            assert_eq!(got, Some(Uuid(whole)), "{case}");
        }
        for case in v["changes"].as_array().unwrap() {
            let asked: Vec<Id> = serde_json::from_value(case["asked"].clone()).unwrap();
            let mut got: Vec<Value> = changes(case["reply"].clone(), &asked)
                .into_iter()
                .map(|((aid, iid), said)| {
                    json!([
                        aid,
                        iid,
                        said.get("value"),
                        said.get("status")
                            .and_then(Value::as_i64)
                            .filter(|s| *s != 0)
                    ])
                })
                .collect();
            got.sort_by_key(|g| (g[0].as_u64(), g[1].as_u64()));
            assert_eq!(json!(got), case["said"], "{case}");
        }
    }

    #[test]
    fn a_value_is_kept_no_longer_than_one_can_be() {
        let data = json!({"iid": 1, "type": "23", "perms": ["pr"], "format": "string"});
        let mut c = Characteristic::parse(&data, &Known::new()).unwrap();
        let mut set = |value: Value| {
            c.change(&Map::from_iter([("value".to_owned(), value)]));
            c.value.clone()
        };
        assert_eq!(set(json!("x".repeat(256))), json!("x".repeat(256)));
        let long = format!("{}é{}", "x".repeat(255), "y".repeat(1 << 20));
        assert_eq!(set(json!(long)), json!("x".repeat(255)));
        assert_eq!(set(json!([1, 2])), Value::Null);
    }

    #[test]
    fn what_is_said_twice_counts_once() {
        let one = |iid: u64, value: u64| json!({"aid": 1, "iid": iid, "value": value});
        let said = json!({"characteristics": [one(9, 1), one(10, 2), one(9, 3)]});
        let got: Vec<_> = changes(said, &[])
            .into_iter()
            .map(|((_, iid), said)| (iid, said["value"].as_u64().unwrap()))
            .collect();
        assert_eq!(got, [(9, 3), (10, 2)]);
    }

    #[test]
    fn a_database_that_is_not_one_is_refused() {
        assert!(parse(b"{}").is_none());
        assert!(parse(b"{\"accessories\": [{\"aid\": 1}]}").is_none());
        assert!(parse(b"{\"accessories\": []}").is_none());
        let of = |services: Value| {
            let all = json!({"accessories": [{"aid": 1, "services": services}]});
            parse(all.to_string().as_bytes())
        };
        let service = |kind: &str| json!({"iid": 1, "type": kind, "characteristics": []});
        assert!(of(json!([])).is_none());
        assert!(of(json!([service("43")])).is_none());
        assert!(of(json!([service("3E")])).is_some());
        assert!(of(json!(vec![service("3E"); MOST_SERVICES + 1])).is_none());
        let many = |n: usize| {
            let one = |aid: usize| json!({"aid": aid, "services": [service("3E")]});
            let all: Vec<Value> = (1..=n).map(one).collect();
            parse(json!({"accessories": all}).to_string().as_bytes())
        };
        assert!(many(MOST_ACCESSORIES).is_some());
        assert!(many(MOST_ACCESSORIES + 1).is_none());
    }
}
