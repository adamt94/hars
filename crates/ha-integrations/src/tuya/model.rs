//! A Tuya device as the cloud describes it (`CustomerDevice` and
//! `tuya_device_handlers`' type information and quirks): its data points,
//! what each holds, and how a push is read into them.

use serde_json::{Map, Value, json};
use smol_str::SmolStr;
use std::collections::HashMap;
use std::sync::Arc;

/// `DPType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Bitmap,
    Boolean,
    Enum,
    Integer,
    Json,
    Raw,
    String,
}

impl Kind {
    /// `DPType.try_parse`, with the misspellings the cloud is known for.
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "Bitmap" | "bitmap" => Kind::Bitmap,
            "Boolean" | "bool" => Kind::Boolean,
            "Enum" | "enum" => Kind::Enum,
            "Integer" | "value" => Kind::Integer,
            "Json" | "json" => Kind::Json,
            "Raw" | "raw" => Kind::Raw,
            "String" | "string" => Kind::String,
            _ => return None,
        })
    }
}

/// A data point's type and range (`DeviceFunction`, `DeviceStatusRange`).
#[derive(Debug, Clone)]
pub(super) struct Spec {
    pub kind: Kind,
    pub values: Value,
    /// `dp-report-types` says `sum`: each report adds to a total.
    pub sum: bool,
}

pub(super) type Specs = HashMap<SmolStr, Spec>;

/// A device's values by code. There are few of each: a list is searched.
#[derive(Debug, Clone, Default)]
pub(super) struct Status(Vec<(SmolStr, Value)>);

impl Status {
    pub fn get(&self, code: &str) -> Option<&Value> {
        self.0.iter().find(|(c, _)| c == code).map(|(_, v)| v)
    }

    pub fn set(&mut self, code: SmolStr, value: Value) {
        match self.0.iter_mut().find(|(c, _)| *c == code) {
            Some((_, v)) => *v = value,
            None => self.0.push((code, value)),
        }
    }

    fn remove(&mut self, code: &str) {
        self.0.retain(|(c, _)| c != code);
    }

    pub fn shrink(&mut self) {
        self.0.shrink_to_fit();
    }
}

/// `CustomerDevice`, the parts used.
#[derive(Debug, Clone, Default)]
pub(super) struct Dev {
    pub id: String,
    pub name: String,
    pub category: String,
    pub product_name: String,
    pub product_id: String,
    pub online: bool,
    pub status: Status,
    /// What can be set.
    pub function: Specs,
    /// What is reported.
    pub status_range: Specs,
    pub support_local: bool,
    /// By dpId, for local-format pushes.
    pub local: HashMap<i64, Local>,
}

/// A string, or a number as one: the cloud's ids are either.
pub(super) fn text(v: &Value, k: &str) -> String {
    match v.get(k) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// JSON in a string, as the cloud nests it.
fn nested(v: Option<&Value>) -> Value {
    match v {
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
        Some(v) => v.clone(),
        None => Value::Null,
    }
}

/// A specification's `functions` or `status`.
pub(super) fn specs(list: &[Value]) -> Specs {
    let list = list.iter();
    list.filter_map(|f| {
        let spec = Spec {
            kind: Kind::parse(f.get("type")?.as_str()?)?,
            values: nested(f.get("values")),
            sum: false,
        };
        Some((f.get("code")?.as_str()?.into(), spec))
    })
    .collect()
}

/// A number, or a string of one: Python's `int()`.
fn int(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn strings(v: Option<&Value>) -> Option<Arc<[SmolStr]>> {
    let all = v?.as_array()?.iter();
    Some(all.filter_map(Value::as_str).map(SmolStr::new).collect())
}

/// `isinstance(value, int)`: a bool is one.
pub(super) fn whole(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_bool().map(i64::from))
}

/// `value in (True, False)`: 0 and 1 are.
pub(super) fn truth(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => match n.as_f64()? {
            0.0 => Some(false),
            1.0 => Some(true),
            _ => None,
        },
        _ => None,
    }
}

/// `BooleanTypeInformation`.
#[derive(Debug, Clone, Copy)]
pub(super) struct Boolean {
    pub code: &'static str,
}

impl Boolean {
    pub fn read(&self, s: &Status) -> Option<bool> {
        truth(s.get(self.code)?)
    }

    pub fn command(&self, on: bool) -> Value {
        json!({"code": self.code, "value": on})
    }
}

/// `EnumTypeInformation`.
#[derive(Debug, Clone)]
pub(super) struct Enum {
    pub code: &'static str,
    pub range: Arc<[SmolStr]>,
}

impl Enum {
    /// The value, if it is one of the range's.
    pub fn read<'a>(&self, s: &'a Status) -> Option<&'a str> {
        let value = s.get(self.code)?.as_str()?;
        self.has(value).then_some(value)
    }

    pub fn has(&self, value: &str) -> bool {
        self.range.iter().any(|r| r == value)
    }

    /// `prepare_set_value`. The error is Python's `ValueError`.
    pub fn command(&self, value: &str) -> Result<Value, String> {
        if !self.has(value) {
            let range = super::py_list(&self.range);
            return Err(format!("Enum value `{value}` out of range: {range}"));
        }
        Ok(json!({"code": self.code, "value": value}))
    }
}

/// `IntegerTypeInformation`.
#[derive(Debug, Clone)]
pub(super) struct Integer {
    pub code: &'static str,
    min: i64,
    max: i64,
    scale: i32,
    step: i64,
    pub unit: Option<SmolStr>,
    pub sum: bool,
}

impl Integer {
    fn parse(code: &'static str, spec: &Spec) -> Option<Self> {
        let v = &spec.values;
        Some(Self {
            code,
            min: int(v.get("min"))?,
            max: int(v.get("max"))?,
            scale: int(v.get("scale"))?.clamp(-30, 30) as i32,
            step: int(v.get("step"))?,
            unit: v.get("unit").and_then(Value::as_str).map(SmolStr::new),
            sum: spec.sum,
        })
    }

    fn scaled(&self, raw: i64) -> f64 {
        raw as f64 / 10f64.powi(self.scale)
    }

    pub fn min(&self) -> f64 {
        self.scaled(self.min)
    }
    pub fn max(&self) -> f64 {
        self.scaled(self.max)
    }
    pub fn step(&self) -> f64 {
        self.scaled(self.step)
    }

    /// The value as the device means it, if it is a whole number in range.
    pub fn read(&self, s: &Status) -> Option<f64> {
        let raw = whole(s.get(self.code)?)?;
        (self.min..=self.max)
            .contains(&raw)
            .then(|| self.scaled(raw))
    }

    /// `DPCodeRoundedIntegerWrapper`.
    pub fn read_rounded(&self, s: &Status) -> Option<i64> {
        self.read(s).map(crate::num::round_int)
    }

    /// `prepare_set_value`. The error is Python's `ValueError`, which says
    /// what the value was given as.
    pub fn command(&self, value: f64, given: &str) -> Result<Value, String> {
        let raw = (value * 10f64.powi(self.scale)).round_ties_even();
        if !(self.min as f64..=self.max as f64).contains(&raw) {
            let shown = match given {
                "int" => format!("{value}"),
                _ => crate::sun::py_float(value),
            };
            return Err(format!(
                "Value `{raw}` (converted from {given} `{shown}`) out of range: ({}-{})",
                self.min, self.max
            ));
        }
        Ok(json!({"code": self.code, "value": raw as i64}))
    }
}

/// `RemapHelper`: a value moved from one range to another.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Remap {
    pub source: (f64, f64),
    pub target: (f64, f64),
}

impl Remap {
    /// From an integer's range as it is read.
    pub fn of(int: &Integer, target: (f64, f64)) -> Self {
        Self {
            source: (int.min(), int.max()),
            target,
        }
    }

    pub fn remap(v: f64, from: (f64, f64), to: (f64, f64), reverse: bool) -> f64 {
        let v = if reverse { from.1 - v + from.0 } else { v };
        (v - from.0) / (from.1 - from.0) * (to.1 - to.0) + to.0
    }

    pub fn to(&self, v: f64, reverse: bool) -> f64 {
        Self::remap(v, self.source, self.target, reverse)
    }

    pub fn back(&self, v: f64, reverse: bool) -> f64 {
        Self::remap(v, self.target, self.source, reverse)
    }
}

/// Python's `round()` of a remapped value: none from an empty range.
pub(super) fn rounded(v: f64) -> Option<i64> {
    v.is_finite().then(|| crate::num::round_int(v))
}

impl Dev {
    pub fn knows(&self, code: &str) -> bool {
        self.function.contains_key(code) || self.status_range.contains_key(code)
    }

    /// `find_dpcode`: the first of `codes` that `read` takes, looking at
    /// what can be set first (`prefer_function`) or at what is reported.
    fn find<T>(
        &self,
        codes: &[&'static str],
        settable: bool,
        kind: Kind,
        read: impl Fn(&'static str, &Spec) -> Option<T>,
    ) -> Option<T> {
        let (first, then) = match settable {
            true => (&self.function, &self.status_range),
            false => (&self.status_range, &self.function),
        };
        codes.iter().find_map(|code| {
            [first, then]
                .into_iter()
                .filter_map(|specs| specs.get(*code))
                .filter(|spec| spec.kind == kind)
                .find_map(|spec| read(code, spec))
        })
    }

    pub fn boolean(&self, codes: &[&'static str], settable: bool) -> Option<Boolean> {
        self.find(codes, settable, Kind::Boolean, |code, _| {
            Some(Boolean { code })
        })
    }

    pub fn enumeration(&self, codes: &[&'static str], settable: bool) -> Option<Enum> {
        self.find(codes, settable, Kind::Enum, |code, spec| {
            let range = strings(spec.values.get("range"))?;
            Some(Enum { code, range })
        })
    }

    pub fn integer(&self, codes: &[&'static str], settable: bool) -> Option<Integer> {
        let found = self.find(codes, settable, Kind::Integer, Integer::parse);
        found.map(|mut int| {
            // Only what is reported has a report type.
            int.sum = self.status_range.get(int.code).is_some_and(|s| s.sum);
            int
        })
    }

    /// What a reported enum may be, for a push's value.
    pub fn range(&self, code: &str) -> Option<Arc<[SmolStr]>> {
        let spec = self.status_range.get(code)?;
        let range = || strings(spec.values.get("range")).unwrap_or_default();
        (spec.kind == Kind::Enum).then(range)
    }

    /// The bit of a bitmap that has this label.
    pub fn bit(&self, codes: &[&'static str], label: &str) -> Option<(&'static str, usize)> {
        let (code, labels) = self.find(codes, false, Kind::Bitmap, |code, spec| {
            Some((code, strings(spec.values.get("label"))?))
        })?;
        Some((code, labels.iter().position(|l| l == label)?))
    }

    /// A code of a type with nothing more to know, and what it says.
    pub fn plain(
        &self,
        codes: &[&'static str],
        settable: bool,
        kind: Kind,
    ) -> Option<(&'static str, Value)> {
        self.find(codes, settable, kind, |code, spec| {
            Some((code, spec.values.clone()))
        })
    }

    /// `initialise_device_quirk`.
    pub fn fix(&mut self) {
        let Some(quirk) = quirk(&self.product_id) else {
            return;
        };
        if let Some(category) = quirk.category {
            self.category = category.to_owned();
        }
        for p in quirk.points {
            let code = SmolStr::new_static(p.code);
            let (kind, values) = match p.fix {
                Fix::Remove => {
                    self.function.remove(p.code);
                    self.status_range.remove(p.code);
                    self.status.remove(p.code);
                    self.local.remove(&p.dp);
                    continue;
                }
                Fix::Boolean => (Kind::Boolean, json!({})),
                Fix::Enum(range) => (Kind::Enum, json!({"range": range})),
                Fix::Integer(unit, min, max, scale) => (
                    Kind::Integer,
                    json!({"unit": unit, "min": min, "max": max, "scale": scale, "step": 1}),
                ),
            };
            if self.support_local {
                let convert = Convert::Default(default_value(kind, &values));
                self.local.insert(
                    p.dp,
                    Local {
                        code: code.clone(),
                        convert,
                    },
                );
            }
            let spec = Spec {
                kind,
                values,
                sum: false,
            };
            match p.settable {
                true => self.function.insert(code.clone(), spec.clone()),
                false => self.function.remove(p.code),
            };
            self.status_range.insert(code, spec);
        }
    }
}

/// What `tuya_device_handlers` corrects of one product.
pub(super) struct Quirk {
    product_id: &'static str,
    category: Option<&'static str>,
    /// Its real manufacturer, model and model id.
    pub made_by: Option<(&'static str, &'static str, &'static str)>,
    points: &'static [Point],
}

struct Point {
    dp: i64,
    code: &'static str,
    settable: bool,
    fix: Fix,
}

enum Fix {
    Remove,
    Boolean,
    Enum(&'static [&'static str]),
    /// Unit, least, most and scale.
    Integer(&'static str, i64, i64, i64),
}

const fn point(dp: i64, code: &'static str, settable: bool, fix: Fix) -> Point {
    Point {
        dp,
        code,
        settable,
        fix,
    }
}

const BATTERY: Fix = Fix::Enum(&["low", "middle", "high"]);

/// `tuya_device_handlers/devices` 0.0.22.
static QUIRKS: &[Quirk] = &[
    Quirk {
        product_id: "dft4ebatvon3ha5s",
        category: None,
        made_by: Some(("Anko", "Smart kettle", "LD-K3068")),
        points: &[point(
            4,
            "temp_setting_quick_c",
            true,
            Fix::Enum(&["80", "85", "90", "95", "100"]),
        )],
    },
    Quirk {
        product_id: "b9oa3zocv4qq47iy",
        category: None,
        made_by: Some(("A-OK", "Tubular motor", "AM45 Plus Wi-Fi")),
        points: &[point(3, "percent_state", false, Fix::Remove)],
    },
    Quirk {
        product_id: "wfkzyy0evslzsmoi",
        category: None,
        made_by: Some(("Cleverio", "Automatic pet feeder", "PF100")),
        points: &[],
    },
    Quirk {
        product_id: "uhtamgih7kkdcqtx",
        category: None,
        made_by: None,
        points: &[
            point(3, "humidity_indoor", false, Fix::Integer("%", 0, 100, 0)),
            point(103, "temp_indoor", false, Fix::Integer("°C", -20, 60, 0)),
        ],
    },
    Quirk {
        product_id: "datzwoplui1zao16",
        category: None,
        made_by: None,
        points: &[
            point(20, "temp_unit_convert", true, Fix::Enum(&["c", "f"])),
            point(27, "temp_current", false, Fix::Integer("℃", -200, 600, 1)),
            point(46, "humidity_value", false, Fix::Integer("%", 0, 100, 0)),
        ],
    },
    Quirk {
        product_id: "x3o8epevyeo3z3oa",
        category: None,
        made_by: None,
        points: &THERMOMETER,
    },
    Quirk {
        product_id: "xeagimantb7d7apb",
        category: None,
        made_by: None,
        points: &THERMOMETER,
    },
    Quirk {
        product_id: "p6sqiuesvhmhvv4f",
        category: Some("mcs"),
        made_by: None,
        points: &[
            point(101, "doorcontact_state", false, Fix::Boolean),
            point(102, "battery_state", false, BATTERY),
        ],
    },
    Quirk {
        product_id: "if6pqia2gbtvqa6l",
        category: None,
        made_by: None,
        points: &[point(2, "mode", true, Fix::Enum(&["auto", "home"]))],
    },
];

static THERMOMETER: [Point; 4] = [
    point(20, "temp_unit_convert", true, Fix::Enum(&["c", "f"])),
    point(27, "temp_current", false, Fix::Integer("℃", -200, 600, 1)),
    point(46, "humidity_value", false, Fix::Integer("%", 0, 100, 0)),
    point(101, "battery_state", false, BATTERY),
];

pub(super) fn quirk(product_id: &str) -> Option<&'static Quirk> {
    QUIRKS.iter().find(|q| q.product_id == product_id)
}

/// How a data point's value in a local-format push becomes the code's
/// (the SDK's `local_strategy`).
#[derive(Debug, Clone)]
pub(super) struct Local {
    pub code: SmolStr,
    convert: Convert,
}

/// The SDK's `strategy_repo`: the conversions whose results an entity
/// reads. A value of another conversion is kept as it comes.
#[derive(Debug, Clone)]
enum Convert {
    /// As it is, or this where there is none.
    Default(Value),
    /// By name, else as [`Convert::Default`].
    Enum(Box<(Map<String, Value>, Value)>),
    /// `dj_v2_color_alg`: a colour in hex.
    ColorV2,
    /// `dj_v1_hsv_alg`, `voice_atm_color`: another, whose saturation and
    /// value are rounded to so many places on the way.
    ColorV1(usize),
    /// `db_v1_params`: a phase's voltage, current and power.
    Phase,
    /// `hb_range_v1`, `hb_range_v2`: a byte from the first value on, as
    /// the range given.
    Range(f64, (f64, f64)),
}

/// `default.convert_value`: what no value stands for.
fn default_value(kind: Kind, desc: &Value) -> Value {
    match kind {
        Kind::Boolean => json!(false),
        Kind::Integer => desc.get("min").cloned().unwrap_or(Value::Null),
        Kind::Enum => desc
            .get("range")
            .and_then(|r| r.get(0))
            .cloned()
            .unwrap_or(Value::Null),
        _ => json!(""),
    }
}

impl Local {
    /// One of `dpStatusRelationDTOS`: its dpId, and what it does.
    pub fn parse(v: &Value) -> Option<(i64, Self)> {
        let code = match nested(v.get("statusFormat")) {
            Value::Object(m) => m.keys().next_back().map(SmolStr::new),
            _ => None,
        };
        let code = code.unwrap_or_else(|| text(v, "statusCode").into());
        let default = || {
            let kind = text(v, "valueType");
            let kind = ["Boolean", "Integer", "Enum"]
                .into_iter()
                .find(|k| k.eq_ignore_ascii_case(&kind))
                .and_then(Kind::parse);
            default_value(kind.unwrap_or(Kind::String), &nested(v.get("valueDesc")))
        };
        let convert = match text(v, "valueConvert").as_str() {
            "enum" => {
                let names = v.get("enumMappingMap").and_then(Value::as_object).cloned();
                Convert::Enum(Box::new((names.unwrap_or_default(), default())))
            }
            "dj_v2_color_alg" => Convert::ColorV2,
            "dj_v1_hsv_alg" => Convert::ColorV1(3),
            "voice_atm_color" => Convert::ColorV1(4),
            "db_v1_params" => Convert::Phase,
            "hb_range_v1" => Convert::Range(25.0, (0.0, 100.0)),
            "hb_range_v2" => Convert::Range(0.0, (1000.0, 12000.0)),
            _ => Convert::Default(default()),
        };
        Some((v.get("dpId")?.as_i64()?, Self { code, convert }))
    }

    /// `strategy.convert`; none for a value it can't take, where the SDK
    /// raises.
    pub fn convert(&self, value: &Value) -> Option<Value> {
        let none = value.is_null();
        Some(match &self.convert {
            Convert::Default(default) if none || value == "" => default.clone(),
            Convert::Default(_) => value.clone(),
            Convert::Enum(names) => {
                // Python's `str()`.
                let key = match value {
                    Value::String(s) => s.clone(),
                    Value::Bool(true) => "True".into(),
                    Value::Bool(false) => "False".into(),
                    other => other.to_string(),
                };
                let named = names.0.get(&key).and_then(|v| v.get("value"));
                named.filter(|v| !v.is_null()).unwrap_or(&names.1).clone()
            }
            Convert::ColorV2 | Convert::ColorV1(_) | Convert::Phase if none => Value::Null,
            Convert::ColorV2 => {
                let s = value.as_str()?;
                let part = |at: usize| hex(s.get(at.min(s.len())..(at + 4).min(s.len()))?);
                json!(json!({"h": part(0)?, "s": part(4)?, "v": part(8)?}).to_string())
            }
            Convert::ColorV1(places) => {
                let (h, s, v) = color_v1(value.as_str()?, *places)?;
                json!(json!({"h": h, "s": s, "v": v}).to_string())
            }
            Convert::Phase => {
                let raw = unbase64(value)?;
                let part = |at: usize, n: usize| {
                    let bytes = raw.iter().skip(at).take(n);
                    bytes.fold(0u32, |all, b| all << 8 | u32::from(*b)) as f64
                };
                let phase = json!({"voltage": part(0, 2) / 10.0,
                    "electricCurrent": part(2, 3) / 1000.0, "power": part(5, 3) / 1000.0});
                json!(phase.to_string())
            }
            Convert::Range(..) if none => json!(""),
            Convert::Range(min, (lo, hi)) => {
                let v = (int(Some(value))? as f64).clamp(*min, 255.0);
                let scaled = (hi - lo) / (255.0 - min) * (v - min) + lo;
                json!(scaled.floor().clamp(*lo, *hi) as i64)
            }
        })
    }
}

/// Python's `b64decode`, which passes over what is not base64, such as the
/// line ends in a long text.
pub(super) fn unbase64(v: &Value) -> Option<Vec<u8>> {
    use base64::Engine;
    let mut text = v.as_str()?.to_owned();
    text.retain(|c| c.is_ascii_alphanumeric() || "+/=".contains(c));
    base64::engine::general_purpose::STANDARD.decode(text).ok()
}

fn hex(s: &str) -> Option<u32> {
    match s {
        "" => Some(0),
        s => u32::from_str_radix(s, 16).ok(),
    }
}

/// `convert_value` of `dj_v1_hsv_alg` and `voice_atm_color`: `rrggbbhhhhssvv`, whose hue, saturation
/// and value a red, green and blue alone leave at a set default.
fn color_v1(s: &str, places: usize) -> Option<(f64, f64, f64)> {
    let part = |from: usize, to: usize| Some(f64::from(hex(s.get(from..to)?)?));
    let round = crate::num::round;
    if s.get(6..)? == "0168ffff" {
        let (r, g, b) = (
            part(0, 2)? / 255.0,
            part(2, 4)? / 255.0,
            part(4, 6)? / 255.0,
        );
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let d = max - min;
        // `colorsys.rgb_to_hsv`.
        let (h, s) = if d == 0.0 {
            (0.0, 0.0)
        } else {
            let (rc, gc, bc) = ((max - r) / d, (max - g) / d, (max - b) / d);
            let h = if r == max {
                bc - gc
            } else if g == max {
                2.0 + rc - bc
            } else {
                4.0 + gc - rc
            };
            ((h / 6.0).rem_euclid(1.0), d / max)
        };
        return Some((
            round(h * 360.0, 1),
            round(s * 255.0, 1),
            round(max * 255.0, 1),
        ));
    }
    let level = |v: f64| round(round(v / 255.0, places) * 255.0, 1);
    // `int("", 16)` raises.
    let value = part(12, s.len()).filter(|_| s.len() > 12)?;
    Some((part(6, 10)?, level(part(10, 12)?), level(value)))
}
