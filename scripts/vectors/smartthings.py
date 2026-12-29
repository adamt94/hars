#!/usr/bin/env python3
"""Generate SmartThings parity vectors from HA 2026.6.1 and pysmartthings 4.0.1.

    .venv/bin/python -P scripts/vectors/smartthings.py > scripts/vectors/smartthings.json
"""

from copy import deepcopy
import importlib.metadata
import json
import sys
from types import SimpleNamespace as NS

from homeassistant.util.unit_conversion import VolumeConverter
from homeassistant.components.smartthings import FullDevice, process_status
from homeassistant.components.smartthings.binary_sensor import (
    CAPABILITY_TO_SENSORS as BINARY_DESCRIPTIONS,
    SmartThingsBinarySensor,
)
from homeassistant.components.smartthings.button import (
    CAPABILITIES_TO_BUTTONS,
    DISHWASHER_OPERATION_COMMANDS_TO_BUTTONS,
    SmartThingsButtonEntity,
)
from homeassistant.components.smartthings.climate import (
    SmartThingsAirConditioner,
    SmartThingsThermostat,
)
from homeassistant.components.smartthings.cover import SmartThingsCover
from homeassistant.components.smartthings.event import SmartThingsButtonEvent
from homeassistant.components.smartthings.fan import SmartThingsFan
from homeassistant.components.smartthings.light import SmartThingsLamp, SmartThingsLight
from homeassistant.components.smartthings.lock import SmartThingsLock
from homeassistant.components.smartthings.media_player import SmartThingsMediaPlayer
from homeassistant.components.smartthings.number import (
    SmartThingsRefrigeratorTemperatureNumberEntity,
    SmartThingsWasherRinseCyclesNumberEntity,
)
from homeassistant.components.smartthings.scene import SmartThingsScene
from homeassistant.components.smartthings.select import (
    CAPABILITIES_TO_SELECT,
    SmartThingsSelectEntity,
)
from homeassistant.components.smartthings.sensor import (
    CAPABILITY_TO_SENSORS as SENSOR_DESCRIPTIONS,
    SmartThingsSensor,
)
from homeassistant.components.smartthings.switch import (
    CAPABILITY_TO_COMMAND_SWITCHES,
    CAPABILITY_TO_SWITCHES,
    SWITCH,
    SmartThingsCommandSwitch,
    SmartThingsSwitch,
)
from homeassistant.components.smartthings.vacuum import SamsungJetBotVacuum
from homeassistant.const import PRECISION_TENTHS, PRECISION_WHOLE, UnitOfTemperature
from homeassistant.helpers.temperature import display_temp
from homeassistant.util.unit_conversion import TemperatureConverter
from pysmartthings import Attribute, Capability, Category, Command, Status

PINNED = {"homeassistant": "2026.6.1", "pysmartthings": "4.0.1"}


def check_versions() -> None:
    for pkg, want in PINNED.items():
        have = importlib.metadata.version(pkg)
        if have != want:
            sys.exit(f"{pkg} is {have}; expected {want}")


def st(value, unit=None, data=None) -> Status:
    return Status(value=value, unit=unit, data=data)


def make_device(
    device_id: str,
    label: str,
    category: Category,
    status: dict,
    *,
    online: bool = True,
) -> FullDevice:
    components = {
        comp: NS(
            id=comp,
            label=comp.capitalize(),
            manufacturer_category=category,
            user_category=None,
        )
        for comp in status
    }
    dev = NS(
        device_id=device_id,
        label=label,
        components=components,
        presentation_id="demo",
    )
    return FullDevice(device=dev, status=status, online=online)


def main() -> None:
    check_versions()
    client = NS()

    # 1. process_status disabled components/capabilities & quirks
    raw_status = {
        "main": {
            Capability.CUSTOM_DISABLED_COMPONENTS: {
                Attribute.DISABLED_COMPONENTS: st(["burner-6", "lamp", "cooler"])
            },
            Capability.CUSTOM_DISABLED_CAPABILITIES: {
                Attribute.DISABLED_CAPABILITIES: st(
                    [
                        Capability.WASHER_OPERATING_STATE,
                        Capability.DRYER_OPERATING_STATE,
                        Capability.SWITCH_LEVEL,
                    ]
                )
            },
            Capability.WASHER_OPERATING_STATE: {
                Attribute.SUPPORTED_MACHINE_STATES: st(["run", "pause", "stop"]),
                Attribute.MACHINE_STATE: st("stop"),
            },
            Capability.DRYER_OPERATING_STATE: {
                Attribute.SUPPORTED_MACHINE_STATES: st(None),
                Attribute.MACHINE_STATE: st("stop"),
            },
            Capability.SWITCH_LEVEL: {Attribute.LEVEL: st(50)},
        },
        "burner-06": {Capability.SWITCH: {Attribute.SWITCH: st("off")}},
        "lamp": {Capability.SWITCH: {Attribute.SWITCH: st("on")}},
        "cooler": {Capability.TEMPERATURE_MEASUREMENT: {Attribute.TEMPERATURE: st(4, "C")}},
    }
    filtered = process_status(deepcopy(raw_status))

    # 2. Air conditioner
    ac_dev = make_device(
        "dev-ac",
        "Living Room AC",
        Category.AIR_CONDITIONER,
        {
            "main": {
                Capability.SWITCH: {Attribute.SWITCH: st("on")},
                Capability.AIR_CONDITIONER_MODE: {
                    Attribute.AIR_CONDITIONER_MODE: st("coolClean"),
                    Attribute.SUPPORTED_AC_MODES: st(
                        ["auto", "cool", "dry", "wind", "heat"]
                    ),
                },
                Capability.AIR_CONDITIONER_FAN_MODE: {
                    Attribute.FAN_MODE: st("medium"),
                    Attribute.SUPPORTED_AC_FAN_MODES: st(
                        ["auto", "low", "medium", "high", "turbo"]
                    ),
                },
                Capability.FAN_OSCILLATION_MODE: {
                    Attribute.FAN_OSCILLATION_MODE: st("vertical"),
                    Attribute.SUPPORTED_FAN_OSCILLATION_MODES: st(
                        ["fixed", "vertical", "horizontal", "all"]
                    ),
                },
                Capability.CUSTOM_AIR_CONDITIONER_OPTIONAL_MODE: {
                    Attribute.AC_OPTIONAL_MODE: st("windFree"),
                    Attribute.SUPPORTED_AC_OPTIONAL_MODE: st(
                        ["off", "sleep", "speed", "windFree", "quiet"]
                    ),
                },
                Capability.TEMPERATURE_MEASUREMENT: {
                    Attribute.TEMPERATURE: st(24.5, "C")
                },
                Capability.THERMOSTAT_COOLING_SETPOINT: {
                    Attribute.COOLING_SETPOINT: st(22.0, "C")
                },
                Capability.DEMAND_RESPONSE_LOAD_CONTROL: {
                    Attribute.DEMAND_RESPONSE_LOAD_CONTROL_STATUS: st(
                        {"duration": 60, "drlcLevel": 1, "override": False}
                    )
                },
                Capability.SAMSUNG_CE_AIR_CONDITIONER_BEEP: {
                    Attribute.BEEP: st("on")
                },
                Capability.SAMSUNG_CE_AIR_CONDITIONER_LIGHTING: {
                    Attribute.LIGHTING: st("off")
                },
            }
        },
    )
    ac = SmartThingsAirConditioner(client, ac_dev)
    beep_sw = SmartThingsSwitch(
        client,
        ac_dev,
        CAPABILITY_TO_SWITCHES[Capability.SAMSUNG_CE_AIR_CONDITIONER_BEEP],
        Capability.SAMSUNG_CE_AIR_CONDITIONER_BEEP,
    )
    light_sw = SmartThingsCommandSwitch(
        client,
        ac_dev,
        CAPABILITY_TO_COMMAND_SWITCHES[Capability.SAMSUNG_CE_AIR_CONDITIONER_LIGHTING],
        Capability.SAMSUNG_CE_AIR_CONDITIONER_LIGHTING,
    )

    # 3. Thermostat in heat_cool
    therm_dev = make_device(
        "dev-therm",
        "Hall Thermostat",
        Category.THERMOSTAT,
        {
            "main": {
                Capability.THERMOSTAT_MODE: {
                    Attribute.THERMOSTAT_MODE: st("auto"),
                    Attribute.SUPPORTED_THERMOSTAT_MODES: st(
                        ["off", "heat", "cool", "auto", "eco"]
                    ),
                },
                Capability.THERMOSTAT_OPERATING_STATE: {
                    Attribute.THERMOSTAT_OPERATING_STATE: st("pending heat")
                },
                Capability.THERMOSTAT_FAN_MODE: {
                    Attribute.THERMOSTAT_FAN_MODE: st("auto"),
                    Attribute.SUPPORTED_THERMOSTAT_FAN_MODES: st(["auto", "on"]),
                },
                Capability.TEMPERATURE_MEASUREMENT: {
                    Attribute.TEMPERATURE: st(20.5, "C")
                },
                Capability.THERMOSTAT_HEATING_SETPOINT: {
                    Attribute.HEATING_SETPOINT: st(19.0, "C")
                },
                Capability.THERMOSTAT_COOLING_SETPOINT: {
                    Attribute.COOLING_SETPOINT: st(24.0, "C")
                },
                Capability.RELATIVE_HUMIDITY_MEASUREMENT: {
                    Attribute.HUMIDITY: st(48, "%")
                },
            }
        },
    )
    therm = SmartThingsThermostat(client, therm_dev)

    # 4. Washer + Fridge appliances
    washer_dev = make_device(
        "dev-washer",
        "Laundry Washer",
        Category.WASHER,
        {
            "main": {
                Capability.SWITCH: {Attribute.SWITCH: st("on")},
                Capability.REMOTE_CONTROL_STATUS: {
                    Attribute.REMOTE_CONTROL_ENABLED: st("true")
                },
                Capability.WASHER_OPERATING_STATE: {
                    Attribute.MACHINE_STATE: st("run"),
                    Attribute.SUPPORTED_MACHINE_STATES: st(["stop", "run", "pause"]),
                    Attribute.WASHER_JOB_STATE: st("aIWash"),
                },
                Capability.CUSTOM_WASHER_SPIN_LEVEL: {
                    Attribute.WASHER_SPIN_LEVEL: st("rinseHold"),
                    Attribute.SUPPORTED_WASHER_SPIN_LEVEL: st(
                        ["noSpin", "rinseHold", "400", "800", "1200"]
                    ),
                },
                Capability.CUSTOM_WASHER_WATER_TEMPERATURE: {
                    Attribute.WASHER_WATER_TEMPERATURE: st("tapCold"),
                    Attribute.SUPPORTED_WASHER_WATER_TEMPERATURE: st(
                        ["tapCold", "cold", "40", "60"]
                    ),
                },
                Capability.CUSTOM_WASHER_RINSE_CYCLES: {
                    Attribute.WASHER_RINSE_CYCLES: st("2"),
                    Attribute.SUPPORTED_WASHER_RINSE_CYCLES: st(["1", "2", "3", "4", "5"]),
                },
                Capability.SAMSUNG_CE_KIDS_LOCK: {
                    Attribute.LOCK_STATE: st("locked")
                },
                Capability.POWER_CONSUMPTION_REPORT: {
                    Attribute.POWER_CONSUMPTION: st(
                        {
                            "energy": 1450,
                            "power": 320,
                            "start": "2026-06-01T10:00:00Z",
                            "end": "2026-06-01T10:15:00Z",
                        }
                    )
                },
            }
        },
    )
    washer_op = SmartThingsSelectEntity(
        client,
        washer_dev,
        CAPABILITIES_TO_SELECT[Capability.WASHER_OPERATING_STATE],
        "main",
    )
    washer_spin = SmartThingsSelectEntity(
        client,
        washer_dev,
        CAPABILITIES_TO_SELECT[Capability.CUSTOM_WASHER_SPIN_LEVEL],
        "main",
    )
    washer_rinse = SmartThingsWasherRinseCyclesNumberEntity(client, washer_dev)
    washer_power_bs = SmartThingsBinarySensor(
        client,
        washer_dev,
        BINARY_DESCRIPTIONS[Capability.SWITCH][Attribute.SWITCH],
        Capability.SWITCH,
        Attribute.SWITCH,
        "main",
    )
    washer_job_sensor = SmartThingsSensor(
        client,
        washer_dev,
        SENSOR_DESCRIPTIONS[Capability.WASHER_OPERATING_STATE][
            Attribute.WASHER_JOB_STATE
        ][0],
        "main",
        Capability.WASHER_OPERATING_STATE,
        Attribute.WASHER_JOB_STATE,
    )
    pcr_descs = SENSOR_DESCRIPTIONS[Capability.POWER_CONSUMPTION_REPORT][
        Attribute.POWER_CONSUMPTION
    ]
    washer_energy_sensor = SmartThingsSensor(
        client,
        washer_dev,
        pcr_descs[0],
        "main",
        Capability.POWER_CONSUMPTION_REPORT,
        Attribute.POWER_CONSUMPTION,
    )
    washer_power_sensor = SmartThingsSensor(
        client,
        washer_dev,
        pcr_descs[1],
        "main",
        Capability.POWER_CONSUMPTION_REPORT,
        Attribute.POWER_CONSUMPTION,
    )

    fridge_dev = make_device(
        "dev-fridge",
        "Kitchen Fridge",
        Category.REFRIGERATOR,
        {
            "main": {
                Capability.CONTACT_SENSOR: {Attribute.CONTACT: st("closed")},
                Capability.SAMSUNG_CE_POWER_COOL: {Attribute.ACTIVATED: st("True")},
                Capability.CUSTOM_WATER_FILTER: {
                    Attribute.WATER_FILTER_STATUS: st("replace")
                },
            },
            "cooler": {
                Capability.CONTACT_SENSOR: {Attribute.CONTACT: st("open")},
                Capability.THERMOSTAT_COOLING_SETPOINT: {
                    Attribute.COOLING_SETPOINT: st(3, "C"),
                    Attribute.COOLING_SETPOINT_RANGE: st(
                        {"minimum": 1, "maximum": 7, "step": 1}
                    ),
                },
            },
            "freezer": {
                Capability.CONTACT_SENSOR: {Attribute.CONTACT: st("closed")},
                Capability.THERMOSTAT_COOLING_SETPOINT: {
                    Attribute.COOLING_SETPOINT: st(-19, "C"),
                    Attribute.COOLING_SETPOINT_RANGE: st(
                        {"minimum": -23, "maximum": -15, "step": 1}
                    ),
                },
            },
            "icemaker": {Capability.SWITCH: {Attribute.SWITCH: st("on")}},
        },
    )
    cooler_num = SmartThingsRefrigeratorTemperatureNumberEntity(
        client, fridge_dev, "cooler"
    )
    power_cool = SmartThingsSwitch(
        client,
        fridge_dev,
        CAPABILITY_TO_SWITCHES[Capability.SAMSUNG_CE_POWER_COOL],
        Capability.SAMSUNG_CE_POWER_COOL,
    )
    icemaker_sw = SmartThingsSwitch(
        client,
        fridge_dev,
        CAPABILITY_TO_SWITCHES[Capability.SWITCH],
        Capability.SWITCH,
        "icemaker",
    )
    filter_btn = SmartThingsButtonEntity(
        client,
        fridge_dev,
        CAPABILITIES_TO_BUTTONS[Capability.CUSTOM_WATER_FILTER],
        Capability.CUSTOM_WATER_FILTER,
    )

    # 5. Light, Lamp, Fan, Cover, Lock, Vacuum, MediaPlayer, Scene, Event, Plug Switch
    bulb_dev = make_device(
        "dev-bulb",
        "Desk Lamp",
        Category.LIGHT,
        {
            "main": {
                Capability.SWITCH: {Attribute.SWITCH: st("on")},
                Capability.SWITCH_LEVEL: {Attribute.LEVEL: st(50)},
                Capability.COLOR_TEMPERATURE: {Attribute.COLOR_TEMPERATURE: st(2700)},
                Capability.COLOR_CONTROL: {
                    Attribute.HUE: st(50),
                    Attribute.SATURATION: st(80),
                },
            }
        },
    )
    bulb = SmartThingsLight(client, bulb_dev)
    bulb._update_attr()

    hood_lamp_dev = make_device(
        "dev-hood",
        "Range Hood",
        Category.VENT,
        {
            "main": {},
            "lamp": {
                Capability.SAMSUNG_CE_LAMP: {
                    Attribute.BRIGHTNESS_LEVEL: st("high"),
                    Attribute.SUPPORTED_BRIGHTNESS_LEVEL: st(["off", "low", "high"]),
                }
            },
        },
    )
    lamp = SmartThingsLamp(client, hood_lamp_dev, "lamp")
    lamp._update_attr()

    fan_dev = make_device(
        "dev-fan",
        "Ceiling Fan",
        Category.FAN,
        {
            "main": {
                Capability.SWITCH: {Attribute.SWITCH: st("on")},
                Capability.FAN_SPEED: {Attribute.FAN_SPEED: st(2)},
            }
        },
    )
    fan = SmartThingsFan(client, fan_dev)

    cover_dev = make_device(
        "dev-shade",
        "Roller Shade",
        Category.BLIND,
        {
            "main": {
                Capability.WINDOW_SHADE: {Attribute.WINDOW_SHADE: st("partially open")},
                Capability.WINDOW_SHADE_LEVEL: {Attribute.SHADE_LEVEL: st(65)},
                Capability.BATTERY: {Attribute.BATTERY: st(88, "%")},
            }
        },
    )
    cover = SmartThingsCover(client, cover_dev, Capability.WINDOW_SHADE)
    cover._update_attr()

    lock_dev = make_device(
        "dev-lock",
        "Front Lock",
        Category.SMART_LOCK,
        {
            "main": {
                Capability.LOCK: {
                    Attribute.LOCK: st(
                        "locked",
                        data={"codeId": "1", "codeName": "Owner", "method": "keypad"},
                    )
                }
            }
        },
    )
    lock = SmartThingsLock(client, lock_dev, {Capability.LOCK})

    vac_dev = make_device(
        "dev-vac",
        "Jet Bot",
        Category.ROBOT_CLEANER,
        {
            "main": {
                Capability.SAMSUNG_CE_ROBOT_CLEANER_OPERATING_STATE: {
                    Attribute.OPERATING_STATE: st("homing")
                },
                Capability.ROBOT_CLEANER_TURBO_MODE: {
                    Attribute.ROBOT_CLEANER_TURBO_MODE: st("extraSilence")
                },
            }
        },
    )
    vac = SamsungJetBotVacuum(client, vac_dev)

    mp_dev = make_device(
        "dev-bar",
        "Soundbar",
        Category.NETWORK_AUDIO,
        {
            "main": {
                Capability.SWITCH: {Attribute.SWITCH: st("on")},
                Capability.AUDIO_MUTE: {Attribute.MUTE: st("unmuted")},
                Capability.AUDIO_VOLUME: {Attribute.VOLUME: st(35)},
                Capability.MEDIA_PLAYBACK: {
                    Attribute.PLAYBACK_STATUS: st("playing"),
                    Attribute.SUPPORTED_PLAYBACK_COMMANDS: st(
                        ["play", "pause", "stop", "fastForward", "rewind"]
                    ),
                },
                Capability.MEDIA_INPUT_SOURCE: {
                    Attribute.INPUT_SOURCE: st("BT"),
                    Attribute.SUPPORTED_INPUT_SOURCES: st(["D.IN", "BT", "HDMI1", "WIFI"]),
                },
                Capability.MEDIA_PLAYBACK_SHUFFLE: {
                    Attribute.PLAYBACK_SHUFFLE: st("enabled")
                },
                Capability.MEDIA_PLAYBACK_REPEAT: {
                    Attribute.PLAYBACK_REPEAT_MODE: st("one")
                },
                Capability.AUDIO_TRACK_DATA: {
                    Attribute.AUDIO_TRACK_DATA: st(
                        {"title": "Dawn Chorus", "artist": "Synth"}
                    )
                },
            }
        },
    )
    mp = SmartThingsMediaPlayer(client, mp_dev)
    mp._update_attr()

    plug_dev = make_device(
        "dev-plug",
        "Smart Plug",
        Category.SMART_PLUG,
        {"main": {Capability.SWITCH: {Attribute.SWITCH: st("on")}}},
    )
    plug_sw = SmartThingsSwitch(client, plug_dev, SWITCH, Capability.SWITCH)

    btn_dev = make_device(
        "dev-btn",
        "Wall Button",
        Category.REMOTE_CONTROLLER,
        {
            "main": {
                Capability.BUTTON: {
                    Attribute.BUTTON: st("pushed"),
                    Attribute.SUPPORTED_BUTTON_VALUES: st(["pushed", "double", "held"]),
                }
            }
        },
    )
    btn_ev = SmartThingsButtonEvent(
        client, btn_dev, btn_dev.device.components["main"]
    )

    scene = SmartThingsScene(
        NS(
            scene_id="scene-evening",
            name="Evening",
            icon="213",
            color="FF9900",
            location_id="loc-home",
        ),
        client,
    )

    dw_cancel_desc = DISHWASHER_OPERATION_COMMANDS_TO_BUTTONS[Command.CANCEL]

    # 6. Ecobee Fahrenheit thermostat (HA ecobee_thermostat fixture values)
    ecobee_dev = make_device(
        "028469cb-6e89-4f14-8d9a-bfbca5e0fbfc",
        "Main Floor",
        Category.THERMOSTAT,
        {
            "main": {
                Capability.RELATIVE_HUMIDITY_MEASUREMENT: {
                    Attribute.HUMIDITY: st(32, "%")
                },
                Capability.THERMOSTAT_OPERATING_STATE: {
                    Attribute.THERMOSTAT_OPERATING_STATE: st("heating")
                },
                Capability.TEMPERATURE_MEASUREMENT: {
                    Attribute.TEMPERATURE: st(71, "F")
                },
                Capability.THERMOSTAT_HEATING_SETPOINT: {
                    Attribute.HEATING_SETPOINT: st(71, "F")
                },
                Capability.THERMOSTAT_FAN_MODE: {
                    Attribute.THERMOSTAT_FAN_MODE: st("auto"),
                    Attribute.SUPPORTED_THERMOSTAT_FAN_MODES: st(["on", "auto"]),
                },
                Capability.THERMOSTAT_MODE: {
                    Attribute.THERMOSTAT_MODE: st("heat"),
                    Attribute.SUPPORTED_THERMOSTAT_MODES: st(
                        ["off", "cool", "auxheatonly", "auto"]
                    ),
                },
                Capability.THERMOSTAT_COOLING_SETPOINT: {
                    Attribute.COOLING_SETPOINT: st(73, "F")
                },
            }
        },
    )
    ecobee_cl = SmartThingsThermostat(client, ecobee_dev)
    ecobee_temp_sensor = SmartThingsSensor(
        client,
        ecobee_dev,
        SENSOR_DESCRIPTIONS[Capability.TEMPERATURE_MEASUREMENT][Attribute.TEMPERATURE][
            0
        ],
        "main",
        Capability.TEMPERATURE_MEASUREMENT,
        Attribute.TEMPERATURE,
    )
    hass_metric = NS(
        config=NS(units=NS(temperature_unit=UnitOfTemperature.CELSIUS))
    )
    hass_us = NS(
        config=NS(units=NS(temperature_unit=UnitOfTemperature.FAHRENHEIT))
    )

    # 7. Extended appliance, air quality, oven/cooktop, water & clean-station coverage
    oven_dev = make_device(
        "dev-oven",
        "Kitchen Range",
        Category.OVEN,
        {
            "main": {
                Capability.TEMPERATURE_MEASUREMENT: {
                    Attribute.TEMPERATURE: st(180, "C")
                },
                Capability.OVEN_MODE: {Attribute.OVEN_MODE: st("ConvectionBake")},
                Capability.OVEN_SETPOINT: {Attribute.OVEN_SETPOINT: st(200)},
                Capability.OVEN_OPERATING_STATE: {
                    Attribute.MACHINE_STATE: st("running"),
                    Attribute.OVEN_JOB_STATE: st("fastPreheat"),
                    Attribute.COMPLETION_TIME: st("2025-02-08T21:13:36Z"),
                },
                Capability.CUSTOM_COOKTOP_OPERATING_STATE: {
                    Attribute.COOKTOP_OPERATING_STATE: st("run"),
                    Attribute.SUPPORTED_COOKTOP_OPERATING_STATE: st(["ready", "run"]),
                },
                Capability.CUSTOM_WATER_FILTER: {
                    Attribute.WATER_FILTER_USAGE: st(42, "%"),
                    Attribute.WATER_FILTER_STATUS: st("normal"),
                },
                Capability.AIR_QUALITY_SENSOR: {Attribute.AIR_QUALITY: st(18)},
                Capability.FINE_DUST_HEALTH_CONCERN: {
                    Attribute.FINE_DUST_HEALTH_CONCERN: st("slightlyUnhealthy")
                },
                Capability.THREE_AXIS: {
                    Attribute.THREE_AXIS: st([12, -34, 980], "mG")
                },
                Capability.SAMSUNG_CE_WATER_CONSUMPTION_REPORT: {
                    Attribute.WATER_CONSUMPTION: st({"cumulativeAmount": 12500})
                },
                Capability.SAMSUNG_CE_SOUND_DETECTION_SENSITIVITY: {
                    Attribute.LEVEL: st("medium"),
                    Attribute.SUPPORTED_LEVELS: st(["low", "medium", "high"]),
                },
                Capability.SAMSUNG_CE_ROBOT_CLEANER_SYSTEM_SOUND_MODE: {
                    Attribute.SOUND_MODE: st("beep"),
                    Attribute.SUPPORTED_SOUND_MODES: st(["voice", "beep", "mute"]),
                },
                Capability.SAMSUNG_CE_STICK_CLEANER_STATUS: {
                    Attribute.OPERATING_STATE: st("ready")
                },
                Capability.SAMSUNG_CE_STICK_CLEANER_DUSTBIN_STATUS: {
                    Attribute.OPERATING_STATE: st("done"),
                    Attribute.LAST_EMPTIED_TIME: st("2025-02-08T20:00:00Z"),
                },
            },
            "cavity-01": {
                Capability.TEMPERATURE_MEASUREMENT: {
                    Attribute.TEMPERATURE: st(90, "C")
                },
                Capability.OVEN_MODE: {Attribute.OVEN_MODE: st("Broil")},
                Capability.OVEN_SETPOINT: {Attribute.OVEN_SETPOINT: st(0)},
                Capability.CUSTOM_OVEN_CAVITY_STATUS: {
                    Attribute.OVEN_CAVITY_STATUS: st("on")
                },
            },
            "burner-01": {
                Capability.SAMSUNG_CE_COOKTOP_HEATING_POWER: {
                    Attribute.MANUAL_LEVEL: st(7),
                    Attribute.HEATING_MODE: st("quickPreheat"),
                    Attribute.SUPPORTED_HEATING_MODES: st(
                        ["off", "manual", "quickPreheat", "simmer"]
                    ),
                }
            },
            "station": {
                Capability.SAMSUNG_CE_ROBOT_CLEANER_DUST_BAG: {
                    Attribute.STATUS: st("full"),
                    Attribute.SUPPORTED_STATUS: st(["normal", "full"]),
                },
                Capability.SAMSUNG_CE_CLEAN_STATION_STICK_STATUS: {
                    Attribute.STATUS: st("attached")
                },
                Capability.SAMSUNG_CE_STICK_CLEANER_DUST_BAG: {
                    Attribute.STATUS: st("normal"),
                    Attribute.USAGE: st(14),
                },
            },
        },
    )
    aq_sensor = SmartThingsSensor(
        client,
        oven_dev,
        SENSOR_DESCRIPTIONS[Capability.AIR_QUALITY_SENSOR][Attribute.AIR_QUALITY][0],
        "main",
        Capability.AIR_QUALITY_SENSOR,
        Attribute.AIR_QUALITY,
    )
    oven_sp_main = SmartThingsSensor(
        client,
        oven_dev,
        SENSOR_DESCRIPTIONS[Capability.OVEN_SETPOINT][Attribute.OVEN_SETPOINT][0],
        "main",
        Capability.OVEN_SETPOINT,
        Attribute.OVEN_SETPOINT,
    )
    oven_sp_cav = SmartThingsSensor(
        client,
        oven_dev,
        SENSOR_DESCRIPTIONS[Capability.OVEN_SETPOINT][Attribute.OVEN_SETPOINT][0],
        "cavity-01",
        Capability.OVEN_SETPOINT,
        Attribute.OVEN_SETPOINT,
    )
    wf_usage = SmartThingsSensor(
        client,
        oven_dev,
        SENSOR_DESCRIPTIONS[Capability.CUSTOM_WATER_FILTER][
            Attribute.WATER_FILTER_USAGE
        ][0],
        "main",
        Capability.CUSTOM_WATER_FILTER,
        Attribute.WATER_FILTER_USAGE,
    )
    burner_mode = SmartThingsSensor(
        client,
        oven_dev,
        SENSOR_DESCRIPTIONS[Capability.SAMSUNG_CE_COOKTOP_HEATING_POWER][
            Attribute.HEATING_MODE
        ][0],
        "burner-01",
        Capability.SAMSUNG_CE_COOKTOP_HEATING_POWER,
        Attribute.HEATING_MODE,
    )
    three_axis_x = SmartThingsSensor(
        client,
        oven_dev,
        SENSOR_DESCRIPTIONS[Capability.THREE_AXIS][Attribute.THREE_AXIS][0],
        "main",
        Capability.THREE_AXIS,
        Attribute.THREE_AXIS,
    )
    dust_bag_bs = SmartThingsBinarySensor(
        client,
        oven_dev,
        BINARY_DESCRIPTIONS[Capability.SAMSUNG_CE_ROBOT_CLEANER_DUST_BAG][
            Attribute.STATUS
        ],
        Capability.SAMSUNG_CE_ROBOT_CLEANER_DUST_BAG,
        Attribute.STATUS,
        "station",
    )
    sound_mode_sel = SmartThingsSelectEntity(
        client,
        oven_dev,
        CAPABILITIES_TO_SELECT[Capability.SAMSUNG_CE_ROBOT_CLEANER_SYSTEM_SOUND_MODE],
        "main",
    )

    catalog_coverage = {
        "sensor_specs": sorted(
            f"{cap}:{attr}:{desc.key}"
            for cap, amap in SENSOR_DESCRIPTIONS.items()
            for attr, descs in amap.items()
            for desc in descs
        ),
        "binary_sensor_specs": sorted(
            f"{cap}:{attr}"
            for cap, amap in BINARY_DESCRIPTIONS.items()
            for attr in amap
        ),
        "select_specs": sorted(
            f"{cap}:{desc.status_attribute}"
            for cap, desc in CAPABILITIES_TO_SELECT.items()
        ),
    }

    vectors = {
        "process_status": {
            "remaining_components": sorted(filtered.keys()),
            "remaining_main_capabilities": sorted(str(k) for k in filtered["main"]),
        },
        "air_conditioner": {
            "unique_id": ac.unique_id,
            "supported_features": int(ac.supported_features),
            "hvac_mode": str(ac.hvac_mode),
            "hvac_modes": [str(m) for m in ac.hvac_modes],
            "fan_mode": ac.fan_mode,
            "fan_modes": ac.fan_modes,
            "swing_mode": ac.swing_mode,
            "swing_modes": ac.swing_modes,
            "preset_mode": ac.preset_mode,
            "preset_modes": ac.preset_modes,
            "current_temperature": ac.current_temperature,
            "target_temperature": ac.target_temperature,
            "extra_state_attributes": ac.extra_state_attributes,
            "beep_switch_uid": beep_sw.unique_id,
            "beep_is_on": beep_sw.is_on,
            "lighting_switch_uid": light_sw.unique_id,
            "lighting_is_on": light_sw.is_on,
        },
        "thermostat": {
            "unique_id": therm.unique_id,
            "supported_features": int(therm.supported_features),
            "hvac_mode": str(therm.hvac_mode),
            "hvac_modes": [str(m) for m in therm.hvac_modes],
            "hvac_action": str(therm.hvac_action),
            "fan_mode": therm.fan_mode,
            "fan_modes": therm.fan_modes,
            "current_temperature": therm.current_temperature,
            "target_temperature": therm.target_temperature,
            "target_temperature_low": therm.target_temperature_low,
            "target_temperature_high": therm.target_temperature_high,
            "current_humidity": therm.current_humidity,
        },
        "washer": {
            "operating_state_uid": washer_op.unique_id,
            "operating_state_current": washer_op.current_option,
            "operating_state_options": washer_op.options,
            "spin_uid": washer_spin.unique_id,
            "spin_current": washer_spin.current_option,
            "spin_options": washer_spin.options,
            "rinse_uid": washer_rinse.unique_id,
            "rinse_value": washer_rinse.native_value,
            "rinse_min": washer_rinse.native_min_value,
            "rinse_max": washer_rinse.native_max_value,
            "rinse_step": washer_rinse.native_step,
            "rinse_mode": str(washer_rinse.mode),
            "power_binary_sensor_uid": washer_power_bs.unique_id,
            "power_binary_sensor_is_on": washer_power_bs.is_on,
            "power_binary_sensor_device_class": str(washer_power_bs.device_class),
            "job_sensor_uid": washer_job_sensor.unique_id,
            "job_sensor_value": washer_job_sensor.native_value,
            "energy_sensor_uid": washer_energy_sensor.unique_id,
            "energy_sensor_value": washer_energy_sensor.native_value,
            "energy_sensor_unit": washer_energy_sensor.native_unit_of_measurement,
            "power_sensor_uid": washer_power_sensor.unique_id,
            "power_sensor_value": washer_power_sensor.native_value,
            "power_sensor_unit": washer_power_sensor.native_unit_of_measurement,
            "power_sensor_extra": washer_power_sensor.extra_state_attributes,
        },
        "fridge": {
            "cooler_uid": cooler_num.unique_id,
            "cooler_value": cooler_num.native_value,
            "cooler_min": cooler_num.native_min_value,
            "cooler_max": cooler_num.native_max_value,
            "cooler_step": cooler_num.native_step,
            "cooler_unit": cooler_num.native_unit_of_measurement,
            "power_cool_uid": power_cool.unique_id,
            "power_cool_is_on": power_cool.is_on,
            "icemaker_uid": icemaker_sw.unique_id,
            "icemaker_is_on": icemaker_sw.is_on,
            "filter_reset_uid": filter_btn.unique_id,
            "dishwasher_cancel_suffix": f"{dw_cancel_desc.key}_{dw_cancel_desc.command}_{dw_cancel_desc.command_identifier}",
        },
        "light": {
            "unique_id": bulb.unique_id,
            "is_on": bulb.is_on,
            "brightness": bulb.brightness,
            "color_mode": str(bulb.color_mode),
            "supported_color_modes": sorted(str(m) for m in bulb.supported_color_modes),
            "supported_features": int(bulb.supported_features),
            "min_color_temp_kelvin": bulb.min_color_temp_kelvin,
            "max_color_temp_kelvin": bulb.max_color_temp_kelvin,
            "color_temp_kelvin": bulb.color_temp_kelvin,
            "hs_color": list(bulb.hs_color),
        },
        "lamp": {
            "unique_id": lamp.unique_id,
            "is_on": lamp.is_on,
            "brightness": lamp.brightness,
            "supported_color_modes": sorted(str(m) for m in lamp.supported_color_modes),
        },
        "fan": {
            "unique_id": fan.unique_id,
            "is_on": fan.is_on,
            "percentage": fan.percentage,
            "speed_count": fan.speed_count,
            "supported_features": int(fan.supported_features),
        },
        "cover": {
            "unique_id": cover.unique_id,
            "is_closed": cover.is_closed,
            "is_opening": cover.is_opening,
            "is_closing": cover.is_closing,
            "current_cover_position": cover.current_cover_position,
            "device_class": str(cover.device_class),
            "supported_features": int(cover.supported_features),
            "extra_state_attributes": cover.extra_state_attributes,
        },
        "lock": {
            "unique_id": lock.unique_id,
            "is_locked": lock.is_locked,
            "extra_state_attributes": lock.extra_state_attributes,
        },
        "vacuum": {
            "unique_id": vac.unique_id,
            "activity": str(vac.activity),
            "fan_speed": vac.fan_speed,
            "fan_speed_list": vac.fan_speed_list,
            "supported_features": int(vac.supported_features),
        },
        "media_player": {
            "unique_id": mp.unique_id,
            "state": str(mp.state),
            "supported_features": int(mp.supported_features),
            "device_class": str(mp.device_class),
            "volume_level": mp.volume_level,
            "is_volume_muted": mp.is_volume_muted,
            "source": mp.source,
            "source_list": mp.source_list,
            "shuffle": mp.shuffle,
            "repeat": str(mp.repeat),
            "media_title": mp.media_title,
            "media_artist": mp.media_artist,
        },
        "plug_switch": {
            "unique_id": plug_sw.unique_id,
            "is_on": plug_sw.is_on,
        },
        "button_event": {
            "unique_id": btn_ev.unique_id,
            "event_types": btn_ev.event_types,
            "device_class": str(btn_ev.device_class),
        },
        "scene": {
            "unique_id": scene.unique_id,
            "name": scene.name,
            "extra_state_attributes": scene.extra_state_attributes,
        },
        "ecobee_thermostat": {
            "unique_id": ecobee_cl.unique_id,
            "hvac_mode": str(ecobee_cl.hvac_mode),
            "hvac_modes": [str(m) for m in ecobee_cl.hvac_modes],
            "hvac_action": str(ecobee_cl.hvac_action),
            "native_temperature_unit": str(ecobee_cl.temperature_unit),
            "metric_current_temperature": display_temp(
                hass_metric,
                ecobee_cl.current_temperature,
                ecobee_cl.temperature_unit,
                PRECISION_TENTHS,
            ),
            "metric_target_temperature": display_temp(
                hass_metric,
                ecobee_cl.target_temperature,
                ecobee_cl.temperature_unit,
                PRECISION_TENTHS,
            ),
            "us_current_temperature": display_temp(
                hass_us,
                ecobee_cl.current_temperature,
                ecobee_cl.temperature_unit,
                PRECISION_WHOLE,
            ),
            "cmd_21_5c_in_f": round(
                TemperatureConverter.convert(
                    21.5, UnitOfTemperature.CELSIUS, UnitOfTemperature.FAHRENHEIT
                ),
                3,
            ),
            "cmd_15c_in_f": round(
                TemperatureConverter.convert(
                    15, UnitOfTemperature.CELSIUS, UnitOfTemperature.FAHRENHEIT
                ),
                3,
            ),
            "cmd_23c_in_f": round(
                TemperatureConverter.convert(
                    23, UnitOfTemperature.CELSIUS, UnitOfTemperature.FAHRENHEIT
                ),
                3,
            ),
            "temp_sensor_uid": ecobee_temp_sensor.unique_id,
            "temp_sensor_metric_state": f"{TemperatureConverter.convert(float(ecobee_temp_sensor.native_value), UnitOfTemperature.FAHRENHEIT, UnitOfTemperature.CELSIUS):.15g}",
        },
        "extended_entities": {
            "air_quality_uid": aq_sensor.unique_id,
            "air_quality_value": aq_sensor.native_value,
            "air_quality_unit": aq_sensor.native_unit_of_measurement,
            "oven_setpoint_main_uid": oven_sp_main.unique_id,
            "oven_setpoint_main_value": oven_sp_main.native_value,
            "oven_setpoint_main_unit": oven_sp_main.native_unit_of_measurement,
            "oven_setpoint_cavity_uid": oven_sp_cav.unique_id,
            "oven_setpoint_cavity_value": oven_sp_cav.native_value,
            "water_filter_usage_uid": wf_usage.unique_id,
            "water_filter_usage_value": wf_usage.native_value,
            "burner_mode_uid": burner_mode.unique_id,
            "burner_mode_value": burner_mode.native_value,
            "burner_mode_options": burner_mode.options,
            "three_axis_x_uid": three_axis_x.unique_id,
            "three_axis_x_value": three_axis_x.native_value,
            "three_axis_x_unit": three_axis_x.native_unit_of_measurement,
            "dust_bag_bs_uid": dust_bag_bs.unique_id,
            "dust_bag_bs_is_on": dust_bag_bs.is_on,
            "sound_mode_select_uid": sound_mode_sel.unique_id,
            "sound_mode_select_current": sound_mode_sel.current_option,
            "sound_mode_select_options": sound_mode_sel.options,
        },
        # HA tests/components/smartthings/fixtures/device_status/copper_water_meter_v03.json
        "water_litres": {
            key: format(VolumeConverter.convert(gal, "gal", "L"), ".15g")
            for key, gal in (("energyUsageDay", 49.75), ("energyUsageMonth", 1276.75))
        },
        "catalog_coverage": catalog_coverage,
    }
    print(json.dumps(vectors, sort_keys=True, indent=2))


if __name__ == "__main__":
    main()
