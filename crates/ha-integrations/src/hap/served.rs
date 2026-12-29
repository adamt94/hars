//! The accessories a bridge serves: services with characteristics, whose
//! values are kept to what their formats allow (`Characteristic`, `Service`
//! and `Accessory` of HAP-python 5.0.0, Apache-2.0).

use ha_core::py::{eq_json, str_json};
use serde_json::{Map, Value, json};
use std::sync::OnceLock;

/// A number as Python has it: `100` and `100.0` are written differently.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Num {
    I(i64),
    F(f64),
}

impl Num {
    fn parse(text: &str) -> Option<Self> {
        let whole = text.parse().map(Self::I);
        whole.or_else(|_| text.parse().map(Self::F)).ok()
    }

    /// `None` for what isn't an `int` or a `float`.
    pub fn of(value: &Value) -> Option<Self> {
        match value {
            Value::Bool(b) => Some(Self::I(i64::from(*b))),
            Value::Number(n) => match n.as_i64() {
                Some(whole) => Some(Self::I(whole)),
                None => n.as_f64().map(Self::F),
            },
            _ => None,
        }
    }

    pub fn float(self) -> f64 {
        match self {
            Self::I(i) => i as f64,
            Self::F(f) => f,
        }
    }

    pub fn json(self) -> Value {
        match self {
            Self::I(i) => i.into(),
            Self::F(f) => f.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Format {
    Bool,
    Text,
    /// Of whole numbers.
    Whole,
    Float,
}

/// What is known of a type of characteristic.
#[derive(Debug)]
struct Kind {
    name: &'static str,
    id: &'static str,
    format: &'static str,
    /// Of `r`ead, `w`rite, `e`vents and `a`nswered writes, those allowed.
    permissions: &'static str,
    min: Option<Num>,
    max: Option<Num>,
    step: Option<Num>,
    unit: &'static str,
    valid: Vec<i64>,
}

struct Table {
    kinds: Vec<Kind>,
    /// The name, type and required characteristics of each service.
    services: Vec<(&'static str, &'static str, &'static str)>,
}

/// `served.txt`, from HAP-python's tables.
fn table() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = Table {
            kinds: Vec::new(),
            services: Vec::new(),
        };
        for line in include_str!("served.txt").lines() {
            let mut parts = line.split('|');
            let mut part = || parts.next().unwrap_or_default();
            let (name, id, third) = (part(), part(), part());
            let permissions = part();
            if permissions.is_empty() {
                if !name.is_empty() {
                    table.services.push((name, id, third));
                }
                continue;
            }
            table.kinds.push(Kind {
                name,
                id,
                format: third,
                permissions,
                min: Num::parse(part()),
                max: Num::parse(part()),
                step: Num::parse(part()),
                unit: part(),
                valid: part().split(',').filter_map(|v| v.parse().ok()).collect(),
            });
        }
        table
    })
}

impl Kind {
    fn format(&self) -> Format {
        match self.format {
            "bool" => Format::Bool,
            "string" | "tlv8" | "data" => Format::Text,
            "float" => Format::Float,
            _ => Format::Whole,
        }
    }

    /// `ProgrammableSwitchEvent`: it is said, never kept.
    fn momentary(&self) -> bool {
        self.id == "73"
    }
}

/// What an accessory limits a characteristic to, unlike the others of its
/// type.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Limits {
    pub min: Option<Num>,
    pub max: Option<Num>,
    pub step: Option<Num>,
}

#[derive(Debug)]
pub(crate) struct Characteristic {
    kind: &'static Kind,
    pub iid: u64,
    value: Value,
    limits: Option<Box<Limits>>,
    valid: Option<Box<[i64]>>,
    /// A controller may write what isn't valid.
    lenient: bool,
    /// What it is called instead of its type's name.
    title: &'static str,
}

impl Characteristic {
    fn new(kind: &'static Kind, iid: u64) -> Self {
        let mut this = Self {
            kind,
            iid,
            value: Value::Null,
            limits: None,
            valid: None,
            lenient: false,
            title: "",
        };
        this.value = this.default();
        this
    }

    fn valid_values(&self) -> &[i64] {
        self.valid.as_deref().unwrap_or(&self.kind.valid)
    }

    fn limits(&self) -> Limits {
        let own = self.limits.as_deref().copied().unwrap_or_default();
        Limits {
            min: own.min.or(self.kind.min),
            max: own.max.or(self.kind.max),
            step: own.step.or(self.kind.step),
        }
    }

    fn default(&self) -> Value {
        if self.kind.momentary() {
            return Value::Null;
        }
        if let Some(least) = self.valid_values().iter().min() {
            return (*least).into();
        }
        let zero = match self.kind.format() {
            Format::Bool => false.into(),
            Format::Text => "".into(),
            Format::Whole => 0.into(),
            Format::Float => 0.0.into(),
        };
        self.to_valid(&zero).unwrap_or(zero)
    }

    /// `to_valid_value`. `None` for what isn't a number and should be.
    fn to_valid(&self, value: &Value) -> Option<Value> {
        let format = self.kind.format();
        Some(match format {
            Format::Text => str_json(value).chars().take(64).collect::<String>().into(),
            Format::Bool => match value {
                Value::Null => false,
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_f64() != Some(0.0),
                Value::String(s) => !s.is_empty(),
                Value::Array(a) => !a.is_empty(),
                Value::Object(o) => !o.is_empty(),
            }
            .into(),
            Format::Whole | Format::Float => {
                let mut value = Num::of(value).filter(|n| n.float().is_finite())?;
                let limits = self.limits();
                let step = limits.step.filter(|s| s.float() != 0.0);
                if let Some(step) = step.filter(|_| value.float() != 0.0) {
                    let steps = (value.float() / step.float()).round_ties_even();
                    value = match step {
                        Num::I(step) => Num::I((step as f64 * steps) as i64),
                        Num::F(step) => Num::F(crate::num::round(step * steps, 14)),
                    };
                }
                // `min(most, value)` and `max(least, value)`: of equals, the
                // first.
                if let Some(most) = limits.max.filter(|m| m.float() <= value.float()) {
                    value = most;
                }
                if let Some(least) = limits.min.filter(|m| m.float() >= value.float()) {
                    value = least;
                }
                match (format, value) {
                    (Format::Whole, Num::F(f)) => Num::I(f as i64),
                    (_, value) => value,
                }
                .json()
            }
        })
    }

    /// `valid_value_or_raise`.
    fn is_valid(&self, value: &Value) -> bool {
        let valid = self.valid_values();
        self.kind.momentary()
            || valid.is_empty()
            || valid.iter().any(|v| eq_json(&(*v).into(), value))
    }

    pub fn value(&self) -> &Value {
        &self.value
    }

    pub fn number(&self) -> f64 {
        Num::of(&self.value).map_or(0.0, Num::float)
    }

    pub fn allows(&self, permission: char) -> bool {
        self.kind.permissions.contains(permission)
    }

    pub fn is(&self, name: &str) -> bool {
        self.kind.name == name
    }

    pub fn name(&self) -> &'static str {
        self.kind.name
    }

    /// Whether its events don't wait to be sent together.
    fn urgent(&self) -> bool {
        self.kind.momentary() || self.kind.id == "126"
    }

    fn to_json(&self, with_value: bool) -> Value {
        let permissions = self.kind.permissions.chars().map(|p| match p {
            'r' => "pr",
            'w' => "pw",
            'e' => "ev",
            _ => "wr",
        });
        let mut out = json!({
            "iid": self.iid,
            "type": self.kind.id,
            "perms": permissions.collect::<Value>(),
            "format": self.kind.format,
        });
        if !self.title.is_empty() {
            out["description"] = self.title.into();
        }
        if matches!(self.kind.format(), Format::Whole | Format::Float) {
            let Limits { min, max, step } = self.limits();
            for (key, limit) in [("minValue", min), ("maxValue", max), ("minStep", step)] {
                if let Some(limit) = limit {
                    out[key] = limit.json();
                }
            }
            if !self.kind.unit.is_empty() {
                out["unit"] = self.kind.unit.into();
            }
            if !self.valid_values().is_empty() {
                let mut valid = self.valid_values().to_vec();
                valid.sort_unstable();
                out["valid-values"] = valid.into();
            }
        }
        if with_value && self.allows('r') {
            out["value"] = self.value.clone();
        }
        out
    }
}

#[derive(Debug)]
pub(crate) struct Service {
    name: &'static str,
    id: &'static str,
    pub iid: u64,
    pub characteristics: Vec<Characteristic>,
    pub primary: Option<bool>,
    /// The numbers of the services that belong to it.
    linked: Vec<u64>,
}

impl Service {
    fn to_json(&self, with_value: bool) -> Value {
        let all = self.characteristics.iter();
        let mut out = json!({
            "iid": self.iid,
            "type": self.id,
            "characteristics": all.map(|c| c.to_json(with_value)).collect::<Value>(),
        });
        if let Some(primary) = self.primary {
            out["primary"] = primary.into();
        }
        if !self.linked.is_empty() {
            out["linked"] = self.linked.clone().into();
        }
        out
    }
}

/// Where a characteristic is in its accessory: the service, and its place
/// in that.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct At(pub u16, pub u8);

/// A value that changed, for whoever asked to be told.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct News {
    pub id: (u64, u64),
    pub value: Value,
    pub urgent: bool,
}

/// Gives the numbers of the services and characteristics of accessories, as
/// they were given before (`HomeIIDManager`).
pub(crate) trait Numbers {
    /// For a service of this type and name of its own, or one of its
    /// characteristics.
    fn iid(&mut self, aid: u64, service: &str, unique: &str, characteristic: &str) -> u64;
}

#[derive(Debug)]
pub(crate) struct Accessory {
    pub aid: u64,
    pub name: String,
    pub category: u8,
    pub services: Vec<Service>,
    /// What changed since this was last taken.
    pub news: Vec<News>,
}

/// The protocol's own version, on a bridge or an accessory of its own.
const PROTOCOL: (&str, &str) = ("HAPProtocolInformation", "A2");

impl Accessory {
    pub fn new(aid: u64, name: String, category: u8) -> Self {
        Self {
            aid,
            name,
            category,
            services: Vec::new(),
            news: Vec::new(),
        }
    }

    /// The services every accessory has. `about` is its maker, model,
    /// serial number, and firmware and hardware version.
    pub fn introduce(&mut self, numbers: &mut dyn Numbers, about: [&str; 5]) {
        let [manufacturer, model, serial, firmware, hardware] = about;
        let more: &[&str] = match hardware {
            "" => &[],
            _ => &["HardwareRevision"],
        };
        // The hardware version is numbered after the protocol's service.
        let info = self.add(numbers, "AccessoryInformation", "", &[]);
        for (name, value) in [
            ("Name", self.name.clone()),
            ("SerialNumber", serial.to_owned()),
            ("Manufacturer", manufacturer.to_owned()),
            ("Model", model.to_owned()),
            ("FirmwareRevision", firmware.to_owned()),
        ] {
            self.init(self.find(info, name), value);
        }
        if self.aid == 1 {
            let version = self.add(numbers, PROTOCOL.0, "", &["Version"]);
            self.init(self.find(version, "Version"), "01.01.00");
        }
        for name in more {
            let at = self.extend(numbers, info, "", name);
            self.init(at, hardware);
        }
        self.news.clear();
    }

    /// `add_preload_service`: with its required characteristics and `more`.
    /// `unique` sets it apart from others of its type.
    pub fn add(
        &mut self,
        numbers: &mut dyn Numbers,
        name: &str,
        unique: &str,
        more: &[&str],
    ) -> u16 {
        let known = table().services.iter().find(|s| s.0 == name);
        let (name, id, required) = *known.unwrap_or(&(PROTOCOL.0, PROTOCOL.1, ""));
        let service = self.services.len() as u16;
        self.services.push(Service {
            name,
            id,
            iid: numbers.iid(self.aid, id, unique, ""),
            characteristics: Vec::new(),
            primary: None,
            linked: Vec::new(),
        });
        let required = required.split(',').filter(|name| !name.is_empty());
        for name in required.chain(more.iter().copied()) {
            let there = &self.services[usize::from(service)].characteristics;
            if !there.iter().any(|c| c.is(name)) {
                self.extend(numbers, service, unique, name);
            }
        }
        service
    }

    fn extend(&mut self, numbers: &mut dyn Numbers, service: u16, unique: &str, name: &str) -> At {
        let aid = self.aid;
        let of = &mut self.services[usize::from(service)];
        let at = At(service, of.characteristics.len() as u8);
        match table().kinds.iter().find(|k| k.name == name) {
            Some(kind) => {
                let iid = numbers.iid(aid, of.id, unique, kind.id);
                of.characteristics.push(Characteristic::new(kind, iid));
            }
            None => debug_assert!(false, "{name} is not in served.txt"),
        }
        at
    }

    /// `add_linked_service`.
    pub fn link(&mut self, service: u16, to: u16) {
        let iid = self.services[usize::from(to)].iid;
        self.services[usize::from(service)].linked.push(iid);
    }

    /// `set_primary_service`: of the services there are so far.
    pub fn lead(&mut self, service: u16) {
        let id = self.services[usize::from(service)].id;
        for service in &mut self.services {
            service.primary = Some(service.id == id);
        }
    }

    /// The characteristic with this name, which the service has.
    pub fn find(&self, service: u16, name: &str) -> At {
        let of = &self.services[usize::from(service)];
        let place = of.characteristics.iter().position(|c| c.is(name));
        debug_assert!(place.is_some(), "{} has no {name}", of.name);
        At(service, place.unwrap_or_default() as u8)
    }

    pub fn get(&self, at: At) -> &Characteristic {
        &self.services[usize::from(at.0)].characteristics[usize::from(at.1)]
    }

    fn get_mut(&mut self, at: At) -> &mut Characteristic {
        &mut self.services[usize::from(at.0)].characteristics[usize::from(at.1)]
    }

    /// Where the characteristic with this number is.
    pub fn at(&self, iid: u64) -> Option<At> {
        self.services.iter().enumerate().find_map(|(s, service)| {
            let mut all = service.characteristics.iter();
            let c = all.position(|c| c.iid == iid)?;
            Some(At(s as u16, c as u8))
        })
    }

    /// `configure_char(value=…)`: nobody is told, and what counts as false
    /// in Python isn't set.
    pub fn init(&mut self, at: At, value: impl Into<Value>) {
        let value = value.into();
        let falsy = match &value {
            Value::Null | Value::Bool(false) => true,
            Value::String(s) => s.is_empty(),
            value => Num::of(value).is_some_and(|n| n.float() == 0.0),
        };
        if !falsy {
            self.quietly(at, value);
        }
    }

    /// [`set`](Self::set), but nobody is told.
    pub fn quietly(&mut self, at: At, value: impl Into<Value>) {
        let before = self.news.len();
        self.set(at, value);
        self.news.truncate(before);
    }

    /// `display_name`.
    pub fn title(&mut self, at: At, title: &'static str) {
        self.get_mut(at).title = title;
    }

    /// `allow_invalid_client_values`.
    pub fn take_any(&mut self, at: At) {
        self.get_mut(at).lenient = true;
    }

    /// `configure_char(properties=…)`.
    pub fn limit(&mut self, at: At, limits: Limits) {
        let c = self.get_mut(at);
        c.limits = Some(Box::new(limits));
        c.check();
    }

    /// `configure_char(valid_values=…)`.
    pub fn allow(&mut self, at: At, valid: &[i64]) {
        let c = self.get_mut(at);
        c.valid = Some(valid.into());
        c.check();
    }

    /// `set_value`. Whether it is one the characteristic can have.
    pub fn set(&mut self, at: At, value: impl Into<Value>) -> bool {
        let c = self.get_mut(at);
        let Some(value) = c.to_valid(&value.into()).filter(|v| c.is_valid(v)) else {
            tracing::debug!("{} can't have this value", c.name());
            return false;
        };
        let before = std::mem::replace(&mut c.value, value);
        if !eq_json(&before, &c.value) {
            self.tell(at);
        }
        true
    }

    /// `client_update_value`'s first half: what a controller wrote. `None`
    /// if it can't be; else whether it changed something.
    pub fn write(&mut self, at: At, value: &Value) -> Option<bool> {
        let c = self.get_mut(at);
        let value = c.to_valid(value).filter(|v| c.lenient || c.is_valid(v))?;
        let before = std::mem::replace(&mut c.value, value);
        Some(!eq_json(&before, &c.value))
    }

    /// `notify`: says the value, changed or not.
    pub fn tell(&mut self, at: At) {
        let aid = self.aid;
        let c = self.get_mut(at);
        let news = News {
            id: (aid, c.iid),
            value: c.value.clone(),
            urgent: c.urgent(),
        };
        if c.kind.momentary() {
            c.value = Value::Null;
        }
        self.news.push(news);
    }

    /// `to_HAP`.
    pub fn to_json(&self, with_value: bool) -> Value {
        let mut out = Map::new();
        out.insert("aid".into(), self.aid.into());
        let services = self.services.iter().map(|s| s.to_json(with_value));
        out.insert("services".into(), services.collect());
        Value::Object(out)
    }
}

impl Characteristic {
    /// The end of `override_properties`.
    fn check(&mut self) {
        if self.kind.momentary() {
            return;
        }
        let kept = self.to_valid(&self.value).filter(|v| self.is_valid(v));
        self.value = kept.unwrap_or_else(|| self.default());
    }
}
