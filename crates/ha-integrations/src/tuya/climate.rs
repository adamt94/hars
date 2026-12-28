//! Thermostats, air conditioners and heaters (`climate.py` and
//! `tuya_device_handlers/definition/climate.py`).

use super::model::{Boolean, Dev, Enum, Integer, Status};
use super::sensor::temp_unit_convert;
use super::table::{self, Row};
use crate::climate::{DEFAULT_MAX_TEMP, DEFAULT_MIN_TEMP, Precision, Temp, display_temp, feature};
use crate::sensor::units;
use ha_core::Attributes;
use serde_json::{Value, json};
use smol_str::SmolStr;

/// `_DEFAULT_DEVICE_MODE_TO_HVACMODE`.
fn hvac_mode(tuya: &str) -> Option<&'static str> {
    Some(match tuya {
        "auto" | "manual" => "heat_cool",
        "cold" | "freeze" => "cool",
        "heat" | "hot" => "heat",
        "off" => "off",
        "wet" => "dry",
        "wind" => "fan_only",
        _ => return None,
    })
}

/// An integer's temperature and its unit, if it is known to have one.
#[derive(Debug)]
struct Degrees {
    int: Integer,
    unit: Option<&'static str>,
}

/// `SwingModeCompositeWrapper`: one switch, or one a direction.
#[derive(Debug)]
struct Swing {
    on_off: Option<Boolean>,
    horizontal: Option<Boolean>,
    vertical: Option<Boolean>,
}

#[derive(Debug)]
pub(super) struct Climate {
    pub switch: Option<Boolean>,
    mode: Option<Enum>,
    /// The mode of a device with only a switch.
    only: &'static str,
    pub hvac_modes: Vec<&'static str>,
    /// The Tuya mode each HVAC mode is set by: one that two would give is
    /// a preset instead.
    modes: Vec<(SmolStr, &'static str)>,
    pub presets: Vec<String>,
    current: Option<Degrees>,
    target: Option<Degrees>,
    /// The unit it speaks: °C or °F.
    pub unit: &'static str,
    fan: Option<Enum>,
    swing: Option<Swing>,
    current_humidity: Option<Integer>,
    humidity: Option<Integer>,
    pub features: u32,
}

/// `get_temperature_wrappers`: which of the data points in °C and °F to
/// use, and the unit that makes.
fn temperatures(
    dev: &Dev,
    system: &'static str,
) -> (Option<Integer>, Option<Integer>, &'static str) {
    let current = dev.integer(&["temp_current", "upper_temp"], false);
    let current_f = dev.integer(&["temp_current_f", "upper_temp_f"], false);
    let set = dev.integer(&["temp_set"], true);
    let set_f = dev.integer(&["temp_set_f"], true);
    // Without a unit, a point has the one the device is set to.
    let convert = dev
        .enumeration(&["temp_unit_convert"], false)
        .and_then(|e| e.read(&dev.status).map(SmolStr::new));
    let is = |int: &Option<Integer>, unit: &str| {
        int.as_ref().is_some_and(|int| {
            let own = int.unit.as_ref().filter(|u| !u.is_empty());
            own.or(convert.as_ref())
                .is_some_and(|u| table::unit("temperature", &u.to_lowercase()) == Some(unit))
        })
    };
    let pick = |a: &Option<Integer>, b: &Option<Integer>, unit| {
        [a, b]
            .into_iter()
            .find(|int| is(int, unit))
            .cloned()
            .flatten()
    };
    let current_c = pick(&current, &current_f, "°C");
    let current_ff = pick(&current_f, &current, "°F");
    let set_c = pick(&set, &set_f, "°C");
    let set_ff = pick(&set_f, &set, "°F");
    let fits = |current: &Option<Integer>, set: &Option<Integer>, other: [&Option<Integer>; 2]| {
        (current.is_some() && (set.is_some() || other[1].is_none()))
            || (set.is_some() && other[0].is_none())
    };
    if system == "°F" && fits(&current_ff, &set_ff, [&current_c, &set_c]) {
        return (current_ff, set_ff, "°F");
    }
    if fits(&current_c, &set_c, [&current_ff, &set_ff]) {
        return (current_c, set_c, "°C");
    }
    match system {
        "°F" => (current_f.or(current), set_f.or(set), "°F"),
        _ => (current.or(current_f), set.or(set_f), "°C"),
    }
}

/// `TemperatureConverter`, where the units are known and differ.
pub(super) fn convert(v: f64, from: Option<&str>, to: Option<&str>) -> f64 {
    let (Some(from), Some(to)) = (from, to) else {
        return v;
    };
    units::class("temperature")
        .and_then(|c| c.convert(v, from, to))
        .unwrap_or(v)
}

impl Climate {
    pub fn new(dev: &Dev, row: &Row, system: &'static str) -> Self {
        let (current, target, unit) = temperatures(dev, system);
        let degrees = |int: Integer| {
            // `get_temperature_unit`.
            let unit = match int.unit.as_deref().filter(|u| !u.is_empty()) {
                Some(unit) => table::unit("temperature", &unit.to_lowercase()),
                None => temp_unit_convert(&dev.status),
            };
            Degrees { int, unit }
        };
        let (current, target) = (current.map(degrees), target.map(degrees));
        let switch = dev.boolean(&["switch"], true);
        let mode = dev.enumeration(&["mode"], true);
        let only = row.get('m').unwrap_or("heat");

        let mut features = 0;
        if target.is_some() {
            features |= feature::TARGET_TEMPERATURE;
        }
        let (mut modes, mut presets) = (Vec::new(), Vec::new());
        let mut hvac_modes = Vec::new();
        if let Some(mode) = &mode {
            // `_filter_hvac_mode_mappings`. A mode listed twice is one.
            let mut range: Vec<&SmolStr> = Vec::new();
            for m in mode.range.iter() {
                if !range.contains(&m) {
                    range.push(m);
                }
            }
            for m in &range {
                let ours = hvac_mode(m);
                let same = range.iter().filter(|x| hvac_mode(x) == ours).count();
                match ours {
                    Some(ours) if same == 1 => modes.push(((*m).clone(), ours)),
                    _ => presets.push(m.to_string()),
                }
            }
            hvac_modes.push("off");
            hvac_modes.extend(modes.iter().map(|(_, m)| *m).filter(|m| *m != "off"));
        } else if switch.is_some() {
            hvac_modes = vec!["off", only];
        }
        if !presets.is_empty() {
            features |= feature::PRESET_MODE;
            if !hvac_modes.contains(&only) {
                hvac_modes.push(only);
            }
        }
        let humidity = dev.integer(&["humidity_set"], true);
        if humidity.is_some() {
            features |= feature::TARGET_HUMIDITY;
        }
        let fan = dev.enumeration(&["fan_speed_enum", "level", "windspeed"], true);
        if fan.is_some() {
            features |= feature::FAN_MODE;
        }
        let swing = Swing {
            on_off: dev.boolean(&["swing", "shake"], true),
            horizontal: dev.boolean(&["switch_horizontal"], true),
            vertical: dev.boolean(&["switch_vertical"], true),
        };
        let swing = Some(swing)
            .filter(|s| s.on_off.is_some() || s.horizontal.is_some() || s.vertical.is_some());
        if swing.is_some() {
            features |= feature::SWING_MODE;
        }
        if switch.is_some() {
            features |= feature::TURN_OFF | feature::TURN_ON;
        }
        Self {
            switch,
            mode,
            only,
            hvac_modes,
            modes,
            presets,
            current,
            target,
            unit,
            fan,
            swing,
            current_humidity: dev.integer(&["humidity_current"], false),
            humidity,
            features,
        }
    }

    /// The least and most it can be set to, in its unit.
    pub fn temp_bounds(&self) -> (Temp, Temp) {
        if let Some(target) = &self.target {
            return (Temp::Float(target.int.min()), Temp::Float(target.int.max()));
        }
        let of = |v: i64| match self.unit {
            "°C" => Temp::Int(v),
            unit => Temp::Float(convert(v as f64, Some("°C"), Some(unit))),
        };
        (of(DEFAULT_MIN_TEMP), of(DEFAULT_MAX_TEMP))
    }

    pub fn humidity_bounds(&self) -> (i64, i64) {
        use crate::climate::{DEFAULT_MAX_HUMIDITY, DEFAULT_MIN_HUMIDITY};
        self.humidity
            .as_ref()
            .map_or((DEFAULT_MIN_HUMIDITY, DEFAULT_MAX_HUMIDITY), |h| {
                let round = crate::num::round_int;
                (round(h.min()), round(h.max()))
            })
    }

    pub fn fan_modes(&self) -> Vec<String> {
        let modes = self.fan.iter().flat_map(|fan| fan.range.iter());
        modes.map(SmolStr::to_string).collect()
    }

    pub fn swing_modes(&self) -> Vec<String> {
        let Some(swing) = &self.swing else {
            return Vec::new();
        };
        let has = [
            ("off", true),
            ("on", swing.on_off.is_some()),
            ("horizontal", swing.horizontal.is_some()),
            ("vertical", swing.vertical.is_some()),
        ];
        has.iter()
            .filter(|(_, has)| *has)
            .map(|(m, _)| (*m).to_owned())
            .collect()
    }

    /// `show_temp`: in the home's unit, a tenth of °C or a whole °F.
    fn show(&self, t: Option<Temp>, system: &str) -> Value {
        let precision = match system {
            "°F" => Precision::Whole,
            _ => Precision::Tenths,
        };
        let t = match t {
            Some(t) if self.unit != system => {
                Some(Temp::Float(convert(t.get(), Some(self.unit), Some(system))))
            }
            t => t,
        };
        display_temp(t, precision)
    }

    pub fn capabilities(&self, system: &str, a: &mut Attributes) {
        let (min, max) = self.temp_bounds();
        a.insert("hvac_modes".into(), json!(self.hvac_modes));
        a.insert("min_temp".into(), self.show(Some(min), system));
        a.insert("max_temp".into(), self.show(Some(max), system));
        let step = self.target.as_ref().map_or(1.0, |t| t.int.step());
        if step != 0.0 {
            a.insert("target_temp_step".into(), json!(step));
        }
        if self.humidity.is_some() {
            let (min, max) = self.humidity_bounds();
            a.insert("min_humidity".into(), json!(min));
            a.insert("max_humidity".into(), json!(max));
        }
        if let Some(fan) = &self.fan {
            a.insert("fan_modes".into(), json!(fan.range));
        }
        if !self.presets.is_empty() {
            a.insert("preset_modes".into(), json!(self.presets));
        }
        if self.swing.is_some() {
            a.insert("swing_modes".into(), json!(self.swing_modes()));
        }
    }

    pub fn hvac_mode(&self, s: &Status) -> Option<&'static str> {
        let on = self.switch.and_then(|switch| switch.read(s));
        match &self.mode {
            _ if on == Some(false) => Some("off"),
            None => on.map(|_| self.only),
            Some(mode) => hvac_mode(mode.read(s)?),
        }
    }

    fn swing_mode(&self, s: &Status) -> Option<&'static str> {
        let swing = self.swing.as_ref()?;
        let on = |b: Option<Boolean>| b.and_then(|b| b.read(s)) == Some(true);
        Some(match (on(swing.horizontal), on(swing.vertical)) {
            _ if on(swing.on_off) => "on",
            (true, true) => "both",
            (true, false) => "horizontal",
            (false, true) => "vertical",
            (false, false) => "off",
        })
    }

    /// `state_attributes`.
    pub fn attributes(&self, s: &Status, system: &str, a: &mut Attributes) {
        let temp = |degrees: &Option<Degrees>| {
            let v = degrees.as_ref().and_then(|d| {
                let v = d.int.read(s)?;
                Some(Temp::Float(convert(v, d.unit, Some(self.unit))))
            });
            self.show(v, system)
        };
        a.insert("current_temperature".into(), temp(&self.current));
        if self.target.is_some() {
            a.insert("temperature".into(), temp(&self.target));
        }
        if let Some(h) = self
            .current_humidity
            .as_ref()
            .and_then(|h| h.read_rounded(s))
        {
            a.insert("current_humidity".into(), json!(h));
        }
        if let Some(humidity) = &self.humidity {
            a.insert("humidity".into(), json!(humidity.read_rounded(s)));
        }
        if let Some(fan) = &self.fan {
            a.insert("fan_mode".into(), json!(fan.read(s)));
        }
        if !self.presets.is_empty() {
            let preset = self.mode.as_ref().and_then(|m| m.read(s));
            let preset = preset.filter(|p| self.presets.iter().any(|x| x == p));
            a.insert("preset_mode".into(), json!(preset));
        }
        if self.swing.is_some() {
            a.insert("swing_mode".into(), json!(self.swing_mode(s)));
        }
    }

    pub fn set_hvac_mode(&self, mode: &str) -> Result<Vec<Value>, String> {
        let mut out: Vec<Value> = self.turn(mode != "off");
        let tuya = self.modes.iter().find(|(_, ours)| *ours == mode);
        if let (Some(setter), Some((tuya, _))) = (&self.mode, tuya) {
            out.push(setter.command(tuya)?);
        }
        Ok(out)
    }

    pub fn turn(&self, on: bool) -> Vec<Value> {
        self.switch
            .iter()
            .map(|switch| switch.command(on))
            .collect()
    }

    pub fn set_preset(&self, mode: &str) -> Result<Vec<Value>, String> {
        self.mode.iter().map(|m| m.command(mode)).collect()
    }

    pub fn set_fan(&self, mode: &str) -> Result<Vec<Value>, String> {
        self.fan.iter().map(|m| m.command(mode)).collect()
    }

    pub fn set_humidity(&self, humidity: i64) -> Result<Vec<Value>, String> {
        let set = |h: &Integer| h.command(humidity as f64, "int");
        self.humidity.iter().map(set).collect()
    }

    /// `v` is in the entity's unit.
    pub fn set_temperature(&self, v: f64) -> Result<Vec<Value>, String> {
        let set = |t: &Degrees| t.int.command(convert(v, Some(self.unit), t.unit), "float");
        self.target.iter().map(set).collect()
    }

    pub fn set_swing(&self, mode: &str) -> Vec<Value> {
        let Some(swing) = &self.swing else {
            return Vec::new();
        };
        let set = |b: Option<Boolean>, on: bool| b.map(|b| b.command(on));
        [
            set(swing.on_off, mode == "on"),
            set(swing.vertical, matches!(mode, "both" | "vertical")),
            set(swing.horizontal, matches!(mode, "both" | "horizontal")),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}
