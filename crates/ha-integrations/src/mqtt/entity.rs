//! A discovered MQTT entity and its
//! configuration, checked as HA's discovery schemas check it
//! (`schemas.py`, `config.py`, the platforms' `DISCOVERY_SCHEMA`), and what
//! it does with a message (`entity.py`'s availability and JSON attributes
//! mixins, `sensor.py`, `binary_sensor.py`, `switch.py`,
//! `light/schema_json.py`) and how its state is written (the components
//! and `helpers/entity.py`).
//!
//! Checked against what HA 2026.6.1 made of Zigbee2MQTT's, Tasmota's and
//! a device-based discovery message (`vectors/v5.json`), and of
//! Zigbee2MQTT's plug and bulb and two optimistic entities
//! (`vectors/platforms.json`).

use super::actuators::{Actuator, Cover, Fan, ranged_int_to_percentage};
use super::tables;
use crate::light::{ColorMode, Modes};
use ha_core::template::Template;
use serde_json::{Map, Value};
use std::sync::Arc;

/// The platforms `hars` runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Domain {
    Sensor,
    BinarySensor,
    Notify,
    Vacuum,
    Climate,
    Event,
    Button,
    Scene,
    Select,
    Number,
    Lock,
    Cover,
    Fan,
    Switch,
    /// A light with the basic, JSON or template schema.
    Light,
}

impl Domain {
    pub fn of(component: &str) -> Option<Domain> {
        match component {
            "notify" => Some(Domain::Notify),
            "climate" => Some(Domain::Climate),
            "vacuum" => Some(Domain::Vacuum),
            "event" => Some(Domain::Event),
            "sensor" => Some(Domain::Sensor),
            "binary_sensor" => Some(Domain::BinarySensor),
            "button" => Some(Domain::Button),
            "select" => Some(Domain::Select),
            "number" => Some(Domain::Number),
            "scene" => Some(Domain::Scene),
            "lock" => Some(Domain::Lock),
            "cover" => Some(Domain::Cover),
            "fan" => Some(Domain::Fan),
            "switch" => Some(Domain::Switch),
            "light" => Some(Domain::Light),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Domain::Notify => "notify",
            Domain::Climate => "climate",
            Domain::Vacuum => "vacuum",
            Domain::Event => "event",
            Domain::Sensor => "sensor",
            Domain::BinarySensor => "binary_sensor",
            Domain::Button => "button",
            Domain::Select => "select",
            Domain::Number => "number",
            Domain::Scene => "scene",
            Domain::Lock => "lock",
            Domain::Cover => "cover",
            Domain::Fan => "fan",
            Domain::Switch => "switch",
            Domain::Light => "light",
        }
    }

    /// `DEFAULT_NAME`.
    fn default_name(self) -> &'static str {
        match self {
            Domain::Notify => "MQTT notify",
            Domain::Climate => "MQTT HVAC",
            Domain::Vacuum => "MQTT State Vacuum",
            Domain::Event => "MQTT Event",
            Domain::Sensor => "MQTT Sensor",
            Domain::BinarySensor => "MQTT Binary sensor",
            Domain::Button => "MQTT Button",
            Domain::Select => "MQTT Select",
            Domain::Number => "MQTT Number",
            Domain::Scene => "MQTT Scene",
            Domain::Lock => "MQTT Lock",
            Domain::Cover => "MQTT Cover",
            Domain::Fan => "MQTT Fan",
            Domain::Switch => "MQTT Switch",
            Domain::Light => "MQTT JSON Light",
        }
    }

    /// A platform that publishes commands.
    pub fn commands(self) -> bool {
        !matches!(self, Domain::Sensor | Domain::BinarySensor | Domain::Event)
    }
}

/// `availability_mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Latest,
    All,
    Any,
}

/// One availability topic.
#[derive(Clone)]
pub struct Availability {
    pub topic: String,
    pub available: String,
    pub not_available: String,
    pub template: Option<Arc<Template>>,
}

/// The `device` block (`MQTT_ENTITY_DEVICE_INFO_SCHEMA`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Device {
    pub identifiers: Vec<String>,
    pub connections: Vec<(String, String)>,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    pub model_id: Option<String>,
    pub name: Option<String>,
    pub hw_version: Option<String>,
    pub serial_number: Option<String>,
    pub sw_version: Option<String>,
    pub via_device: Option<String>,
    pub suggested_area: Option<String>,
    pub configuration_url: Option<String>,
}

/// `name`: not given, given as `null`, or a string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Name {
    Unset,
    Null,
    Some(String),
}

/// What each platform has of its own.
#[derive(Debug, Clone)]
pub enum Platform {
    Climate(Arc<super::climate::Config>),
    Vacuum(Arc<super::vacuum::Config>),
    Notify,
    Event {
        device_class: Option<String>,
        types: Vec<String>,
    },
    Sensor {
        device_class: Option<String>,
        state_class: Option<String>,
        unit: Option<String>,
        precision: Option<u64>,
        options: Option<Vec<String>>,
    },
    BinarySensor {
        device_class: Option<String>,
        payload_on: String,
        payload_off: String,
        off_delay: Option<u64>,
    },
    Button {
        device_class: Option<String>,
        payload: String,
    },
    Scene {
        payload: Option<String>,
    },
    Switch {
        device_class: Option<String>,
        payload_on: String,
        payload_off: String,
        state_on: Option<String>,
        state_off: Option<String>,
    },
    Actuator(Arc<Actuator>),
    Select(Arc<[String]>),
    Number(Arc<super::controls::Number>),
    Light(Arc<LightConfig>),
}

#[derive(Debug)]
pub(super) enum LightSchema {
    Basic(super::basic::Basic),
    Json,
    Template(super::template_light::TemplateLight),
}

impl LightConfig {
    pub(super) fn basic(&self) -> Option<&super::basic::Basic> {
        match &self.schema {
            LightSchema::Basic(b) => Some(b),
            _ => None,
        }
    }

    pub(super) fn templates(&self) -> Option<&super::template_light::TemplateLight> {
        match &self.schema {
            LightSchema::Template(t) => Some(t),
            _ => None,
        }
    }
}

/// The three schemas share capabilities and temperature limits.
#[derive(Debug)]
pub struct LightConfig {
    pub(super) schema: LightSchema,
    pub brightness: bool,
    pub brightness_scale: i64,
    pub color_temp_kelvin: bool,
    pub effect_list: Option<Vec<String>>,
    pub flash_time_long: u64,
    pub flash_time_short: u64,
    pub white_scale: i64,
    pub min_kelvin: i64,
    pub max_kelvin: i64,
    /// The supported colour modes, and the mode a light starts in.
    pub modes: Modes,
    pub initial_mode: ColorMode,
    /// `LightEntityFeature`: effect, flash and transition.
    pub features: u32,
}

/// A discovered entity's configuration.
#[derive(Clone)]
pub struct Config {
    pub domain: Domain,
    pub name: Name,
    pub unique_id: Option<String>,
    pub default_entity_id: Option<String>,
    pub device: Option<Device>,
    pub availability: Vec<Availability>,
    pub mode: Mode,
    pub attributes_topic: Option<String>,
    pub attributes_template: Option<Arc<Template>>,
    pub enabled_by_default: bool,
    pub entity_category: Option<String>,
    pub icon: Option<String>,
    pub entity_picture: Option<String>,
    pub qos: u8,
    pub encoding: String,
    /// Required for a sensor; a switch or light without one is
    /// optimistic.
    pub state_topic: Option<String>,
    pub reset_template: Option<Arc<Template>>,
    pub value_template: Option<Arc<Template>>,
    /// Optional even for a cover, which can be read-only.
    pub command_topic: Option<String>,
    pub command_template: Option<Arc<Template>>,
    pub retain: bool,
    /// `optimistic` as configured ([`Config::optimistic`] is what runs).
    pub optimistic: bool,
    /// `message_expiry_interval`, in seconds, for what it publishes.
    pub expiry: Option<u32>,
    pub expire_after: Option<u64>,
    pub force_update: bool,
    pub platform: Platform,
}

/// `cv.string`: a string, or a number or boolean as Python's `str()`.
pub fn cv_string(v: &Value) -> Result<String, String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Bool(true) => Ok("True".into()),
        Value::Bool(false) => Ok("False".into()),
        Value::Number(n) => Ok(match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), _, _) => i.to_string(),
            (_, Some(u), _) => u.to_string(),
            (_, _, Some(f)) => ha_core::py::repr_float(f),
            _ => n.to_string(),
        }),
        Value::Null => Err("string value is None".into()),
        _ => Err("expected str".into()),
    }
}

/// `cv.boolean`.
fn cv_boolean(v: &Value) -> Result<bool, String> {
    match v {
        Value::Bool(b) => Ok(*b),
        Value::Number(n) => Ok(n.as_f64() != Some(0.0)),
        Value::String(s) => match s.to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" | "enable" => Ok(true),
            "0" | "false" | "no" | "off" | "disable" => Ok(false),
            _ => Err(format!("invalid boolean value {s}")),
        },
        _ => Err(format!("invalid boolean value {v}")),
    }
}

/// `vol.Coerce(int)`: Python's `int()` of a number, a string or a bool.
fn coerce_int(v: &Value) -> Result<i64, String> {
    let bad = || "expected int".to_owned();
    match v {
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::Number(n) => match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => Ok(i),
            (_, Some(f)) if f.is_finite() && f.abs() < 9.2e18 => Ok(f.trunc() as i64),
            _ => Err(bad()),
        },
        Value::String(s) => crate::num::py_int_str(s)
            .and_then(|i| i64::try_from(i).ok())
            .ok_or_else(bad),
        _ => Err(bad()),
    }
}

/// `valid_message_expiry_interval`: seconds, or a time period.
fn expiry_interval(v: &Value) -> Result<u32, String> {
    if v.is_object() {
        return super::client::period(v).ok_or_else(|| "expected a time period".to_owned());
    }
    let n = positive_int(v)?;
    u32::try_from(n).map_err(|_| "value too large".to_owned())
}

/// `cv.positive_int`.
fn positive_int(v: &Value) -> Result<u64, String> {
    match v {
        Value::Number(n) if n.as_u64().is_some() => Ok(n.as_u64().unwrap_or_default()),
        Value::Number(n) if n.as_f64().is_some_and(|f| f >= 0.0 && f.fract() == 0.0) => {
            Ok(n.as_f64().unwrap_or_default() as u64)
        }
        Value::String(s) => s
            .trim()
            .parse::<u64>()
            .map_err(|_| "expected int".to_owned()),
        Value::Number(_) => Err("value must be at least 0".into()),
        _ => Err("expected int".into()),
    }
}

/// `cv.ensure_list`.
pub(super) fn list(v: &Value) -> Vec<&Value> {
    match v {
        Value::Array(items) => items.iter().collect(),
        Value::Null => Vec::new(),
        other => vec![other],
    }
}

/// `valid_subscribe_topic`.
pub fn valid_subscribe_topic(topic: &str) -> Result<(), String> {
    valid_topic(topic)?;
    let bytes = topic.as_bytes();
    for (i, &c) in bytes.iter().enumerate() {
        if c == b'+'
            && ((i > 0 && bytes[i - 1] != b'/') || (i + 1 < bytes.len() && bytes[i + 1] != b'/'))
        {
            return Err("Single-level wildcard must occupy an entire level of the filter".into());
        }
    }
    if let Some(i) = topic.find('#') {
        if i != topic.len() - 1 {
            return Err(
                "Multi-level wildcard must be the last character in the topic filter.".into(),
            );
        }
        if topic.len() > 1 && bytes[i - 1] != b'/' {
            return Err("Multi-level wildcard must be after a topic level separator.".into());
        }
    }
    Ok(())
}

/// `valid_topic`.
pub fn valid_topic(topic: &str) -> Result<(), String> {
    if topic.is_empty() {
        return Err("MQTT topic name/filter must not be empty.".into());
    }
    if topic.len() > 65535 {
        return Err("MQTT topic name/filter must not be longer than 65535 encoded bytes.".into());
    }
    for c in topic.chars() {
        if c == '\0' {
            return Err("MQTT topic name/filter must not contain null character.".into());
        }
        if c <= '\u{1f}' || ('\u{7f}'..='\u{9f}').contains(&c) {
            return Err("MQTT topic name/filter must not contain control characters.".into());
        }
        if ('\u{fdd0}'..='\u{fdef}').contains(&c)
            || matches!(u32::from(c) & 0xFFFF, 0xFFFE | 0xFFFF)
        {
            return Err("MQTT topic name/filter must not contain non-characters.".into());
        }
    }
    Ok(())
}

/// `valid_publish_topic`.
pub fn valid_publish_topic(topic: &str) -> Result<(), String> {
    valid_topic(topic)?;
    if topic.contains(['+', '#']) {
        return Err("Wildcards cannot be used in topic names".into());
    }
    Ok(())
}

/// `cv.template`: compiled now, so a template that doesn't is a schema
/// error, as HA's `ensure_valid`.
pub(super) fn template(v: &Value) -> Result<Arc<Template>, String> {
    let source = cv_string(v).map_err(|_| "template value should be a string".to_owned())?;
    let t = Template::new(&source);
    if !t.is_static() {
        t.compile(false)
            .map_err(|e| format!("invalid template ({e})"))?;
    }
    Ok(Arc::new(t))
}

/// One error, as voluptuous names where it is.
pub(super) fn at(key: &str, why: String) -> String {
    format!("{why} for dictionary value @ data['{key}']")
}

fn device(v: &Value) -> Result<Device, String> {
    let Value::Object(m) = v else {
        return Err("expected a dictionary".into());
    };
    let s = |k: &str| -> Result<Option<String>, String> {
        m.get(k)
            .map(|v| cv_string(v).map_err(|e| format!("{e} @ data['{k}']")))
            .transpose()
    };
    let mut d = Device {
        identifiers: m
            .get("identifiers")
            .map(list)
            .unwrap_or_default()
            .into_iter()
            .map(cv_string)
            .collect::<Result<_, _>>()?,
        manufacturer: s("manufacturer")?,
        model: s("model")?,
        model_id: s("model_id")?,
        name: s("name")?,
        hw_version: s("hw_version")?,
        serial_number: s("serial_number")?,
        sw_version: s("sw_version")?,
        // `cv.deprecated(via_hub, via_device)`.
        via_device: s("via_device")?.or(s("via_hub")?),
        suggested_area: s("suggested_area")?,
        configuration_url: s("configuration_url")?,
        connections: Vec::new(),
    };
    for c in m.get("connections").map(list).unwrap_or_default() {
        let pair = list(c);
        if pair.len() != 2 {
            return Err("length of value must be at least 2 @ data['connections']".into());
        }
        d.connections
            .push((cv_string(pair[0])?, cv_string(pair[1])?));
    }
    if let Some(url) = &d.configuration_url
        && !(url.starts_with("http://")
            || url.starts_with("https://")
            || url.starts_with("homeassistant://"))
    {
        return Err("invalid url @ data['configuration_url']".into());
    }
    if d.identifiers.is_empty() && d.connections.is_empty() {
        return Err(
            "Device must have at least one identifying value in 'identifiers' and/or \
                    'connections'"
                .into(),
        );
    }
    Ok(d)
}

/// The class a platform names, lower-cased and checked (`vol.Lower`,
/// `vol.Coerce(SensorDeviceClass)`), or `None` (`vol.Any(…, None)`).
fn device_class(v: Option<&Value>, classes: &[&str]) -> Result<Option<String>, String> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let s = cv_string(v)?.to_lowercase();
            match classes.binary_search(&s.as_str()) {
                Ok(_) => Ok(Some(s)),
                Err(_) => Err(at(
                    "device_class",
                    format!("expected {s} to be a valid class"),
                )),
            }
        }
    }
}

impl Config {
    /// A discovery payload (abbreviations expanded) for `domain`, as its
    /// `DISCOVERY_SCHEMA` takes it. Keys the schema doesn't know are
    /// dropped (`vol.REMOVE_EXTRA`).
    pub fn parse(domain: Domain, p: &Map<String, Value>) -> Result<Config, String> {
        let get = |k: &str| p.get(k);
        let opt_str = |k: &str| -> Result<Option<String>, String> {
            get(k)
                .map(|v| cv_string(v).map_err(|e| at(k, e)))
                .transpose()
        };
        let opt_tpl = |k: &str| -> Result<Option<Arc<Template>>, String> {
            get(k)
                .map(|v| template(v).map_err(|e| at(k, e)))
                .transpose()
        };
        let bool_or = |k: &str, default: bool| -> Result<bool, String> {
            get(k).map_or(Ok(default), |v| cv_boolean(v).map_err(|e| at(k, e)))
        };
        let opt_int = |k: &str| -> Result<Option<u64>, String> {
            get(k)
                .map(|v| positive_int(v).map_err(|e| at(k, e)))
                .transpose()
        };
        let qos = match get("qos") {
            None => 0,
            Some(v) => match v
                .as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            {
                Some(q @ 0..=2) => q as u8,
                _ => return Err(at("qos", "value must be one of [0, 1, 2]".into())),
            },
        };
        let rw = domain.commands();
        let action = matches!(domain, Domain::Button | Domain::Scene | Domain::Notify);
        let state_topic = match get("state_topic") {
            _ if action || domain == Domain::Climate => None,
            None if rw => None,
            None => return Err("required key not provided @ data['state_topic']".into()),
            Some(v) => Some(cv_string(v).map_err(|e| at("state_topic", e))?),
        };
        if let Some(t) = &state_topic {
            if domain == Domain::Vacuum {
                valid_publish_topic(t)
            } else {
                valid_subscribe_topic(t)
            }
            .map_err(|e| at("state_topic", e))?;
        }
        let command_topic = match (rw, get("command_topic")) {
            (false, _) => None,
            _ if domain == Domain::Climate => None,
            (true, None) if matches!(domain, Domain::Cover | Domain::Vacuum) => None,
            (true, None) => return Err("required key not provided @ data['command_topic']".into()),
            (true, Some(v)) => {
                let t = cv_string(v).map_err(|e| at("command_topic", e))?;
                valid_publish_topic(&t).map_err(|e| at("command_topic", e))?;
                Some(t)
            }
        };
        // `availability_topic` or an `availability` list, not both.
        if get("availability_topic").is_some() && get("availability").is_some() {
            return Err(
                "two or more values in the same group of exclusion 'availability' \
                        @ data[<availability>]"
                    .into(),
            );
        }
        let mut availability = Vec::new();
        if let Some(topic) = opt_str("availability_topic")? {
            valid_subscribe_topic(&topic).map_err(|e| at("availability_topic", e))?;
            availability.push(Availability {
                topic,
                available: opt_str("payload_available")?.unwrap_or_else(|| "online".into()),
                not_available: opt_str("payload_not_available")?
                    .unwrap_or_else(|| "offline".into()),
                template: opt_tpl("availability_template")?,
            });
        }
        if let Some(v) = get("availability") {
            for item in list(v) {
                let Value::Object(a) = item else {
                    return Err(at("availability", "expected a dictionary".into()));
                };
                let s = |k: &str| a.get(k).map(cv_string).transpose();
                let Some(topic) = s("topic")? else {
                    return Err(
                        "required key not provided @ data['availability'][0]['topic']".into(),
                    );
                };
                valid_subscribe_topic(&topic).map_err(|e| at("availability", e))?;
                // A later entry for a topic replaces an earlier one, as
                // HA's dict by topic.
                availability.retain(|x: &Availability| x.topic != topic);
                availability.push(Availability {
                    topic,
                    available: s("payload_available")?.unwrap_or_else(|| "online".into()),
                    not_available: s("payload_not_available")?.unwrap_or_else(|| "offline".into()),
                    template: a.get("value_template").map(template).transpose()?,
                });
            }
        }
        let mode = match opt_str("availability_mode")?.as_deref() {
            None | Some("latest") => Mode::Latest,
            Some("all") => Mode::All,
            Some("any") => Mode::Any,
            Some(other) => {
                return Err(at(
                    "availability_mode",
                    format!("value must be one of ['all', 'any', 'latest'], got {other}"),
                ));
            }
        };
        let attributes_topic = opt_str("json_attributes_topic")?;
        if let Some(t) = &attributes_topic {
            valid_subscribe_topic(t).map_err(|e| at("json_attributes_topic", e))?;
        }
        let entity_category = opt_str("entity_category")?;
        if let Some(c) = &entity_category
            && c != "config"
            && c != "diagnostic"
        {
            return Err(at(
                "entity_category",
                "expected EntityCategory or one of 'config', 'diagnostic'".into(),
            ));
        }
        let icon = opt_str("icon")?;
        if let Some(i) = &icon
            && !i.contains(':')
        {
            return Err(at(
                "icon",
                "Icons should be specified in the form \"prefix:name\"".into(),
            ));
        }
        let name = match get("name") {
            None => Name::Unset,
            Some(Value::Null) => Name::Null,
            Some(v) => Name::Some(cv_string(v).map_err(|e| at("name", e))?),
        };
        let platform = match domain {
            Domain::Notify => Platform::Notify,
            Domain::Climate => Platform::Climate(Arc::new(super::climate::Config::parse(p)?)),
            Domain::Vacuum => Platform::Vacuum(Arc::new(super::vacuum::Config::parse(p)?)),
            Domain::Event => {
                let types =
                    get("event_types").ok_or("required key not provided @ data['event_types']")?;
                if get("device_class").is_some_and(Value::is_null) {
                    return Err(at("device_class", "expected a valid event class".into()));
                }
                Platform::Event {
                    device_class: device_class(get("device_class"), crate::event::DEVICE_CLASSES)?,
                    types: list(types)
                        .into_iter()
                        .map(cv_string)
                        .collect::<Result<_, _>>()?,
                }
            }
            Domain::Sensor => sensor(p)?,
            Domain::BinarySensor => Platform::BinarySensor {
                device_class: device_class(get("device_class"), tables::BINARY_SENSOR_CLASSES)?,
                payload_on: opt_str("payload_on")?.unwrap_or_else(|| "ON".into()),
                payload_off: opt_str("payload_off")?.unwrap_or_else(|| "OFF".into()),
                off_delay: opt_int("off_delay")?,
            },
            Domain::Button => Platform::Button {
                device_class: device_class(
                    get("device_class"),
                    &["identify", "restart", "update"],
                )?,
                payload: opt_str("payload_press")?.unwrap_or_else(|| "PRESS".into()),
            },
            Domain::Scene => Platform::Scene {
                payload: opt_str("payload_on")?,
            },
            Domain::Select => {
                let options =
                    get("options").ok_or("required key not provided @ data['options']")?;
                Platform::Select(
                    list(options)
                        .into_iter()
                        .map(|v| {
                            v.as_str()
                                .map(str::to_owned)
                                .ok_or_else(|| at("options", "expected strings".into()))
                        })
                        .collect::<Result<_, _>>()?,
                )
            }
            Domain::Number => number(p)?,
            Domain::Lock => {
                let code_format = opt_str("code_format")?;
                if let Some(fmt) = &code_format
                    && !crate::lock::valid_code_format(fmt)
                {
                    return Err(at("code_format", "invalid or unsupported pattern".into()));
                }
                Platform::Actuator(Arc::new(Actuator::Lock {
                    code_format,
                    lock: opt_str("payload_lock")?.unwrap_or_else(|| "LOCK".into()),
                    unlock: opt_str("payload_unlock")?.unwrap_or_else(|| "UNLOCK".into()),
                    open: opt_str("payload_open")?,
                    reset: opt_str("payload_reset")?.unwrap_or_else(|| "None".into()),
                    states: Box::new([
                        opt_str("state_jammed")?.unwrap_or_else(|| "JAMMED".into()),
                        opt_str("state_opening")?.unwrap_or_else(|| "OPENING".into()),
                        opt_str("state_locking")?.unwrap_or_else(|| "LOCKING".into()),
                        opt_str("state_open")?.unwrap_or_else(|| "OPEN".into()),
                        opt_str("state_unlocking")?.unwrap_or_else(|| "UNLOCKING".into()),
                        opt_str("state_locked")?.unwrap_or_else(|| "LOCKED".into()),
                        opt_str("state_unlocked")?.unwrap_or_else(|| "UNLOCKED".into()),
                    ]),
                }))
            }
            Domain::Cover => {
                let sub_topic = |k: &str| -> Result<Option<String>, String> {
                    match opt_str(k)? {
                        None => Ok(None),
                        Some(t) => {
                            valid_subscribe_topic(&t).map_err(|e| at(k, e))?;
                            Ok(Some(t))
                        }
                    }
                };
                let pub_topic = |k: &str| -> Result<Option<String>, String> {
                    match opt_str(k)? {
                        None => Ok(None),
                        Some(t) => {
                            valid_publish_topic(&t).map_err(|e| at(k, e))?;
                            Ok(Some(t))
                        }
                    }
                };
                let int_or = |k: &str, default: i64| -> Result<i64, String> {
                    match get(k) {
                        None => Ok(default),
                        Some(Value::Number(n)) if n.as_i64().is_some() => {
                            Ok(n.as_i64().unwrap_or(default))
                        }
                        Some(Value::Bool(b)) => Ok(i64::from(*b)),
                        _ => Err(at(k, "expected int".into())),
                    }
                };
                let position_topic = sub_topic("position_topic")?;
                let set_position_topic = pub_topic("set_position_topic")?;
                let position_template = opt_tpl("position_template")?;
                let set_position_template = opt_tpl("set_position_template")?;
                let tilt_status_topic = sub_topic("tilt_status_topic")?;
                let tilt_command_topic = pub_topic("tilt_command_topic")?;
                let tilt_status_template = opt_tpl("tilt_status_template")?;
                let tilt_command_template = opt_tpl("tilt_command_template")?;
                if set_position_topic.is_some() && position_topic.is_none() {
                    return Err(
                        "'set_position_topic' must be set together with 'position_topic'.".into(),
                    );
                }
                if get("value_template").is_some() && state_topic.is_none() {
                    return Err("'value_template' must be set together with 'state_topic'.".into());
                }
                if position_template.is_some() && position_topic.is_none() {
                    return Err(
                        "'position_template' must be set together with 'position_topic'.".into(),
                    );
                }
                if set_position_template.is_some() && set_position_topic.is_none() {
                    return Err(
                        "'set_position_template' must be set together with 'set_position_topic'."
                            .into(),
                    );
                }
                if tilt_command_template.is_some() && tilt_command_topic.is_none() {
                    return Err(
                        "'tilt_command_template' must be set together with 'tilt_command_topic'."
                            .into(),
                    );
                }
                if tilt_status_template.is_some() && tilt_status_topic.is_none() {
                    return Err(
                        "'tilt_status_template' must be set together with 'tilt_status_topic'."
                            .into(),
                    );
                }
                let position_closed = int_or("position_closed", 0)?;
                let position_open = int_or("position_open", 100)?;
                let tilt_min = int_or("tilt_min", 0)?;
                let tilt_max = int_or("tilt_max", 100)?;
                let tilt_opened_value = int_or("tilt_opened_value", 100)?;
                let tilt_closed_value = int_or("tilt_closed_value", 0)?;
                let Some(tilt_open_pct) =
                    ranged_int_to_percentage(tilt_min, tilt_max, tilt_opened_value)
                else {
                    return Err("'tilt_min' and 'tilt_max' must not be equal".into());
                };
                let tilt_closed_pct =
                    ranged_int_to_percentage(tilt_min, tilt_max, tilt_closed_value).unwrap_or(0);
                let payload = |key: &str, default: &str| match get(key) {
                    None => Ok(Some(default.to_owned())),
                    Some(Value::Null) => Ok(None),
                    _ => opt_str(key),
                };
                Platform::Actuator(Arc::new(Actuator::Cover(Box::new(Cover {
                    device_class: device_class(
                        get("device_class"),
                        &[
                            "awning", "blind", "curtain", "damper", "door", "garage", "gate",
                            "shade", "shutter", "window",
                        ],
                    )?,
                    open: payload("payload_open", "OPEN")?,
                    close: payload("payload_close", "CLOSE")?,
                    stop: payload("payload_stop", "STOP")?,
                    states: [
                        opt_str("state_stopped")?.unwrap_or_else(|| "stopped".into()),
                        opt_str("state_opening")?.unwrap_or_else(|| "opening".into()),
                        opt_str("state_closing")?.unwrap_or_else(|| "closing".into()),
                        opt_str("state_open")?.unwrap_or_else(|| "open".into()),
                        opt_str("state_closed")?.unwrap_or_else(|| "closed".into()),
                    ],
                    has_state_topic: state_topic.is_some(),
                    position_topic,
                    position_template,
                    set_position_topic,
                    set_position_template,
                    position_open,
                    position_closed,
                    tilt_status_topic,
                    tilt_status_template,
                    tilt_command_topic,
                    tilt_command_template,
                    payload_stop_tilt: payload("payload_stop_tilt", "STOP")?,
                    tilt_min,
                    tilt_max,
                    tilt_opened_value,
                    tilt_closed_value,
                    tilt_optimistic_cfg: bool_or("tilt_optimistic", false)?,
                    tilt_open_percentage: tilt_open_pct.clamp(0, 100) as u8,
                    tilt_closed_percentage: tilt_closed_pct.clamp(0, 100) as u8,
                }))))
            }
            Domain::Fan => {
                let sub_topic = |k: &str| -> Result<Option<String>, String> {
                    match opt_str(k)? {
                        None => Ok(None),
                        Some(t) => {
                            valid_subscribe_topic(&t).map_err(|e| at(k, e))?;
                            Ok(Some(t))
                        }
                    }
                };
                let pub_topic = |k: &str| -> Result<Option<String>, String> {
                    match opt_str(k)? {
                        None => Ok(None),
                        Some(t) => {
                            valid_publish_topic(&t).map_err(|e| at(k, e))?;
                            Ok(Some(t))
                        }
                    }
                };
                let speed_range_min = opt_int("speed_range_min")?.unwrap_or(1);
                let speed_range_max = opt_int("speed_range_max")?.unwrap_or(100);
                if speed_range_min == 0 {
                    return Err("speed_range_min must be > 0".into());
                }
                if speed_range_min >= speed_range_max {
                    return Err("speed_range_max must be > speed_range_min".into());
                }
                let preset_mode_command_topic = pub_topic("preset_mode_command_topic")?;
                let preset_modes_given = get("preset_modes");
                if preset_mode_command_topic.is_some() != preset_modes_given.is_some() {
                    return Err(
                        "some but not all values in the same group of inclusion 'preset_modes'"
                            .into(),
                    );
                }
                let preset_modes = match preset_modes_given {
                    None => Vec::new(),
                    Some(v) => list(v)
                        .into_iter()
                        .map(|item| cv_string(item).map_err(|e| at("preset_modes", e)))
                        .collect::<Result<Vec<_>, _>>()?,
                };
                let payload_reset_preset_mode =
                    opt_str("payload_reset_preset_mode")?.unwrap_or_else(|| "None".into());
                if preset_modes.iter().any(|m| m == &payload_reset_preset_mode) {
                    return Err("preset_modes must not contain payload_reset_preset_mode".into());
                }
                Platform::Actuator(Arc::new(Actuator::Fan(Box::new(Fan {
                    on: opt_str("payload_on")?.unwrap_or_else(|| "ON".into()),
                    off: opt_str("payload_off")?.unwrap_or_else(|| "OFF".into()),
                    speed_range_min,
                    speed_range_max,
                    percentage_state_topic: sub_topic("percentage_state_topic")?,
                    percentage_command_topic: pub_topic("percentage_command_topic")?,
                    percentage_value_template: opt_tpl("percentage_value_template")?,
                    percentage_command_template: opt_tpl("percentage_command_template")?,
                    payload_reset_percentage: opt_str("payload_reset_percentage")?
                        .unwrap_or_else(|| "None".into()),
                    preset_modes,
                    preset_mode_state_topic: sub_topic("preset_mode_state_topic")?,
                    preset_mode_command_topic,
                    preset_mode_value_template: opt_tpl("preset_mode_value_template")?,
                    preset_mode_command_template: opt_tpl("preset_mode_command_template")?,
                    payload_reset_preset_mode,
                    oscillation_state_topic: sub_topic("oscillation_state_topic")?,
                    oscillation_command_topic: pub_topic("oscillation_command_topic")?,
                    oscillation_value_template: opt_tpl("oscillation_value_template")?,
                    oscillation_command_template: opt_tpl("oscillation_command_template")?,
                    payload_oscillation_on: opt_str("payload_oscillation_on")?
                        .unwrap_or_else(|| "oscillate_on".into()),
                    payload_oscillation_off: opt_str("payload_oscillation_off")?
                        .unwrap_or_else(|| "oscillate_off".into()),
                    direction_state_topic: sub_topic("direction_state_topic")?,
                    direction_command_topic: pub_topic("direction_command_topic")?,
                    direction_value_template: opt_tpl("direction_value_template")?,
                    direction_command_template: opt_tpl("direction_command_template")?,
                }))))
            }
            Domain::Switch => Platform::Switch {
                device_class: device_class(get("device_class"), SWITCH_CLASSES)?,
                payload_on: opt_str("payload_on")?.unwrap_or_else(|| "ON".into()),
                payload_off: opt_str("payload_off")?.unwrap_or_else(|| "OFF".into()),
                state_on: opt_str("state_on")?,
                state_off: opt_str("state_off")?,
            },
            Domain::Light => Platform::Light(Arc::new(light_config(p)?)),
        };
        let sensors = matches!(domain, Domain::Sensor | Domain::BinarySensor);
        Ok(Config {
            domain,
            name,
            unique_id: opt_str("unique_id")?,
            default_entity_id: opt_str("default_entity_id")?,
            device: get("device")
                .map(|d| {
                    device(d).map_err(|e| format!("{e} for dictionary value @ data['device']"))
                })
                .transpose()?,
            availability,
            mode,
            attributes_topic,
            attributes_template: opt_tpl("json_attributes_template")?,
            enabled_by_default: bool_or("enabled_by_default", true)?,
            entity_category,
            icon,
            entity_picture: opt_str("entity_picture")?,
            qos,
            encoding: opt_str("encoding")?.unwrap_or_else(|| "utf-8".into()),
            state_topic,
            reset_template: match domain {
                Domain::Sensor => opt_tpl("last_reset_value_template")?,
                _ => None,
            },
            value_template: match domain {
                Domain::Light if matches!(&platform, Platform::Light(l) if l.basic().is_some()) => {
                    opt_tpl("state_value_template")?
                }
                Domain::Light
                | Domain::Vacuum
                | Domain::Button
                | Domain::Scene
                | Domain::Notify => None,
                Domain::Fan => opt_tpl("state_value_template")?,
                _ => opt_tpl("value_template")?,
            },
            command_topic,
            command_template: match domain {
                Domain::Button
                | Domain::Notify
                | Domain::Select
                | Domain::Number
                | Domain::Switch
                | Domain::Lock
                | Domain::Fan => opt_tpl("command_template")?,
                _ => None,
            },
            retain: rw && bool_or("retain", false)?,
            optimistic: rw && !action && bool_or("optimistic", false)?,
            expiry: get("message_expiry_interval")
                .map(|v| expiry_interval(v).map_err(|e| at("message_expiry_interval", e)))
                .transpose()?,
            expire_after: match sensors {
                true => opt_int("expire_after")?,
                false => None,
            },
            force_update: sensors && bool_or("force_update", false)?,
            platform,
        })
    }

    pub fn device_class(&self) -> Option<&str> {
        match &self.platform {
            Platform::Sensor { device_class, .. }
            | Platform::Event { device_class, .. }
            | Platform::BinarySensor { device_class, .. }
            | Platform::Button { device_class, .. }
            | Platform::Switch { device_class, .. } => device_class.as_deref(),
            Platform::Actuator(a) => match a.as_ref() {
                Actuator::Cover(c) => c.device_class.as_deref(),
                _ => None,
            },
            Platform::Number(n) => n.device_class.as_deref(),
            Platform::Notify
            | Platform::Climate(_)
            | Platform::Vacuum(_)
            | Platform::Select(_)
            | Platform::Scene { .. }
            | Platform::Light(_) => None,
        }
    }

    /// A writable state is optimistic when configured so or missing a state topic.
    pub fn optimistic(&self) -> bool {
        if let Platform::Actuator(a) = &self.platform
            && let Actuator::Cover(c) = a.as_ref()
        {
            return self.optimistic
                || c.auto_optimistic(self.command_topic.is_some(), self.state_topic.is_some());
        }
        if let Some(t) = self.light().and_then(|l| l.templates())
            && t.state.is_none()
        {
            return true;
        }
        matches!(
            self.domain,
            Domain::Light
                | Domain::Switch
                | Domain::Select
                | Domain::Number
                | Domain::Lock
                | Domain::Cover
                | Domain::Fan
        ) && (self.optimistic || self.state_topic.is_none())
    }

    /// Light options shared between the client and service calls.
    pub fn light(&self) -> Option<&Arc<LightConfig>> {
        match &self.platform {
            Platform::Light(l) => Some(l),
            _ => None,
        }
    }

    pub(super) fn basic(&self) -> Option<&super::basic::Basic> {
        self.light()?.basic()
    }

    /// A template light can receive raw on/off reports with no field
    /// templates. Keep those messages on the ordinary synchronous path.
    pub(super) fn report_templates(&self) -> Option<&Arc<LightConfig>> {
        let light = self.light()?;
        light.templates()?.fields().next().map(|_| light)
    }

    /// `supported_features` as this config sets it.
    pub fn supported_features(&self) -> u32 {
        match &self.platform {
            Platform::Actuator(a) => a.features(self.command_topic.is_some()),
            Platform::Climate(c) => c.features(),
            Platform::Vacuum(v) => v.features,
            Platform::Light(l) => l.features,
            _ => 0,
        }
    }

    /// `Entity.name`: the configured name (`None` for `name: null`), else
    /// the device class's name, else the platform's default.
    pub fn entity_name(&self) -> Option<String> {
        match &self.name {
            Name::Some(n) => Some(n.clone()),
            Name::Null => None,
            Name::Unset => {
                if self.basic().is_some() {
                    return Some("MQTT LightEntity".into());
                }
                if self.light().is_some_and(|l| l.templates().is_some()) {
                    return Some("MQTT Template Light".into());
                }
                let table = match self.domain {
                    Domain::Event => tables::EVENT_NAMES,
                    Domain::Sensor => tables::SENSOR_NAMES,
                    Domain::BinarySensor => tables::BINARY_SENSOR_NAMES,
                    // `_default_to_device_class_name` is false.
                    Domain::Button => tables::BUTTON_NAMES,
                    Domain::Number => tables::NUMBER_NAMES,
                    Domain::Climate
                    | Domain::Vacuum
                    | Domain::Notify
                    | Domain::Select
                    | Domain::Scene
                    | Domain::Switch
                    | Domain::Light
                    | Domain::Lock
                    | Domain::Cover
                    | Domain::Fan => {
                        return Some(self.domain.default_name().to_owned());
                    }
                };
                // `_default_to_device_class_name`: a sensor's `enum` class
                // doesn't name it.
                match self.device_class().filter(|dc| *dc != "enum") {
                    Some(dc) => table
                        .binary_search_by(|(k, _)| k.cmp(&dc))
                        .ok()
                        .map(|i| table[i].1.to_owned()),
                    None => Some(self.domain.default_name().to_owned()),
                }
            }
        }
    }

    /// A light's capabilities, with the features it has now (they only
    /// grow when its config changes, as HA's `|=`).
    pub fn light_caps(&self, features: u32) -> Option<crate::light::Capabilities> {
        let l = self.light()?;
        Some(crate::light::Capabilities {
            modes: l.modes.clone(),
            features,
            effect_list: l.effect_list.clone(),
        })
    }

    /// `capability_attributes` for states and the entity registry.
    pub fn capabilities(&self) -> Option<Map<String, Value>> {
        self.capabilities_with(self.supported_features())
    }

    /// [`Config::capabilities`] with a light's features as they are now.
    pub fn capabilities_with(&self, features: u32) -> Option<Map<String, Value>> {
        match &self.platform {
            Platform::Climate(c) => return Some(c.capabilities(c.system_unit())),
            Platform::Vacuum(v) => return v.capabilities(),
            Platform::Event { types, .. } => {
                return Some(Map::from_iter([(
                    "event_types".into(),
                    serde_json::json!(types),
                )]));
            }
            Platform::Select(options) => {
                return Some(Map::from_iter([(
                    "options".into(),
                    serde_json::json!(options.as_ref()),
                )]));
            }
            // FanEntity.capability_attributes returns `{"preset_modes": ...}`
            // when SET_SPEED or PRESET_MODE is supported, else `{}`.
            Platform::Actuator(a) if self.domain == Domain::Fan => {
                if let Actuator::Fan(f) = a.as_ref() {
                    return Some(f.capabilities(self.command_topic.is_some()));
                }
                return Some(Map::new());
            }
            Platform::Number(n) => return Some(n.capabilities()),
            _ => {}
        }
        if let (Some(l), Some(caps)) = (self.light(), self.light_caps(features)) {
            let state = crate::light::LightState {
                min_color_temp_kelvin: l.min_kelvin,
                max_color_temp_kelvin: l.max_kelvin,
                ..Default::default()
            };
            return Some(crate::light::attributes(&caps, &state, false));
        }
        let Platform::Sensor {
            state_class,
            options,
            ..
        } = &self.platform
        else {
            return None;
        };
        let mut m = Map::new();
        if let Some(sc) = state_class {
            m.insert("state_class".into(), Value::from(sc.as_str()));
        }
        if let Some(o) = options {
            m.insert("options".into(), Value::from(o.clone()));
        }
        (!m.is_empty()).then_some(m)
    }
}

pub(super) fn optional_float(p: &Map<String, Value>, key: &str) -> Result<Option<f64>, String> {
    p.get(key)
        .map(|v| {
            match v {
                Value::String(s) => crate::num::py_float_str(s),
                Value::Bool(b) => Some(f64::from(*b)),
                _ => v.as_f64(),
            }
            .filter(|f| f.is_finite())
            .ok_or_else(|| at(key, "expected float".into()))
        })
        .transpose()
}

/// `number.py`'s DISCOVERY_SCHEMA and validate_config.
fn number(p: &Map<String, Value>) -> Result<Platform, String> {
    let float = |key, default| optional_float(p, key).map(|n| n.unwrap_or(default));
    let min = float("min", crate::number::DEFAULT_MIN_VALUE)?;
    let max = float("max", crate::number::DEFAULT_MAX_VALUE)?;
    let step = float("step", crate::number::DEFAULT_STEP)?;
    if min > max {
        return Err("max must be >= min".into());
    }
    if step < 0.001 {
        return Err(at("step", "value must be at least 0.001".into()));
    }
    let mode = match p.get("mode") {
        None => "auto",
        Some(Value::String(s)) if matches!(s.as_str(), "auto" | "box" | "slider") => s,
        _ => return Err(at("mode", "expected NumberMode".into())),
    };
    let unit = p
        .get("unit_of_measurement")
        .filter(|v| !v.is_null())
        .map(cv_string)
        .transpose()?
        .map(|u| {
            tables::AMBIGUOUS_UNITS
                .iter()
                .find(|(from, _)| *from == u)
                .map_or(u, |(_, to)| (*to).to_owned())
        });
    Ok(Platform::Number(Arc::new(super::controls::Number {
        device_class: device_class(p.get("device_class"), tables::NUMBER_CLASSES)?,
        unit,
        min,
        max,
        step,
        mode: mode.to_owned(),
        reset: p
            .get("payload_reset")
            .map(cv_string)
            .transpose()?
            .unwrap_or_else(|| "None".into()),
        convert_to: None,
    })))
}

/// `sensor.py`'s schema and `validate_sensor_state_and_device_class_config`.
fn sensor(p: &Map<String, Value>) -> Result<Platform, String> {
    let device_class = device_class(p.get("device_class"), tables::SENSOR_CLASSES)?;
    let state_class = match p.get("state_class") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = cv_string(v)
                .map_err(|e| at("state_class", e))?
                .to_lowercase();
            if tables::STATE_CLASSES.binary_search(&s.as_str()).is_err() {
                return Err(at(
                    "state_class",
                    format!("expected {s} to be a valid class"),
                ));
            }
            Some(s)
        }
    };
    if p.contains_key("last_reset_value_template") && state_class.as_deref() != Some("total") {
        return Err(format!(
            "The option `last_reset_value_template` cannot be used together with state class \
             `{}`",
            state_class.as_deref().unwrap_or("None")
        ));
    }
    let mut unit = match p.get("unit_of_measurement") {
        None | Some(Value::Null) => None,
        Some(v) => Some(cv_string(v).map_err(|e| at("unit_of_measurement", e))?),
    };
    if unit.as_deref().is_some_and(|u| u.trim().is_empty()) {
        unit = None;
    }
    let options = match p.get("options") {
        None => None,
        Some(v) => Some(
            list(v)
                .into_iter()
                .map(cv_string)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| at("options", e))?,
        ),
    };
    if let Some(o) = &options {
        if o.is_empty() {
            return Err("An empty options list is not allowed".into());
        }
        if state_class.is_some() || unit.is_some() {
            return Err(
                "Specifying `options` is not allowed together with the `state_class` or \
                        `unit_of_measurement` option"
                    .into(),
            );
        }
        if device_class.as_deref() != Some("enum") {
            return Err(format!(
                "The option `options` must be used together with device class `enum`, got \
                 `device_class` '{}'",
                device_class.as_deref().unwrap_or("None")
            ));
        }
    }
    if let Some(sc) = &state_class
        && let Some((_, units)) = tables::STATE_CLASS_UNITS.iter().find(|(c, _)| c == sc)
        && !units.contains(&unit.as_deref().unwrap_or(""))
    {
        return Err(format!(
            "The unit of measurement '{}' is not valid together with state class '{sc}'",
            unit.as_deref().unwrap_or("None")
        ));
    }
    if let Some(u) = &unit {
        let mapped = tables::AMBIGUOUS_UNITS
            .iter()
            .find(|(from, _)| from == u)
            .map(|(_, to)| (*to).to_owned());
        if let Some(m) = mapped {
            unit = Some(m);
        }
    }
    if let (Some(u), Some(dc)) = (&unit, &device_class)
        && let Some((_, units)) = tables::DEVICE_CLASS_UNITS.iter().find(|(c, _)| c == dc)
        && !units.contains(&u.as_str())
    {
        return Err(format!(
            "The unit of measurement `{u}` is not valid together with device class `{dc}`"
        ));
    }
    let precision = match p.get("suggested_display_precision") {
        None => None,
        Some(v) => Some(positive_int(v).map_err(|e| at("suggested_display_precision", e))?),
    };
    Ok(Platform::Sensor {
        device_class,
        state_class,
        unit,
        precision,
        options,
    })
}

/// `_numeric_state_expected`.
pub fn numeric_expected(
    device_class: Option<&str>,
    state_class: Option<&str>,
    unit: Option<&str>,
    precision: Option<u64>,
) -> bool {
    if device_class.is_some_and(|dc| tables::NON_NUMERIC_SENSOR_CLASSES.contains(&dc)) {
        return false;
    }
    if state_class.is_some() || unit.is_some() || precision.is_some() {
        return true;
    }
    device_class.is_some()
}

/// `_get_adjusted_display_precision` for a sensor that shows its own
/// unit: the integration's precision, else the device class's.
pub fn display_precision(
    device_class: Option<&str>,
    unit: Option<&str>,
    given: Option<u64>,
) -> Option<u64> {
    let (Some(dc), Some(unit), None) = (device_class, unit, given) else {
        return given;
    };
    tables::UNIT_PRECISION
        .iter()
        .find(|(c, u, _)| *c == dc && *u == unit)
        .map(|(_, _, p)| u64::from(*p))
}

/// HA's `MQTT_ATTRIBUTES_BLOCKED`, and the sensor's own
/// (`last_reset`, `state_class`).
pub fn attribute_blocked(domain: Domain, key: &str) -> bool {
    const BLOCKED: [&str; 18] = [
        "assumed_state",
        "available",
        "device_class",
        "device_info",
        "entity_category",
        "entity_id",
        "entity_picture",
        "entity_registry_enabled_default",
        "extra_state_attributes",
        "force_update",
        "friendly_name",
        "group_entities",
        "icon",
        "should_poll",
        "state",
        "supported_features",
        "unique_id",
        "unit_of_measurement",
    ];
    BLOCKED.contains(&key)
        || (domain == Domain::Climate
            && matches!(
                key,
                "current_humidity"
                    | "current_temperature"
                    | "fan_mode"
                    | "fan_modes"
                    | "humidity"
                    | "hvac_action"
                    | "hvac_modes"
                    | "max_humidity"
                    | "max_temp"
                    | "min_humidity"
                    | "min_temp"
                    | "preset_mode"
                    | "preset_modes"
                    | "swing_mode"
                    | "swing_modes"
                    | "swing_horizontal_mode"
                    | "swing_horizontal_modes"
                    | "target_temp_high"
                    | "target_temp_low"
                    | "target_temp_step"
                    | "temperature"
            ))
        || (domain == Domain::Vacuum && key == "fan_speed")
        || (domain == Domain::Event && matches!(key, "event_type" | "event_types"))
        || (domain == Domain::Sensor && matches!(key, "last_reset" | "state_class"))
        || (domain == Domain::Lock && matches!(key, "changed_by" | "code_format"))
        || (domain == Domain::Cover && matches!(key, "current_position" | "current_tilt_position"))
        || (domain == Domain::Fan
            && matches!(
                key,
                "direction"
                    | "oscillating"
                    | "percentage_step"
                    | "percentage"
                    | "preset_mode"
                    | "preset_modes"
            ))
        || (domain == Domain::Select && key == "options")
        || (domain == Domain::Number && matches!(key, "min" | "max" | "step"))
        || (domain == Domain::Light && LIGHT_BLOCKED.contains(&key))
}

/// `MQTT_LIGHT_ATTRIBUTES_BLOCKED`.
const LIGHT_BLOCKED: [&str; 13] = [
    "brightness",
    "color_mode",
    "color_temp_kelvin",
    "effect",
    "effect_list",
    "hs_color",
    "max_color_temp_kelvin",
    "min_color_temp_kelvin",
    "rgb_color",
    "rgbw_color",
    "rgbww_color",
    "supported_color_modes",
    "xy_color",
];

/// `SwitchDeviceClass`'s values, sorted.
const SWITCH_CLASSES: &[&str] = &["outlet", "switch"];

/// `DEFAULT_MIN_KELVIN` and `DEFAULT_MAX_KELVIN`.
const DEFAULT_MIN_KELVIN: i64 = 2000;
const DEFAULT_MAX_KELVIN: i64 = 6535;

/// A light's `schema` (`MQTT_LIGHT_SCHEMA_SCHEMA`): `basic` unless given.
pub fn light_schema(p: &Map<String, Value>) -> Result<String, String> {
    let Some(v) = p.get("schema") else {
        return Ok("basic".into());
    };
    let s = cv_string(v).map_err(|e| at("schema", e))?.to_lowercase();
    match s.as_str() {
        "basic" | "json" | "template" => Ok(s),
        _ => Err(at(
            "schema",
            format!("value must be one of ['basic', 'json', 'template'], got {s}"),
        )),
    }
}

/// `_setup_from_config` in components/mqtt/light/schema_*.py.
fn light_config(p: &Map<String, Value>) -> Result<LightConfig, String> {
    let bool_or = |k: &str, default: bool| -> Result<bool, String> {
        p.get(k)
            .map_or(Ok(default), |v| cv_boolean(v).map_err(|e| at(k, e)))
    };
    let schema = match light_schema(p)?.as_str() {
        "basic" => LightSchema::Basic(super::basic::Basic::parse(
            p,
            bool_or("optimistic", false)?,
        )?),
        "template" => LightSchema::Template(super::template_light::TemplateLight::parse(p)?),
        _ => LightSchema::Json,
    };
    let scale = |k: &str| -> Result<i64, String> {
        if matches!(schema, LightSchema::Template(_)) {
            return Ok(255);
        }
        match p.get(k) {
            None => Ok(255),
            Some(v) => match coerce_int(v).map_err(|e| at(k, e))? {
                n if n >= 1 => Ok(n),
                _ => Err(at(k, "value must be at least 1".into())),
            },
        }
    };
    let int = |k: &str| -> Result<Option<u64>, String> {
        p.get(k)
            .map(|v| positive_int(v).map_err(|e| at(k, e)))
            .transpose()
    };
    let effect_list = match p.get("effect_list") {
        None => None,
        Some(v) => Some(
            list(v)
                .into_iter()
                .map(cv_string)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| at("effect_list", e))?,
        ),
    };
    let modes = match (&schema, p.get("supported_color_modes")) {
        (LightSchema::Basic(b), _) => Some(b.modes()?),
        (LightSchema::Template(t), _) => Some(t.modes()),
        (LightSchema::Json, None) => None,
        (LightSchema::Json, Some(v)) => {
            let mut found = Vec::new();
            for m in list(v) {
                let name = m.as_str().unwrap_or_default();
                let Some(mode) = ColorMode::parse(name) else {
                    return Err(at(
                        "supported_color_modes",
                        format!("value must be one of the colour modes, got {m}"),
                    ));
                };
                if found.contains(&mode) {
                    return Err(at(
                        "supported_color_modes",
                        "contains duplicate items".into(),
                    ));
                }
                found.push(mode);
            }
            let has = |m: ColorMode| found.contains(&m);
            let color = found.iter().any(|m| {
                matches!(
                    m,
                    ColorMode::Hs
                        | ColorMode::Xy
                        | ColorMode::Rgb
                        | ColorMode::Rgbw
                        | ColorMode::Rgbww
                )
            });
            // `valid_supported_color_modes`.
            if found.is_empty()
                || (has(ColorMode::Brightness) && found.len() > 1)
                || (has(ColorMode::Onoff) && found.len() > 1)
                || (has(ColorMode::White) && !color)
            {
                let mut names: Vec<&str> = found.iter().map(|m| m.as_str()).collect();
                names.sort_unstable();
                return Err(at(
                    "supported_color_modes",
                    format!("Invalid supported_color_modes {names:?}"),
                ));
            }
            Some(Modes::new(found))
        }
    };
    let json = matches!(schema, LightSchema::Json);
    let brightness = json && bool_or("brightness", false)?;
    let mireds = |k: &str| -> Result<Option<i64>, String> {
        Ok(int(k)?.filter(|m| *m > 0).map(|m| (1_000_000 / m) as i64))
    };
    let min_kelvin = match mireds("max_mireds")? {
        Some(k) => k,
        None => int("min_kelvin")?.map_or(DEFAULT_MIN_KELVIN, |k| k as i64),
    };
    let max_kelvin = match mireds("min_mireds")? {
        Some(k) => k,
        None => int("max_kelvin")?.map_or(DEFAULT_MAX_KELVIN, |k| k as i64),
    };
    let (modes, initial_mode) = match modes {
        Some(m) => {
            let initial = m.single().unwrap_or(ColorMode::Unknown);
            (m, initial)
        }
        None if brightness => (Modes::new([ColorMode::Brightness]), ColorMode::Brightness),
        None => (Modes::new([ColorMode::Onoff]), ColorMode::Onoff),
    };
    use crate::light::{FEATURE_EFFECT, FEATURE_FLASH, FEATURE_TRANSITION};
    let mut features = match &schema {
        LightSchema::Basic(_) => 0,
        LightSchema::Template(_) => FEATURE_FLASH | FEATURE_TRANSITION,
        LightSchema::Json => {
            let flash = if bool_or("flash", true)? {
                FEATURE_FLASH
            } else {
                0
            };
            let transition = if bool_or("transition", true)? {
                FEATURE_TRANSITION
            } else {
                0
            };
            flash | transition
        }
    };
    let effect = match &schema {
        LightSchema::Basic(b) => b.sends(super::basic::Field::Effect),
        LightSchema::Template(_) => effect_list.is_some(),
        LightSchema::Json => bool_or("effect", false)?,
    };
    if effect {
        features |= FEATURE_EFFECT;
    }
    Ok(LightConfig {
        brightness,
        brightness_scale: scale("brightness_scale")?,
        color_temp_kelvin: bool_or("color_temp_kelvin", false)?,
        effect_list,
        flash_time_long: if !json {
            0
        } else {
            int("flash_time_long")?.unwrap_or(10)
        },
        flash_time_short: if !json {
            0
        } else {
            int("flash_time_short")?.unwrap_or(2)
        },
        white_scale: scale("white_scale")?,
        schema,
        min_kelvin,
        max_kelvin,
        modes,
        initial_mode,
        features,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cfg(domain: Domain, v: Value) -> Result<Config, String> {
        Config::parse(domain, v.as_object().unwrap())
    }

    #[test]
    fn invalid_actuator_configs_are_rejected() {
        for config in [
            json!({"set_position_topic": "shade/set_pos"}),
            json!({"position_template": "{{ value }}"}),
            json!({"set_position_template": "{{ value }}"}),
            json!({"tilt_command_template": "{{ value }}"}),
            json!({"tilt_status_template": "{{ value }}"}),
            json!({"tilt_min": 50, "tilt_max": 50}),
        ] {
            assert!(cfg(Domain::Cover, config).is_err());
        }
        for config in [
            json!({"command_topic": "fan/set", "speed_range_min": 0}),
            json!({"command_topic": "fan/set", "speed_range_min": 5, "speed_range_max": 5}),
            json!({"command_topic": "fan/set", "preset_mode_command_topic": "fan/preset"}),
            json!({"command_topic": "fan/set", "preset_modes": ["auto"]}),
            json!({"command_topic": "fan/set", "preset_mode_command_topic": "fan/preset", "preset_modes": ["None", "auto"]}),
        ] {
            assert!(cfg(Domain::Fan, config).is_err());
        }
        assert!(
            cfg(
                Domain::Lock,
                json!({"command_topic":"gate/set", "code_format":"["})
            )
            .is_err()
        );
    }

    #[test]
    fn strings_are_pythons() {
        assert_eq!(cv_string(&json!(false)).unwrap(), "False");
        assert_eq!(cv_string(&json!(21.5)).unwrap(), "21.5");
        assert_eq!(cv_string(&json!(3)).unwrap(), "3");
        assert_eq!(cv_string(&json!(1e16)).unwrap(), "1e+16");
    }

    #[test]
    fn names_come_from_the_device_class_or_the_platform() {
        let c = cfg(
            Domain::Sensor,
            json!({"state_topic": "t", "device_class": "atmospheric_pressure",
                                           "unit_of_measurement": "hPa"}),
        )
        .unwrap();
        assert_eq!(c.entity_name().as_deref(), Some("Atmospheric pressure"));
        let c = cfg(Domain::Sensor, json!({"state_topic": "t"})).unwrap();
        assert_eq!(c.entity_name().as_deref(), Some("MQTT Sensor"));
        let c = cfg(
            Domain::BinarySensor,
            json!({"state_topic": "t", "name": null}),
        )
        .unwrap();
        assert_eq!(c.entity_name(), None);
        let c = cfg(
            Domain::BinarySensor,
            json!({"state_topic": "t", "device_class": "door"}),
        )
        .unwrap();
        assert_eq!(c.entity_name().as_deref(), Some("Door"));
    }

    #[test]
    fn the_schema_refuses_what_has_does() {
        assert!(cfg(Domain::Sensor, json!({})).is_err());
        assert!(cfg(Domain::Sensor, json!({"state_topic": "a/+b"})).is_err());
        assert!(
            cfg(
                Domain::Sensor,
                json!({"state_topic": "t", "device_class": "nope"})
            )
            .is_err()
        );
        assert!(
            cfg(
                Domain::Sensor,
                json!({"state_topic": "t", "device_class": "temperature",
                                           "unit_of_measurement": "hPa"})
            )
            .is_err()
        );
        assert!(
            cfg(
                Domain::Sensor,
                json!({"state_topic": "t", "options": ["a"]})
            )
            .is_err()
        );
        assert!(
            cfg(
                Domain::Sensor,
                json!({"state_topic": "t", "device": {"name": "x"}})
            )
            .is_err()
        );
        assert!(
            cfg(
                Domain::Sensor,
                json!({"state_topic": "t", "value_template": "{{ x"})
            )
            .is_err()
        );
        // `message_expiry_interval` coerces a period's strings, as
        // `cv.time_period_dict` does.
        let c = cfg(
            Domain::Sensor,
            json!({"state_topic": "t", "message_expiry_interval": {"seconds": "30"}}),
        )
        .unwrap();
        assert_eq!(c.expiry, Some(30));
        // Unknown keys are dropped, not refused.
        assert!(cfg(Domain::Sensor, json!({"state_topic": "t", "whatever": 1})).is_ok());
        // An empty unit is no unit.
        let c = cfg(
            Domain::Sensor,
            json!({"state_topic": "t", "unit_of_measurement": " "}),
        )
        .unwrap();
        assert!(matches!(c.platform, Platform::Sensor { unit: None, .. }));
    }

    #[test]
    fn switches_and_lights_take_their_platforms_defaults() {
        // A switch isn't named by its device class.
        let c = cfg(
            Domain::Switch,
            json!({"command_topic": "c", "device_class": "OUTLET"}),
        )
        .unwrap();
        assert_eq!(c.entity_name().as_deref(), Some("MQTT Switch"));
        assert_eq!(c.device_class(), Some("outlet"));
        assert!(c.optimistic());
        assert!(cfg(Domain::Switch, json!({"state_topic": "s"})).is_err());
        assert!(cfg(Domain::Switch, json!({"command_topic": "c/+"})).is_err());
        let c = cfg(
            Domain::Light,
            json!({"schema": "json", "command_topic": "c", "state_topic": "s",
                   "max_mireds": 454, "min_mireds": 158, "effect": true,
                   "supported_color_modes": ["xy", "color_temp"]}),
        )
        .unwrap();
        assert_eq!(c.entity_name().as_deref(), Some("MQTT JSON Light"));
        assert!(!c.optimistic());
        let l = c.light().unwrap();
        assert_eq!((l.min_kelvin, l.max_kelvin), (2202, 6329));
        assert_eq!(l.initial_mode, ColorMode::Unknown);
        assert_eq!(l.features, 44);
        assert_eq!(
            Value::Object(c.capabilities().unwrap()),
            json!({"min_color_temp_kelvin": 2202, "max_color_temp_kelvin": 6329,
                   "effect_list": null, "supported_color_modes": ["color_temp", "xy"]})
        );
        // No modes: brightness, else on/off.
        let l = |v: Value| cfg(Domain::Light, v).map(|c| c.light().unwrap().clone());
        let b = l(json!({"schema": "json", "command_topic": "c", "brightness": true})).unwrap();
        assert_eq!(b.initial_mode, ColorMode::Brightness);
        let o = l(
            json!({"schema": "json", "command_topic": "c", "flash": false,
                         "transition": false}),
        )
        .unwrap();
        assert_eq!((o.initial_mode, o.features), (ColorMode::Onoff, 0));
        // `valid_supported_color_modes`.
        for bad in [
            json!([]),
            json!(["onoff", "xy"]),
            json!(["white"]),
            json!(["xy", "xy"]),
        ] {
            let v = json!({"schema": "json", "command_topic": "c", "supported_color_modes": bad});
            assert!(l(v).is_err());
        }
        assert!(l(json!({"schema": "json", "command_topic": "c", "brightness_scale": 0})).is_err());
        assert_eq!(
            light_schema(json!({}).as_object().unwrap()).unwrap(),
            "basic"
        );
        assert!(light_schema(json!({"schema": "other"}).as_object().unwrap()).is_err());
    }

    #[test]
    fn precision_follows_the_device_class_unit() {
        assert_eq!(
            display_precision(Some("temperature"), Some("°C"), None),
            Some(1)
        );
        assert_eq!(
            display_precision(Some("atmospheric_pressure"), Some("hPa"), None),
            Some(2)
        );
        assert_eq!(display_precision(Some("humidity"), Some("%"), None), None);
        assert_eq!(
            display_precision(Some("humidity"), Some("%"), Some(3)),
            Some(3)
        );
        assert_eq!(display_precision(None, Some("%"), Some(3)), Some(3));
        assert_eq!(display_precision(None, Some("%"), None), None);
    }
}
