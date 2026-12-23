//! `components/esphome/climate.py` (Home Assistant 2026.6.1).
//!
//! ESPHome always speaks °C. States, limits and service inputs are in the
//! home's unit, as HA's `climate` component converts them.

use super::client::Command;
use super::entity::{Link, fix_f32};
use super::proto::{ClimateCommand, ClimateInfo, ClimateState};
use crate::climate::{self, Climate, Precision, SetTemperature, Temp, feature};
use crate::light::BoxFuture;
use crate::num::round_int;
use crate::sensor::{from_celsius, system_unit};
use ha_core::{EntityId, Hass, ServiceError};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// `HVACMode`s, indexed by `ClimateMode`.
const MODES: [&str; 7] = [
    "off",
    "heat_cool",
    "cool",
    "heat",
    "fan_only",
    "dry",
    "auto",
];
/// HA's fan modes, indexed by `ClimateFanMode`.
const FAN_MODES: [&str; 10] = [
    "on", "off", "auto", "low", "medium", "high", "middle", "focus", "diffuse", "quiet",
];
/// Indexed by `ClimateSwingMode`.
const SWING_MODES: [&str; 4] = ["off", "both", "vertical", "horizontal"];
/// Indexed by `ClimatePreset`.
const PRESETS: [&str; 8] = [
    "none", "home", "away", "boost", "comfort", "eco", "sleep", "activity",
];

const MODE_COOL: u32 = 2;
const MODE_HEAT: u32 = 3;
const MODE_AUTO: u32 = 6;

/// `aioesphomeapi`'s `ClimateFeature`.
mod flag {
    pub const CURRENT_TEMPERATURE: u32 = 1;
    pub const TWO_POINT: u32 = 2;
    pub const REQUIRES_TWO_POINT: u32 = 4;
    pub const CURRENT_HUMIDITY: u32 = 8;
    pub const TARGET_HUMIDITY: u32 = 16;
    pub const ACTION: u32 = 32;
}

/// The name of a wire enum value; `None` for one `aioesphomeapi` doesn't
/// know.
fn name(names: &[&'static str], value: u32) -> Option<&'static str> {
    names.get(value as usize).copied()
}

fn value_of(names: &[&str], wanted: &str) -> Option<u32> {
    (0..)
        .zip(names)
        .find(|(_, n)| **n == wanted)
        .map(|(v, _)| v)
}

/// `HVACAction`, by `ClimateAction`. HA maps no `defrosting`.
fn action(value: u32) -> Option<&'static str> {
    match value {
        0 => Some("off"),
        2 => Some("cooling"),
        3 => Some("heating"),
        4 => Some("idle"),
        5 => Some("drying"),
        6 => Some("fan"),
        _ => None,
    }
}

/// What the entity's static info settles (`_on_static_info_update`).
pub(super) struct Spec {
    pub info: Box<ClimateInfo>,
    api_version: (u32, u32),
    flags: u32,
    /// `ClimateEntityFeature`.
    pub features: u32,
    precision: Precision,
    hvac_modes: Vec<&'static str>,
    fan_modes: Vec<String>,
    preset_modes: Vec<String>,
    swing_modes: Vec<String>,
}

impl Spec {
    pub fn new(info: Box<ClimateInfo>, api_version: (u32, u32)) -> Self {
        // `supported_feature_flags_compat`: booleans before API 1.13.
        let flags = if api_version >= (1, 13) {
            info.feature_flags
        } else {
            [
                (info.supports_current_temperature, flag::CURRENT_TEMPERATURE),
                (
                    info.supports_two_point_target_temperature,
                    flag::REQUIRES_TWO_POINT,
                ),
                (info.supports_current_humidity, flag::CURRENT_HUMIDITY),
                (info.supports_target_humidity, flag::TARGET_HUMIDITY),
                (info.supports_action, flag::ACTION),
            ]
            .iter()
            .filter(|(on, _)| *on)
            .fold(0, |all, (_, bit)| all | bit)
        };
        let step = match info.visual_current_temperature_step {
            0.0 => info.visual_target_temperature_step,
            step => step,
        };
        let step = fix_f32(step);
        let precision = if step >= 1.0 {
            Precision::Whole
        } else if step >= 0.5 {
            Precision::Halves
        } else {
            Precision::Tenths
        };
        let hvac_modes: Vec<&'static str> = info
            .supported_modes
            .iter()
            .filter_map(|&m| name(&MODES, m))
            .collect();
        let named = |names: &[&'static str], values: &[u32], custom: &[String]| {
            values
                .iter()
                .filter_map(|&v| name(names, v))
                .map(str::to_owned)
                .chain(custom.iter().cloned())
                .collect::<Vec<String>>()
        };
        let fan_modes = named(
            &FAN_MODES,
            &info.supported_fan_modes,
            &info.supported_custom_fan_modes,
        );
        // `supported_presets_compat`.
        let legacy_presets: &[u32] = if info.legacy_supports_away {
            &[1, 2]
        } else {
            &[]
        };
        let presets = if api_version < (1, 5) {
            legacy_presets
        } else {
            &info.supported_presets
        };
        let preset_modes = named(&PRESETS, presets, &info.supported_custom_presets);
        let swing_modes = named(&SWING_MODES, &info.supported_swing_modes, &[]);

        let mut features = 0;
        if flags & flag::TARGET_HUMIDITY != 0 {
            features |= feature::TARGET_HUMIDITY;
        }
        if flags & flag::REQUIRES_TWO_POINT != 0 {
            features |= feature::TARGET_TEMPERATURE_RANGE;
        } else {
            features |= feature::TARGET_TEMPERATURE;
            if flags & flag::TWO_POINT != 0 {
                features |= feature::TARGET_TEMPERATURE_RANGE;
            }
        }
        if !preset_modes.is_empty() {
            features |= feature::PRESET_MODE;
        }
        if !fan_modes.is_empty() {
            features |= feature::FAN_MODE;
        }
        if !swing_modes.is_empty() {
            features |= feature::SWING_MODE;
        }
        if hvac_modes.len() > 1 && hvac_modes.contains(&"off") {
            features |= feature::TURN_OFF | feature::TURN_ON;
        }
        Self {
            info,
            api_version,
            flags,
            features,
            precision,
            hvac_modes,
            fan_modes,
            preset_modes,
            swing_modes,
        }
    }

    /// `show_temp`: a device temperature in the home's `unit`, rounded.
    fn show(&self, celsius: f32, unit: &str) -> Value {
        let t = fix_f32(celsius);
        if !t.is_finite() {
            return Value::Null;
        }
        climate::display_temp(Some(Temp::Float(from_celsius(t, unit))), self.precision)
    }

    fn min_max_humidity(&self) -> (i64, i64) {
        (
            round_int(f64::from(self.info.visual_min_humidity)),
            round_int(f64::from(self.info.visual_max_humidity)),
        )
    }

    /// `capability_attributes`: also the registry row's `capabilities`.
    pub fn capabilities(&self, unit: &str) -> Map<String, Value> {
        let mut a = Map::new();
        a.insert("hvac_modes".into(), json!(self.hvac_modes));
        a.insert(
            "min_temp".into(),
            self.show(self.info.visual_min_temperature, unit),
        );
        a.insert(
            "max_temp".into(),
            self.show(self.info.visual_max_temperature, unit),
        );
        // The step stays as the device gives it, whatever the home's unit.
        let step = crate::num::round(fix_f32(self.info.visual_target_temperature_step), 1);
        if step != 0.0 {
            a.insert("target_temp_step".into(), json!(step));
        }
        if self.features & feature::TARGET_HUMIDITY != 0 {
            let (min, max) = self.min_max_humidity();
            a.insert("min_humidity".into(), json!(min));
            a.insert("max_humidity".into(), json!(max));
        }
        for (bit, key, modes) in [
            (feature::FAN_MODE, "fan_modes", &self.fan_modes),
            (feature::PRESET_MODE, "preset_modes", &self.preset_modes),
            (feature::SWING_MODE, "swing_modes", &self.swing_modes),
        ] {
            if self.features & bit != 0 {
                a.insert(key.into(), json!(modes));
            }
        }
        a
    }

    fn target_temperature(&self, s: &ClimateState) -> Option<f32> {
        let two_point = self.flags & (flag::TWO_POINT | flag::REQUIRES_TWO_POINT) != 0;
        match s.mode {
            MODE_HEAT if two_point => Some(s.target_temperature_low),
            MODE_COOL if two_point => Some(s.target_temperature_high),
            MODE_AUTO => None,
            _ if two_point => None,
            _ => Some(s.target_temperature),
        }
    }

    /// `state_attributes` of an available entity; `s` is `None` until the
    /// device has reported.
    fn state_attributes(&self, s: Option<&ClimateState>, unit: &str, a: &mut Map<String, Value>) {
        let temp = |t: Option<f32>| t.map_or(Value::Null, |t| self.show(t, unit));
        let current = s
            .filter(|_| self.flags & flag::CURRENT_TEMPERATURE != 0)
            .map(|s| s.current_temperature);
        a.insert("current_temperature".into(), temp(current));
        if self.features & feature::TARGET_TEMPERATURE != 0 {
            let target = s.and_then(|s| self.target_temperature(s));
            a.insert("temperature".into(), temp(target));
        }
        if self.features & feature::TARGET_TEMPERATURE_RANGE != 0 {
            let range = s.filter(|s| s.mode != MODE_AUTO);
            a.insert(
                "target_temp_high".into(),
                temp(range.map(|s| s.target_temperature_high)),
            );
            a.insert(
                "target_temp_low".into(),
                temp(range.map(|s| s.target_temperature_low)),
            );
        }
        if self.flags & flag::CURRENT_HUMIDITY != 0
            && let Some(s) = s
            && s.current_humidity.is_finite()
        {
            let humidity = round_int(f64::from(s.current_humidity));
            a.insert("current_humidity".into(), json!(humidity));
        }
        if self.features & feature::TARGET_HUMIDITY != 0 {
            let humidity = s
                .filter(|s| s.target_humidity.is_finite())
                .map(|s| round_int(f64::from(s.target_humidity)));
            a.insert("humidity".into(), json!(humidity));
        }
        if self.features & feature::FAN_MODE != 0 {
            let fan = s.and_then(|s| match s.custom_fan_mode.as_str() {
                "" => name(&FAN_MODES, s.fan_mode),
                custom => Some(custom),
            });
            a.insert("fan_mode".into(), json!(fan));
        }
        if self.flags & flag::ACTION != 0
            && let Some(action) = s.and_then(|s| action(s.action))
        {
            a.insert("hvac_action".into(), json!(action));
        }
        if self.features & feature::PRESET_MODE != 0 {
            let preset = s.and_then(|s| match s.custom_preset.as_str() {
                // `preset_compat`.
                "" if self.api_version < (1, 5) => {
                    name(&PRESETS, if s.unused_legacy_away { 2 } else { 1 })
                }
                "" => name(&PRESETS, s.preset),
                custom => Some(custom),
            });
            a.insert("preset_mode".into(), json!(preset));
        }
        if self.features & feature::SWING_MODE != 0 {
            let swing = s.and_then(|s| name(&SWING_MODES, s.swing_mode));
            a.insert("swing_mode".into(), json!(swing));
        }
    }
}

pub(super) struct ClimateHandle {
    pub entity_id: EntityId,
    friendly_name: String,
    icon: Option<String>,
    spec: Spec,
    hass: Hass,
    link: Arc<Link>,
    pub last: Mutex<Option<Box<ClimateState>>>,
}

impl ClimateHandle {
    pub fn new(
        entity_id: EntityId,
        friendly_name: String,
        icon: Option<String>,
        spec: Spec,
        hass: Hass,
        link: Arc<Link>,
    ) -> Self {
        Self {
            entity_id,
            friendly_name,
            icon,
            spec,
            hass,
            link,
            last: Mutex::new(None),
        }
    }

    pub fn write(&self) {
        let unit = system_unit(&self.hass);
        let mut a = self.spec.capabilities(unit);
        let state = if !self.link.is_available() {
            "unavailable"
        } else {
            let last = self.last.lock();
            let last = last.as_deref();
            self.spec.state_attributes(last, unit, &mut a);
            last.and_then(|s| name(&MODES, s.mode)).unwrap_or("unknown")
        };
        if let Some(icon) = &self.icon {
            a.insert("icon".into(), json!(icon));
        }
        a.insert("friendly_name".into(), json!(self.friendly_name));
        a.insert("supported_features".into(), json!(self.spec.features));
        self.hass.set_state(self.entity_id.clone(), state, a);
    }

    fn command(&self) -> ClimateCommand {
        ClimateCommand {
            key: self.spec.info.key,
            device_id: self.spec.info.device_id,
            ..Default::default()
        }
    }

    fn send<'a>(&self, command: ClimateCommand) -> BoxFuture<'a> {
        let res = self.link.send(Command::Climate(Box::new(command)));
        Box::pin(async move { res })
    }

    /// The command for `climate.set_temperature` (`async_set_temperature`).
    /// Temperatures arrive in °C.
    fn temperature_command(&self, args: SetTemperature) -> Result<ClimateCommand, ServiceError> {
        let mut command = self.command();
        command.mode = args.hvac_mode.as_deref().and_then(|m| value_of(&MODES, m));
        if let Some(t) = args.temperature {
            let t = t as f32;
            if self.spec.flags & (flag::TWO_POINT | flag::REQUIRES_TWO_POINT) == 0 {
                command.target_temperature = Some(t);
            } else {
                // One target goes to the side the mode drives.
                let mode = command.mode.or_else(|| {
                    let last = self.last.lock();
                    last.as_deref().map(|s| s.mode)
                });
                match mode {
                    Some(MODE_HEAT) => command.target_temperature_low = Some(t),
                    Some(MODE_COOL) => command.target_temperature_high = Some(t),
                    _ => return Err(self.one_target_refused()),
                }
            }
        }
        if let Some(t) = args.target_temp_low {
            command.target_temperature_low = Some(t as f32);
        }
        if let Some(t) = args.target_temp_high {
            command.target_temperature_high = Some(t as f32);
        }
        Ok(command)
    }

    fn one_target_refused(&self) -> ServiceError {
        let name = &self.spec.info.name;
        let error = "Setting target_temperature is only supported in heat or cool modes";
        let mut p = Map::new();
        p.insert("call_name".into(), json!("climate.set_temperature"));
        p.insert("device_name".into(), json!(name));
        p.insert("error".into(), json!(error));
        ServiceError::validation(
            super::DOMAIN,
            "action_call_failed",
            Some(p),
            format!("Failed to execute the action call climate.set_temperature on {name}: {error}"),
        )
    }
}

impl Climate for ClimateHandle {
    fn entity_id(&self) -> &EntityId {
        &self.entity_id
    }
    fn available(&self) -> bool {
        self.link.is_available()
    }
    fn supported_features(&self) -> u32 {
        self.spec.features
    }
    fn hvac_mode(&self) -> Option<String> {
        let last = self.last.lock();
        let mode = name(&MODES, last.as_deref()?.mode)?;
        Some(mode.to_owned())
    }
    fn hvac_modes(&self) -> &[&'static str] {
        &self.spec.hvac_modes
    }
    fn fan_modes_vec(&self) -> Vec<String> {
        self.spec.fan_modes.clone()
    }
    fn preset_modes_vec(&self) -> Vec<String> {
        self.spec.preset_modes.clone()
    }
    fn swing_modes_vec(&self) -> Vec<String> {
        self.spec.swing_modes.clone()
    }
    fn native_temperature(&self, value: f64) -> f64 {
        match system_unit(&self.hass) {
            "°F" => (value - 32.0) / 1.8,
            _ => value,
        }
    }
    fn temp_bounds(&self) -> (Temp, Temp) {
        (
            Temp::Float(fix_f32(self.spec.info.visual_min_temperature)),
            Temp::Float(fix_f32(self.spec.info.visual_max_temperature)),
        )
    }
    fn humidity_bounds(&self) -> (Temp, Temp) {
        let (min, max) = self.spec.min_max_humidity();
        (Temp::Int(min), Temp::Int(max))
    }
    fn set_hvac_mode(&self, mode: &str) -> BoxFuture<'_> {
        let mut command = self.command();
        command.mode = value_of(&MODES, mode);
        self.send(command)
    }
    fn set_temperature(&self, args: SetTemperature) -> BoxFuture<'_> {
        match self.temperature_command(args) {
            Ok(command) => self.send(command),
            Err(e) => Box::pin(async move { Err(e) }),
        }
    }
    fn set_humidity(&self, humidity: i64) -> BoxFuture<'_> {
        let mut command = self.command();
        command.target_humidity = Some(humidity as f32);
        self.send(command)
    }
    fn set_fan_mode(&self, mode: &str) -> BoxFuture<'_> {
        let mut command = self.command();
        if self
            .spec
            .info
            .supported_custom_fan_modes
            .iter()
            .any(|m| m == mode)
        {
            command.custom_fan_mode = Some(mode.to_owned());
        } else {
            command.fan_mode = value_of(&FAN_MODES, mode);
        }
        self.send(command)
    }
    fn set_preset_mode(&self, mode: &str) -> BoxFuture<'_> {
        let mut command = self.command();
        if self
            .spec
            .info
            .supported_custom_presets
            .iter()
            .any(|m| m == mode)
        {
            command.custom_preset = Some(mode.to_owned());
        } else if self.spec.api_version < (1, 5) {
            command.legacy_away = Some(mode == "away");
        } else {
            command.preset = value_of(&PRESETS, mode);
        }
        self.send(command)
    }
    fn set_swing_mode(&self, mode: &str) -> BoxFuture<'_> {
        let mut command = self.command();
        command.swing_mode = value_of(&SWING_MODES, mode);
        self.send(command)
    }
}
