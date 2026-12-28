//! What both families' devices come to: the features and the light
//! python-kasa 0.10.2 gives a device, and HA 2026.6.1's entity
//! descriptions for them. Which device has which, and every row and state,
//! is checked against HA (`vectors/*.json`).

use super::wire::Error;

/// python-kasa's `DeviceType`, as far as entities depend on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Plug,
    Strip,
    /// A socket of an IOT strip (a SMART strip's is a `Plug`).
    Socket,
    WallSwitch,
    Dimmer,
    Bulb,
    LightStrip,
    Fan,
    /// A hub, sensor, thermostat, vacuum, camera or chime: `hars` runs none
    /// as HA does.
    Other,
}

impl Kind {
    /// `get_device_name`'s name for a child with none.
    pub fn name(self) -> &'static str {
        match self {
            Self::Plug => "Plug",
            Self::Strip => "Strip",
            Self::Socket => "Stripsocket",
            Self::WallSwitch => "Wallswitch",
            Self::Dimmer => "Dimmer",
            Self::Bulb => "Bulb",
            Self::LightStrip => "Lightstrip",
            Self::Fan => "Fan",
            Self::Other => "Unknown",
        }
    }

    /// `DEVICETYPES_WITH_SPECIALIZED_PLATFORMS`: its primary features are
    /// its light's (or fan's), not entities of their own.
    pub fn specialized(self) -> bool {
        matches!(
            self,
            Self::Dimmer | Self::Bulb | Self::LightStrip | Self::Fan
        )
    }
}

/// A feature's value now.
#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    /// The device gives none: `unknown`.
    Unknown,
    /// Its query failed: `unavailable`.
    Gone,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Time(jiff::Timestamp),
    /// A number and the highest it can be.
    Number(i64, i64),
    /// The option chosen, and all of them.
    Choice(usize, Vec<String>),
    /// A button.
    Action,
}

/// Where a feature's entity belongs, and python-kasa's category for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Primary,
    Config,
    /// `diagnostic`, enabled.
    Info,
    /// `diagnostic`, disabled when made.
    Debug,
}

/// HA's description of a feature's entity.
#[derive(Debug, PartialEq, Eq)]
pub struct Desc {
    pub key: &'static str,
    pub domain: &'static str,
    /// Its name (none for `state`, which is named after its device).
    pub name: &'static str,
    pub class: Option<&'static str>,
    pub unit: Option<&'static str>,
    pub state_class: Option<&'static str>,
    pub category: Category,
    /// `precision_hint`.
    pub precision: Option<u8>,
    /// What follows the device's id in the unique id.
    pub suffix: &'static str,
}

const fn d(
    domain: &'static str,
    key: &'static str,
    name: &'static str,
    category: Category,
    class: Option<&'static str>,
) -> Desc {
    Desc {
        key,
        domain,
        name,
        class,
        unit: None,
        state_class: None,
        category,
        precision: None,
        suffix: key,
    }
}

const fn measured(mut desc: Desc, unit: &'static str, precision: Option<u8>) -> Desc {
    desc.unit = Some(unit);
    desc.state_class = Some("measurement");
    desc.precision = precision;
    desc
}

const fn energy(mut desc: Desc, suffix: &'static str) -> Desc {
    desc.unit = Some("kWh");
    desc.state_class = Some("total_increasing");
    desc.precision = Some(3);
    desc.suffix = suffix;
    desc
}

const fn renamed(mut desc: Desc, suffix: &'static str) -> Desc {
    desc.suffix = suffix;
    desc
}

/// Every feature `hars` has an entity for.
pub static DESCS: &[Desc] = {
    use Category::*;
    &[
        d("switch", "state", "", Primary, None),
        d("switch", "led", "LED", Config, None),
        d(
            "switch",
            "auto_off_enabled",
            "Auto-off enabled",
            Config,
            None,
        ),
        d(
            "switch",
            "auto_update_enabled",
            "Auto-update enabled",
            Config,
            None,
        ),
        d(
            "switch",
            "smooth_transitions",
            "Smooth transitions",
            Config,
            None,
        ),
        d("switch", "child_lock", "Child lock", Config, None),
        d("switch", "pir_enabled", "Motion sensor", Config, None),
        d("switch", "fan_sleep_mode", "Fan sleep mode", Config, None),
        d(
            "binary_sensor",
            "overheated",
            "Overheated",
            Info,
            Some("problem"),
        ),
        d(
            "binary_sensor",
            "overloaded",
            "Overloaded",
            Info,
            Some("problem"),
        ),
        d(
            "binary_sensor",
            "cloud_connection",
            "Cloud connection",
            Info,
            Some("connectivity"),
        ),
        d("button", "reboot", "Restart", Debug, Some("restart")),
        d("number", "auto_off_minutes", "Turn off in", Config, None),
        d(
            "number",
            "power_protection_threshold",
            "Power protection",
            Config,
            None,
        ),
        d("number", "smooth_transition_on", "Smooth on", Config, None),
        d(
            "number",
            "smooth_transition_off",
            "Smooth off",
            Config,
            None,
        ),
        d("select", "light_preset", "Light preset", Config, None),
        renamed(
            measured(
                d(
                    "sensor",
                    "current_consumption",
                    "Current consumption",
                    Primary,
                    Some("power"),
                ),
                "W",
                Some(1),
            ),
            "current_power_w",
        ),
        measured(
            d("sensor", "voltage", "Voltage", Primary, Some("voltage")),
            "V",
            Some(1),
        ),
        renamed(
            measured(
                d("sensor", "current", "Current", Primary, Some("current")),
                "A",
                Some(2),
            ),
            "current_a",
        ),
        energy(
            d(
                "sensor",
                "consumption_today",
                "Today's consumption",
                Info,
                Some("energy"),
            ),
            "today_energy_kwh",
        ),
        energy(
            d(
                "sensor",
                "consumption_this_month",
                "This month's consumption",
                Info,
                Some("energy"),
            ),
            "consumption_this_month",
        ),
        energy(
            d(
                "sensor",
                "consumption_total",
                "Total consumption",
                Info,
                Some("energy"),
            ),
            "total_energy_kwh",
        ),
        // The description disables it, whatever the category.
        d("sensor", "on_since", "On since", Debug, Some("timestamp")),
        measured(
            d(
                "sensor",
                "rssi",
                "Signal strength",
                Debug,
                Some("signal_strength"),
            ),
            "dBm",
            None,
        ),
        Desc {
            state_class: Some("measurement"),
            ..d("sensor", "signal_level", "Signal level", Info, None)
        },
        d("sensor", "ssid", "SSID", Debug, None),
        d(
            "sensor",
            "auto_off_at",
            "Auto-off at",
            Info,
            Some("timestamp"),
        ),
        d(
            "sensor",
            "device_time",
            "Device time",
            Debug,
            Some("timestamp"),
        ),
    ]
};

/// A light's capabilities and state (python-kasa's `Light`, `LightPreset`
/// and `LightEffect` modules).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Light {
    pub on: bool,
    /// 0 to 100.
    pub brightness: Option<i64>,
    /// The range of white, for a light that has one.
    pub kelvin: Option<(i64, i64)>,
    pub color_temp: Option<i64>,
    /// For a colour light.
    pub hs: Option<(i64, i64)>,
    /// `TPLinkLightEffectEntity`, which sets a colour or a temperature in
    /// one command.
    pub has_effects: bool,
    /// The effects that can be chosen, `Off` first: a SMART bulb's. A light
    /// strip's are in no reply, only in python-kasa's table.
    pub effects: Option<Vec<String>>,
    /// The effect running.
    pub effect: Option<String>,
}

/// One device, or one child of it, as the last update left it.
#[derive(Debug, Clone, PartialEq)]
pub struct Dev {
    /// `device_id`: the registry identifier.
    pub id: String,
    pub mac: String,
    /// `None` for an empty one.
    pub alias: Option<String>,
    pub model: String,
    pub sw: String,
    pub hw: String,
    pub kind: Kind,
    pub features: Vec<(&'static str, Val)>,
    pub light: Option<Light>,
}

impl Dev {
    pub fn get(&self, key: &str) -> Option<&Val> {
        self.features
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v)
    }
}

/// What a light is told, in one command.
#[derive(Debug, Clone, PartialEq)]
pub enum LightOp {
    /// Milliseconds.
    On {
        brightness: Option<i64>,
        transition: Option<i64>,
    },
    Off {
        transition: Option<i64>,
    },
    Kelvin {
        kelvin: i64,
        brightness: Option<i64>,
        transition: Option<i64>,
    },
    Color {
        hue: i64,
        saturation: i64,
        brightness: Option<i64>,
        transition: Option<i64>,
    },
    /// `None` stops the effect.
    Effect {
        name: Option<String>,
        brightness: Option<i64>,
    },
}

/// What a feature is told.
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    Bool(bool),
    Int(i64),
    /// An option's index.
    Option(usize),
    Press,
}

/// A command for a feature that no longer exists (the device changed).
pub fn missing(what: &str) -> Error {
    Error::Device(format!("The device no longer has {what}"))
}

/// `on_since` as python-kasa keeps it: the time it was switched on, moved
/// only when a reply puts it more than 5 s later.
#[derive(Debug, Default)]
pub struct Since(Vec<(String, jiff::Timestamp)>);

impl Since {
    pub fn at(&mut self, id: &str, now: jiff::Timestamp, on_for: Option<i64>) -> Val {
        let old = self.0.iter().position(|(i, _)| i == id);
        let Some(seconds) = on_for else {
            old.map(|i| self.0.swap_remove(i));
            return Val::Unknown;
        };
        let new = now
            .checked_sub(jiff::SignedDuration::from_secs(seconds))
            .unwrap_or(now);
        match old {
            Some(i) => {
                if new.duration_since(self.0[i].1) > jiff::SignedDuration::from_secs(5) {
                    self.0[i].1 = new;
                }
                Val::Time(self.0[i].1)
            }
            None => {
                self.0.push((id.to_owned(), new));
                Val::Time(new)
            }
        }
    }
}
