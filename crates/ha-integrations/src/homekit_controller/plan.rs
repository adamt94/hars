//! The entities an accessory's database makes (each platform's
//! `async_setup_entry`, and `entity.py`'s names and unique ids).

use super::kinds::*;
use crate::hap::model::{Accessory, Characteristic, Service, Uuid};
use crate::light::{Capabilities, ColorMode, Modes};
use ha_core::casefold::casefold;
use kind::*;
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap};

/// `light.const`: what a light can do that doesn't say.
const DEFAULT_MIN_KELVIN: i64 = 2000;
const DEFAULT_MAX_KELVIN: i64 = 6535;

/// What an entity is, and reads.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum What {
    /// On is this characteristic.
    Switch(Uuid),
    Valve,
    CharacteristicSwitch(&'static SwitchKind),
    Light(Light),
    /// Its device class and characteristic.
    Binary(&'static str, Uuid),
    Button(&'static ButtonKind),
    /// Of a thermostat, or of a heater-cooler.
    Climate {
        heater: bool,
    },
    Garage,
    Cover {
        window: bool,
    },
    /// On is this characteristic, and by itself that one.
    Fan {
        on: Uuid,
        preset: Uuid,
    },
    Humidifier {
        /// It dries the air.
        dry: bool,
    },
    Lock,
    Television,
    Number(&'static NumberKind),
    Select(&'static SelectKind),
    Event {
        doorbell: bool,
        types: Vec<String>,
    },
    /// `service`: it is the sensor of its service, not of a characteristic.
    Sensor {
        kind: &'static SensorKind,
        service: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Light {
    pub capabilities: Capabilities,
    pub mode: ColorMode,
    pub min_kelvin: i64,
    pub max_kelvin: i64,
}

impl Light {
    fn new(service: &Service) -> Self {
        let color = service.has(HUE) || service.has(SATURATION);
        let temperature = service.get(COLOR_TEMPERATURE);
        // One with colours is also given temperatures, made of colours.
        let (mode, modes) = if color {
            (ColorMode::Hs, vec![ColorMode::Hs, ColorMode::ColorTemp])
        } else if temperature.is_some() {
            (ColorMode::ColorTemp, vec![ColorMode::ColorTemp])
        } else if service.has(BRIGHTNESS) {
            (ColorMode::Brightness, vec![ColorMode::Brightness])
        } else {
            (ColorMode::Onoff, vec![ColorMode::Onoff])
        };
        let kelvin = |mired: Option<f64>, default: i64| {
            let mired = mired.filter(|m| *m != 0.0);
            let kelvin = mired.and_then(|m| crate::light::color::mired_to_kelvin(m).ok());
            kelvin.unwrap_or(default)
        };
        let limit = |of: fn(&Characteristic) -> &Option<serde_json::Number>| {
            temperature.and_then(|c| of(c).as_ref()?.as_f64())
        };
        Self {
            capabilities: Capabilities {
                modes: Modes::new(modes),
                ..Default::default()
            },
            mode,
            min_kelvin: kelvin(limit(|c| &c.max), DEFAULT_MIN_KELVIN),
            max_kelvin: kelvin(limit(|c| &c.min), DEFAULT_MAX_KELVIN),
        }
    }
}

impl What {
    pub fn platform(&self) -> &'static str {
        match self {
            Self::Switch(_) | Self::Valve | Self::CharacteristicSwitch(_) => "switch",
            Self::Light(_) => "light",
            Self::Binary(..) => "binary_sensor",
            Self::Button(_) => "button",
            Self::Sensor { .. } => "sensor",
            Self::Climate { .. } => "climate",
            Self::Garage | Self::Cover { .. } => "cover",
            Self::Fan { .. } => "fan",
            Self::Humidifier { .. } => "humidifier",
            Self::Lock => "lock",
            Self::Television => "media_player",
            Self::Number(_) => "number",
            Self::Select(_) => "select",
            Self::Event { .. } => "event",
        }
    }

    /// `get_characteristic_types`; none for all of them.
    fn types(&self) -> Vec<Uuid> {
        match self {
            Self::Switch(ACTIVE) => vec![ACTIVE],
            Self::Switch(_) => vec![ON, OUTLET_IN_USE],
            Self::Valve => vec![ACTIVE, IN_USE, IS_CONFIGURED, REMAINING_DURATION],
            Self::CharacteristicSwitch(of) => vec![of.kind],
            Self::Light(_) => vec![ON, BRIGHTNESS, COLOR_TEMPERATURE, HUE, SATURATION],
            Self::Binary(_, kind) => vec![*kind],
            Self::Button(of) if of.press == Press::FalseThenTrue => Vec::new(),
            Self::Button(of) => vec![of.kind],
            Self::Sensor { kind, .. } if kind.kind == BATTERY_LEVEL => {
                vec![BATTERY_LEVEL, STATUS_LO_BATT, CHARGING_STATE]
            }
            Self::Sensor { kind, .. } => vec![kind.kind],
            Self::Climate { heater } => {
                let mut types = vec![
                    TEMPERATURE_CURRENT,
                    FAN_STATE_TARGET,
                    TEMPERATURE_COOLING_THRESHOLD,
                    TEMPERATURE_HEATING_THRESHOLD,
                ];
                types.extend(match heater {
                    true => vec![
                        ACTIVE,
                        HEATER_COOLER_CURRENT,
                        HEATER_COOLER_TARGET,
                        SWING,
                        ROTATION_SPEED,
                    ],
                    false => vec![
                        HEATING_COOLING_CURRENT,
                        HEATING_COOLING_TARGET,
                        TEMPERATURE_TARGET,
                        HUMIDITY_CURRENT,
                        HUMIDITY_TARGET,
                        FAN_STATE_CURRENT,
                    ],
                });
                types
            }
            Self::Garage => vec![DOOR_CURRENT, DOOR_TARGET, OBSTRUCTION],
            Self::Cover { .. } => vec![
                POSITION_STATE,
                POSITION_CURRENT,
                POSITION_TARGET,
                POSITION_HOLD,
                VERTICAL_TILT_CURRENT,
                VERTICAL_TILT_TARGET,
                HORIZONTAL_TILT_CURRENT,
                HORIZONTAL_TILT_TARGET,
                OBSTRUCTION,
            ],
            Self::Fan { on, preset } => {
                vec![SWING, ROTATION_DIRECTION, ROTATION_SPEED, *on, *preset]
            }
            Self::Humidifier { dry } => {
                let mut types = vec![
                    ACTIVE,
                    HUMIDIFIER_CURRENT,
                    HUMIDIFIER_TARGET,
                    HUMIDIFIER_THRESHOLD,
                ];
                types.extend(dry.then_some(DEHUMIDIFIER_THRESHOLD));
                types
            }
            Self::Lock => vec![LOCK_CURRENT, LOCK_TARGET, BATTERY_LEVEL],
            Self::Television => vec![
                ACTIVE,
                MEDIA_STATE_CURRENT,
                MEDIA_STATE_TARGET,
                REMOTE_KEY,
                ACTIVE_IDENTIFIER,
                CONFIGURED_NAME,
                IDENTIFIER,
            ],
            Self::Number(of) => vec![of.kind],
            Self::Select(of) => vec![of.kind],
            Self::Event { .. } => vec![INPUT_EVENT],
        }
    }

    /// One it reads or writes without following it.
    fn aside(&self) -> Option<Uuid> {
        match self {
            Self::Humidifier { .. } => Some(HUMIDITY_CURRENT),
            Self::Select(of) if of.ecobee() => Some(of.puts),
            _ => None,
        }
    }

    pub fn device_class(&self) -> Option<&'static str> {
        match self {
            Self::Binary(class, _) => Some(class),
            Self::Button(of) => of.class,
            Self::Sensor { kind, .. } => kind.class,
            Self::Garage => Some("garage"),
            Self::Cover { window: true } => Some("window"),
            Self::Humidifier { dry: false } => Some("humidifier"),
            Self::Humidifier { dry: true } => Some("dehumidifier"),
            Self::Television => Some("tv"),
            Self::Event { doorbell: true, .. } => Some("doorbell"),
            Self::Event { .. } => Some("button"),
            _ => None,
        }
    }

    pub fn category(&self) -> Option<&'static str> {
        match self {
            Self::CharacteristicSwitch(_) | Self::Number(_) => Some("config"),
            Self::Select(of) => (!of.ecobee()).then_some("config"),
            Self::Binary("battery", _) => Some("diagnostic"),
            Self::Button(of) => of.category,
            Self::Sensor { kind, .. } => kind.diagnostic.then_some("diagnostic"),
            _ => None,
        }
    }

    pub fn translation_key(&self) -> Option<&'static str> {
        match self {
            Self::Valve => Some("valve"),
            Self::CharacteristicSwitch(of) => Some(of.key),
            Self::Button(of) => of.key,
            Self::Sensor { kind, .. } => kind.key,
            Self::Number(of) => Some(of.key),
            Self::Select(of) => Some(of.key),
            Self::Event { doorbell: true, .. } => Some("doorbell"),
            Self::Event { .. } => Some("button"),
            _ => None,
        }
    }

    /// `capability_attributes`, but for a light's.
    pub fn capabilities(&self) -> Map<String, Value> {
        let mut a = Map::new();
        if let Self::Sensor { kind, .. } = self {
            if let Some(class) = kind.state_class() {
                a.insert("state_class".into(), class.into());
            }
            if let Some(options) = kind.options() {
                a.insert("options".into(), json!(options));
            }
        }
        a
    }
}

/// A characteristic an entity is about.
#[derive(Debug, Clone)]
pub(super) struct Part {
    /// Of the entity's service, not of one linked to it.
    pub own: bool,
    /// Only read or written along with the others: the entity doesn't
    /// follow it.
    pub aside: bool,
    /// The television's input it is of, else 0.
    pub input: u64,
    pub it: Characteristic,
}

impl Part {
    /// Whether it is asked for (`pollable_characteristics`).
    pub fn polled(&self) -> bool {
        self.it.readable && !pressed(self.it.kind)
    }

    /// Whether the entity follows it (`all_characteristics`).
    pub fn followed(&self) -> bool {
        self.polled() || self.it.events
    }
}

/// An entity as Home Assistant would make it, enabled or not.
#[derive(Debug, Clone)]
pub(super) struct Plan {
    pub aid: u64,
    /// Its characteristic, for one that is of a single one.
    pub iid: Option<u64>,
    pub what: What,
    pub unique_id: String,
    pub name: String,
    pub parts: Vec<Part>,
}

/// `folded_name`.
fn folded(name: &str) -> String {
    casefold(name).replace(' ', "")
}

/// `HomeKitEntity.name`, given what the service calls itself.
fn name(accessory: &str, own: Option<&str>) -> String {
    let Some(own) = own.filter(|own| !own.is_empty()) else {
        return accessory.to_owned();
    };
    let (folded_own, folded_accessory) = (folded(own), folded(accessory));
    // "My ecobee Occupancy", of "My ecobee".
    if folded_own.starts_with(&folded_accessory) {
        return own.to_owned();
    }
    if !folded_own.contains(&folded_accessory) && !folded_accessory.contains(&folded_own) {
        return format!("{accessory} {own}");
    }
    accessory.to_owned()
}

fn plan(
    pairing: &str,
    accessory: &Accessory,
    (service, linked): &(&Service, Vec<&Service>),
    of: Option<&Characteristic>,
    what: What,
) -> Plan {
    let types = what.types();
    let wanted = |c: &&Characteristic| types.is_empty() || types.contains(&c.kind);
    let mut parts: Vec<Part> = Vec::new();
    let mut called: Option<&Value> = None;
    let linked = linked.iter().map(|s| (false, s));
    for (own, service) in std::iter::once((true, service)).chain(linked) {
        let from = parts.len();
        let its = service.characteristics.iter().filter(wanted).cloned();
        let input = match !own && service.kind == service::INPUT_SOURCE {
            true => service.iid,
            false => 0,
        };
        parts.extend(its.map(|it| Part {
            own,
            aside: false,
            input,
            it,
        }));
        if parts.len() > from && called.is_none() {
            let name = service.get(NAME).map(|c| &c.value);
            called = name.filter(|v| !v.is_null());
        }
    }
    if let Some(it) = what.aside().and_then(|kind| service.get(kind)) {
        parts.push(Part {
            own: true,
            aside: true,
            input: 0,
            it: it.clone(),
        });
    }
    let called = called.and_then(Value::as_str);
    let of_accessory = accessory.info(NAME);
    let after = |name: &str| match of_accessory.is_empty() {
        true => name.to_owned(),
        false => format!("{of_accessory} {name}"),
    };
    let default = |default: &'static str| called.filter(|c| !c.is_empty()).or(Some(default));
    let name = match &what {
        What::CharacteristicSwitch(of) => after(of.name),
        What::Binary("battery", _) => after("Low Battery"),
        What::Button(of) if of.press == Press::FalseThenTrue => {
            format!("{} {}", name(&of_accessory, called), of.name)
        }
        What::Button(of) => after(of.name),
        What::Number(of) => after(of.name),
        What::Select(of) if of.ecobee() => {
            format!("{} {}", name(&of_accessory, called), of.name)
        }
        What::Select(of) => after(of.name),
        What::Sensor {
            kind,
            service: false,
        } => after(kind.name),
        What::Sensor {
            kind,
            service: true,
        } => {
            let full = name(&of_accessory, default(kind.name));
            match !full.is_empty() && !folded(&full).contains(&folded(kind.name)) {
                true => format!("{full} {}", kind.name),
                false => full,
            }
        }
        _ => name(&of_accessory, called),
    };
    let (aid, sid) = (accessory.aid, service.iid);
    Plan {
        aid,
        iid: of.map(|c| c.iid),
        unique_id: match of {
            Some(c) => format!("{pairing}_{aid}_{sid}_{}", c.iid),
            // Without the accessory: so it is in Home Assistant.
            None if what == What::Humidifier { dry: true } => {
                format!("{pairing}_{sid}_dehumidifier")
            }
            None => format!("{pairing}_{aid}_{sid}"),
        },
        what,
        name,
        parts,
    }
}

/// The entity a service is, on a platform where it is one at most.
fn single(platform: &str, service: &Service) -> Option<What> {
    Some(match platform {
        "binary_sensor" => {
            let (class, kind) = binary_sensor(service.kind)?;
            // A battery with a level is a sensor.
            if service.kind == service::BATTERY
                && (!service.has(STATUS_LO_BATT) || service.has(BATTERY_LEVEL))
            {
                return None;
            }
            What::Binary(class, kind)
        }
        "light" if service.kind == service::LIGHTBULB => What::Light(Light::new(service)),
        "sensor" => {
            let kind = service_sensor(service.kind)?;
            if service.kind == service::BATTERY && !service.has(BATTERY_LEVEL) {
                return None;
            }
            What::Sensor {
                kind,
                service: true,
            }
        }
        "switch" => match service.kind {
            service::SWITCH | service::OUTLET => What::Switch(ON),
            service::FAUCET => What::Switch(ACTIVE),
            service::VALVE => What::Valve,
            _ => return None,
        },
        "climate" => What::Climate {
            heater: match service.kind {
                service::HEATER_COOLER => true,
                service::THERMOSTAT => false,
                _ => return None,
            },
        },
        "cover" => match service.kind {
            service::GARAGE_DOOR_OPENER => What::Garage,
            service::WINDOW_COVERING => What::Cover { window: false },
            service::WINDOW => What::Cover { window: true },
            _ => return None,
        },
        "fan" => {
            let (on, preset) = match service.kind {
                service::FAN => (ON, FAN_STATE_TARGET),
                service::FAN_V2 => (ACTIVE, FAN_STATE_TARGET),
                service::AIR_PURIFIER => (ACTIVE, PURIFIER_TARGET),
                _ => return None,
            };
            What::Fan { on, preset }
        }
        "lock" if service.kind == service::LOCK_MECHANISM => What::Lock,
        "media_player" if service.kind == service::TELEVISION => What::Television,
        _ => return None,
    })
}

/// The entity a characteristic is, on this platform.
fn of_characteristic(platform: &str, service: &Service, kind: Uuid) -> Option<What> {
    match platform {
        "button" => {
            let of = BUTTONS.iter().find(|b| b.kind == kind)?;
            Some(What::Button(of))
        }
        "number" => {
            let of = NUMBERS.iter().find(|n| n.kind == kind)?;
            Some(What::Number(of))
        }
        "select" => {
            let of = SELECTS.iter().find(|s| s.kind == kind)?;
            Some(What::Select(of))
        }
        "sensor" => {
            let of = SENSORS.iter().find(|s| s.kind == kind)?;
            (of.not_in != Some(service.kind)).then_some(What::Sensor {
                kind: of,
                service: false,
            })
        }
        "switch" => {
            let of = SWITCHES.iter().find(|s| s.kind == kind)?;
            Some(What::CharacteristicSwitch(of))
        }
        _ => None,
    }
}

/// The buttons a service has: a doorbell's, its own, or those it numbers.
fn events<'a>(accessory: &'a Accessory, service: &'a Service) -> Vec<(&'a Service, What)> {
    let numbered = |s: &Service| s.get(SERVICE_LABEL_INDEX).map(|c| c.value.as_f64());
    let of = match service.kind {
        service::DOORBELL => vec![service],
        service::STATELESS_SWITCH if numbered(service).is_none() => vec![service],
        service::SERVICE_LABEL => {
            let all = accessory.services.iter();
            let mut all: Vec<_> = all
                .filter(|s| s.kind == service::STATELESS_SWITCH && s.linked.contains(&service.iid))
                .collect();
            all.sort_by(|a, b| {
                let order = numbered(a).partial_cmp(&numbered(b));
                order.unwrap_or(std::cmp::Ordering::Equal)
            });
            all
        }
        _ => Vec::new(),
    };
    let one = |s: &'a Service| {
        let presses = ["single_press", "double_press", "long_press"];
        let can = super::platforms::clamp(s.get(INPUT_EVENT)?, 0..=2);
        let types = can.into_iter().map(|v| presses[v as usize].to_owned());
        let what = What::Event {
            doorbell: service.kind == service::DOORBELL,
            types: types.collect(),
        };
        Some((s, what))
    };
    of.into_iter().filter_map(one).collect()
}

/// The entities a service has on this platform, and the service of each.
fn of_service<'a>(
    platform: &str,
    accessory: &'a Accessory,
    service: &'a Service,
) -> Vec<(&'a Service, What)> {
    match platform {
        "event" => events(accessory, service),
        "humidifier" if service.kind == service::HUMIDIFIER_DEHUMIDIFIER => [false, true]
            .into_iter()
            .filter(|dry| service.has(super::platforms::threshold(*dry)))
            .map(|dry| (service, What::Humidifier { dry }))
            .collect(),
        _ => {
            let what = single(platform, service);
            what.map(|what| (service, what)).into_iter().collect()
        }
    }
}

/// `async_load_platforms`: whether anything of the accessories brings this
/// platform up. One that nothing does makes none of its other entities.
fn loads(platform: &str, all: &[Accessory]) -> bool {
    let services = || all.iter().flat_map(|a| &a.services);
    let by_service = |s: &Service| match platform {
        // With or without what its entity needs.
        "sensor" => service_sensor(s.kind).is_some(),
        "binary_sensor" => s.kind != service::BATTERY && binary_sensor(s.kind).is_some(),
        "button" | "light" | "switch" => single(platform, s).is_some(),
        // Whatever makes an entity of one of the others brings it up.
        _ => true,
    };
    let by_characteristic = |c: &Characteristic| match platform {
        "button" => c.kind == THREAD_CONTROL_POINT || BUTTONS.iter().any(|b| b.kind == c.kind),
        "sensor" => SENSORS.iter().any(|s| s.alone && s.kind == c.kind),
        "switch" => SWITCHES.iter().any(|s| s.alone && s.kind == c.kind),
        _ => false,
    };
    services().any(|s| by_service(s) || s.characteristics.iter().any(by_characteristic))
}

/// The most a pairing's entities may take, in characteristics: each has
/// its own of those it is about. It is several times what the largest
/// bridges need, and some 80 MB if each is as long a text as can be.
const MOST_PARTS: usize = 200_000;

/// The most entities of a pairing: 20 for each accessory of the largest
/// bridge there can be.
const MOST_ENTITIES: usize = 3_000;

/// The most entities one characteristic is of. In Home Assistant's 56
/// recorded accessories, that is 2 at most.
const MOST_FOLLOWERS: usize = 20;

/// The most inputs of a television: the specification's most services of an
/// accessory. All their names are in each of its states.
const MOST_INPUTS: usize = 100;

/// What a value takes, in characteristics: a text is short.
fn weight(v: &Value) -> usize {
    v.as_str().map_or(0, |text| text.len() / 128)
}

/// What an entity of all of a service, and of those linked to it, takes.
fn weigh(accessory: &Accessory, (service, linked): &(&Service, Vec<&Service>)) -> usize {
    let one = |c: &Characteristic| 1 + weight(&c.value) + c.valid.len() / 16;
    let all = |s: &Service| 1 + s.characteristics.iter().map(one).sum::<usize>();
    let name = weight(&Value::String(accessory.info(NAME)));
    all(service) + linked.iter().map(|s| all(s)).sum::<usize>() + name
}

/// Every entity of a pairing's accessories, platform by platform. `None`
/// for accessories no real one is like, which would take all there is.
/// `loaded` has the platforms there are already: what brought one up may go,
/// and it stays.
pub(super) fn plans(
    pairing: &str,
    all: &[Accessory],
    loaded: &mut Vec<&'static str>,
) -> Option<Vec<Plan>> {
    let mut each = Vec::new();
    for accessory in all {
        // Of several of a number, the last is what a link is to.
        let services = accessory.services.iter().enumerate();
        let places: HashMap<u64, usize> = services.map(|(i, s)| (s.iid, i)).collect();
        for service in &accessory.services {
            let linked = service.linked.iter().filter_map(|iid| places.get(iid));
            let linked: BTreeSet<usize> = linked.copied().collect();
            let linked = linked.into_iter().map(|i| &accessory.services[i]);
            let linked: Vec<&Service> = linked.collect();
            let service = (service, linked);
            let weight = weigh(accessory, &service);
            each.push((accessory, service, weight));
        }
    }
    let of = |(i, (_, (service, _), _)): (usize, &(_, (&Service, _), _))| {
        (std::ptr::from_ref::<Service>(service), i)
    };
    let at: HashMap<*const Service, usize> = each.iter().enumerate().map(of).collect();
    let mut left = MOST_PARTS;
    let mut fits = |weight: usize| {
        let rest = left.checked_sub(weight);
        left = rest.unwrap_or(0);
        rest.is_some()
    };
    let mut out: Vec<Plan> = Vec::new();
    for platform in super::PLATFORMS {
        if !loaded.contains(platform) {
            if !loads(platform, all) {
                continue;
            }
            loaded.push(platform);
        }
        let from = out.len();
        for (accessory, service, weight) in &each {
            for (of, what) in of_service(platform, accessory, service.0) {
                // A numbered button is another service than what numbers it.
                let other = at.get(&std::ptr::from_ref(of)).map(|i| &each[*i]);
                let (service, weight) = other.map_or((service, weight), |(_, s, w)| (s, w));
                let input = |s: &&&Service| s.kind == service::INPUT_SOURCE;
                let inputs = service.1.iter().filter(input).count();
                if !fits(*weight) || (what == What::Television && inputs > MOST_INPUTS) {
                    return None;
                }
                out.push(plan(pairing, accessory, service, None, what));
            }
        }
        for (accessory, service, weight) in &each {
            for c in &service.0.characteristics {
                if let Some(what) = of_characteristic(platform, service.0, c.kind) {
                    if !fits(*weight) {
                        return None;
                    }
                    out.push(plan(pairing, accessory, service, Some(c), what));
                }
            }
        }
        // Home Assistant refuses a second one of a unique id.
        let mut seen = std::collections::HashSet::new();
        let fresh: Vec<Plan> = out
            .drain(from..)
            .filter(|p| seen.insert(p.unique_id.clone()))
            .collect();
        out.extend(fresh);
        if out.len() > MOST_ENTITIES {
            return None;
        }
    }
    // One it tells of is written for each of its entities, every time.
    let mut followers: HashMap<(u64, u64), usize> = HashMap::new();
    for plan in &out {
        for part in plan.parts.iter().filter(|p| p.followed()) {
            *followers.entry((plan.aid, part.it.iid)).or_default() += 1;
        }
    }
    (followers.into_values().max() <= Some(MOST_FOLLOWERS)).then_some(out)
}
