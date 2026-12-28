//! Lights (`light.py` and `tuya_device_handlers`' wrappers for them).

use super::model::{Boolean, Dev, Enum, Integer, Kind, Remap, Status, rounded};
use super::table::Row;
use crate::light::{Capabilities, ColorMode, LightState, Modes, Params, White};
use serde_json::{Value, json};

/// `ColorTempWrapper`'s range.
const KELVIN: (i64, i64) = (2000, 6500);

fn mired(kelvin: i64) -> f64 {
    1_000_000.0 / kelvin as f64
}

/// `BrightnessWrapper`: a value on HA's scale, 0 to 255.
#[derive(Debug)]
struct Brightness {
    int: Integer,
    remap: Remap,
    /// The least and most it goes to, where the user can set those.
    limits: Option<((Integer, Remap), (Integer, Remap))>,
}

impl Brightness {
    fn new(dev: &Dev, row: &Row) -> Option<Self> {
        let on_scale = |codes: &[&'static str]| {
            let int = dev.integer(codes, true)?;
            let remap = Remap::of(&int, (0.0, 255.0));
            Some((int, remap))
        };
        let (int, remap) = on_scale(&row.codes('b'))?;
        let limits = on_scale(&row.codes('l')).zip(on_scale(&row.codes('h')));
        Some(Self { int, remap, limits })
    }

    fn range(&self, s: &Status) -> Option<(f64, f64)> {
        let ((min, min_remap), (max, max_remap)) = self.limits.as_ref()?;
        let (min, max) = (min.read(s)?, max.read(s)?);
        Some((min_remap.to(min, false), max_remap.to(max, false)))
    }

    fn read(&self, s: &Status) -> Option<i64> {
        let mut v = self.remap.to(self.int.read(s)?, false);
        if let Some(range) = self.range(s) {
            v = Remap::remap(v, range, (0.0, 255.0), false);
        }
        rounded(v)
    }

    fn command(&self, v: i64, s: &Status) -> Result<Value, String> {
        let mut v = v as f64;
        if let Some(range) = self.range(s) {
            v = Remap::remap(v, (0.0, 255.0), range, false);
        }
        self.int.command(self.remap.back(v, false), "float")
    }
}

/// `ColorDataWrapper`: hue, saturation and value as JSON.
#[derive(Debug)]
struct Color {
    code: &'static str,
    h: Remap,
    s: Remap,
    v: Remap,
}

impl Color {
    fn new(dev: &Dev, row: &Row, brightness: Option<&Brightness>) -> Option<Self> {
        let (code, values) = dev.plain(&row.codes('r'), true, Kind::Json)?;
        let of = |source, most: f64| Remap {
            source,
            target: (0.0, most),
        };
        if values.as_object().is_some_and(|m| !m.is_empty()) {
            let range = |key: &str, default: f64| match values.get(key) {
                None => Some((0.0, default)),
                Some(v) => Some((v.get("min")?.as_f64()?, v.get("max")?.as_f64()?)),
            };
            return Some(Self {
                code,
                h: of(range("h", 360.0)?, 360.0),
                s: of(range("s", 255.0)?, 100.0),
                v: of(range("v", 255.0)?, 255.0),
            });
        }
        let v2 = row.has("v")
            || code == "colour_data_v2"
            || brightness.is_some_and(|b| b.int.max() > 255.0);
        let most = if v2 { 1000.0 } else { 255.0 };
        Some(Self {
            code,
            h: of((1.0, 360.0), 360.0),
            s: of((1.0, most), 100.0),
            v: of((1.0, most), 255.0),
        })
    }

    fn read(&self, s: &Status) -> Option<(f64, f64, f64)> {
        let v: Value = serde_json::from_str(s.get(self.code)?.as_str()?).ok()?;
        let of = |key: &str, remap: &Remap| Some(remap.to(v.get(key)?.as_f64()?, false));
        Some((of("h", &self.h)?, of("s", &self.s)?, of("v", &self.v)?))
    }

    fn command(&self, (h, s): (f64, f64), v: i64) -> Value {
        let of = |v: f64, remap: &Remap| rounded(remap.back(v, false)).unwrap_or_default();
        let (h, s, v) = (of(h, &self.h), of(s, &self.s), of(v as f64, &self.v));
        // As Python's `json.dumps` writes it.
        let value = format!(r#"{{"h": {h}, "s": {s}, "v": {v}}}"#);
        json!({"code": self.code, "value": value})
    }
}

#[derive(Debug)]
pub(super) struct Light {
    pub switch: Boolean,
    brightness: Option<Brightness>,
    color: Option<Color>,
    mode: Option<Enum>,
    temp: Option<(Integer, Remap)>,
    pub capabilities: Capabilities,
    /// The mode it is in while its work mode is white.
    white: ColorMode,
}

impl Light {
    pub fn new(dev: &Dev, row: &Row) -> Option<Self> {
        let switch = dev.boolean(&[row.key], true)?;
        let brightness = Brightness::new(dev, row);
        let color = Color::new(dev, row, brightness.as_ref());
        let mode = dev.enumeration(&row.codes('m'), true);
        let temp = dev.integer(&row.codes('k'), true).map(|int| {
            let remap = Remap::of(&int, (mired(KELVIN.1), mired(KELVIN.0)));
            (int, remap)
        });
        let mut white = ColorMode::ColorTemp;
        let mut modes = vec![ColorMode::Onoff];
        if brightness.is_some() {
            modes.push(ColorMode::Brightness);
        }
        if color.is_some() {
            modes.push(ColorMode::Hs);
        }
        if temp.is_some() {
            modes.push(ColorMode::ColorTemp);
        } else if color.is_some() && mode.as_ref().is_some_and(|m| m.has("white")) {
            modes.push(ColorMode::White);
            white = ColorMode::White;
        }
        Some(Self {
            switch,
            brightness,
            color,
            mode,
            temp,
            capabilities: Capabilities {
                modes: Modes::filtered(modes),
                ..Default::default()
            },
            white,
        })
    }

    fn color_mode(&self, s: &Status) -> ColorMode {
        if let Some(only) = self.capabilities.modes.single() {
            return only;
        }
        // In colour when its work mode is anything but white.
        match &self.mode {
            Some(mode) if mode.read(s) != Some("white") => ColorMode::Hs,
            _ => self.white,
        }
    }

    /// `color` is what [`Color::read`] gave.
    fn brightness(&self, s: &Status, color: Option<(f64, f64, f64)>) -> Option<i64> {
        match &self.color {
            Some(_) if self.color_mode(s) == ColorMode::Hs => rounded(color?.2),
            _ => self.brightness.as_ref()?.read(s),
        }
    }

    pub fn state(&self, s: &Status) -> LightState {
        let color = self.color.as_ref().and_then(|c| c.read(s));
        let kelvin = self.temp.as_ref().and_then(|(int, remap)| {
            let mireds = remap.to(int.read(s)?, true);
            rounded(1_000_000.0 / mireds)
        });
        LightState {
            on: self.switch.read(s) == Some(true),
            color_mode: Some(self.color_mode(s)),
            brightness: self.brightness(s, color),
            color_temp_kelvin: kelvin,
            min_color_temp_kelvin: KELVIN.0,
            max_color_temp_kelvin: KELVIN.1,
            hs_color: color.map(|(h, s, _)| (h, s)),
            ..Default::default()
        }
    }

    /// `async_turn_on`: its commands, in HA's order.
    pub fn turn_on(&self, p: &Params, s: &Status) -> Result<Vec<Value>, String> {
        let mut out = vec![self.switch.command(true)];
        let whitish = p.white.is_some() || p.color_temp_kelvin.is_some();
        if let (Some(mode), true) = (&self.mode, whitish) {
            out.push(mode.command("white")?);
        }
        if let (Some((int, remap)), Some(kelvin)) = (&self.temp, p.color_temp_kelvin) {
            out.push(int.command(remap.back(mired(kelvin), true), "float")?);
        }
        let colored = p.hs_color.is_some()
            || (p.brightness.is_some() && !whitish && self.color_mode(s) == ColorMode::Hs);
        if let (Some(color), true) = (&self.color, colored) {
            if let Some(mode) = &self.mode {
                out.push(mode.command("colour")?);
            }
            let was = color.read(s);
            let level = p.brightness.or_else(|| self.brightness(s, was));
            let level = level.unwrap_or(0);
            let hs = p.hs_color.or(was.map(|(h, s, _)| (h, s)));
            let hs = hs.unwrap_or_default();
            out.push(color.command(hs, level));
        } else if let Some(brightness) = &self.brightness {
            let white = match p.white {
                Some(White::Level(level)) => level,
                _ => None,
            };
            if let Some(level) = p.brightness.or(white) {
                out.push(brightness.command(level, s)?);
            }
        }
        Ok(out)
    }
}
