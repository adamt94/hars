//! What each entity is in Apple Home (`accessories.py`'s `get_accessory`,
//! `type_switches.py`, `type_locks.py`, `type_sensors.py`), and how its state
//! and commands go to and fro. The larger ones have files of their own.

use super::alarm::Alarm;
use super::climate::{Thermostat, WaterHeater};
use super::cover::{Garage, Opening};
use super::fan::Fan;
use super::humidifier::Humidifier;
use super::light::Light;
use super::media::{Player, Television, plays};
use crate::hap::served::{Accessory, At, Limits, Num, Numbers};
use crate::num::py_float_str;
use ha_core::{EntityId, Hass, State};
use serde_json::{Map, Value, json};
use std::time::Duration;

mod category {
    pub const FAN: u8 = 3;
    pub const GARAGE_DOOR_OPENER: u8 = 4;
    pub const LIGHTBULB: u8 = 5;
    pub const DOOR_LOCK: u8 = 6;
    pub const OUTLET: u8 = 7;
    pub const SWITCH: u8 = 8;
    pub const THERMOSTAT: u8 = 9;
    pub const SENSOR: u8 = 10;
    pub const ALARM_SYSTEM: u8 = 11;
    pub const DOOR: u8 = 12;
    pub const WINDOW: u8 = 13;
    pub const WINDOW_COVERING: u8 = 14;
    pub const AIR_PURIFIER: u8 = 19;
    pub const HUMIDIFIER: u8 = 22;
    pub const SPRINKLER: u8 = 28;
    pub const FAUCET: u8 = 29;
    pub const SHOWER_HEAD: u8 = 30;
    pub const TELEVISION: u8 = 31;
    pub const RECEIVER: u8 = 34;
}

/// `ACTIVATE_ONLY_RESET_SECONDS`.
const RESET: Duration = Duration::from_secs(10);

/// A service call a controller's change leads to (`async_call_service`).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Call {
    /// The accessory's.
    pub entity: EntityId,
    pub name: String,
    pub domain: &'static str,
    pub service: String,
    pub data: Map<String, Value>,
    /// What `homekit_state_change` says was set.
    pub value: Value,
}

/// What a controller's change leads to, in order.
#[derive(Debug, Clone)]
pub(super) enum Act {
    Call(Call),
    /// An event for automations.
    Fire(ha_core::EventKind),
}

/// When an accessory wants [`Thing::due`]: once more, or instead of what it
/// wanted before.
#[derive(Debug, Clone, Copy)]
pub(super) enum Later {
    Also(Duration),
    Instead(Duration),
}

/// An accessory while something is done with it.
pub(super) struct Desk<'a> {
    pub hass: &'a Hass,
    pub entity: &'a EntityId,
    pub accessory: &'a mut Accessory,
    pub calls: &'a mut Vec<Act>,
    /// When the accessory wants [`Thing::due`].
    pub later: &'a mut Vec<Later>,
    /// What was asked for can't be done: the controller is told so.
    pub failed: bool,
}

impl Desk<'_> {
    pub fn call(&mut self, domain: &'static str, service: &str, data: Value, value: Value) {
        self.calls.push(Act::Call(Call {
            entity: self.entity.clone(),
            name: self.accessory.name.clone(),
            domain,
            service: service.to_owned(),
            data: data.as_object().cloned().unwrap_or_default(),
            value,
        }));
    }

    /// One for the accessory's own entity.
    pub fn act(&mut self, domain: &'static str, service: &str) {
        let data = json!({"entity_id": self.entity});
        self.call(domain, service, data, Value::Null);
    }

    fn state(&self, entity: &str) -> Option<std::sync::Arc<State>> {
        self.hass.states().get(&EntityId::parse(entity).ok()?)
    }
}

pub(super) trait Thing: Send {
    /// `async_update_state`.
    fn update(&mut self, desk: &mut Desk<'_>, state: &State);
    /// A characteristic's `setter_callback`. Not of those in the
    /// accessory's information: they are no part of what it does.
    fn written(&mut self, _: &mut Desk<'_>, _: At, _: &Value) {}
    /// A service's: all that one request changed, as it was sent.
    fn all_written(&mut self, _: &mut Desk<'_>, _: &[(At, Value)]) {}
    /// The time it asked for has come.
    fn due(&mut self, _: &mut Desk<'_>) {}
    /// Values that are only worked out when they are read.
    fn read(&mut self, _: &mut Desk<'_>) {}
    /// The other entities it shows something of.
    fn follows(&self) -> Vec<EntityId> {
        Vec::new()
    }
    /// The state of one of them, before and now.
    fn linked(&mut self, _: &mut Desk<'_>, _: Option<&State>, _: &State) {}
    /// `_reload_on_change_attrs`, but for those of all: the attributes that
    /// make it something else.
    fn reshapes(&self) -> &'static [&'static str] {
        &[]
    }
}

/// The entity's config in the entry's options.
pub(super) type Config = Map<String, Value>;

pub(super) fn text<'a>(config: &'a Config, key: &str) -> Option<&'a str> {
    config.get(key).and_then(Value::as_str)
}

pub(super) fn features(state: &State) -> u64 {
    let features = state.attributes.get("supported_features");
    features.and_then(Value::as_u64).unwrap_or(0)
}

/// An entity the config links the accessory with.
pub(super) fn linked(config: &Config, key: &str) -> Option<EntityId> {
    EntityId::parse(text(config, key)?).ok()
}

/// Python's `value == number`, of what a controller sent.
pub(super) fn is(value: &Value, number: i64) -> bool {
    ha_core::py::eq_json(value, &number.into())
}

/// Python's `bool(value)`, of a plain value.
pub(super) fn truthy(value: &Value) -> bool {
    !(value.is_null() || *value == "" || is(value, 0))
}

/// `temperature_to_homekit`, by the unit of the state.
pub(super) fn celsius(number: f64, state: &State) -> Option<f64> {
    let unit = state.attributes.get("unit_of_measurement");
    Some(match unit.and_then(Value::as_str) {
        None | Some("°C") => number,
        Some("°F") => (number - 32.0) / 1.8,
        Some("K") => number - 273.15,
        Some(_) => return None,
    })
}

/// The `density_to_air_quality` functions.
pub(super) fn air_quality(kind: Air, density: f64) -> usize {
    let steps = match kind {
        Air::Particulate | Air::Pm25 => [9.0, 35.4, 55.4, 125.4],
        Air::Pm10 => [54.0, 154.0, 254.0, 354.0],
        Air::Nitrogen => [30.0, 60.0, 80.0, 90.0],
        Air::Volatile => [250.0, 500.0, 1000.0, 3000.0],
    };
    1 + steps.iter().filter(|step| density > **step).count()
}

/// `convert_to_float`, but for what no characteristic can show.
pub(super) fn float(state: &str) -> Option<f64> {
    py_float_str(state).filter(|f| f.is_finite())
}

/// Home Assistant serves these too.
pub(super) fn not_yet(domain: &str) -> bool {
    domain == "camera"
}

/// `state_needs_accessory_mode`, of what is served.
pub(super) fn is_best_alone(state: &State) -> bool {
    match state.entity_id.domain() {
        "lock" => true,
        "media_player" => {
            let class = state.attributes.get("device_class");
            matches!(class.and_then(Value::as_str), Some("tv" | "receiver"))
        }
        // `ACTIVITY`.
        "remote" => features(state) & 4 != 0,
        _ => false,
    }
}

/// What an entity becomes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Type {
    Binary,
    Light,
    Lock,
    Temperature,
    Humidity,
    /// Its characteristic for what it measures.
    Air(Air),
    Monoxide,
    Dioxide,
    Illuminance,
    Outlet,
    Switch,
    Vacuum,
    Mower,
    /// A switch that is one: its category and the valve's type.
    ValveSwitch(u8, i64),
    /// Its category and the valve's type.
    Valve(u8, i64),
    Select,
    Alarm,
    Garage,
    Window,
    Door,
    Covering,
    /// One that only opens and closes.
    CoveringBasic,
    Fan,
    Purifier,
    Humidifier,
    Thermostat,
    WaterHeater,
    Player,
    Television,
    Receiver,
    /// A remote with activities.
    Remote,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Air {
    Particulate,
    Pm10,
    Pm25,
    Nitrogen,
    Volatile,
}

/// `get_accessory`'s choice. `None` for one that Apple Home has nothing
/// like, or that isn't done yet.
pub(super) fn choose(state: &State, config: &Config) -> Option<Type> {
    let attribute = |key: &str| state.attributes.get(key).and_then(Value::as_str);
    let class = attribute("device_class");
    let id = state.entity_id.as_str();
    Some(match state.entity_id.domain() {
        "binary_sensor" | "device_tracker" | "person" => Type::Binary,
        "light" => Type::Light,
        "lock" => Type::Lock,
        "sensor" => {
            let unit = attribute("unit_of_measurement");
            match (class, unit) {
                (Some("temperature"), _) | (_, Some("°C" | "°F")) => Type::Temperature,
                (Some("humidity"), Some("%")) => Type::Humidity,
                (Some("pm10"), _) => Type::Air(Air::Pm10),
                (Some("pm25"), _) => Type::Air(Air::Pm25),
                (Some("nitrogen_dioxide"), _) => Type::Air(Air::Nitrogen),
                (Some("volatile_organic_compounds"), _) => Type::Air(Air::Volatile),
                (Some("gas"), _) => Type::Air(Air::Particulate),
                (Some("carbon_monoxide"), _) => Type::Monoxide,
                (Some("carbon_dioxide"), _) => Type::Dioxide,
                (Some("illuminance"), _) | (_, Some("lx")) => Type::Illuminance,
                _ if id.contains("pm10") => Type::Air(Air::Pm10),
                _ if id.contains("pm25") => Type::Air(Air::Pm25),
                _ if id.contains("gas") => Type::Air(Air::Particulate),
                _ if id.contains("co2") => Type::Dioxide,
                _ => return None,
            }
        }
        "switch" => match text(config, "type") {
            Some("outlet") => Type::Outlet,
            Some("faucet") => Type::ValveSwitch(category::FAUCET, 3),
            Some("shower") => Type::ValveSwitch(category::SHOWER_HEAD, 2),
            Some("sprinkler") => Type::ValveSwitch(category::SPRINKLER, 1),
            Some("valve") => Type::ValveSwitch(category::FAUCET, 0),
            Some(_) => Type::Switch,
            None if class == Some("outlet") => Type::Outlet,
            None => Type::Switch,
        },
        "valve" => Type::Valve(category::FAUCET, 0),
        "vacuum" => Type::Vacuum,
        // `DOCK` and `START_MOWING`.
        "lawn_mower" if features(state) & 5 == 5 => Type::Mower,
        // `ACTIVITY`.
        "remote" if features(state) & 4 != 0 => Type::Remote,
        "automation" | "button" | "input_boolean" | "input_button" | "remote" | "scene"
        | "script" => Type::Switch,
        "input_select" | "select" => Type::Select,
        "alarm_control_panel" => Type::Alarm,
        "cover" => {
            let has = |feature| features(state) & feature != 0;
            // `OPEN` or `CLOSE`, `SET_POSITION` and `SET_TILT_POSITION`.
            let (moves, positions, tilts) = (has(1 | 2), has(4), has(128));
            match class {
                Some("garage" | "gate") if moves => Type::Garage,
                Some("window") if positions => Type::Window,
                Some("door") if positions => Type::Door,
                _ if positions => Type::Covering,
                _ if moves => Type::CoveringBasic,
                _ if tilts => Type::Covering,
                _ => return None,
            }
        }
        "fan" => match text(config, "type") {
            Some("air_purifier") => Type::Purifier,
            _ => Type::Fan,
        },
        "humidifier" => Type::Humidifier,
        "climate" => Type::Thermostat,
        "water_heater" => Type::WaterHeater,
        "media_player" => match class {
            Some("receiver") => Type::Receiver,
            Some("tv") => Type::Television,
            _ if plays(state, config) => Type::Player,
            _ => return None,
        },
        _ => return None,
    })
}

impl Type {
    pub fn category(self) -> u8 {
        match self {
            Self::Light => category::LIGHTBULB,
            Self::Lock => category::DOOR_LOCK,
            Self::Outlet => category::OUTLET,
            Self::Switch | Self::Vacuum | Self::Mower | Self::Select | Self::Player => {
                category::SWITCH
            }
            Self::Thermostat | Self::WaterHeater => category::THERMOSTAT,
            Self::Television | Self::Remote => category::TELEVISION,
            Self::Receiver => category::RECEIVER,
            Self::ValveSwitch(category, _) | Self::Valve(category, _) => category,
            Self::Alarm => category::ALARM_SYSTEM,
            Self::Garage => category::GARAGE_DOOR_OPENER,
            Self::Window => category::WINDOW,
            Self::Door => category::DOOR,
            Self::Covering | Self::CoveringBasic => category::WINDOW_COVERING,
            Self::Fan => category::FAN,
            Self::Purifier => category::AIR_PURIFIER,
            Self::Humidifier => category::HUMIDIFIER,
            Self::Binary
            | Self::Temperature
            | Self::Humidity
            | Self::Air(_)
            | Self::Monoxide
            | Self::Dioxide
            | Self::Illuminance => category::SENSOR,
        }
    }

    /// Its class in Home Assistant.
    pub fn class(self) -> &'static str {
        match self {
            Self::Binary => "BinarySensor",
            Self::Light => "Light",
            Self::Lock => "Lock",
            Self::Temperature => "TemperatureSensor",
            Self::Humidity => "HumiditySensor",
            Self::Air(Air::Particulate) => "AirQualitySensor",
            Self::Air(Air::Pm10) => "PM10Sensor",
            Self::Air(Air::Pm25) => "PM25Sensor",
            Self::Air(Air::Nitrogen) => "NitrogenDioxideSensor",
            Self::Air(Air::Volatile) => "VolatileOrganicCompoundsSensor",
            Self::Monoxide => "CarbonMonoxideSensor",
            Self::Dioxide => "CarbonDioxideSensor",
            Self::Illuminance => "LightSensor",
            Self::Outlet => "Outlet",
            Self::Switch => "Switch",
            Self::Vacuum => "Vacuum",
            Self::Mower => "LawnMower",
            Self::ValveSwitch(..) => "ValveSwitch",
            Self::Valve(..) => "Valve",
            Self::Select => "SelectSwitch",
            Self::Alarm => "SecuritySystem",
            Self::Garage => "GarageDoorOpener",
            Self::Window => "Window",
            Self::Door => "Door",
            Self::Covering => "WindowCovering",
            Self::CoveringBasic => "WindowCoveringBasic",
            Self::Fan => "Fan",
            Self::Purifier => "AirPurifier",
            Self::Humidifier => "HumidifierDehumidifier",
            Self::Thermostat => "Thermostat",
            Self::WaterHeater => "WaterHeater",
            Self::Player => "MediaPlayer",
            Self::Television => "TelevisionMediaPlayer",
            Self::Receiver => "ReceiverMediaPlayer",
            Self::Remote => "ActivityRemote",
        }
    }

    /// Adds its services to the accessory and shows its state. `None` if
    /// the entity lacks what they need.
    pub fn make(
        self,
        desk: &mut Desk<'_>,
        numbers: &mut dyn Numbers,
        state: &State,
        config: &Config,
    ) -> Option<Box<dyn Thing>> {
        let a = &mut *desk.accessory;
        let mut simple = |service: &str, shown: &str, how: How| {
            let service = a.add(numbers, service, "", &[]);
            let on = a.find(service, shown);
            Box::new(Simple { on, how })
        };
        let mut thing: Box<dyn Thing> = match self {
            Self::Light => Box::new(Light::new(desk, numbers, state)?),
            Self::Outlet => {
                let outlet = simple("Outlet", "On", How::Outlet);
                let used = a.find(outlet.on.0, "OutletInUse");
                a.init(used, true);
                outlet
            }
            Self::Switch => simple("Switch", "On", How::Switch),
            Self::Vacuum => simple("Switch", "On", How::Vacuum),
            Self::Mower => simple("Switch", "On", How::Mower),
            Self::Temperature => {
                let sensor = simple("TemperatureSensor", "CurrentTemperature", How::Celsius);
                let limits = Limits {
                    min: Some(Num::I(-273)),
                    max: Some(Num::I(999)),
                    step: None,
                };
                a.limit(sensor.on, limits);
                sensor
            }
            Self::Humidity => simple("HumiditySensor", "CurrentRelativeHumidity", How::Number),
            Self::Illuminance => simple("LightSensor", "CurrentAmbientLightLevel", How::Number),
            Self::Binary => {
                let class = state.attributes.get("device_class").and_then(Value::as_str);
                let (service, shown) = match class {
                    Some("carbon_monoxide" | "gas") => {
                        ("CarbonMonoxideSensor", "CarbonMonoxideDetected")
                    }
                    Some("door" | "garage_door" | "opening" | "window") => {
                        ("ContactSensor", "ContactSensorState")
                    }
                    Some("moisture") => ("LeakSensor", "LeakDetected"),
                    Some("motion") => ("MotionSensor", "MotionDetected"),
                    Some("smoke") => ("SmokeSensor", "SmokeDetected"),
                    _ => ("OccupancySensor", "OccupancyDetected"),
                };
                simple(service, shown, How::Detected)
            }
            Self::Lock => {
                let bell = Bell::new(a, numbers, desk.hass, config);
                let lock = a.add(numbers, "LockMechanism", "", &[]);
                let current = a.find(lock, "LockCurrentState");
                let target = a.find(lock, "LockTargetState");
                a.init(current, 3);
                a.init(target, 1);
                let code = config.get("code").filter(|c| !c.is_null() && **c != "");
                Box::new(Lock {
                    current,
                    target,
                    code: code.cloned(),
                    bell,
                })
            }
            Self::Air(kind) => {
                let density = match kind {
                    Air::Particulate => "AirParticulateDensity",
                    Air::Pm10 => "PM10Density",
                    Air::Pm25 => "PM2.5Density",
                    Air::Nitrogen => "NitrogenDioxideDensity",
                    Air::Volatile => "VOCDensity",
                };
                let service = a.add(numbers, "AirQualitySensor", "", &[density]);
                let density = a.find(service, density);
                if kind == Air::Volatile {
                    let limits = Limits {
                        min: Some(Num::I(0)),
                        max: Some(Num::I(5000)),
                        step: None,
                    };
                    a.limit(density, limits);
                }
                let quality = a.find(service, "AirQuality");
                Box::new(Quality {
                    kind,
                    quality,
                    density,
                })
            }
            Self::Monoxide | Self::Dioxide => {
                let (service, name, option, usual) = match self {
                    Self::Monoxide => ("CarbonMonoxideSensor", "CarbonMonoxide", "co", 25.0),
                    _ => ("CarbonDioxideSensor", "CarbonDioxide", "co2", 1000.0),
                };
                let of = |what: &str| format!("{name}{what}");
                let (level, peak) = (of("Level"), of("PeakLevel"));
                let service = a.add(numbers, service, "", &[&level, &peak]);
                let threshold = config.get(&format!("{option}_threshold"));
                Box::new(Gas {
                    level: a.find(service, &level),
                    peak: a.find(service, &peak),
                    detected: a.find(service, &of("Detected")),
                    threshold: threshold.and_then(Value::as_f64).unwrap_or(usual),
                })
            }
            Self::Select => {
                let options = state.attributes.get("options")?.as_array()?;
                let mut all = Vec::with_capacity(options.len());
                for option in options.iter().filter_map(Value::as_str) {
                    let more = ["Name", "ConfiguredName", "InUse"];
                    let service = a.add(numbers, "Outlet", option, &more);
                    let name = super::about::clean(option);
                    a.init(a.find(service, "Name"), name.clone());
                    a.init(a.find(service, "ConfiguredName"), name);
                    all.push((option.to_owned(), a.find(service, "On")));
                }
                if all.is_empty() {
                    return None;
                }
                // Home Assistant means to make the first the primary one.
                for service in &mut a.services {
                    service.primary = Some(false);
                }
                Box::new(Select { options: all })
            }
            Self::ValveSwitch(_, kind) | Self::Valve(_, kind) => {
                Box::new(Valve::new(desk, numbers, kind, config))
            }
            Self::Alarm => Box::new(Alarm::new(desk, numbers, state, config)),
            Self::Garage => Box::new(Garage::new(desk, numbers, config)),
            Self::Window => Box::new(Opening::new(desk, numbers, state, "Window", false)),
            Self::Door => Box::new(Opening::new(desk, numbers, state, "Door", false)),
            Self::Covering | Self::CoveringBasic => {
                let basic = self == Self::CoveringBasic;
                Box::new(Opening::new(desk, numbers, state, "WindowCovering", basic))
            }
            Self::Fan | Self::Purifier => {
                let purifies = self == Self::Purifier;
                Box::new(Fan::new(desk, numbers, state, config, purifies))
            }
            Self::Humidifier => Box::new(Humidifier::new(desk, numbers, state, config)?),
            Self::Thermostat => Box::new(Thermostat::new(desk, numbers, state)?),
            Self::WaterHeater => Box::new(WaterHeater::new(desk, numbers, state)),
            Self::Player => Box::new(Player::new(desk, numbers, state, config)),
            Self::Television | Self::Receiver | Self::Remote => {
                Box::new(Television::new(desk, numbers, state))
            }
        };
        // Of two that say the same, the later one counts: a humidifier's
        // sensor, but a garage door itself.
        let first = self == Self::Humidifier;
        if first {
            thing.update(desk, state);
        }
        for entity in thing.follows() {
            if let Some(there) = desk.hass.states().get(&entity) {
                thing.linked(desk, None, &there);
            }
        }
        if !first {
            thing.update(desk, state);
        }
        Some(thing)
    }
}

/// One that shows, and perhaps sets, a single value.
struct Simple {
    on: At,
    how: How,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum How {
    Outlet,
    Switch,
    Vacuum,
    Mower,
    Celsius,
    Number,
    Detected,
}

/// What can only be set off (`ACTIVATE_ONLY_SWITCH_DOMAINS`).
fn activates(domain: &str) -> bool {
    matches!(domain, "button" | "input_button" | "scene" | "script")
}

impl Thing for Simple {
    fn update(&mut self, desk: &mut Desk<'_>, state: &State) {
        let shown = state.state.as_str();
        let value: Value = match self.how {
            How::Switch if activates(state.entity_id.domain()) => return,
            How::Outlet | How::Switch => (shown == "on").into(),
            How::Vacuum => matches!(shown, "cleaning" | "on").into(),
            How::Mower => matches!(shown, "mowing" | "on").into(),
            How::Detected => matches!(shown, "on" | "home").into(),
            How::Number => match float(shown) {
                Some(number) => number.into(),
                None => return,
            },
            How::Celsius => {
                let Some(number) = float(shown).and_then(|n| celsius(n, state)) else {
                    return;
                };
                number.into()
            }
        };
        desk.accessory.set(self.on, value);
    }

    fn written(&mut self, desk: &mut Desk<'_>, _: At, value: &Value) {
        let on = *value == true;
        let turn = if on { "turn_on" } else { "turn_off" };
        let has = |feature| {
            let state = desk.hass.states().get(desk.entity);
            state.is_some_and(|s| features(&s) & feature != 0)
        };
        match self.how {
            How::Outlet => desk.act("switch", turn),
            How::Vacuum => {
                let service = match on {
                    true if has(8192) => "start",
                    false if has(16) => "return_to_base",
                    _ => turn,
                };
                desk.act("vacuum", service);
            }
            How::Mower => desk.act("lawn_mower", if on { "start_mowing" } else { "dock" }),
            How::Switch => {
                let once = activates(desk.entity.domain());
                if once && !on {
                    return;
                }
                match desk.entity.domain() {
                    // A script is an action of its own name.
                    "script" => {
                        let name = desk.entity.object_id().to_owned();
                        desk.call("script", &name, json!({}), Value::Null);
                    }
                    "button" => desk.act("button", "press"),
                    "input_button" => desk.act("input_button", "press"),
                    "automation" => desk.act("automation", turn),
                    "input_boolean" => desk.act("input_boolean", turn),
                    "remote" => desk.act("remote", turn),
                    "scene" => desk.act("scene", turn),
                    _ => desk.act("switch", turn),
                }
                if once {
                    desk.later.push(Later::Also(RESET));
                }
            }
            How::Celsius | How::Number | How::Detected => {}
        }
    }

    /// `reset_switch`.
    fn due(&mut self, desk: &mut Desk<'_>) {
        desk.accessory.set(self.on, false);
    }
}

struct Lock {
    current: At,
    target: At,
    code: Option<Value>,
    bell: Option<Bell>,
}

/// The doorbell of a lock (`doorbell.py`).
struct Bell {
    entity: EntityId,
    /// Of the bell, and of a button for automations.
    rings: [At; 2],
}

impl Bell {
    fn new(
        a: &mut Accessory,
        numbers: &mut dyn Numbers,
        hass: &Hass,
        config: &Config,
    ) -> Option<Self> {
        let entity = linked(config, "linked_doorbell_sensor")?;
        hass.states().get(&entity)?;
        let bell = a.add(numbers, "Doorbell", "", &[]);
        a.lead(bell);
        let button = a.add(numbers, "StatelessProgrammableSwitch", "", &[]);
        a.add(numbers, "Speaker", "", &[]);
        let rings = [bell, button].map(|s| a.find(s, "ProgrammableSwitchEvent"));
        a.allow(rings[1], &[0]);
        Some(Self { entity, rings })
    }
}

impl Thing for Lock {
    fn follows(&self) -> Vec<EntityId> {
        self.bell.iter().map(|bell| bell.entity.clone()).collect()
    }

    fn linked(&mut self, desk: &mut Desk<'_>, old: Option<&State>, state: &State) {
        let Some(bell) = &self.bell else { return };
        if old.is_some_and(|old| old.state == state.state) {
            return;
        }
        // An event entity's state is the time of the last press.
        let pressed = bell.entity.domain() == "event"
            && old.is_some_and(|old| old.state != "unavailable")
            && !matches!(state.state.as_str(), "unknown" | "unavailable");
        if pressed || state.state == "on" {
            for at in bell.rings {
                desk.accessory.set(at, 0);
            }
        }
    }

    fn update(&mut self, desk: &mut Desk<'_>, state: &State) {
        let (current, target) = match state.state.as_str() {
            "unlocked" => (0, Some(0)),
            "unlocking" => (1, Some(0)),
            "locking" => (0, Some(1)),
            "locked" => (1, Some(1)),
            "jammed" => (2, None),
            _ => (3, None),
        };
        if let Some(target) = target {
            desk.accessory.set(self.target, target);
        }
        desk.accessory.set(self.current, current);
    }

    fn written(&mut self, desk: &mut Desk<'_>, at: At, value: &Value) {
        if at != self.target {
            return;
        }
        let mut data = json!({"entity_id": desk.entity});
        if let Some(code) = &self.code {
            data["code"] = code.clone();
        }
        let service = if *value == 1 { "lock" } else { "unlock" };
        desk.call("lock", service, data, Value::Null);
    }
}

struct Quality {
    kind: Air,
    quality: At,
    density: At,
}

impl Thing for Quality {
    fn update(&mut self, desk: &mut Desk<'_>, state: &State) {
        let Some(density) = float(&state.state) else {
            return;
        };
        desk.accessory.set(self.density, density);
        let quality = air_quality(self.kind, density);
        desk.accessory.set(self.quality, quality);
    }
}

struct Gas {
    level: At,
    peak: At,
    detected: At,
    threshold: f64,
}

impl Thing for Gas {
    fn update(&mut self, desk: &mut Desk<'_>, state: &State) {
        let Some(level) = float(&state.state) else {
            return;
        };
        let a = &mut *desk.accessory;
        a.set(self.level, level);
        if level > a.get(self.peak).number() {
            a.set(self.peak, level);
        }
        a.set(self.detected, level > self.threshold);
    }
}

struct Select {
    options: Vec<(String, At)>,
}

impl Thing for Select {
    fn update(&mut self, desk: &mut Desk<'_>, state: &State) {
        let current = super::about::clean(&state.state);
        for (option, on) in &self.options {
            desk.accessory.set(*on, *option == current);
        }
    }

    fn written(&mut self, desk: &mut Desk<'_>, at: At, _: &Value) {
        let Some((option, _)) = self.options.iter().find(|(_, on)| *on == at) else {
            return;
        };
        let domain = match desk.entity.domain() {
            "select" => "select",
            _ => "input_select",
        };
        let data = json!({"entity_id": desk.entity, "option": option});
        desk.call(domain, "select_option", data, Value::Null);
    }
}

struct Valve {
    active: At,
    in_use: At,
    /// How long it runs, and the entity that says so.
    duration: Option<(At, String)>,
    /// How much longer, and the entity that says when it ends.
    remaining: Option<(At, String)>,
}

impl Valve {
    fn new(desk: &mut Desk<'_>, numbers: &mut dyn Numbers, kind: i64, config: &Config) -> Self {
        let of = |key: &str| text(config, key).filter(|e| !e.is_empty());
        let duration = of("linked_valve_duration");
        let end = of("linked_valve_end_time");
        let more: Vec<&str> = [
            duration.map(|_| "SetDuration"),
            end.map(|_| "RemainingDuration"),
        ]
        .into_iter()
        .flatten()
        .collect();
        let limits = duration.and_then(|e| desk.state(e));
        let limit = |key: &str, usual: i64| {
            let given = limits.as_ref().and_then(|s| s.attributes.get(key));
            let given = given.and_then(Value::as_f64);
            Some(Num::I(given.map_or(usual, |n| n as i64)))
        };
        let a = &mut *desk.accessory;
        let service = a.add(numbers, "Valve", "", &more);
        a.init(a.find(service, "ValveType"), kind);
        let this = Self {
            active: a.find(service, "Active"),
            in_use: a.find(service, "InUse"),
            duration: duration.map(|e| (a.find(service, "SetDuration"), e.to_owned())),
            remaining: end.map(|e| (a.find(service, "RemainingDuration"), e.to_owned())),
        };
        if let Some((at, _)) = &this.duration {
            let limits = Limits {
                min: limit("min", 0),
                max: limit("max", 3600),
                step: limit("step", 1),
            };
            a.limit(*at, limits);
        }
        if let Some((at, _)) = &this.remaining {
            let limits = Limits {
                max: limit("max", 60 * 60 * 48),
                ..Limits::default()
            };
            a.limit(*at, limits);
        }
        this
    }

    /// `get_duration`.
    fn seconds(&self, desk: &Desk<'_>) -> i64 {
        let state = self.duration.as_ref().and_then(|(_, e)| desk.state(e));
        let seconds = state.and_then(|s| float(&s.state));
        seconds.map_or(0, |s| (s as i64).max(0))
    }

    /// `get_remaining_duration`.
    fn left(&self, desk: &Desk<'_>) -> i64 {
        let end = self.remaining.as_ref().and_then(|(_, e)| desk.state(e));
        match end.and_then(|s| s.state.parse::<jiff::Timestamp>().ok()) {
            Some(end) => {
                let left = end.duration_since(desk.hass.clock().now());
                left.as_secs().max(0)
            }
            None if desk.accessory.get(self.in_use).number() != 0.0 => self.seconds(desk),
            None => 0,
        }
    }
}

impl Thing for Valve {
    fn update(&mut self, desk: &mut Desk<'_>, state: &State) {
        let open = match state.entity_id.domain() {
            "valve" => matches!(state.state.as_str(), "open" | "opening" | "closing"),
            _ => state.state == "on",
        };
        desk.accessory.set(self.active, open);
        desk.accessory.set(self.in_use, open);
        if let Some((at, _)) = self.duration {
            let seconds = self.seconds(desk);
            desk.accessory.set(at, seconds);
        }
        self.read(desk);
    }

    fn written(&mut self, desk: &mut Desk<'_>, at: At, value: &Value) {
        if let Some((_, entity)) = self.duration.as_ref().filter(|(d, _)| *d == at) {
            let data = json!({"entity_id": entity, "value": value});
            desk.call("input_number", "set_value", data, value.clone());
            return;
        }
        let on = *value == 1;
        desk.accessory.set(self.in_use, on);
        match desk.entity.domain() {
            "valve" => desk.act("valve", if on { "open_valve" } else { "close_valve" }),
            _ => desk.act("switch", if on { "turn_on" } else { "turn_off" }),
        }
    }

    fn read(&mut self, desk: &mut Desk<'_>) {
        if let Some((at, _)) = self.remaining {
            let left = self.left(desk);
            desk.accessory.set(at, left);
        }
    }
}
