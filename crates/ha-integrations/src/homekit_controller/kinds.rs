//! The characteristic and service types the entities are made of, and the
//! descriptions of `sensor.py`, `switch.py`, `button.py`,
//! `binary_sensor.py`, `number.py` and `select.py`.

use crate::hap::model::Uuid;

/// Services (`ServicesTypes`).
pub(super) mod service {
    use super::Uuid;
    pub const AIR_PURIFIER: Uuid = Uuid::hap(0xBB);
    pub const BATTERY: Uuid = Uuid::hap(0x96);
    pub const CARBON_DIOXIDE_SENSOR: Uuid = Uuid::hap(0x97);
    pub const CARBON_MONOXIDE_SENSOR: Uuid = Uuid::hap(0x7F);
    pub const CONTACT_SENSOR: Uuid = Uuid::hap(0x80);
    pub const DOORBELL: Uuid = Uuid::hap(0x121);
    pub const FAN: Uuid = Uuid::hap(0x40);
    pub const FAN_V2: Uuid = Uuid::hap(0xB7);
    pub const FAUCET: Uuid = Uuid::hap(0xD7);
    pub const GARAGE_DOOR_OPENER: Uuid = Uuid::hap(0x41);
    pub const HEATER_COOLER: Uuid = Uuid::hap(0xBC);
    pub const HUMIDIFIER_DEHUMIDIFIER: Uuid = Uuid::hap(0xBD);
    pub const HUMIDITY_SENSOR: Uuid = Uuid::hap(0x82);
    pub const INPUT_SOURCE: Uuid = Uuid::hap(0xD9);
    pub const LEAK_SENSOR: Uuid = Uuid::hap(0x83);
    pub const LIGHTBULB: Uuid = Uuid::hap(0x43);
    pub const LIGHT_SENSOR: Uuid = Uuid::hap(0x84);
    pub const LOCK_MECHANISM: Uuid = Uuid::hap(0x45);
    pub const MOTION_SENSOR: Uuid = Uuid::hap(0x85);
    pub const OCCUPANCY_SENSOR: Uuid = Uuid::hap(0x86);
    pub const OUTLET: Uuid = Uuid::hap(0x47);
    pub const SERVICE_LABEL: Uuid = Uuid::hap(0xCC);
    pub const SMOKE_SENSOR: Uuid = Uuid::hap(0x87);
    pub const STATELESS_SWITCH: Uuid = Uuid::hap(0x89);
    pub const SWITCH: Uuid = Uuid::hap(0x49);
    pub const TELEVISION: Uuid = Uuid::hap(0xD8);
    pub const TEMPERATURE_SENSOR: Uuid = Uuid::hap(0x8A);
    pub const THERMOSTAT: Uuid = Uuid::hap(0x4A);
    pub const VALVE: Uuid = Uuid::hap(0xD0);
    pub const WINDOW: Uuid = Uuid::hap(0x8B);
    pub const WINDOW_COVERING: Uuid = Uuid::hap(0x8C);
}

/// Characteristics (`CharacteristicsTypes`).
pub(super) mod kind {
    use super::Uuid;
    pub const ACTIVE: Uuid = Uuid::hap(0xB0);
    pub const ACTIVE_IDENTIFIER: Uuid = Uuid::hap(0xE7);
    pub const BATTERY_LEVEL: Uuid = Uuid::hap(0x68);
    pub const BRIGHTNESS: Uuid = Uuid::hap(0x08);
    pub const BUTTON_EVENT: Uuid = Uuid::hap(0x126);
    pub const CHARGING_STATE: Uuid = Uuid::hap(0x8F);
    pub const COLOR_TEMPERATURE: Uuid = Uuid::hap(0xCE);
    pub const CONFIGURED_NAME: Uuid = Uuid::hap(0xE3);
    pub const DEHUMIDIFIER_THRESHOLD: Uuid = Uuid::hap(0xC9);
    pub const DOOR_CURRENT: Uuid = Uuid::hap(0x0E);
    pub const DOOR_TARGET: Uuid = Uuid::hap(0x32);
    pub const FAN_STATE_CURRENT: Uuid = Uuid::hap(0xAF);
    pub const FAN_STATE_TARGET: Uuid = Uuid::hap(0xBF);
    pub const FIRMWARE_REVISION: Uuid = Uuid::hap(0x52);
    pub const HARDWARE_REVISION: Uuid = Uuid::hap(0x53);
    pub const HEATER_COOLER_CURRENT: Uuid = Uuid::hap(0xB1);
    pub const HEATER_COOLER_TARGET: Uuid = Uuid::hap(0xB2);
    pub const HEATING_COOLING_CURRENT: Uuid = Uuid::hap(0x0F);
    pub const HEATING_COOLING_TARGET: Uuid = Uuid::hap(0x33);
    pub const HORIZONTAL_TILT_CURRENT: Uuid = Uuid::hap(0x6C);
    pub const HORIZONTAL_TILT_TARGET: Uuid = Uuid::hap(0x7B);
    pub const HUE: Uuid = Uuid::hap(0x13);
    pub const HUMIDIFIER_CURRENT: Uuid = Uuid::hap(0xB3);
    pub const HUMIDIFIER_TARGET: Uuid = Uuid::hap(0xB4);
    pub const HUMIDIFIER_THRESHOLD: Uuid = Uuid::hap(0xCA);
    pub const HUMIDITY_CURRENT: Uuid = Uuid::hap(0x10);
    pub const HUMIDITY_TARGET: Uuid = Uuid::hap(0x34);
    pub const IDENTIFIER: Uuid = Uuid::hap(0xE6);
    pub const INPUT_EVENT: Uuid = Uuid::hap(0x73);
    pub const IN_USE: Uuid = Uuid::hap(0xD2);
    pub const IS_CONFIGURED: Uuid = Uuid::hap(0xD6);
    pub const LOCK_CURRENT: Uuid = Uuid::hap(0x1D);
    pub const LOCK_TARGET: Uuid = Uuid::hap(0x1E);
    pub const MANUFACTURER: Uuid = Uuid::hap(0x20);
    pub const MEDIA_STATE_CURRENT: Uuid = Uuid::hap(0xE0);
    pub const MEDIA_STATE_TARGET: Uuid = Uuid::hap(0x137);
    pub const MODEL: Uuid = Uuid::hap(0x21);
    pub const NAME: Uuid = Uuid::hap(0x23);
    pub const OBSTRUCTION: Uuid = Uuid::hap(0x24);
    pub const ON: Uuid = Uuid::hap(0x25);
    pub const OUTLET_IN_USE: Uuid = Uuid::hap(0x26);
    pub const POSITION_CURRENT: Uuid = Uuid::hap(0x6D);
    pub const POSITION_HOLD: Uuid = Uuid::hap(0x6F);
    pub const POSITION_STATE: Uuid = Uuid::hap(0x72);
    pub const POSITION_TARGET: Uuid = Uuid::hap(0x7C);
    pub const PURIFIER_TARGET: Uuid = Uuid::hap(0xA8);
    pub const REMAINING_DURATION: Uuid = Uuid::hap(0xD4);
    pub const REMOTE_KEY: Uuid = Uuid::hap(0xE1);
    pub const ROTATION_DIRECTION: Uuid = Uuid::hap(0x28);
    pub const ROTATION_SPEED: Uuid = Uuid::hap(0x29);
    pub const SATURATION: Uuid = Uuid::hap(0x2F);
    pub const SERIAL_NUMBER: Uuid = Uuid::hap(0x30);
    pub const SERVICE_LABEL_INDEX: Uuid = Uuid::hap(0xCB);
    pub const STATUS_LO_BATT: Uuid = Uuid::hap(0x79);
    pub const SWING: Uuid = Uuid::hap(0xB6);
    pub const TEMPERATURE_COOLING_THRESHOLD: Uuid = Uuid::hap(0x0D);
    pub const TEMPERATURE_CURRENT: Uuid = Uuid::hap(0x11);
    pub const TEMPERATURE_HEATING_THRESHOLD: Uuid = Uuid::hap(0x12);
    pub const TEMPERATURE_TARGET: Uuid = Uuid::hap(0x35);
    pub const TEMPERATURE_UNITS: Uuid = Uuid::hap(0x36);
    pub const THREAD_CONTROL_POINT: Uuid = Uuid::hap(0x704);
    pub const VERTICAL_TILT_CURRENT: Uuid = Uuid::hap(0x6E);
    pub const VERTICAL_TILT_TARGET: Uuid = Uuid::hap(0x7D);
}
use kind::*;

const fn eve(short: u128) -> Uuid {
    Uuid(0xE863_F000_079E_48FF_8F27_9C26_05A2_9F52 | short << 96)
}

const fn connectsense(short: u128) -> Uuid {
    Uuid(short << 96 | 0x1000_8000_001D_4B47_4349)
}

/// `EVENT_CHARACTERISTICS`: presses. Asked for, they would seem to happen
/// again.
pub(super) fn pressed(kind: Uuid) -> bool {
    matches!(kind, INPUT_EVENT | BUTTON_EVENT)
}

/// A binary sensor's class, and the characteristic that is 1 when it is on.
pub(super) fn binary_sensor(of: Uuid) -> Option<(&'static str, Uuid)> {
    Some(match of {
        service::MOTION_SENSOR => ("motion", MOTION_DETECTED),
        service::CONTACT_SENSOR => ("opening", Uuid::hap(0x6A)),
        service::SMOKE_SENSOR => ("smoke", Uuid::hap(0x76)),
        service::CARBON_MONOXIDE_SENSOR => ("carbon_monoxide", Uuid::hap(0x69)),
        service::OCCUPANCY_SENSOR => ("occupancy", Uuid::hap(0x71)),
        service::LEAK_SENSOR => ("moisture", Uuid::hap(0x70)),
        service::BATTERY => ("battery", STATUS_LO_BATT),
        _ => return None,
    })
}

/// It is on only for a true `true`.
pub(super) const MOTION_DETECTED: Uuid = Uuid::hap(0x22);

/// A switch that is one characteristic (`SWITCH_ENTITIES`).
#[derive(Debug, PartialEq)]
pub(super) struct SwitchKind {
    pub kind: Uuid,
    pub name: &'static str,
    pub key: &'static str,
    /// Whether the characteristic alone brings up the platform
    /// (`CHARACTERISTIC_PLATFORMS`).
    pub alone: bool,
}

const fn switch(kind: Uuid, name: &'static str, key: &'static str) -> SwitchKind {
    SwitchKind {
        kind,
        name,
        key,
        alone: true,
    }
}

pub(super) const SWITCHES: &[SwitchKind] = &[
    // Aqara's gateways.
    switch(
        Uuid(0xB1C0_9E4C_E202_4827_B343_B0F3_2F72_7CFF),
        "Pairing Mode",
        "pairing_mode",
    ),
    switch(
        Uuid(0xB1C0_9E4C_E202_4827_B863_B0F3_2F72_7CFF),
        "Pairing Mode",
        "pairing_mode",
    ),
    SwitchKind {
        alone: false,
        ..switch(
            Uuid::hap(0xA7),
            "Lock Physical Controls",
            "lock_physical_controls",
        )
    },
    switch(Uuid::hap(0x11A), "Mute", "mute"),
    // Airversa's purifiers.
    switch(
        Uuid(0x0000_0006_5E50_11EC_B400_0A80_FF26_03DE),
        "Sleep Mode",
        "sleep_mode",
    ),
    switch(Uuid::hap(0x25B), "AirPlay Enable", "airplay_enable"),
];

/// A button that writes one characteristic (`BUTTON_ENTITIES`,
/// `BUTTON_ENTITY_CLASSES`).
#[derive(Debug, PartialEq)]
pub(super) struct ButtonKind {
    pub kind: Uuid,
    pub name: &'static str,
    pub class: Option<&'static str>,
    pub key: Option<&'static str>,
    pub category: Option<&'static str>,
    pub press: Press,
}

#[derive(Debug, PartialEq)]
pub(super) enum Press {
    True,
    Text(&'static str),
    /// Ecobee's thermostats pass over a `true` they think has no effect.
    FalseThenTrue,
}

/// Home Accessory Architect's.
const HAA: Press = Press::Text("#HAA@trcmd");

pub(super) const BUTTONS: &[ButtonKind] = &[
    ButtonKind {
        kind: Uuid(0xF000_0102_0218_2017_81BF_AF2B_7C83_3922),
        name: "Setup",
        class: None,
        key: Some("setup"),
        category: Some("config"),
        press: HAA,
    },
    ButtonKind {
        kind: Uuid(0xF000_0101_0218_2017_81BF_AF2B_7C83_3922),
        name: "Update",
        class: Some("update"),
        key: None,
        category: Some("config"),
        press: HAA,
    },
    ButtonKind {
        kind: Uuid::hap(0x14),
        name: "Identify",
        class: Some("identify"),
        key: None,
        category: Some("diagnostic"),
        press: Press::True,
    },
    ButtonKind {
        kind: Uuid(0xFA12_8DE6_9D7D_49A4_B6D8_4E4E_234D_EE38),
        name: "Clear Hold",
        class: None,
        key: None,
        category: None,
        press: Press::FalseThenTrue,
    },
];

/// A number that is one characteristic (`NUMBER_ENTITIES`).
#[derive(Debug, PartialEq)]
pub(super) struct NumberKind {
    pub kind: Uuid,
    pub name: &'static str,
    pub key: &'static str,
}

const fn number(kind: Uuid, name: &'static str, key: &'static str) -> NumberKind {
    NumberKind { kind, name, key }
}

pub(super) const NUMBERS: &[NumberKind] = &[
    // VOCOlinc's.
    number(
        Uuid(0x69D5_2519_0A4E_4898_8335_4739_F911_6D0A),
        "Spray Quantity",
        "spray_quantity",
    ),
    number(eve(0x130), "Elevation", "elevation"),
    // Aqara's gateways.
    number(
        Uuid(0xEE56_B186_B0D3_528E_8C79_C21F_C9BC_F437),
        "Volume",
        "volume",
    ),
    number(
        Uuid(0xEE56_B186_B0D3_488E_8C79_C21F_C9BC_F437),
        "Volume",
        "volume",
    ),
    number(eve(0x12D), "Duration", "duration"),
    number(eve(0x120), "Sensitivity", "sensitivity"),
];

/// A select that is one characteristic (`SELECT_ENTITIES`, and
/// `EcobeeModeSelect`).
#[derive(Debug, PartialEq)]
pub(super) struct SelectKind {
    pub kind: Uuid,
    pub name: &'static str,
    pub key: &'static str,
    pub options: &'static [(&'static str, i64)],
    /// The characteristic an option is put to.
    pub puts: Uuid,
}

pub(super) const SELECTS: &[SelectKind] = &[
    SelectKind {
        kind: TEMPERATURE_UNITS,
        name: "Temperature Display Units",
        key: "temperature_display_units",
        options: &[("celsius", 0), ("fahrenheit", 1)],
        puts: TEMPERATURE_UNITS,
    },
    SelectKind {
        kind: PURIFIER_TARGET,
        name: "Air Purifier Mode",
        key: "air_purifier_state_target",
        options: &[("automatic", 1), ("manual", 0)],
        puts: PURIFIER_TARGET,
    },
    SelectKind {
        kind: Uuid(0xB7DD_B9A3_54BB_4572_91D2_F1F5_B051_0F8C),
        name: "Current Mode",
        key: "ecobee_mode",
        options: &[("home", 0), ("sleep", 1), ("away", 2)],
        puts: Uuid(0x1B30_0BC2_CFFC_47FF_89F9_BD6C_CF5F_2853),
    },
];

impl SelectKind {
    /// Whether it is Ecobee's: named and written its own way.
    pub fn ecobee(&self) -> bool {
        self.puts != self.kind
    }
}

/// What a sensor's state is made of.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Read {
    Number,
    /// One of these, by its number.
    Listed(&'static [&'static str]),
    /// The first of these whose bit is set; the last if none is.
    Flags(&'static [(i64, &'static str)]),
}

#[derive(Debug, PartialEq)]
pub(super) struct SensorKind {
    pub kind: Uuid,
    pub name: &'static str,
    pub class: Option<&'static str>,
    pub unit: Option<&'static str>,
    pub key: Option<&'static str>,
    pub diagnostic: bool,
    pub read: Read,
    pub total: bool,
    pub alone: bool,
    /// The service whose own sensor this characteristic is.
    pub not_in: Option<Uuid>,
}

const fn sensor(
    kind: Uuid,
    name: &'static str,
    class: &'static str,
    unit: &'static str,
) -> SensorKind {
    SensorKind {
        kind,
        name,
        class: Some(class),
        unit: Some(unit),
        key: None,
        diagnostic: false,
        read: Read::Number,
        total: false,
        alone: true,
        not_in: None,
    }
}

const UG: &str = "μg/m³";

/// `ENTITY_TYPES`: the sensor a service is.
pub(super) fn service_sensor(of: Uuid) -> Option<&'static SensorKind> {
    const ALL: &[(Uuid, SensorKind)] = &[
        (
            service::HUMIDITY_SENSOR,
            sensor(Uuid::hap(0x10), "Humidity", "humidity", "%"),
        ),
        (
            service::TEMPERATURE_SENSOR,
            sensor(Uuid::hap(0x11), "Temperature", "temperature", "°C"),
        ),
        (
            service::LIGHT_SENSOR,
            sensor(Uuid::hap(0x6B), "Light Level", "illuminance", "lx"),
        ),
        (
            service::CARBON_DIOXIDE_SENSOR,
            sensor(Uuid::hap(0x93), "Carbon Dioxide", "carbon_dioxide", "ppm"),
        ),
        (
            service::BATTERY,
            SensorKind {
                diagnostic: true,
                ..sensor(BATTERY_LEVEL, "Battery", "battery", "%")
            },
        ),
    ];
    ALL.iter().find(|(s, _)| *s == of).map(|(_, kind)| kind)
}

/// `SIMPLE_SENSOR`: the sensors that are one characteristic of whatever
/// service.
pub(super) const SENSORS: &[SensorKind] = &[
    sensor(connectsense(0xA), "Power", "power", "W"),
    sensor(connectsense(0x4), "Current", "current", "A"),
    sensor(connectsense(0x9), "Current", "current", "A"),
    SensorKind {
        total: true,
        ..sensor(connectsense(0xC), "Energy kWh", "energy", "kWh")
    },
    sensor(eve(0x10D), "Power", "power", "W"),
    SensorKind {
        total: true,
        alone: false,
        ..sensor(eve(0x10C), "Energy kWh", "energy", "kWh")
    },
    SensorKind {
        alone: false,
        ..sensor(eve(0x10A), "Volts", "voltage", "V")
    },
    SensorKind {
        alone: false,
        ..sensor(eve(0x126), "Amps", "current", "A")
    },
    // Koogeek's, then VOCOlinc's.
    sensor(
        Uuid(0x4AAA_F931_0DEC_11E5_B939_0800_200C_9A66),
        "Power",
        "power",
        "W",
    ),
    sensor(
        Uuid(0x7BBB_A96E_EB2D_11E5_A837_0800_200C_9A66),
        "Power",
        "power",
        "W",
    ),
    sensor(eve(0x10F), "Air Pressure", "pressure", "hPa"),
    sensor(
        Uuid(0xFC09_3458_18F0_4B1D_8360_BB68_A3FC_C9C5),
        "Power",
        "power",
        "W",
    ),
    SensorKind {
        not_in: Some(service::TEMPERATURE_SENSOR),
        ..sensor(Uuid::hap(0x11), "Current Temperature", "temperature", "°C")
    },
    SensorKind {
        not_in: Some(service::HUMIDITY_SENSOR),
        ..sensor(Uuid::hap(0x10), "Current Humidity", "humidity", "%")
    },
    SensorKind {
        unit: None,
        ..sensor(Uuid::hap(0x95), "Air Quality", "aqi", "")
    },
    sensor(Uuid::hap(0xC6), "PM2.5 Density", "pm25", UG),
    sensor(Uuid::hap(0xC7), "PM10 Density", "pm10", UG),
    sensor(Uuid::hap(0xC3), "Ozone Density", "ozone", UG),
    sensor(
        Uuid::hap(0xC4),
        "Nitrogen Dioxide Density",
        "nitrogen_dioxide",
        UG,
    ),
    sensor(
        Uuid::hap(0xC5),
        "Sulphur Dioxide Density",
        "sulphur_dioxide",
        UG,
    ),
    sensor(
        Uuid::hap(0xC8),
        "Volatile Organic Compound Density",
        "volatile_organic_compounds",
        UG,
    ),
    SensorKind {
        unit: None,
        key: Some("thread_node_capabilities"),
        diagnostic: true,
        read: Read::Flags(&[
            (0x10, "border_router_capable"),
            (0x08, "router_eligible"),
            (0x04, "full"),
            (0x01, "minimal"),
            (0x02, "sleepy"),
            (0, "none"),
        ]),
        ..sensor(Uuid::hap(0x702), "Thread Capabilities", "enum", "")
    },
    SensorKind {
        unit: None,
        key: Some("thread_status"),
        diagnostic: true,
        alone: false,
        read: Read::Flags(&[
            (0x40, "border_router"),
            (0x20, "leader"),
            (0x10, "router"),
            (0x08, "child"),
            (0x04, "joining"),
            (0x02, "detached"),
            (0, "disabled"),
        ]),
        ..sensor(Uuid::hap(0x703), "Thread Status", "enum", "")
    },
    SensorKind {
        unit: None,
        key: Some("air_purifier_state_current"),
        diagnostic: true,
        read: Read::Listed(&["inactive", "idle", "purifying"]),
        ..sensor(Uuid::hap(0xA9), "Air Purifier Status", "enum", "")
    },
    // Netatmo's.
    SensorKind {
        alone: false,
        ..sensor(
            Uuid(0xB3BB_FABC_D78C_5B8D_948C_5DAC_1EE2_CDE5),
            "Noise",
            "sound_pressure",
            "dB",
        )
    },
    SensorKind {
        class: None,
        ..sensor(Uuid::hap(0xAB), "Filter lifetime", "", "%")
    },
    SensorKind {
        class: None,
        key: Some("water_level"),
        alone: false,
        ..sensor(Uuid::hap(0xB5), "Water level", "", "%")
    },
    SensorKind {
        class: None,
        key: Some("valve_position"),
        diagnostic: true,
        ..sensor(eve(0x12E), "Valve position", "", "%")
    },
];

impl SensorKind {
    pub fn state_class(&self) -> Option<&'static str> {
        (self.read == Read::Number).then_some(match self.total {
            true => "total_increasing",
            false => "measurement",
        })
    }

    /// `options`, in Home Assistant's order.
    pub fn options(&self) -> Option<Vec<&'static str>> {
        match self.read {
            Read::Number => None,
            Read::Listed(all) => Some(all.to_vec()),
            Read::Flags(all) => {
                let mut all: Vec<_> = all.iter().map(|(_, name)| *name).collect();
                all.sort_unstable();
                Some(all)
            }
        }
    }
}
