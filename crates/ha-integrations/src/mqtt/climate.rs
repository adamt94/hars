//! Single-setpoint MQTT thermostats (components/mqtt/climate.py).
//! The five report fields can share one topic. Each writable field
//! independently chooses feedback or optimistic state. No RestoreEntity.
use super::entity::{at, cv_string, list, template, valid_publish_topic, valid_subscribe_topic};
use crate::climate::{self, Precision, Temp, feature as f};
use ha_core::template::Template;
use serde_json::{Map, Value, json};
use smol_str::SmolStr;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Action,
    Mode,
    Fan,
    Current,
    Target,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Mode(SmolStr),
    Fan(SmolStr),
    Power(bool),
    Target(f64),
}

pub struct Channel {
    pub topic: Option<String>,
    pub template: Option<Arc<Template>>,
}

pub struct Config {
    reports: [Channel; 5],
    pub power: Channel,
    mode: Channel,
    fan: Channel,
    target: Channel,
    on: String,
    off: String,
    pub modes: Vec<String>,
    pub fans: Vec<String>,
    min: Option<f64>,
    max: Option<f64>,
    initial: Option<f64>,
    step: f64,
    precision: Option<Precision>,
    unit: Option<&'static str>,
    home: Option<tokio::sync::watch::Receiver<Arc<ha_core::config::CoreConfig>>>,
}

#[derive(Default)]
pub struct State {
    pub display_unit: &'static str,
    pub mode: Option<SmolStr>,
    fan: Option<SmolStr>,
    action: Option<SmolStr>,
    current: Option<f64>,
    target: Option<f64>,
}

impl Config {
    pub fn parse(p: &Map<String, Value>) -> Result<Self, String> {
        let channel = |base: &str, command: bool| -> Result<Channel, String> {
            let key = format!("{base}_topic");
            let topic = p
                .get(&key)
                .map(cv_string)
                .transpose()
                .map_err(|e| at(&key, e))?;
            if let Some(t) = &topic {
                if command {
                    valid_publish_topic(t)
                } else {
                    valid_subscribe_topic(t)
                }
                .map_err(|e| at(&key, e))?;
            }
            Ok(Channel {
                topic,
                template: p
                    .get(&format!("{base}_template"))
                    .map(template)
                    .transpose()?,
            })
        };
        let strings = |key: &str, defaults: &[&str]| -> Result<Vec<String>, String> {
            match p.get(key) {
                Some(v) => list(v).into_iter().map(cv_string).collect(),
                None => Ok(defaults.iter().map(|s| (*s).into()).collect()),
            }
        };
        let float = |key| super::entity::optional_float(p, key);
        Ok(Self {
            reports: [
                channel("action", false)?,
                channel("mode_state", false)?,
                channel("fan_mode_state", false)?,
                channel("current_temperature", false)?,
                channel("temperature_state", false)?,
            ],
            mode: channel("mode_command", true)?,
            power: channel("power_command", true)?,
            fan: channel("fan_mode_command", true)?,
            target: channel("temperature_command", true)?,
            on: p
                .get("payload_on")
                .map_or_else(|| Ok("ON".into()), cv_string)?,
            off: p
                .get("payload_off")
                .map_or_else(|| Ok("OFF".into()), cv_string)?,
            modes: strings("modes", &["auto", "off", "cool", "heat", "dry", "fan_only"])?,
            fans: strings("fan_modes", &["auto", "low", "medium", "high"])?,
            initial: float("initial")?,
            min: float("min_temp")?,
            max: float("max_temp")?,
            step: float("temp_step")?.unwrap_or(1.0),
            precision: match float("precision")? {
                None => None,
                Some(0.1) => Some(Precision::Tenths),
                Some(0.5) => Some(Precision::Halves),
                Some(1.0) => Some(Precision::Whole),
                _ => return Err(at("precision", "value must be one of [0.1, 0.5, 1]".into())),
            },
            unit: match p.get("temperature_unit") {
                None => None,
                Some(v) => match v.as_str() {
                    Some("F" | "f") => Some("°F"),
                    Some("C" | "c") => Some("°C"),
                    _ => {
                        return Err(at(
                            "temperature_unit",
                            "invalid temperature unit (expected C or F)".into(),
                        ));
                    }
                },
            },
            home: None,
        })
    }

    // _setup_from_config only assigns these overrides when present.
    pub fn keep_overrides(&mut self, old: &Self) {
        self.min = self.min.or(old.min);
        self.max = self.max.or(old.max);
        self.precision = self.precision.or(old.precision);
    }

    pub fn topics(&self) -> impl Iterator<Item = (Field, &String)> {
        use Field::*;
        [Action, Mode, Fan, Current, Target]
            .into_iter()
            .filter_map(|field| Some((field, self.report(field).topic.as_ref()?)))
    }
    pub fn report(&self, field: Field) -> &Channel {
        &self.reports[field as usize]
    }
    pub fn features(&self) -> u32 {
        let mut features = f::TURN_ON | f::TURN_OFF;
        if self.target.topic.is_some() || self.report(Field::Target).topic.is_some() {
            features |= f::TARGET_TEMPERATURE;
        }
        if self.fan.topic.is_some() || self.report(Field::Fan).topic.is_some() {
            features |= f::FAN_MODE;
        }
        features
    }
    // _setup_from_config fixes the device unit once, even when it
    // defaults to the home's unit. Service inputs follow live settings.
    pub fn setup_units(&mut self, hass: &ha_core::Hass) {
        self.home = Some(hass.watch_config());
        self.unit = Some(self.unit.unwrap_or_else(|| self.system_unit()));
    }

    pub fn system_unit(&self) -> &'static str {
        self.home.as_ref().map_or("°C", |home| {
            crate::sensor::temperature_unit(&home.borrow())
        })
    }

    fn unit(&self) -> &str {
        self.unit.unwrap_or("°C")
    }
    fn default_temp(&self, celsius: i64) -> Temp {
        if self.unit() == "°F" {
            Temp::Float(super::controls::convert(celsius as f64, "°F"))
        } else {
            Temp::Int(celsius)
        }
    }
    pub fn bounds(&self) -> (Temp, Temp) {
        (
            self.min
                .map(Temp::Float)
                .unwrap_or_else(|| self.default_temp(climate::DEFAULT_MIN_TEMP)),
            self.max
                .map(Temp::Float)
                .unwrap_or_else(|| self.default_temp(climate::DEFAULT_MAX_TEMP)),
        )
    }
    pub fn native(&self, t: f64) -> f64 {
        if self.unit() == self.system_unit() {
            t
        } else {
            super::controls::convert(t, self.unit())
        }
    }
    fn display(&self, t: Option<Temp>, system: &str) -> Value {
        let precision = self.precision.unwrap_or(if system == "°F" {
            Precision::Whole
        } else {
            Precision::Tenths
        });
        let t = t.map(|t| {
            if self.unit() == system {
                t
            } else {
                Temp::Float(super::controls::convert(t.get(), system))
            }
        });
        climate::display_temp(t, precision)
    }
    pub fn capabilities(&self, system: &str) -> Map<String, Value> {
        let (min, max) = self.bounds();
        let mut a = Map::from_iter([
            ("hvac_modes".into(), json!(self.modes)),
            ("min_temp".into(), self.display(Some(min), system)),
            ("max_temp".into(), self.display(Some(max), system)),
        ]);
        if self.step != 0.0 {
            a.insert("target_temp_step".into(), json!(self.step));
        }
        if self.features() & f::FAN_MODE != 0 {
            a.insert("fan_modes".into(), json!(self.fans));
        }
        a
    }
    pub fn attributes(&self, s: &State, a: &mut Map<String, Value>) {
        a.insert(
            "current_temperature".into(),
            self.display(s.current.map(Temp::Float), s.display_unit),
        );
        let features = self.features();
        if features & f::TARGET_TEMPERATURE != 0 {
            a.insert(
                "temperature".into(),
                self.display(s.target.map(Temp::Float), s.display_unit),
            );
        }
        if features & f::FAN_MODE != 0 {
            a.insert("fan_mode".into(), json!(s.fan.as_deref()));
        }
        if let Some(action) = &s.action {
            a.insert("hvac_action".into(), json!(action.as_str()));
        }
    }
    pub fn channel(&self, cmd: &Command) -> &Channel {
        match cmd {
            Command::Mode(_) => &self.mode,
            Command::Fan(_) => &self.fan,
            Command::Target(_) => &self.target,
            Command::Power(_) => &self.power,
        }
    }
    pub fn payload(&self, cmd: &Command) -> SmolStr {
        match cmd {
            Command::Mode(mode) | Command::Fan(mode) => mode.clone(),
            Command::Target(t) => ha_core::py::repr_float(*t).into(),
            Command::Power(on) => SmolStr::new(if *on { &self.on } else { &self.off }),
        }
    }
}

impl State {
    pub fn configure(&mut self, c: &Config, optimistic: bool) {
        self.display_unit = c.system_unit();
        if optimistic || c.report(Field::Mode).topic.is_none() {
            self.mode = Some("off".into());
        }
        if optimistic || c.report(Field::Fan).topic.is_none() {
            self.fan = Some("low".into());
        }
        if optimistic || c.report(Field::Target).topic.is_none() {
            self.target = Some(c.initial.unwrap_or_else(|| c.default_temp(21).get()));
        }
    }
    pub fn update(&mut self, c: &Config, field: Field, value: &str) -> bool {
        let clear = value == "None";
        let slot = match field {
            Field::Current | Field::Target => {
                let slot = if field == Field::Current {
                    &mut self.current
                } else {
                    &mut self.target
                };
                if clear {
                    return slot.take().is_some();
                }
                if value.is_empty() {
                    return false;
                }
                let Some(next) = value
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .or_else(|| crate::num::py_float_str(value))
                    .filter(|t| t.is_finite())
                else {
                    let key = if field == Field::Current {
                        "current_temperature_template"
                    } else {
                        "temperature_state_template"
                    };
                    tracing::error!("Could not parse {key} from {value}");
                    return false;
                };
                return slot.replace(next) != Some(next);
            }
            Field::Action => {
                if !clear
                    && !matches!(
                        value,
                        "cooling"
                            | "defrosting"
                            | "drying"
                            | "fan"
                            | "heating"
                            | "idle"
                            | "off"
                            | "preheating"
                    )
                {
                    if !value.is_empty() {
                        tracing::warn!(
                            "Invalid ['cooling', 'defrosting', 'drying', 'fan', 'heating', 'idle', 'off', 'preheating'] action: {value}"
                        );
                    }
                    return false;
                }
                &mut self.action
            }
            Field::Mode | Field::Fan => {
                let (key, modes, slot) = if field == Field::Mode {
                    ("modes", &c.modes, &mut self.mode)
                } else {
                    ("fan_modes", &c.fans, &mut self.fan)
                };
                if !clear && !modes.iter().any(|m| m == value) {
                    tracing::warn!("Invalid {key} mode: {value}");
                    return false;
                }
                // ClimateEntity.state also validates configured strings as HVACMode.
                if !clear && field == Field::Mode && !climate::HVAC_MODES.contains(&value) {
                    tracing::error!("'{value}' is not a valid HVACMode");
                    return false;
                }
                slot
            }
        };
        if clear {
            return slot.take().is_some();
        }
        if slot.as_deref() == Some(value) {
            return false;
        }
        *slot = Some(value.into());
        true
    }

    // HA stages the temperature before publishing. A report during the
    // acknowledgement wait wins. Mode and fan are assigned after the wait.
    pub fn stage(&mut self, c: &Config, optimistic: bool, cmd: &Command) {
        if let Command::Target(t) = cmd
            && (optimistic || c.report(Field::Target).topic.is_none())
        {
            self.target = Some(*t);
        }
    }
    pub fn finish(&mut self, c: &Config, optimistic: bool, cmd: Command) -> bool {
        match cmd {
            Command::Mode(mode) if optimistic || c.report(Field::Mode).topic.is_none() => {
                self.mode = Some(mode)
            }
            Command::Fan(fan) if optimistic || c.report(Field::Fan).topic.is_none() => {
                self.fan = Some(fan)
            }
            Command::Power(false) if optimistic => self.mode = Some("off".into()),
            Command::Target(_) => return optimistic || c.report(Field::Target).topic.is_none(),
            _ => return false,
        }
        true
    }
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Climate")
            .field("modes", &self.modes)
            .finish_non_exhaustive()
    }
}
