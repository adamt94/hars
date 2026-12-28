//! Covers, fans, (de)humidifiers and vacuums (`cover.py`, `fan.py`,
//! `humidifier.py`, `vacuum.py`, and `tuya_device_handlers`' definitions
//! and wrappers for them).

use super::model::{Boolean, Dev, Enum, Integer, Remap, Status, rounded};
use super::table::Row;
use crate::{cover, fan, humidifier, vacuum};
use ha_core::Attributes;
use serde_json::{Value, json};
use smol_str::SmolStr;

/// `DPCodePercentageWrapper`: a position on HA's scale.
#[derive(Debug)]
struct Position {
    int: Integer,
    remap: Remap,
    /// Inverted unless `control_back_mode` is `back`, not always.
    control_back: bool,
}

impl Position {
    fn new(dev: &Dev, codes: &[&'static str], settable: bool, control_back: bool) -> Option<Self> {
        let int = dev.integer(codes, settable)?;
        Some(Self {
            remap: Remap::of(&int, (0.0, 100.0)),
            int,
            control_back,
        })
    }

    fn inverted(&self, s: &Status) -> bool {
        !self.control_back || s.get("control_back_mode").is_none_or(|v| v != "back")
    }

    fn read(&self, s: &Status) -> Option<u8> {
        let v = self.remap.to(self.int.read(s)?, self.inverted(s));
        Some(rounded(v)?.clamp(0, 100) as u8)
    }

    fn command(&self, v: u8, s: &Status) -> Result<Value, String> {
        let v = self.remap.back(f64::from(v), self.inverted(s));
        self.int.command(v, "float")
    }
}

/// What a cover's instruction data point takes.
#[derive(Debug)]
enum Instruction {
    /// Its code, and the values that open, close and stop it.
    Values(&'static str, [Option<&'static str>; 3]),
    /// True opens, false closes.
    Boolean(Boolean),
}

#[derive(Debug)]
enum Closed {
    Enum(Enum),
    /// A contact that is true while open.
    Inverted(Boolean),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Move {
    Open,
    Close,
    Stop,
}

#[derive(Debug)]
pub(super) struct Cover {
    /// Where it is, if it says apart from where it was sent.
    current: Option<Position>,
    set: Option<Position>,
    tilt: Option<Position>,
    closed: Option<Closed>,
    instruction: Option<Instruction>,
    pub features: u32,
}

impl Cover {
    pub fn new(dev: &Dev, row: &Row) -> Option<Self> {
        if !dev.knows(row.key) {
            return None;
        }
        let back = row.get('y') == Some("control_back");
        let values = match row.get('q') {
            Some("special") => ["FZ", "ZZ", "STOP"],
            _ => ["open", "close", "stop"],
        };
        let instruction = match dev.enumeration(&[row.key], true) {
            Some(e) => Some(Instruction::Values(
                e.code,
                values.map(|v| Some(v).filter(|v| e.has(v))),
            )),
            None => dev.boolean(&[row.key], true).map(Instruction::Boolean),
        };
        let states = row.codes('t');
        let closed = match row.get('w') {
            Some("inverted") => dev.boolean(&states, false).map(Closed::Inverted),
            _ => dev.enumeration(&states, false).map(Closed::Enum),
        };
        let mut c = Self {
            current: Position::new(dev, &row.codes('n'), false, back),
            set: Position::new(dev, &row.codes('z'), true, back),
            tilt: Position::new(dev, &["angle_horizontal", "angle_vertical"], true, back),
            closed,
            instruction,
            features: 0,
        };
        for (to, bit) in [
            (Move::Open, cover::feature::OPEN),
            (Move::Close, cover::feature::CLOSE),
            (Move::Stop, cover::feature::STOP),
        ] {
            if c.instruct(to).is_some() {
                c.features |= bit;
            }
        }
        if c.set.is_some() {
            c.features |= cover::feature::SET_POSITION;
        }
        if c.tilt.is_some() {
            c.features |= cover::feature::SET_TILT_POSITION;
        }
        Some(c)
    }

    fn instruct(&self, to: Move) -> Option<Value> {
        match self.instruction.as_ref()? {
            Instruction::Values(code, values) => {
                let value = values[to as usize]?;
                Some(json!({"code": code, "value": value}))
            }
            Instruction::Boolean(b) => (to != Move::Stop).then(|| b.command(to == Move::Open)),
        }
    }

    pub fn position(&self, s: &Status) -> Option<u8> {
        self.current.as_ref().or(self.set.as_ref())?.read(s)
    }

    pub fn tilt(&self, s: &Status) -> Option<u8> {
        self.tilt.as_ref()?.read(s)
    }

    pub fn is_closed(&self, s: &Status) -> Option<bool> {
        if let Some(position) = self.position(s) {
            return Some(position == 0);
        }
        match self.closed.as_ref()? {
            Closed::Inverted(open) => open.read(s).map(|open| !open),
            Closed::Enum(state) => match state.read(s)? {
                "close" | "fully_close" => Some(true),
                "open" | "fully_open" => Some(false),
                _ => None,
            },
        }
    }

    pub fn attributes(&self, s: &Status, a: &mut Attributes) {
        a.insert("is_closed".into(), json!(self.is_closed(s)));
        if let Some(position) = self.position(s) {
            a.insert("current_position".into(), json!(position));
        }
        if let Some(tilt) = self.tilt(s) {
            a.insert("current_tilt_position".into(), json!(tilt));
        }
    }

    /// A cover that can be sent somewhere is opened and closed so.
    pub fn go(&self, to: Move, s: &Status) -> Result<Vec<Value>, String> {
        match (&self.set, to) {
            (Some(set), Move::Open) => Ok(vec![set.command(100, s)?]),
            (Some(set), Move::Close) => Ok(vec![set.command(0, s)?]),
            _ => Ok(self.instruct(to).into_iter().collect()),
        }
    }

    pub fn set_position(&self, v: u8, s: &Status) -> Result<Vec<Value>, String> {
        self.set.iter().map(|p| p.command(v, s)).collect()
    }

    pub fn set_tilt(&self, v: u8, s: &Status) -> Result<Vec<Value>, String> {
        self.tilt.iter().map(|p| p.command(v, s)).collect()
    }
}

#[derive(Debug)]
enum Speed {
    /// Remapped to 1–100 %.
    Integer(Integer, Remap),
    /// The range's steps, as percentages.
    Enum(Enum),
}

#[derive(Debug)]
pub(super) struct Fan {
    pub switch: Option<Boolean>,
    speed: Option<Speed>,
    mode: Option<Enum>,
    oscillate: Option<Boolean>,
    direction: Option<Enum>,
    pub features: u32,
}

impl Fan {
    pub fn new(dev: &Dev) -> Option<Self> {
        const SWITCH: [&str; 3] = ["switch_fan", "fan_switch", "switch"];
        const SPEED: [&str; 4] = ["fan_speed_percent", "fan_speed", "speed", "fan_speed_enum"];
        const OSCILLATE: [&str; 2] = ["switch_horizontal", "switch_vertical"];
        const DIRECTION: [&str; 1] = ["fan_direction"];
        let mut any = SWITCH
            .iter()
            .chain(&SPEED)
            .chain(&OSCILLATE)
            .chain(&DIRECTION);
        if !any.any(|c| dev.knows(c) || dev.status.get(c).is_some()) {
            return None;
        }
        let speed = match dev.integer(&SPEED, true) {
            Some(int) => {
                let remap = Remap::of(&int, (1.0, 100.0));
                Some(Speed::Integer(int, remap))
            }
            None => dev.enumeration(&SPEED, true).map(Speed::Enum),
        };
        let mut f = Self {
            switch: dev.boolean(&SWITCH, true),
            speed,
            mode: dev.enumeration(&["fan_mode", "mode"], true),
            oscillate: dev.boolean(&OSCILLATE, true),
            direction: dev.enumeration(&DIRECTION, true),
            features: 0,
        };
        for (has, bits) in [
            (f.mode.is_some(), fan::feature::PRESET_MODE),
            (f.speed.is_some(), fan::feature::SET_SPEED),
            (f.oscillate.is_some(), fan::feature::OSCILLATE),
            (f.direction.is_some(), fan::feature::DIRECTION),
            (
                f.switch.is_some(),
                fan::feature::TURN_ON | fan::feature::TURN_OFF,
            ),
        ] {
            if has {
                f.features |= bits;
            }
        }
        Some(f)
    }

    pub fn is_on(&self, s: &Status) -> Option<bool> {
        self.switch?.read(s)
    }

    pub fn percentage(&self, s: &Status) -> Option<u8> {
        let v = match self.speed.as_ref()? {
            Speed::Integer(int, remap) => rounded(remap.to(int.read(s)?, false))?,
            Speed::Enum(e) => {
                let value = e.read(s)?;
                let at = e.range.iter().position(|r| r == value)? + 1;
                (at * 100 / e.range.len()) as i64
            }
        };
        Some(v.clamp(0, 100) as u8)
    }

    pub fn speed_count(&self) -> u32 {
        match &self.speed {
            Some(Speed::Enum(e)) => e.range.len() as u32,
            _ => 100,
        }
    }

    pub fn modes(&self) -> Vec<String> {
        let modes = self.mode.iter().flat_map(|m| m.range.iter());
        modes.map(SmolStr::to_string).collect()
    }

    pub fn capabilities(&self, a: &mut Attributes) {
        if self.speed.is_some() || self.mode.is_some() {
            let modes = self.mode.as_ref().map(|m| &m.range);
            a.insert("preset_modes".into(), json!(modes));
        }
    }

    pub fn attributes(&self, s: &Status, a: &mut Attributes) {
        if let Some(direction) = &self.direction {
            let way = direction
                .read(s)
                .filter(|d| matches!(*d, "forward" | "reverse"));
            a.insert("direction".into(), json!(way));
        }
        if let Some(oscillate) = &self.oscillate {
            a.insert("oscillating".into(), json!(oscillate.read(s)));
        }
        if self.speed.is_some() {
            a.insert("percentage".into(), json!(self.percentage(s)));
            let step = match self.speed_count() {
                0 => Value::Null,
                n => json!(100.0 / f64::from(n)),
            };
            a.insert("percentage_step".into(), step);
        }
        if self.speed.is_some() || self.mode.is_some() {
            let mode = self.mode.as_ref().and_then(|m| m.read(s));
            a.insert("preset_mode".into(), json!(mode));
        }
    }

    pub fn turn(&self, on: bool) -> Vec<Value> {
        self.switch
            .iter()
            .map(|switch| switch.command(on))
            .collect()
    }

    pub fn turn_on(&self, speed: Option<u8>, mode: Option<&str>) -> Result<Vec<Value>, String> {
        let mut out = self.turn(true);
        if out.is_empty() {
            return Ok(out);
        }
        if let Some(v) = speed {
            out.extend(self.set_percentage(v)?);
        }
        if let Some(mode) = mode {
            out.extend(self.set_mode(mode)?);
        }
        Ok(out)
    }

    pub fn set_percentage(&self, v: u8) -> Result<Vec<Value>, String> {
        Ok(match &self.speed {
            None => Vec::new(),
            Some(Speed::Integer(int, remap)) => {
                vec![int.command(remap.back(f64::from(v), false), "float")?]
            }
            Some(Speed::Enum(e)) => {
                let len = e.range.len();
                let at = (1..=len).position(|at| usize::from(v) <= at * 100 / len);
                let value = at.and_then(|at| e.range.get(at)).or(e.range.last());
                value
                    .map(|v| json!({"code": e.code, "value": v}))
                    .into_iter()
                    .collect()
            }
        })
    }

    pub fn set_mode(&self, mode: &str) -> Result<Vec<Value>, String> {
        self.mode.iter().map(|m| m.command(mode)).collect()
    }

    pub fn set_direction(&self, way: &str) -> Result<Vec<Value>, String> {
        self.direction.iter().map(|d| d.command(way)).collect()
    }

    pub fn oscillate(&self, on: bool) -> Vec<Value> {
        self.oscillate.iter().map(|o| o.command(on)).collect()
    }
}

#[derive(Debug)]
pub(super) struct Humidifier {
    switch: Option<Boolean>,
    current: Option<Integer>,
    target: Option<Integer>,
    mode: Option<Enum>,
    /// The codes a missing switch or target was looked for under, and
    /// those that can be set.
    missing: Option<Box<Missing>>,
}

#[derive(Debug)]
pub(super) struct Missing {
    switch: Vec<&'static str>,
    target: Vec<&'static str>,
    pub settable: Vec<SmolStr>,
}

impl Humidifier {
    pub fn new(dev: &Dev, row: &Row) -> Option<Self> {
        let (switch, current, target) = (row.dpcodes(), row.codes('n'), row.codes('z'));
        let mut any = switch.iter().chain(&current).chain(&target);
        if !any.any(|c| dev.knows(c) || dev.status.get(c).is_some()) {
            return None;
        }
        let mut h = Self {
            switch: dev.boolean(&switch, true),
            current: dev.integer(&current, false),
            target: dev.integer(&target, true),
            mode: dev.enumeration(&["mode"], true),
            missing: None,
        };
        if h.switch.is_none() || h.target.is_none() {
            let mut settable: Vec<SmolStr> = dev.function.keys().cloned().collect();
            settable.sort();
            h.missing = Some(Box::new(Missing {
                switch,
                target,
                settable,
            }));
        }
        Some(h)
    }

    pub fn features(&self) -> u32 {
        match self.mode {
            Some(_) => humidifier::feature::MODES,
            None => 0,
        }
    }

    /// The target's range, rounded, else HA's defaults.
    pub fn bounds(&self) -> (i64, i64) {
        let round = crate::num::round_int;
        self.target
            .as_ref()
            .map_or((0, 100), |t| (round(t.min()), round(t.max())))
    }

    pub fn is_on(&self, s: &Status) -> Option<bool> {
        self.switch?.read(s)
    }

    pub fn capabilities(&self, a: &mut Attributes) {
        let (min, max) = self.bounds();
        a.insert("min_humidity".into(), json!(min));
        a.insert("max_humidity".into(), json!(max));
        if let Some(mode) = &self.mode {
            a.insert("available_modes".into(), json!(mode.range));
        }
    }

    pub fn attributes(&self, s: &Status, a: &mut Attributes) {
        if let Some(h) = self.current.as_ref().and_then(|c| c.read_rounded(s)) {
            a.insert("current_humidity".into(), json!(h));
        }
        if let Some(h) = self.target.as_ref().and_then(|t| t.read_rounded(s)) {
            a.insert("humidity".into(), json!(h));
        }
        if let Some(mode) = &self.mode {
            a.insert("mode".into(), json!(mode.read(s)));
        }
    }

    /// `None` where HA raises `ActionDPCodeNotFoundError`.
    pub fn turn(&self, on: bool) -> Option<Vec<Value>> {
        Some(vec![self.switch?.command(on)])
    }

    pub fn set_humidity(&self, humidity: i64) -> Option<Result<Vec<Value>, String>> {
        let command = self.target.as_ref()?.command(humidity as f64, "int");
        Some(command.map(|c| vec![c]))
    }

    pub fn set_mode(&self, mode: &str) -> Result<Vec<Value>, String> {
        self.mode.iter().map(|m| m.command(mode)).collect()
    }

    /// What was looked for, for the error of a missing switch or target.
    pub fn missing(&self, target: bool) -> (Vec<SmolStr>, &[SmolStr]) {
        let Some(m) = &self.missing else {
            return Default::default();
        };
        let codes = if target { &m.target } else { &m.switch };
        let mut codes: Vec<SmolStr> = codes.iter().map(|c| SmolStr::new_static(c)).collect();
        codes.sort();
        (codes, &m.settable)
    }
}

#[derive(Debug)]
pub(super) struct Vacuum {
    pause: Option<Boolean>,
    status: Option<Enum>,
    charge: Option<Boolean>,
    locate: Option<Boolean>,
    /// Goes home by its mode `chargego`.
    mode: Option<Enum>,
    switch: Option<Boolean>,
    speed: Option<Enum>,
    pub features: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Action {
    Start,
    Stop,
    Pause,
    Home,
    Locate,
}

impl Vacuum {
    pub fn new(dev: &Dev) -> Self {
        use vacuum::feature;
        let mut v = Self {
            pause: dev.boolean(&["pause"], false),
            status: dev.enumeration(&["status"], false),
            charge: dev.boolean(&["switch_charge"], true),
            locate: dev.boolean(&["seek"], true),
            mode: dev
                .enumeration(&["mode"], true)
                .filter(|m| m.has("chargego")),
            switch: dev.boolean(&["power_go"], true),
            speed: dev.enumeration(&["suction"], true),
            features: feature::SEND_COMMAND,
        };
        for (has, bits) in [
            (v.pause.is_some(), feature::PAUSE),
            (v.charge.is_some() || v.mode.is_some(), feature::RETURN_HOME),
            (v.locate.is_some(), feature::LOCATE),
            (v.switch.is_some(), feature::START | feature::STOP),
            (v.pause.is_some() || v.status.is_some(), feature::STATE),
            (v.speed.is_some(), feature::FAN_SPEED),
        ] {
            if has {
                v.features |= bits;
            }
        }
        v
    }

    pub fn activity(&self, s: &Status) -> Option<&'static str> {
        if let Some(status) = self.status.as_ref().and_then(|e| e.read(s)) {
            return Some(match status {
                "charge_done" | "chargecompleted" | "chargego" | "charging" => "docked",
                "docking" | "goto_charge" => "returning",
                "paused" => "paused",
                "sleep" | "standby" => "idle",
                "cleaning" | "goto_pos" | "mop_clean" | "part_clean" | "pick_zone_clean"
                | "pos_arrived" | "pos_unarrive" | "random" | "smart_clean" | "smart"
                | "spot_clean" | "wall_clean" | "wall_follow" | "zone_clean" => "cleaning",
                _ => return None,
            });
        }
        (self.pause?.read(s) == Some(true)).then_some("paused")
    }

    pub fn capabilities(&self, a: &mut Attributes) {
        if let Some(speed) = &self.speed {
            a.insert("fan_speed_list".into(), json!(speed.range));
        }
    }

    pub fn attributes(&self, s: &Status, a: &mut Attributes) {
        if let Some(speed) = &self.speed {
            a.insert("fan_speed".into(), json!(speed.read(s)));
        }
    }

    pub fn act(&self, action: Action) -> Vec<Value> {
        let command = match action {
            Action::Start => self.switch.map(|b| b.command(true)),
            Action::Stop => self.switch.map(|b| b.command(false)),
            Action::Pause => self.pause.map(|b| b.command(true)),
            Action::Locate => self.locate.map(|b| b.command(true)),
            Action::Home => self.charge.map(|b| b.command(true)).or_else(|| {
                let mode = self.mode.as_ref()?;
                Some(json!({"code": mode.code, "value": "chargego"}))
            }),
        };
        command.into_iter().collect()
    }

    pub fn set_speed(&self, speed: &str) -> Result<Vec<Value>, String> {
        self.speed.iter().map(|e| e.command(speed)).collect()
    }
}
