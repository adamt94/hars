"""SmartThings out-of-process stdio plugin for hars (NDJSON JSON-RPC 2.0).

Mirrors Home Assistant 2026.6.1 `components/smartthings` on `pysmartthings==4.0.1`:
v3 config entries, OAuth2 token refresh (`auth-global.api.smartthings.com`),
SSE real-time subscriptions (or PAT polling when `installed_app_id` is absent),
`process_status` capability quirks, and appliance / smart-home entity platforms.
"""

from __future__ import annotations

import asyncio
from collections.abc import Callable
from copy import deepcopy
from dataclasses import dataclass
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import re
import sys
import tempfile
import time
from typing import Any

TOKEN_URL = "https://auth-global.api.smartthings.com/oauth/token"
API_HOST = "api.smartthings.com"
MAIN = "main"
SAFE_ID_RE = re.compile(r"^[A-Za-z0-9_-]{1,128}$")

INVALID_SWITCH_CATEGORIES = {
    "ClothingCareMachine",
    "Cooktop",
    "Dryer",
    "Washer",
    "Microwave",
    "Dishwasher",
}
LIGHT_CAPS = ("switchLevel", "colorControl", "colorTemperature")
SWITCH_EXCLUDE_CAPS = (*LIGHT_CAPS, "fanSpeed")
AC_CAPS = (
    "airConditionerMode",
    "airConditionerFanMode",
    "switch",
    "temperatureMeasurement",
    "thermostatCoolingSetpoint",
)
AC_SWITCH_CAPS = (
    "airConditionerMode",
    "airConditionerFanMode",
    "temperatureMeasurement",
    "thermostatCoolingSetpoint",
)
THERMOSTAT_CAPS = (
    "temperatureMeasurement",
    "thermostatHeatingSetpoint",
    "thermostatMode",
)
HEAT_PUMP_CAPS = (
    "temperatureMeasurement",
    "custom.thermostatSetpointControl",
    "airConditionerMode",
    "thermostatCoolingSetpoint",
    "switch",
)
MEDIA_PLAYER_CAPS = ("audioMute", "audioVolume")
UNIT_MAP = {
    "C": "°C",
    "F": "°F",
    "lux": "lx",
    "Wh": "Wh",
    "kWh": "kWh",
    "W": "W",
    "V": "V",
    "%": "%",
}

MODE_TO_HVAC = {
    "auto": "heat_cool",
    "cool": "cool",
    "eco": "auto",
    "rush hour": "auto",
    "emergency heat": "heat",
    "heat": "heat",
    "off": "off",
}
HVAC_TO_MODE = {"heat_cool": "auto", "cool": "cool", "heat": "heat", "off": "off"}
OP_STATE_TO_ACTION = {
    "cooling": "cooling",
    "fan only": "fan",
    "heating": "heating",
    "idle": "idle",
    "pending cool": "cooling",
    "pending heat": "heating",
    "vent economizer": "fan",
    "wind": "fan",
}
AC_MODE_TO_HVAC = {
    "auto": "auto",
    "cool": "cool",
    "dry": "dry",
    "coolClean": "cool",
    "dryClean": "dry",
    "heat": "heat",
    "heatClean": "heat",
    "fanOnly": "fan_only",
    "fan": "fan_only",
    "wind": "fan_only",
}
HVAC_TO_AC_MODE = {
    "auto": "auto",
    "cool": "cool",
    "dry": "dry",
    "heat": "heat",
    "fan_only": "fanOnly",
}
HEAT_PUMP_MODE_TO_HVAC = {"auto": "auto", "cool": "cool", "heat": "heat"}
HVAC_TO_HEAT_PUMP_MODE = {v: k for k, v in HEAT_PUMP_MODE_TO_HVAC.items()}
SWING_TO_ST = {
    "both": "all",
    "horizontal": "horizontal",
    "vertical": "vertical",
    "off": "fixed",
}
ST_TO_SWING = {v: k for k, v in SWING_TO_ST.items()}
PRESET_TO_HA = {
    "off": "none",
    "windFree": "wind_free",
    "sleep": "sleep",
    "windFreeSleep": "wind_free_sleep",
    "speed": "boost",
    "quiet": "quiet",
    "longWind": "long_wind",
    "smart": "smart",
    "motionIndirect": "motion_indirect",
    "motionDirect": "motion_direct",
}
HA_TO_PRESET = {v: k for k, v in PRESET_TO_HA.items()}

LAMP_TO_HA = {
    "extraHigh": "extra_high",
    "high": "high",
    "mid": "mid",
    "low": "low",
    "on": "on",
    "off": "off",
}
SOUND_MODE_TO_HA = {"voice": "voice", "beep": "tone", "mute": "mute"}
DRIVING_MODE_TO_HA = {
    "areaThenWalls": "area_then_walls",
    "wallFirst": "walls_first",
    "quickCleaningZigzagPattern": "quick_clean_zigzag_pattern",
}
CLEANING_TYPE_TO_HA = {
    "vacuum": "vacuum",
    "mop": "mop",
    "vacuumAndMopTogether": "vacuum_and_mop_together",
    "mopAfterVacuum": "mop_after_vacuum",
}
WASHER_SOIL_TO_HA = {
    "none": "none",
    "heavy": "heavy",
    "normal": "normal",
    "light": "light",
    "extraLight": "extra_light",
    "extraHeavy": "extra_heavy",
    "up": "up",
    "down": "down",
}
WATER_SPRAY_TO_HA = {
    "high": "high",
    "mediumHigh": "moderate_high",
    "medium": "medium",
    "mediumLow": "moderate_low",
    "low": "low",
}
WASHER_SPIN_TO_HA = {
    "none": "none",
    "rinseHold": "rinse_hold",
    "noSpin": "no_spin",
    "low": "low",
    "extraLow": "extra_low",
    "delicate": "delicate",
    "medium": "medium",
    "high": "high",
    "extraHigh": "extra_high",
    "200": "200",
    "400": "400",
    "600": "600",
    "800": "800",
    "1000": "1000",
    "1200": "1200",
    "1400": "1400",
    "1600": "1600",
}
WASHER_TEMP_TO_HA = {
    "none": "none",
    "20": "20",
    "30": "30",
    "40": "40",
    "50": "50",
    "60": "60",
    "65": "65",
    "70": "70",
    "75": "75",
    "80": "80",
    "90": "90",
    "95": "95",
    "tapCold": "tap_cold",
    "cold": "cold",
    "cool": "cool",
    "ecoWarm": "eco_warm",
    "warm": "warm",
    "semiHot": "semi_hot",
    "hot": "hot",
    "extraHot": "extra_hot",
    "extraLow": "extra_low",
    "low": "low",
    "mediumLow": "medium_low",
    "medium": "medium",
    "high": "high",
}
TURBO_TO_FAN_SPEED = {
    "silence": "normal",
    "on": "maximum",
    "off": "smart",
    "extraSilence": "quiet",
}
FAN_SPEED_TO_TURBO = {v: k for k, v in TURBO_TO_FAN_SPEED.items()}
VAC_ACTIVITY = {
    "cleaning": "cleaning",
    "homing": "returning",
    "idle": "idle",
    "paused": "paused",
    "docked": "docked",
    "error": "error",
    "charging": "docked",
}
COVER_STATES = {
    "closed": "closed",
    "closing": "closing",
    "open": "open",
    "opening": "opening",
    "partially open": "open",
    "unknown": None,
}
LOCK_ATTR_MAP = {
    "codeId": "code_id",
    "codeName": "code_name",
    "lockName": "lock_name",
    "method": "method",
    "timeout": "timeout",
    "usedCode": "used_code",
}
MEDIA_SOURCE_TO_HA = {
    "AM": "am",
    "BT": "bluetooth",
    "CD": "cd",
    "D.IN": "digital_input",
    "HDMI": "hdmi",
    "HDMI1": "hdmi1",
    "HDMI2": "hdmi2",
    "HDMI3": "hdmi3",
    "HDMI4": "hdmi4",
    "HDMI5": "hdmi5",
    "HDMI6": "hdmi6",
    "USB": "usb",
    "WIFI": "wifi",
    "digitalTv": "digital_tv",
    "dtv": "digital_tv",
    "melon": "melon",
    "youtube": "youtube",
}
MEDIA_DEVICE_CLASS = {
    "NetworkAudio": "speaker",
    "Speaker": "speaker",
    "Television": "tv",
    "Receiver": "receiver",
}
MEDIA_PLAYBACK_STATES = {
    "buffering": "buffering",
    "paused": "paused",
    "playing": "playing",
    "stopped": "idle",
    "fast forwarding": "buffering",
    "rewinding": "buffering",
}
REPEAT_TO_HA = {"all": "all", "one": "one", "off": "off"}
JOB_STATE_MAP = {
    "airWash": "air_wash",
    "airwash": "air_wash",
    "aIRinse": "ai_rinse",
    "aISpin": "ai_spin",
    "aIWash": "ai_wash",
    "aIDrying": "ai_drying",
    "internalCare": "internal_care",
    "continuousDehumidifying": "continuous_dehumidifying",
    "thawingFrozenInside": "thawing_frozen_inside",
    "delayWash": "delay_wash",
    "weightSensing": "weight_sensing",
    "freezeProtection": "freeze_protection",
    "preDrain": "pre_drain",
    "preWash": "pre_wash",
    "prewash": "pre_wash",
    "wrinklePrevent": "wrinkle_prevent",
    "unknown": None,
}
OVEN_JOB_STATE_MAP = {
    "scheduledStart": "scheduled_start",
    "fastPreheat": "fast_preheat",
    "scheduledEnd": "scheduled_end",
    "stone_heating": "stone_heating",
    "timeHoldPreheat": "time_hold_preheat",
}
COOKTOP_HEATING_MODES = {
    "off": "off",
    "manual": "manual",
    "boost": "boost",
    "keepWarm": "keep_warm",
    "quickPreheat": "quick_preheat",
    "defrost": "defrost",
    "melt": "melt",
    "simmer": "simmer",
}
MEDIA_PLAYBACK_SENSOR_MAP = {"fast forwarding": "fast_forwarding"}
ROBOT_CLEANER_TURBO_SENSOR_MAP = {"extraSilence": "extra_silence"}
ROBOT_CLEANER_MOVEMENT_MAP = {"powerOff": "off", "washingMop": "washing_mop"}
OVEN_MODE_MAP = {
    "Conventional": "conventional",
    "Bake": "bake",
    "BottomHeat": "bottom_heat",
    "ConvectionBake": "convection_bake",
    "ConvectionRoast": "convection_roast",
    "Broil": "broil",
    "ConvectionBroil": "convection_broil",
    "SteamCook": "steam_cook",
    "SteamBake": "steam_bake",
    "SteamRoast": "steam_roast",
    "SteamBottomHeatplusConvection": "steam_bottom_heat_plus_convection",
    "Microwave": "microwave",
    "MWplusGrill": "microwave_plus_grill",
    "MWplusConvection": "microwave_plus_convection",
    "MWplusHotBlast": "microwave_plus_hot_blast",
    "MWplusHotBlast2": "microwave_plus_hot_blast_2",
    "SlimMiddle": "slim_middle",
    "SlimStrong": "slim_strong",
    "SlowCook": "slow_cook",
    "Proof": "proof",
    "Dehydrate": "dehydrate",
    "Others": "others",
    "StrongSteam": "strong_steam",
    "Descale": "descale",
    "Rinse": "rinse",
}
HEALTH_CONCERN_MAP = {
    "good": "good",
    "moderate": "moderate",
    "slightlyUnhealthy": "slightly_unhealthy",
    "unhealthy": "unhealthy",
    "veryUnhealthy": "very_unhealthy",
    "hazardous": "hazardous",
}
STICK_CLEANER_STATUS_OPTIONS = [
    "ready",
    "using_vacuum",
    "emptying_dustbin",
    "uv_cleaning",
    "uv_paused",
]
WASHER_OPTIONS = ["pause", "run", "stop"]
DEFAULT_BUTTON_EVENTS = [
    "double",
    "down",
    "down_2x",
    "down_3x",
    "down_4x",
    "down_5x",
    "down_6x",
    "down_hold",
    "held",
    "pushed",
    "pushed_2x",
    "pushed_3x",
    "pushed_4x",
    "pushed_5x",
    "pushed_6x",
    "swipe_down",
    "swipe_left",
    "swipe_right",
    "swipe_up",
    "up",
    "up_2x",
    "up_3x",
    "up_4x",
    "up_5x",
    "up_6x",
    "up_hold",
]
SENSOR_UNITS: dict[str, str | None] = {
    "C": "°C",
    "F": "°F",
    "Celsius": "°C",
    "Fahrenheit": "°F",
    "ccf": "CCF",
    "lux": "lx",
    "mG": None,
    "μg/m^3": "µg/m³",
    "µg/m^3": "µg/m³",
    "kPa": "kPa",
}

# Switch specs: (capability, attr, name, on_key, on_cmd, off_cmd, cmd_mode_off_key, category, components)
COMMAND_SWITCHES = (
    ("custom.spiMode", "spiMode", "Purify", "on", "setSpiMode", "off", "config"),
    (
        "samsungce.airConditionerLighting",
        "lighting",
        "Display lighting",
        "on",
        "setLightingLevel",
        "off",
        "config",
    ),
    (
        "custom.dryerWrinklePrevent",
        "dryerWrinklePrevent",
        "Wrinkle prevent",
        "on",
        "setDryerWrinklePrevent",
        "off",
        "config",
    ),
    (
        "samsungce.steamClosetAutoCycleLink",
        "steamClosetAutoCycleLink",
        "Auto cycle link",
        "on",
        "setSteamClosetAutoCycleLink",
        "off",
        "config",
    ),
    (
        "samsungce.microfiberFilterSettings",
        "bypassMode",
        "Bypass mode",
        "enabled",
        "setBypassMode",
        "disabled",
        "config",
    ),
)
CAPABILITY_SWITCHES = (
    (
        "samsungce.airConditionerBeep",
        "beep",
        "Sound effect",
        "on",
        "on",
        "off",
        "config",
        None,
    ),
    (
        "samsungce.washerBubbleSoak",
        "status",
        "Bubble soak",
        "on",
        "on",
        "off",
        "config",
        None,
    ),
    (
        "switch",
        "switch",
        None,
        "on",
        "on",
        "off",
        None,
        {"icemaker": "Ice maker", "icemaker-02": "Ice maker 2"},
    ),
    (
        "samsungce.sabbathMode",
        "status",
        "Sabbath mode",
        "on",
        "on",
        "off",
        "config",
        None,
    ),
    (
        "samsungce.powerCool",
        "activated",
        "Power cool",
        "True",
        "activate",
        "deactivate",
        "config",
        None,
    ),
    (
        "samsungce.powerFreeze",
        "activated",
        "Power freeze",
        "True",
        "activate",
        "deactivate",
        "config",
        None,
    ),
    (
        "samsungce.steamClosetSanitizeMode",
        "status",
        "Sanitize",
        "on",
        "on",
        "off",
        "config",
        None,
    ),
    (
        "samsungce.steamClosetKeepFreshMode",
        "status",
        "Keep fresh mode",
        "on",
        "on",
        "off",
        "config",
        None,
    ),
    (
        "custom.doNotDisturbMode",
        "doNotDisturb",
        "Do not disturb",
        "on",
        "doNotDisturbOn",
        "doNotDisturbOff",
        "config",
        None,
    ),
    (
        "soundDetection",
        "soundDetectionState",
        "Sound detection",
        "enabled",
        "enableSoundDetection",
        "disableSoundDetection",
        "config",
        None,
    ),
    (
        "samsungce.stickCleanerDustbinStatus",
        "operatingState",
        "Empty dustbin",
        "emptying",
        "startEmptying",
        "stopEmptying",
        None,
        None,
    ),
)

DISHWASHER_OPTION_SWITCHES = (
    ("addRinse", "Add rinse", "setAddRinse"),
    ("dryPlus", "Dry plus", "setDryPlus"),
    ("heatedDry", "Heated dry", "setHeatedDry"),
    ("highTempWash", "High temp wash", "setHighTempWash"),
    ("hotAirDry", "Hot air dry", "setHotAirDry"),
    ("multiTab", "Multi-tab", "setMultiTab"),
    ("rinsePlus", "Rinse plus", "setRinsePlus"),
    ("sanitize", "Sanitize", "setSanitize"),
    ("sanitizingWash", "Sanitizing wash", "setSanitizingWash"),
    ("speedBooster", "Speed booster", "setSpeedBooster"),
    ("steamSoak", "Steam soak", "setSteamSoak"),
    ("stormWash", "Storm wash", "setStormWash"),
)
DISHWASHER_OPTION_SELECTS = (
    ("selectedZone", "Selected zone"),
    ("zoneBooster", "Zone booster"),
)

SELECT_SPECS = (
    (
        "dishwasherOperatingState",
        None,
        True,
        "supportedMachineStates",
        "machineState",
        "setMachineState",
        None,
        None,
        None,
        None,
        False,
        None,
    ),
    (
        "dryerOperatingState",
        None,
        True,
        "supportedMachineStates",
        "machineState",
        "setMachineState",
        None,
        ["run", "pause", "stop"],
        None,
        None,
        False,
        None,
    ),
    (
        "washerOperatingState",
        None,
        True,
        "supportedMachineStates",
        "machineState",
        "setMachineState",
        None,
        ["run", "pause", "stop"],
        None,
        None,
        False,
        None,
    ),
    (
        "samsungce.autoDispenseDetergent",
        "Detergent amount",
        False,
        "supportedAmount",
        "amount",
        "setAmount",
        None,
        None,
        None,
        None,
        False,
        "config",
    ),
    (
        "samsungce.flexibleAutoDispenseDetergent",
        "Flexible detergent amount",
        False,
        "supportedAmount",
        "amount",
        "setAmount",
        None,
        None,
        None,
        None,
        False,
        "config",
    ),
    (
        "samsungce.lamp",
        "Lamp",
        False,
        "supportedBrightnessLevel",
        "brightnessLevel",
        "setBrightnessLevel",
        LAMP_TO_HA,
        None,
        ["hood"],
        ["samsungce.connectionState"],
        False,
        "config",
    ),
    (
        "samsungce.soundDetectionSensitivity",
        "Sound detection sensitivity",
        False,
        "supportedLevels",
        "level",
        "setLevel",
        None,
        None,
        None,
        None,
        False,
        "config",
    ),
    (
        "custom.washerSpinLevel",
        "Spin level",
        False,
        "supportedWasherSpinLevel",
        "washerSpinLevel",
        "setWasherSpinLevel",
        WASHER_SPIN_TO_HA,
        None,
        None,
        None,
        False,
        "config",
    ),
    (
        "custom.washerSoilLevel",
        "Soil level",
        False,
        "supportedWasherSoilLevel",
        "washerSoilLevel",
        "setWasherSoilLevel",
        WASHER_SOIL_TO_HA,
        None,
        None,
        None,
        False,
        "config",
    ),
    (
        "custom.washerWaterTemperature",
        "Water temperature",
        True,
        "supportedWasherWaterTemperature",
        "washerWaterTemperature",
        "setWasherWaterTemperature",
        WASHER_TEMP_TO_HA,
        None,
        None,
        None,
        False,
        "config",
    ),
    (
        "samsungce.robotCleanerWaterSprayLevel",
        "Water spray level",
        False,
        "supportedWaterSprayLevels",
        "waterSprayLevel",
        "setWaterSprayLevel",
        WATER_SPRAY_TO_HA,
        None,
        None,
        None,
        False,
        "config",
    ),
    (
        "samsungce.robotCleanerDrivingMode",
        "Driving mode",
        False,
        "supportedDrivingModes",
        "drivingMode",
        "setDrivingMode",
        DRIVING_MODE_TO_HA,
        None,
        None,
        None,
        False,
        "config",
    ),
    (
        "samsungce.dustFilterAlarm",
        "Dust filter alarm",
        False,
        "supportedAlarmThresholds",
        "alarmThreshold",
        "setAlarmThreshold",
        None,
        None,
        None,
        None,
        True,
        "config",
    ),
    (
        "samsungce.robotCleanerSystemSoundMode",
        "Sound mode",
        False,
        "supportedSoundModes",
        "soundMode",
        "setSoundMode",
        SOUND_MODE_TO_HA,
        None,
        None,
        None,
        False,
        "config",
    ),
    (
        "samsungce.robotCleanerCleaningType",
        "Cleaning type",
        False,
        "supportedCleaningTypes",
        "cleaningType",
        "setCleaningType",
        CLEANING_TYPE_TO_HA,
        None,
        None,
        None,
        False,
        "config",
    ),
)

BUTTON_SPECS = (
    ("ovenOperatingState", "Stop", "stop", None, [MAIN], None, None, False, None),
    (
        "custom.waterFilter",
        "Reset water filter",
        "resetWaterFilter",
        None,
        [MAIN],
        None,
        "diagnostic",
        False,
        None,
    ),
    (
        "samsungce.hoodFilter",
        "Reset filter",
        "resetHoodFilter",
        None,
        [MAIN],
        None,
        "diagnostic",
        False,
        None,
    ),
    (
        "custom.hepaFilter",
        "Reset HEPA filter",
        "resetHepaFilter",
        None,
        [MAIN, "station"],
        None,
        "diagnostic",
        False,
        None,
    ),
)
DISHWASHER_BUTTON_SPECS = (
    ("Cancel", "cancel", "drain", [True], True, None),
    ("Pause", "pause", None, None, True, {"run"}),
    ("Resume", "resume", None, None, True, {"pause"}),
    ("Start", "start", None, None, True, {"stop"}),
)

BINARY_SPECS = (
    ("accelerationSensor", "acceleration", "Acceleration", "moving", "active", None, None, None, None, None),
    (
        "contactSensor",
        "contact",
        None,
        "door",
        "open",
        None,
        None,
        {"freezer": "Freezer door", "cooler": "Fridge door", "cvroom": "CoolSelect+ door"},
        lambda comp, status: not ("freezer" in status and "cooler" in status) if comp == MAIN else True,
        None,
    ),
    (
        "custom.dryerWrinklePrevent",
        "operatingState",
        "Wrinkle prevent active",
        None,
        "running",
        "diagnostic",
        None,
        None,
        None,
        None,
    ),
    ("custom.waterFilter", "waterFilterStatus", "Filter status", "problem", "replace", None, None, None, None, None),
    (
        "samsungce.steamClosetKeepFreshMode",
        "operatingState",
        "Keep fresh mode active",
        None,
        "running",
        "diagnostic",
        None,
        None,
        None,
        None,
    ),
    ("filterStatus", "filterStatus", "Filter status", "problem", "replace", None, None, None, None, None),
    ("samsungce.kidsLock", "lockState", "Child lock", None, "locked", None, None, None, None, None),
    ("motionSensor", "motion", None, "motion", "active", None, None, None, None, None),
    ("presenceSensor", "presence", None, "presence", "present", None, None, None, None, None),
    (
        "remoteControlStatus",
        "remoteControlEnabled",
        "Remote control",
        None,
        "true",
        None,
        None,
        {"sub": "Upper washer remote control"},
        None,
        None,
    ),
    ("soundSensor", "sound", None, "sound", "detected", None, None, None, None, None),
    ("switch", "switch", None, "power", "on", None, INVALID_SWITCH_CATEGORIES, None, None, None),
    ("tamperAlert", "tamper", None, "tamper", "detected", "diagnostic", None, None, None, None),
    ("waterSensor", "water", None, "moisture", "wet", None, None, None, None, None),
    ("samsungce.doorState", "doorState", "Door", "opening", "open", None, None, None, None, None),
    ("gasDetector", "gas", None, "gas", "detected", None, None, None, None, None),
    (
        "custom.ovenCavityStatus",
        "ovenCavityStatus",
        None,
        None,
        "on",
        None,
        None,
        {"cavity-01": "Second cavity status"},
        None,
        None,
    ),
    (
        "samsungce.robotCleanerDustBag",
        "status",
        None,
        None,
        "full",
        None,
        None,
        {"station": "Dust bag full"},
        lambda comp, _: comp == "station",
        "supportedStatus",
    ),
    (
        "custom.cooktopOperatingState",
        "cooktopOperatingState",
        "Operating state",
        None,
        "run",
        None,
        None,
        None,
        None,
        "supportedCooktopOperatingState",
    ),
    (
        "samsungce.cleanStationStickStatus",
        "status",
        None,
        None,
        "attached",
        None,
        None,
        {"station": "Stick cleaner in station"},
        lambda comp, _: comp == "station",
        None,
    ),
    (
        "samsungce.microfiberFilterStatus",
        "status",
        "Filter blockage",
        "problem",
        "blockage",
        "diagnostic",
        None,
        None,
        None,
        None,
    ),
    (
        "samsungce.stickCleanerDustBag",
        "status",
        None,
        "problem",
        "full",
        None,
        None,
        {"station": "Dust bag full"},
        lambda comp, _: comp == "station",
        None,
    ),
    (
        "samsungce.stickCleanerStickStatus",
        "status",
        None,
        "battery_charging",
        "charging",
        "diagnostic",
        None,
        None,
        None,
        None,
    ),
)

CONTACT_CATEGORY_CLASS = {
    "GarageDoor": "garage_door",
    "Door": "door",
    "Window": "window",
}


class SmartThingsAuthError(PermissionError):
    """401/403 or permanently rejected SmartThings OAuth refresh."""


def send(**msg: Any) -> None:
    print(json.dumps({"jsonrpc": "2.0", **msg}, separators=(",", ":")), flush=True)


async def reject_redirect(session: Any, context: Any, params: Any) -> None:
    from yarl import URL

    headers = params.response.headers
    raw_target = headers.get("Location")
    if raw_target is None:
        raw_target = headers.get("URI")
    if not raw_target:
        raise PermissionError("Refusing redirect without target header")
    orig = URL(str(params.url))
    resolved = orig.join(URL(raw_target))
    if (resolved.scheme, resolved.host, resolved.port) != (
        orig.scheme,
        orig.host,
        orig.port,
    ):
        raise PermissionError(
            "Refusing cross-origin redirect with SmartThings credentials"
        )


def normalize_temp_unit(unit: str | None) -> str:
    if unit in ("F", "°F", "Fahrenheit", "us_customary"):
        return "F"
    return "C"


def temp_symbol(unit: str) -> str:
    return "°F" if normalize_temp_unit(unit) == "F" else "°C"


def convert_temp(value: float, from_unit: str, to_unit: str) -> float:
    fu = normalize_temp_unit(from_unit)
    tu = normalize_temp_unit(to_unit)
    if fu == tu:
        return value
    if fu == "F":
        return (value - 32.0) / 1.8
    return value * 1.8 + 32.0


def display_climate_temp(
    value: Any, native_unit: str, home_unit: str
) -> int | float | None:
    if value is None or isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    fu = normalize_temp_unit(native_unit)
    tu = normalize_temp_unit(home_unit)
    temp: int | float = (
        convert_temp(float(value), fu, tu) if fu != tu else value
    )
    return round(temp) if tu == "F" else round(temp, 1)


def command_climate_temp(
    value: int | float,
    home_unit: str,
    native_unit: str,
    *,
    round_digits: int | None = 3,
) -> float:
    fu = normalize_temp_unit(home_unit)
    tu = normalize_temp_unit(native_unit)
    raw = float(value) if fu == tu else convert_temp(float(value), fu, tu)
    return round(raw, round_digits) if round_digits is not None else raw


def parse_ha_timestamp(value: Any) -> str | None:
    if not value or not isinstance(value, str):
        return None
    try:
        dt = datetime.fromisoformat(value)
    except ValueError:
        return None
    if dt.tzinfo is None:
        dt = dt.replace(tzinfo=timezone.utc)
    return dt.astimezone(timezone.utc).isoformat(timespec="seconds")


@dataclass(frozen=True)
class SensorSpec:
    cap: str
    attr: str
    key: str
    label: str | None = None
    device_class: str | None = None
    state_class: str | None = None
    unit: str | None = None
    entity_category: str | None = None
    value_fn: Callable[[Any], Any] | None = None
    options: list[str] | None = None
    options_attr: str | None = None
    options_map: dict[str, str] | None = None
    ignore_caps: tuple[tuple[str, ...], ...] | None = None
    component_fn: Callable[[str], bool] | None = None
    component_labels: dict[str, str] | None = None
    label_fn: Callable[[str], str] | None = None
    exists_fn: Callable[[Any], bool] | None = None
    deprecated_fn: Callable[[dict[str, Any]], bool] | None = None
    use_temp_unit: bool = False
    extra_attrs_fn: Callable[[Any], dict[str, Any]] | None = None
    presentation_fn: Callable[[str, Any], Any] | None = None


def _pcr_has(field: str) -> Callable[[Any], bool]:
    return lambda slot: isinstance(getattr(slot, "value", None), dict) and field in slot.value


def _pcr_power_attrs(val: Any) -> dict[str, Any]:
    if not isinstance(val, dict):
        return {}
    return {
        f"power_consumption_{k}": val[k]
        for k in ("start", "end")
        if val.get(k) is not None
    }


SENSOR_SPECS: tuple[SensorSpec, ...] = (
    SensorSpec("activityLightingMode", "lightingMode", "lightingMode", "Activity lighting mode", entity_category="diagnostic"),
    SensorSpec(
        "airConditionerMode",
        "airConditionerMode",
        "airConditionerMode",
        "Air conditioner mode",
        entity_category="diagnostic",
        ignore_caps=(("temperatureMeasurement", "thermostatCoolingSetpoint"),),
    ),
    SensorSpec("airQualitySensor", "airQuality", "airQuality", "Air quality", state_class="measurement", unit="CAQI"),
    SensorSpec("alarm", "alarm", "alarm", "Alarm", device_class="enum", options=["both", "strobe", "siren", "off"]),
    SensorSpec("atmosphericPressureMeasurement", "atmosphericPressure", "atmosphericPressure", None, device_class="atmospheric_pressure", state_class="measurement"),
    SensorSpec(
        "audioVolume",
        "volume",
        "volume",
        "Volume",
        unit="%",
        deprecated_fn=lambda main_st: "audioMute" in main_st,
    ),
    SensorSpec("battery", "battery", "battery", None, device_class="battery", unit="%", entity_category="diagnostic"),
    SensorSpec("bodyMassIndexMeasurement", "bmiMeasurement", "bmiMeasurement", "Body mass index", state_class="measurement", unit="kg/m²"),
    SensorSpec("bodyWeightMeasurement", "bodyWeightMeasurement", "bodyWeightMeasurement", "Body weight", device_class="weight", state_class="measurement", unit="kg"),
    SensorSpec("carbonDioxideMeasurement", "carbonDioxide", "carbonDioxide", None, device_class="carbon_dioxide", state_class="measurement", unit="ppm"),
    SensorSpec("carbonMonoxideDetector", "carbonMonoxide", "carbonMonoxide", "Carbon monoxide detector", device_class="enum", options=["detected", "clear", "tested"]),
    SensorSpec("carbonMonoxideMeasurement", "carbonMonoxideLevel", "carbonMonoxideLevel", None, device_class="carbon_monoxide", state_class="measurement", unit="ppm"),
    SensorSpec(
        "samsungce.cooktopHeatingPower",
        "manualLevel",
        "manualLevel",
        component_fn=lambda c: c.startswith("burner-0"),
        label_fn=lambda c: f"Burner {c.split('-0')[-1]} level",
    ),
    SensorSpec(
        "samsungce.cooktopHeatingPower",
        "heatingMode",
        "heatingMode",
        device_class="enum",
        options_attr="supportedHeatingModes",
        options_map=COOKTOP_HEATING_MODES,
        component_fn=lambda c: c.startswith("burner-0"),
        label_fn=lambda c: f"Burner {c.split('-0')[-1]} heating mode",
    ),
    SensorSpec(
        "custom.cooktopOperatingState",
        "cooktopOperatingState",
        "cooktopOperatingState",
        "Operating state",
        device_class="enum",
        options_attr="supportedCooktopOperatingState",
    ),
    SensorSpec("custom.waterFilter", "waterFilterUsage", "waterFilterUsage", "Water filter usage", state_class="measurement", unit="%"),
    SensorSpec("dishwasherOperatingState", "machineState", "machineState", "Machine state", device_class="enum", options=WASHER_OPTIONS),
    SensorSpec(
        "dishwasherOperatingState",
        "dishwasherJobState",
        "dishwasherJobState",
        "Job state",
        device_class="enum",
        options=["air_wash", "cooling", "drying", "finish", "pre_drain", "pre_wash", "rinse", "spin", "wash", "wrinkle_prevent"],
        value_fn=lambda v: JOB_STATE_MAP.get(v, v),
    ),
    SensorSpec("dishwasherOperatingState", "completionTime", "completionTime", "Completion time", device_class="timestamp", value_fn=parse_ha_timestamp),
    SensorSpec("dryerMode", "dryerMode", "dryerMode", "Dryer mode", entity_category="diagnostic"),
    SensorSpec("dryerOperatingState", "machineState", "machineState", "Machine state", device_class="enum", options=WASHER_OPTIONS),
    SensorSpec(
        "dryerOperatingState",
        "dryerJobState",
        "dryerJobState",
        "Job state",
        device_class="enum",
        options=[
            "cooling",
            "delay_wash",
            "drying",
            "finished",
            "none",
            "refreshing",
            "weight_sensing",
            "wrinkle_prevent",
            "dehumidifying",
            "ai_drying",
            "sanitizing",
            "internal_care",
            "freeze_protection",
            "continuous_dehumidifying",
            "thawing_frozen_inside",
        ],
        value_fn=lambda v: JOB_STATE_MAP.get(v, v),
    ),
    SensorSpec("dryerOperatingState", "completionTime", "completionTime", "Completion time", device_class="timestamp", value_fn=parse_ha_timestamp),
    SensorSpec("dustHealthConcern", "dustHealthConcern", "dustHealthConcern", "PM10 health concern", device_class="enum", options=list(HEALTH_CONCERN_MAP.values()), value_fn=HEALTH_CONCERN_MAP.get),
    SensorSpec("dustSensor", "dustLevel", "dustLevel", None, device_class="pm10", state_class="measurement", unit="µg/m³"),
    SensorSpec("dustSensor", "fineDustLevel", "fineDustLevel", None, device_class="pm25", state_class="measurement", unit="µg/m³"),
    SensorSpec("samsungce.ehsDiverterValve", "position", "position", "Valve position", device_class="enum", options=["room", "tank"]),
    SensorSpec("energyMeter", "energy", "energy", None, device_class="energy", state_class="total_increasing", unit="kWh"),
    SensorSpec("equivalentCarbonDioxideMeasurement", "equivalentCarbonDioxideMeasurement", "equivalentCarbonDioxideMeasurement", "Equivalent carbon dioxide", device_class="carbon_dioxide", state_class="measurement", unit="ppm"),
    SensorSpec("fineDustHealthConcern", "fineDustHealthConcern", "fineDustHealthConcern", "PM2.5 health concern", device_class="enum", options=list(HEALTH_CONCERN_MAP.values()), value_fn=HEALTH_CONCERN_MAP.get),
    SensorSpec("fineDustSensor", "fineDustLevel", "fineDustLevel", None, device_class="pm25", state_class="measurement", unit="µg/m³"),
    SensorSpec("formaldehydeMeasurement", "formaldehydeLevel", "formaldehydeLevel", "Formaldehyde", state_class="measurement", unit="ppm"),
    SensorSpec("gasMeter", "gasMeter", "gasMeter", "Gas meter", device_class="energy", state_class="total", unit="kWh"),
    SensorSpec("gasMeter", "gasMeterCalorific", "gasMeterCalorific", "Gas meter calorific"),
    SensorSpec("gasMeter", "gasMeterTime", "gasMeterTime", "Gas meter time", device_class="timestamp", value_fn=parse_ha_timestamp),
    SensorSpec("gasMeter", "gasMeterVolume", "gasMeterVolume", None, device_class="gas", state_class="total", unit="m³"),
    SensorSpec("illuminanceMeasurement", "illuminance", "illuminance", None, device_class="illuminance", state_class="measurement", unit="lx"),
    SensorSpec("infraredLevel", "infraredLevel", "infraredLevel", "Infrared level", state_class="measurement", unit="%"),
    SensorSpec(
        "mediaInputSource",
        "inputSource",
        "inputSource",
        "Media input source",
        device_class="enum",
        options_attr="supportedInputSources",
        value_fn=lambda v: v.lower() if isinstance(v, str) and v else None,
        deprecated_fn=lambda _: True,
    ),
    SensorSpec("mediaPlaybackRepeat", "playbackRepeatMode", "playbackRepeatMode", "Media playback repeat", deprecated_fn=lambda _: True),
    SensorSpec("mediaPlaybackShuffle", "playbackShuffle", "playbackShuffle", "Media playback shuffle", deprecated_fn=lambda _: True),
    SensorSpec(
        "mediaPlayback",
        "playbackStatus",
        "playbackStatus",
        "Media playback status",
        device_class="enum",
        options=["paused", "playing", "stopped", "fast_forwarding", "rewinding", "buffering"],
        value_fn=lambda v: MEDIA_PLAYBACK_SENSOR_MAP.get(v, v),
        deprecated_fn=lambda _: True,
    ),
    SensorSpec("odorSensor", "odorLevel", "odorLevel", "Odor sensor"),
    SensorSpec(
        "ovenMode",
        "ovenMode",
        "ovenMode",
        "Oven mode",
        device_class="enum",
        entity_category="diagnostic",
        options=[*OVEN_MODE_MAP.values(), "heating", "grill", "defrosting", "warming"],
        value_fn=lambda v: OVEN_MODE_MAP.get(v, v),
        component_fn=lambda c: c == "cavity-01",
        component_labels={"cavity-01": "Second cavity oven mode"},
    ),
    SensorSpec(
        "ovenOperatingState",
        "machineState",
        "machineState",
        "Machine state",
        device_class="enum",
        options=["ready", "running", "paused"],
        component_fn=lambda c: c == "cavity-01",
        component_labels={"cavity-01": "Second cavity machine state"},
    ),
    SensorSpec(
        "ovenOperatingState",
        "ovenJobState",
        "ovenJobState",
        "Job state",
        device_class="enum",
        options=[
            "cleaning",
            "cooking",
            "cooling",
            "draining",
            "preheat",
            "ready",
            "rinsing",
            "finished",
            "scheduled_start",
            "warming",
            "defrosting",
            "sensing",
            "searing",
            "fast_preheat",
            "scheduled_end",
            "stone_heating",
            "time_hold_preheat",
        ],
        value_fn=lambda v: OVEN_JOB_STATE_MAP.get(v, v),
        component_fn=lambda c: c == "cavity-01",
        component_labels={"cavity-01": "Second cavity job state"},
    ),
    SensorSpec(
        "ovenOperatingState",
        "completionTime",
        "completionTime",
        "Completion time",
        device_class="timestamp",
        value_fn=parse_ha_timestamp,
        component_fn=lambda c: c == "cavity-01",
        component_labels={"cavity-01": "Second cavity completion time"},
    ),
    SensorSpec(
        "ovenSetpoint",
        "ovenSetpoint",
        "ovenSetpoint",
        "Setpoint",
        device_class="temperature",
        use_temp_unit=True,
        value_fn=lambda v: None if v in (-17, 0, 1) else v,
        component_fn=lambda c: c == "cavity-01",
        component_labels={"cavity-01": "Second cavity setpoint"},
    ),
    SensorSpec(
        "powerConsumptionReport",
        "powerConsumption",
        "energy_meter",
        None,
        device_class="energy",
        state_class="total_increasing",
        unit="kWh",
        value_fn=lambda v: v["energy"] / 1000 if isinstance(v, dict) and "energy" in v else None,
        exists_fn=_pcr_has("energy"),
    ),
    SensorSpec(
        "powerConsumptionReport",
        "powerConsumption",
        "power_meter",
        None,
        device_class="power",
        state_class="measurement",
        unit="W",
        value_fn=lambda v: v["power"] if isinstance(v, dict) and "power" in v else None,
        exists_fn=_pcr_has("power"),
        extra_attrs_fn=_pcr_power_attrs,
        presentation_fn=lambda pres, v: v * 1000 if "EHS" in pres and isinstance(v, (int, float)) else v,
    ),
    SensorSpec(
        "powerConsumptionReport",
        "powerConsumption",
        "deltaEnergy_meter",
        "Energy difference",
        device_class="energy",
        state_class="total",
        unit="kWh",
        value_fn=lambda v: v["deltaEnergy"] / 1000 if isinstance(v, dict) and "deltaEnergy" in v else None,
        exists_fn=_pcr_has("deltaEnergy"),
    ),
    SensorSpec(
        "powerConsumptionReport",
        "powerConsumption",
        "powerEnergy_meter",
        "Power energy",
        device_class="energy",
        state_class="total",
        unit="kWh",
        value_fn=lambda v: v["powerEnergy"] / 1000 if isinstance(v, dict) and "powerEnergy" in v else None,
        exists_fn=_pcr_has("powerEnergy"),
    ),
    SensorSpec(
        "powerConsumptionReport",
        "powerConsumption",
        "energySaved_meter",
        "Energy saved",
        device_class="energy",
        state_class="total_increasing",
        unit="kWh",
        value_fn=lambda v: v["energySaved"] / 1000 if isinstance(v, dict) and "energySaved" in v else None,
        exists_fn=_pcr_has("energySaved"),
    ),
    SensorSpec("powerMeter", "power", "power", None, device_class="power", state_class="measurement", unit="W"),
    SensorSpec("powerSource", "powerSource", "powerSource", "Power source", entity_category="diagnostic"),
    SensorSpec("refrigerationSetpoint", "refrigerationSetpoint", "refrigerationSetpoint", "Setpoint", device_class="temperature"),
    SensorSpec("relativeBrightness", "brightnessIntensity", "brightnessIntensity", "Brightness intensity", state_class="measurement"),
    SensorSpec("relativeHumidityMeasurement", "humidity", "humidity", None, device_class="humidity", state_class="measurement", unit="%"),
    SensorSpec(
        "robotCleanerCleaningMode",
        "robotCleanerCleaningMode",
        "robotCleanerCleaningMode",
        "Cleaning mode",
        device_class="enum",
        entity_category="diagnostic",
        options=["auto", "part", "repeat", "manual", "stop", "map"],
    ),
    SensorSpec(
        "robotCleanerMovement",
        "robotCleanerMovement",
        "robotCleanerMovement",
        "Movement",
        device_class="enum",
        options=["homing", "idle", "charging", "alarm", "off", "reserve", "point", "after", "cleaning", "pause", "washing_mop"],
        value_fn=lambda v: ROBOT_CLEANER_MOVEMENT_MAP.get(v, v),
    ),
    SensorSpec(
        "robotCleanerTurboMode",
        "robotCleanerTurboMode",
        "robotCleanerTurboMode",
        "Turbo mode",
        device_class="enum",
        entity_category="diagnostic",
        options=["on", "off", "silence", "extra_silence"],
        value_fn=lambda v: ROBOT_CLEANER_TURBO_SENSOR_MAP.get(v, v),
    ),
    SensorSpec("signalStrength", "lqi", "lqi", "Link quality", state_class="measurement", entity_category="diagnostic"),
    SensorSpec("signalStrength", "rssi", "rssi", None, device_class="signal_strength", state_class="measurement", entity_category="diagnostic"),
    SensorSpec("smokeDetector", "smoke", "smoke", "Smoke detector", device_class="enum", options=["detected", "clear", "tested"]),
    SensorSpec(
        "temperatureMeasurement",
        "temperature",
        "temperature",
        None,
        device_class="temperature",
        state_class="measurement",
        deprecated_fn=lambda main_st: "custom.outingMode" in main_st,
        component_fn=lambda c: c in {"freezer", "cooler", "onedoor", "cavity-01"},
        component_labels={
            "freezer": "Freezer temperature",
            "cooler": "Fridge temperature",
            "cavity-01": "Second cavity temperature",
        },
    ),
    SensorSpec(
        "thermostatCoolingSetpoint",
        "coolingSetpoint",
        "coolingSetpoint",
        "Cooling setpoint",
        device_class="temperature",
        ignore_caps=(
            ("airConditionerFanMode", "temperatureMeasurement", "airConditionerMode"),
            THERMOSTAT_CAPS,
        ),
        deprecated_fn=lambda main_st: "custom.outingMode" in main_st,
    ),
    SensorSpec("thermostatFanMode", "thermostatFanMode", "thermostatFanMode", "Fan mode", entity_category="diagnostic", ignore_caps=(THERMOSTAT_CAPS,)),
    SensorSpec("thermostatHeatingSetpoint", "heatingSetpoint", "heatingSetpoint", "Heating setpoint", device_class="temperature", entity_category="diagnostic", ignore_caps=(THERMOSTAT_CAPS,)),
    SensorSpec("thermostatMode", "thermostatMode", "thermostatMode", "Mode", entity_category="diagnostic", ignore_caps=(THERMOSTAT_CAPS,)),
    SensorSpec("thermostatOperatingState", "thermostatOperatingState", "thermostatOperatingState", "Operating state", ignore_caps=(THERMOSTAT_CAPS,)),
    SensorSpec("thermostatSetpoint", "thermostatSetpoint", "thermostatSetpoint", "Setpoint", device_class="temperature", entity_category="diagnostic"),
    SensorSpec("threeAxis", "threeAxis", "x_coordinate", "X coordinate", value_fn=lambda v: v[0] if isinstance(v, (list, tuple)) and len(v) > 0 else None),
    SensorSpec("threeAxis", "threeAxis", "y_coordinate", "Y coordinate", value_fn=lambda v: v[1] if isinstance(v, (list, tuple)) and len(v) > 1 else None),
    SensorSpec("threeAxis", "threeAxis", "z_coordinate", "Z coordinate", value_fn=lambda v: v[2] if isinstance(v, (list, tuple)) and len(v) > 2 else None),
    SensorSpec("tvChannel", "tvChannel", "tvChannel", "TV channel"),
    SensorSpec("tvChannel", "tvChannelName", "tvChannelName", "TV channel name"),
    SensorSpec("tvocMeasurement", "tvocLevel", "tvocLevel", None, device_class="volatile_organic_compounds_parts", state_class="measurement", unit="ppm"),
    SensorSpec("ultravioletIndex", "ultravioletIndex", "ultravioletIndex", "UV index", state_class="measurement"),
    SensorSpec("veryFineDustHealthConcern", "veryFineDustHealthConcern", "veryFineDustHealthConcern", "PM1 health concern", device_class="enum", options=list(HEALTH_CONCERN_MAP.values()), value_fn=HEALTH_CONCERN_MAP.get),
    SensorSpec("veryFineDustSensor", "veryFineDustLevel", "veryFineDustLevel", None, device_class="pm1", state_class="measurement", unit="µg/m³"),
    SensorSpec("voltageMeasurement", "voltage", "voltage", None, device_class="voltage", state_class="measurement"),
    SensorSpec("washerMode", "washerMode", "washerMode", "Washer mode", entity_category="diagnostic"),
    SensorSpec(
        "washerOperatingState",
        "machineState",
        "machineState",
        "Machine state",
        device_class="enum",
        options=WASHER_OPTIONS,
        component_fn=lambda c: c == "sub",
        component_labels={"sub": "Upper washer machine state"},
    ),
    SensorSpec(
        "washerOperatingState",
        "washerJobState",
        "washerJobState",
        "Job state",
        device_class="enum",
        options=[
            "air_wash",
            "ai_rinse",
            "ai_spin",
            "ai_wash",
            "cooling",
            "delay_wash",
            "drying",
            "finish",
            "none",
            "pre_wash",
            "rinse",
            "spin",
            "wash",
            "weight_sensing",
            "wrinkle_prevent",
            "freeze_protection",
        ],
        value_fn=lambda v: JOB_STATE_MAP.get(v, v),
        component_fn=lambda c: c == "sub",
        component_labels={"sub": "Upper washer job state"},
    ),
    SensorSpec(
        "washerOperatingState",
        "completionTime",
        "completionTime",
        "Completion time",
        device_class="timestamp",
        value_fn=parse_ha_timestamp,
        component_fn=lambda c: c == "sub",
        component_labels={"sub": "Upper washer completion time"},
    ),
    SensorSpec(
        "samsungce.waterConsumptionReport",
        "waterConsumption",
        "waterConsumption",
        "Water consumption",
        device_class="water",
        state_class="total_increasing",
        unit="L",
        value_fn=lambda v: v["cumulativeAmount"] / 1000 if isinstance(v, dict) and "cumulativeAmount" in v else None,
    ),
    SensorSpec("samsungce.hoodFilter", "hoodFilterUsage", "hoodFilterUsage", "Filter usage", state_class="measurement", unit="%", entity_category="diagnostic"),
    SensorSpec("samsungce.microfiberFilterOperatingState", "microfiberFilterJobState", "microfiberFilterJobState", "Job state", device_class="enum", options_attr="supportedJobStates"),
    SensorSpec("samsungce.microfiberFilterOperatingState", "operatingState", "operatingState", "Operating state", device_class="enum", options_attr="supportedOperatingStates"),
    SensorSpec(
        "samsungce.stickCleanerDustBag",
        "usage",
        "usage",
        "Dust bag cycles",
        state_class="total_increasing",
        entity_category="diagnostic",
        component_fn=lambda c: c == "station",
    ),
    SensorSpec("samsungce.stickCleanerStatus", "operatingState", "operatingState", None, device_class="enum", options=STICK_CLEANER_STATUS_OPTIONS),
    SensorSpec("samsungce.stickCleanerDustbinStatus", "lastEmptiedTime", "lastEmptiedTime", "Last emptied", device_class="timestamp", entity_category="diagnostic", value_fn=parse_ha_timestamp),
    SensorSpec("mirrorhappy40050.copperWaterMeter", "energyUsageDay", "energyUsageDay", "Water usage today", device_class="water", state_class="total_increasing", unit="gal"),
    SensorSpec("mirrorhappy40050.copperWaterMeter", "energyUsageMonth", "energyUsageMonth", "Water usage this month", device_class="water", state_class="total_increasing", unit="gal"),
    SensorSpec("mirrorhappy40050.copperWaterMeter", "powerCurrent", "powerCurrent", "Current water usage", device_class="volume_flow_rate", state_class="measurement", unit="gal/min"),
)


def convert_scale(
    value: float, value_scale: int, target_scale: int, round_digits: int = 4
) -> float:
    return round(value * target_scale / value_scale, round_digits)


def ordered_list_to_pct(ordered: list[Any], item: Any) -> int:
    if not ordered or item not in ordered:
        return 0
    return int(((ordered.index(item) + 1) * 100) // len(ordered))


def pct_to_ordered_list(ordered: list[Any], percentage: int) -> Any:
    if not ordered:
        raise ValueError("empty ordered list")
    idx = min(len(ordered) - 1, max(0, math.ceil(len(ordered) * percentage / 100) - 1))
    return ordered[idx]


def ranged_to_pct(low_high: tuple[int, int], value: float | None) -> int | None:
    if value is None:
        return None
    low, high = low_high
    # HA `ranged_value_to_percentage((1, 3), v)` uses scale `(low - 1, high)` -> `int(v * 100 / 3)`.
    offset = low - 1
    span = high - offset
    return max(0, min(100, int(((value - offset) * 100) // span)))


def pct_to_ranged(low_high: tuple[int, int], percentage: int) -> float:
    low, high = low_high
    offset = low - 1
    return (high - offset) * percentage / 100 + offset


def str_key(k: Any) -> str:
    return str(getattr(k, "value", k))


def normalize_status(raw: dict[str, Any]) -> dict[str, dict[str, dict[str, Any]]]:
    out: dict[str, dict[str, dict[str, Any]]] = {}
    for comp, caps in raw.items():
        cmap: dict[str, dict[str, Any]] = {}
        for cap, attrs in caps.items():
            cmap[str_key(cap)] = {str_key(attr): st for attr, st in attrs.items()}
        out[str_key(comp)] = cmap
    return out


KEEP_CAPABILITY_QUIRK = {
    "dryerOperatingState": lambda s: s["supportedMachineStates"].value is not None,
    "washerOperatingState": lambda s: s["supportedMachineStates"].value is not None,
    "demandResponseLoadControl": lambda _: True,
    "samsungce.airConditionerLighting": lambda s: s["lighting"].value is not None,
    "samsungce.airConditionerBeep": lambda s: s["beep"].value is not None,
}


def process_status(
    raw: dict[str, Any],
) -> dict[str, dict[str, dict[str, Any]]]:
    """Mirror HA 2026.6.1 `components/smartthings/__init__.py::process_status`."""
    status = normalize_status(deepcopy(raw))
    main = status.get(MAIN)
    if main is None:
        return status
    if (dc_cap := main.get("custom.disabledComponents")) is not None:
        disabled = dc_cap.get("disabledComponents")
        for comp in (disabled.value if disabled else None) or []:
            if "burner" in comp:
                comp = f"burner-0{int(comp.split('-')[-1])}"
            if comp in status and comp != "lamp":
                del status[comp]
    for comp_status in status.values():
        if (dcap := comp_status.get("custom.disabledCapabilities")) is not None:
            dc_attr = dcap.get("disabledCapabilities")
            for cap in (dc_attr.value if dc_attr else None) or []:
                cap_s = str_key(cap)
                if cap_s in comp_status and (
                    cap_s not in KEEP_CAPABILITY_QUIRK
                    or not KEEP_CAPABILITY_QUIRK[cap_s](comp_status[cap_s])
                ):
                    del comp_status[cap_s]
    return status


def main_category(device: Any) -> str:
    comp = (getattr(device, "components", None) or {}).get(MAIN)
    if comp is None:
        return ""
    cat = getattr(comp, "user_category", None) or getattr(
        comp, "manufacturer_category", None
    )
    return str_key(cat) if cat is not None else ""


def device_metadata(device: Any, status: dict[str, Any], rooms: dict[str, str]) -> dict[str, Any]:
    meta: dict[str, Any] = {"name": getattr(device, "label", None) or device.device_id}
    if (hub := getattr(device, "hub", None)) is not None:
        meta["sw_version"] = getattr(hub, "firmware_version", None)
        meta["model"] = getattr(hub, "hardware_type", None)
    if (ocf := getattr(device, "ocf", None)) is not None:
        meta["manufacturer"] = getattr(ocf, "manufacturer_name", None)
        meta["model_id"] = getattr(ocf, "model_code", None)
        mnum = getattr(ocf, "model_number", None)
        meta["model"] = mnum.split("|")[0] if mnum else None
        meta["sw_version"] = getattr(ocf, "firmware_version", None)
    if (viper := getattr(device, "viper", None)) is not None:
        meta["manufacturer"] = getattr(viper, "manufacturer_name", None)
        meta["model"] = getattr(viper, "model_name", None)
        meta["sw_version"] = getattr(viper, "software_version", None)
    if (matter := getattr(device, "matter", None)) is not None:
        meta["sw_version"] = getattr(matter, "software_version", None)
    if (main := status.get(MAIN)) and (
        ident := main.get("samsungce.deviceIdentification")
    ):
        if not meta.get("model_id") and "modelName" in ident:
            meta["model_id"] = ident["modelName"].value
    room_id = getattr(device, "room_id", None)
    if room_id and room_id in rooms:
        meta["suggested_area"] = rooms[room_id]
    return {k: v for k, v in meta.items() if v is not None}


def val_of(status: dict[str, Any], comp: str, cap: str, attr: str) -> Any:
    st = status.get(comp, {}).get(cap, {}).get(attr)
    return st.value if st is not None else None


def raw_unit_of(status: dict[str, Any], comp: str, cap: str, attr: str) -> str | None:
    st = status.get(comp, {}).get(cap, {}).get(attr)
    return getattr(st, "unit", None) if st is not None else None


def unit_of(status: dict[str, Any], comp: str, cap: str, attr: str) -> str | None:
    u = raw_unit_of(status, comp, cap, attr)
    return UNIT_MAP.get(u, u) if u else None


def sensor_unit_of(
    status: dict[str, Any], comp: str, cap: str, attr: str, default_unit: str | None
) -> str | None:
    u = raw_unit_of(status, comp, cap, attr)
    if u:
        return SENSOR_UNITS[u] if u in SENSOR_UNITS else u
    return default_unit


def dev_climate_unit(status: dict[str, Any], comp: str = MAIN) -> str:
    return normalize_temp_unit(
        raw_unit_of(status, comp, "temperatureMeasurement", "temperature")
    )


def data_of(status: dict[str, Any], comp: str, cap: str, attr: str) -> Any:
    st = status.get(comp, {}).get(cap, {}).get(attr)
    return getattr(st, "data", None) if st is not None else None


@dataclass
class BoundEntity:
    wire_id: str
    domain: str
    device_id: str | None
    component: str
    kind: str
    meta: dict[str, Any]


def build_device_entities(
    dev: Any,
    status: dict[str, dict[str, dict[str, Any]]],
    online: bool,
    light_modes: dict[tuple[str, str], str] | None = None,
    home_temp_unit: str = "C",
) -> tuple[list[dict[str, Any]], list[tuple[dict[str, Any], dict[str, Any], BoundEntity]]]:
    """Return `(extra_subdevices, [(upsert_params, state_params, binding), ...])`."""
    did = dev.device_id
    cat = main_category(dev)
    main = status.get(MAIN, {})
    home_tu = normalize_temp_unit(home_temp_unit)
    home_tsym = temp_symbol(home_tu)
    subdevices: list[dict[str, Any]] = []
    out: list[tuple[dict[str, Any], dict[str, Any], BoundEntity]] = []

    def add(
        domain: str,
        reg_uid: str,
        state: Any,
        *,
        device_ident: str | None = did,
        comp: str = MAIN,
        kind: str | None = None,
        meta: dict[str, Any] | None = None,
        attrs: dict[str, Any] | None = None,
        **upsert: Any,
    ) -> None:
        resolved_kind = kind or domain
        wire_id = f"{domain}:{reg_uid}"
        up = {
            "unique_id": wire_id,
            "domain": domain,
            **({"device_identifier": device_ident} if device_ident else {}),
            **{k: v for k, v in upsert.items() if v is not None},
        }
        if "name" not in up and upsert.get("name", ...) is None:
            up["object_id_base"] = ""
        if not online:
            st_val = "unavailable"
            st_attrs: dict[str, Any] = {}
        elif state is None:
            st_val = "unknown"
            st_attrs = {k: v for k, v in (attrs or {}).items() if v is not None}
        else:
            st_val = (
                "on"
                if state is True
                else "off"
                if state is False
                else str(state)
            )
            st_attrs = {k: v for k, v in (attrs or {}).items() if v is not None}
        out.append(
            (
                up,
                {"unique_id": wire_id, "state": st_val, "attributes": st_attrs},
                BoundEntity(wire_id, domain, did, comp, resolved_kind, meta or {}),
            )
        )

    # --- Switches ---
    for cap, attr, label, on_key, cmd, off_key, ecat in COMMAND_SWITCHES:
        if cap in main:
            is_on = val_of(status, MAIN, cap, attr) == on_key
            add(
                "switch",
                f"{did}_{MAIN}_{cap}_{attr}_{attr}",
                is_on,
                name=label,
                entity_category=ecat,
                kind="cmd_switch",
                meta={"cap": cap, "cmd": cmd, "on_key": on_key, "off_key": off_key},
            )
    for cap, attr, label, on_key, on_cmd, off_cmd, ecat, comp_names in CAPABILITY_SWITCHES:
        for comp in status:
            if cap not in status[comp]:
                continue
            if comp_names is None and comp != MAIN:
                continue
            if comp_names is not None and comp not in comp_names:
                continue
            sw_name = comp_names[comp] if comp_names else label
            is_on = val_of(status, comp, cap, attr) == on_key
            add(
                "switch",
                f"{did}_{comp}_{cap}_{attr}_{attr}",
                is_on,
                comp=comp,
                name=sw_name,
                entity_category=ecat,
                kind="cap_switch",
                meta={"cap": cap, "on_cmd": on_cmd, "off_cmd": off_cmd},
            )
    if "samsungce.dishwasherWashingOptions" in main:
        supported_dw = (
            val_of(status, MAIN, "samsungce.dishwasherWashingOptions", "supportedList")
            or []
        )
        dw_switch_map = {a: (lbl, cmd) for a, lbl, cmd in DISHWASHER_OPTION_SWITCHES}
        for attr in supported_dw:
            if attr in dw_switch_map:
                lbl, cmd = dw_switch_map[attr]
                raw_opt = val_of(
                    status, MAIN, "samsungce.dishwasherWashingOptions", attr
                )
                cur_on = raw_opt.get("value") is True if isinstance(raw_opt, dict) else False
                add(
                    "switch",
                    f"{did}_{MAIN}_samsungce.dishwasherWashingOptions_{attr}_{attr}",
                    cur_on,
                    name=lbl,
                    entity_category="config",
                    kind="dw_switch",
                    meta={"attr": attr, "cmd": cmd},
                )
    if (
        "switch" in main
        and not any(c in main for c in SWITCH_EXCLUDE_CAPS)
        and not all(c in main for c in AC_SWITCH_CAPS)
        and not all(c in main for c in MEDIA_PLAYER_CAPS)
        and cat not in INVALID_SWITCH_CATEGORIES
        and "samsungce.ehsFsvSettings" not in main
    ):
        is_on = val_of(status, MAIN, "switch", "switch") == "on"
        add(
            "switch",
            f"{did}_{MAIN}_switch_switch_switch",
            is_on,
            name=None,
            kind="cap_switch",
            meta={"cap": "switch", "on_cmd": "on", "off_cmd": "off"},
        )

    # --- Lights & Lamps ---
    for comp, caps in status.items():
        if (
            "switch" in caps
            and any(c in caps for c in LIGHT_CAPS)
            and "samsungce.lamp" not in caps
        ):
            modes: list[str] = []
            cm: str | None = None
            if "colorTemperature" in caps:
                modes.append("color_temp")
                cm = "color_temp"
            if "colorControl" in caps:
                modes.append("hs")
                cm = "hs"
            if not modes and "switchLevel" in caps:
                modes.append("brightness")
                cm = "brightness"
            if not modes:
                modes.append("onoff")
                cm = "onoff"
            if light_modes and (saved_cm := light_modes.get((did, comp))) in modes:
                cm = saved_cm
            feats = 32 if "switchLevel" in caps else 0
            sw_val = val_of(status, comp, "switch", "switch")
            is_on = None if sw_val is None else (sw_val == "on")
            lattrs: dict[str, Any] = {"color_mode": cm}
            if "switchLevel" in caps:
                lvl = val_of(status, comp, "switchLevel", "level")
                if lvl is not None:
                    lattrs["brightness"] = int(convert_scale(lvl, 100, 255, 0))
            if "color_temp" in modes:
                ct = val_of(status, comp, "colorTemperature", "colorTemperature")
                if ct is not None:
                    lattrs["color_temp_kelvin"] = ct
            if "hs" in modes:
                hue = val_of(status, comp, "colorControl", "hue")
                sat = val_of(status, comp, "colorControl", "saturation")
                if hue is not None and sat is not None:
                    lattrs["hs_color"] = [convert_scale(hue, 100, 360), sat]
            add(
                "light",
                f"{did}_{comp}",
                is_on,
                comp=comp,
                name=None if comp == MAIN else comp.capitalize(),
                supported_features=feats,
                supported_color_modes=sorted(modes),
                min_color_temp_kelvin=2000 if "color_temp" in modes else None,
                max_color_temp_kelvin=9000 if "color_temp" in modes else None,
                attrs=lattrs,
                kind="light",
                meta={"modes": modes, "has_level": "switchLevel" in caps},
            )
    for comp in ("lamp", "hood", "cavity-02", MAIN):
        if comp not in status or "samsungce.lamp" not in status[comp]:
            continue
        if comp == "hood" and val_of(
            status, comp, "samsungce.connectionState", "connectionState"
        ) == "disconnected":
            continue
        if comp == MAIN and cat not in {"Microwave", "Oven", "Range"}:
            continue
        levels = (
            val_of(status, comp, "samsungce.lamp", "supportedBrightnessLevel") or []
        )
        use_switch = "off" not in levels and "switch" in status[comp]
        modes = ["brightness"] if ("off" not in levels or len(levels) > 2) else ["onoff"]
        lvl = val_of(status, comp, "samsungce.lamp", "brightnessLevel")
        bright: int | None = None
        if lvl is not None:
            if "off" in levels and lvl == "off":
                bright = 0
            else:
                active_levels = [x for x in levels if x != "off"]
                bright = int(
                    convert_scale(ordered_list_to_pct(active_levels, lvl), 100, 255)
                )
        if use_switch:
            sw = val_of(status, comp, "switch", "switch")
            is_on = None if sw is None else (sw == "on")
        else:
            is_on = None if bright is None else (bright > 0)
        add(
            "light",
            f"{did}_{comp}",
            is_on,
            comp=comp,
            name="Light",
            supported_color_modes=modes,
            attrs={"color_mode": modes[0], "brightness": bright},
            kind="lamp",
            meta={"levels": levels, "use_switch": use_switch},
        )

    # --- Climate: Air Conditioner, Thermostat, HeatPumpZone ---
    if all(c in main for c in AC_CAPS):
        ac_modes = val_of(status, MAIN, "airConditionerMode", "supportedAcModes") or []
        hvac_modes = ["off"]
        for m in ac_modes:
            if (hm := AC_MODE_TO_HVAC.get(m)) and hm not in hvac_modes:
                hvac_modes.append(hm)
        fan_modes = (
            val_of(status, MAIN, "airConditionerFanMode", "supportedAcFanModes") or []
        )
        swing_modes = None
        if "fanOscillationMode" in main:
            raw_sw = (
                val_of(
                    status,
                    MAIN,
                    "fanOscillationMode",
                    "supportedFanOscillationModes",
                )
                or []
            )
            swing_modes = [ST_TO_SWING.get(m, "off") for m in raw_sw]
        preset_modes = None
        if "custom.airConditionerOptionalMode" in main:
            raw_pr = (
                val_of(
                    status,
                    MAIN,
                    "custom.airConditionerOptionalMode",
                    "supportedAcOptionalMode",
                )
                or []
            )
            preset_modes = [PRESET_TO_HA[m] for m in raw_pr if m in PRESET_TO_HA]
        feats = 1 | 8 | 128 | 256
        if swing_modes is not None:
            feats |= 32
        if preset_modes:
            feats |= 16
        sw_off = val_of(status, MAIN, "switch", "switch") == "off"
        cur_mode = (
            "off"
            if sw_off
            else AC_MODE_TO_HVAC.get(
                val_of(status, MAIN, "airConditionerMode", "airConditionerMode")
            )
        )
        ac_nu = dev_climate_unit(status, MAIN)
        cattrs: dict[str, Any] = {
            "current_temperature": display_climate_temp(
                val_of(status, MAIN, "temperatureMeasurement", "temperature"),
                ac_nu,
                home_tu,
            ),
            "temperature": display_climate_temp(
                val_of(status, MAIN, "thermostatCoolingSetpoint", "coolingSetpoint"),
                ac_nu,
                home_tu,
            ),
            "fan_mode": val_of(status, MAIN, "airConditionerFanMode", "fanMode"),
        }
        if swing_modes is not None:
            cattrs["swing_mode"] = ST_TO_SWING.get(
                val_of(status, MAIN, "fanOscillationMode", "fanOscillationMode"), "off"
            )
        if preset_modes:
            cattrs["preset_mode"] = PRESET_TO_HA.get(
                val_of(
                    status,
                    MAIN,
                    "custom.airConditionerOptionalMode",
                    "acOptionalMode",
                )
            )
        if "demandResponseLoadControl" in main:
            drlc = (
                val_of(
                    status,
                    MAIN,
                    "demandResponseLoadControl",
                    "drlcStatus",
                )
                or {}
            )
            if isinstance(drlc, dict):
                for k in ("duration", "start", "override", "drlcLevel"):
                    if k in drlc:
                        ak = "drlc_status_level" if k == "drlcLevel" else f"drlc_status_{k}"
                        cattrs[ak] = drlc[k]
        add(
            "climate",
            f"{did}_{MAIN}",
            cur_mode,
            name=None,
            supported_features=feats,
            hvac_modes=hvac_modes,
            fan_modes=fan_modes,
            swing_modes=swing_modes,
            preset_modes=preset_modes,
            attrs=cattrs,
            kind="ac",
            meta={"supported_ac_modes": ac_modes},
        )
    if all(c in main for c in THERMOSTAT_CAPS):
        raw_tmodes = (
            val_of(status, MAIN, "thermostatMode", "supportedThermostatModes") or []
        )
        hvac_modes = []
        for m in raw_tmodes:
            if (hm := MODE_TO_HVAC.get(m)) and hm not in hvac_modes:
                hvac_modes.append(hm)
        has_fan = "thermostatFanMode" in main
        feats = 1 | 2 | 128 | 256 | (8 if has_fan else 0)
        hmode = MODE_TO_HVAC.get(val_of(status, MAIN, "thermostatMode", "thermostatMode"))
        th_nu = dev_climate_unit(status, MAIN)
        tattrs: dict[str, Any] = {
            "current_temperature": display_climate_temp(
                val_of(status, MAIN, "temperatureMeasurement", "temperature"),
                th_nu,
                home_tu,
            ),
            "current_humidity": val_of(
                status, MAIN, "relativeHumidityMeasurement", "humidity"
            ),
        }
        if hmode == "cool":
            tattrs["temperature"] = display_climate_temp(
                val_of(status, MAIN, "thermostatCoolingSetpoint", "coolingSetpoint"),
                th_nu,
                home_tu,
            )
        elif hmode == "heat":
            tattrs["temperature"] = display_climate_temp(
                val_of(status, MAIN, "thermostatHeatingSetpoint", "heatingSetpoint"),
                th_nu,
                home_tu,
            )
        elif hmode == "heat_cool":
            tattrs["target_temp_low"] = display_climate_temp(
                val_of(status, MAIN, "thermostatHeatingSetpoint", "heatingSetpoint"),
                th_nu,
                home_tu,
            )
            tattrs["target_temp_high"] = display_climate_temp(
                val_of(status, MAIN, "thermostatCoolingSetpoint", "coolingSetpoint"),
                th_nu,
                home_tu,
            )
        if "thermostatOperatingState" in main:
            tattrs["hvac_action"] = OP_STATE_TO_ACTION.get(
                val_of(
                    status,
                    MAIN,
                    "thermostatOperatingState",
                    "thermostatOperatingState",
                )
            )
        fan_modes = (
            val_of(status, MAIN, "thermostatFanMode", "supportedThermostatFanModes")
            if has_fan
            else None
        )
        if has_fan:
            tattrs["fan_mode"] = val_of(
                status, MAIN, "thermostatFanMode", "thermostatFanMode"
            )
        add(
            "climate",
            f"{did}_{MAIN}",
            hmode,
            name=None,
            supported_features=feats,
            hvac_modes=hvac_modes,
            fan_modes=fan_modes,
            attrs=tattrs,
            kind="thermostat",
        )
    for comp in ("INDOOR", "INDOOR1", "INDOOR2"):
        if comp in status and all(c in status[comp] for c in HEAT_PUMP_CAPS):
            sub_id = f"{did}_{comp}"
            subdevices.append(
                {
                    "identifier": sub_id,
                    "name": f"{getattr(dev, 'label', did)} {comp}",
                }
            )
            ac_modes = (
                val_of(status, comp, "airConditionerMode", "supportedAcModes") or []
            )
            hvac_modes = ["off"] + [
                HEAT_PUMP_MODE_TO_HVAC[m]
                for m in ac_modes
                if m in HEAT_PUMP_MODE_TO_HVAC
            ]
            raw_mode = val_of(status, comp, "airConditionerMode", "airConditionerMode")
            feats = 128 | 256 | (0 if raw_mode == "auto" else 1)
            sw_off = val_of(status, comp, "switch", "switch") == "off"
            hmode = "off" if sw_off else HEAT_PUMP_MODE_TO_HVAC.get(raw_mode)
            min_sp = val_of(
                status, comp, "custom.thermostatSetpointControl", "minimumSetpoint"
            )
            max_sp = val_of(
                status, comp, "custom.thermostatSetpointControl", "maximumSetpoint"
            )
            hp_nu = dev_climate_unit(status, comp)
            conv_min = (
                None
                if min_sp in (None, -1000)
                else (
                    min_sp
                    if hp_nu == home_tu
                    else round(convert_temp(float(min_sp), hp_nu, home_tu), 3)
                )
            )
            conv_max = (
                None
                if max_sp in (None, -1000)
                else (
                    max_sp
                    if hp_nu == home_tu
                    else round(convert_temp(float(max_sp), hp_nu, home_tu), 3)
                )
            )
            add(
                "climate",
                f"{did}_{comp}",
                hmode,
                device_ident=sub_id,
                comp=comp,
                name=None,
                supported_features=feats,
                hvac_modes=hvac_modes,
                min_temp=conv_min,
                max_temp=conv_max,
                attrs={
                    "current_temperature": display_climate_temp(
                        val_of(status, comp, "temperatureMeasurement", "temperature"),
                        hp_nu,
                        home_tu,
                    ),
                    "temperature": display_climate_temp(
                        val_of(
                            status, comp, "thermostatCoolingSetpoint", "coolingSetpoint"
                        ),
                        hp_nu,
                        home_tu,
                    ),
                },
                kind="heat_pump",
            )

    # --- Select ---
    for (
        cap,
        label,
        req_rc,
        opt_attr,
        st_attr,
        cmd,
        omap,
        def_opts,
        extra_comps,
        ign_caps,
        is_int,
        ecat,
    ) in SELECT_SPECS:
        for comp in status:
            if cap not in status[comp]:
                continue
            if comp != MAIN and (not extra_comps or comp not in extra_comps):
                continue
            if ign_caps and not any(ic not in status[comp] for ic in ign_caps):
                continue
            raw_opts = val_of(status, comp, cap, opt_attr) or def_opts or []
            opts = [omap.get(o, o) for o in raw_opts] if omap else list(raw_opts)
            if is_int:
                opts = [str(o) for o in opts]
            cur = val_of(status, comp, cap, st_attr)
            if omap:
                cur = omap.get(cur)
            if is_int and cur is not None:
                cur = str(cur)
            add(
                "select",
                f"{did}_{comp}_{cap}_{st_attr}_{st_attr}",
                cur,
                comp=comp,
                name=label,
                options=opts,
                entity_category=ecat,
                kind="select",
                meta={
                    "cap": cap,
                    "cmd": cmd,
                    "req_rc": req_rc,
                    "omap": omap,
                    "is_int": is_int,
                },
            )
    if "samsungce.dishwasherWashingOptions" in main:
        supported_dw = (
            val_of(status, MAIN, "samsungce.dishwasherWashingOptions", "supportedList")
            or []
        )
        dw_sel_map = dict(DISHWASHER_OPTION_SELECTS)
        selected_course = val_of(
            status, MAIN, "samsungce.dishwasherWashingCourse", "washingCourse"
        )
        courses = (
            val_of(
                status,
                MAIN,
                "samsungce.dishwasherWashingCourseDetails",
                "predefinedCourses",
            )
            or []
        )
        for attr in supported_dw:
            if attr in dw_sel_map:
                raw_opt = (
                    val_of(status, MAIN, "samsungce.dishwasherWashingOptions", attr)
                    or {}
                )
                dev_opts = raw_opt.get("settable") or []
                course_opts = set(
                    next(
                        (
                            c.get("options", {}).get(attr, {}).get("settable", [])
                            for c in courses
                            if c.get("courseName") == selected_course
                        ),
                        [],
                    )
                )
                opts = [o for o in dev_opts if o in course_opts]
                add(
                    "select",
                    f"{did}_{MAIN}_samsungce.dishwasherWashingOptions_{attr}_{attr}",
                    raw_opt.get("value"),
                    name=dw_sel_map[attr],
                    options=opts,
                    entity_category="config",
                    kind="dw_select",
                    meta={"attr": attr},
                )

    # --- Number ---
    if "custom.washerRinseCycles" in main:
        vals = [
            int(v)
            for v in (
                val_of(
                    status,
                    MAIN,
                    "custom.washerRinseCycles",
                    "supportedWasherRinseCycles",
                )
                or [1, 5]
            )
        ]
        cur = val_of(status, MAIN, "custom.washerRinseCycles", "washerRinseCycles")
        add(
            "number",
            f"{did}_{MAIN}_custom.washerRinseCycles_washerRinseCycles_washerRinseCycles",
            int(cur) if cur is not None else None,
            name="Rinse cycles",
            min_value=float(min(vals)),
            max_value=float(max(vals)),
            step=1.0,
            mode="box",
            entity_category="config",
            kind="rinse_number",
        )
    if (
        "hood" in status
        and "samsungce.hoodFanSpeed" in status["hood"]
        and "samsungce.connectionState" not in status["hood"]
    ):
        mn = val_of(status, "hood", "samsungce.hoodFanSpeed", "settableMinFanSpeed") or 0
        mx = val_of(status, "hood", "samsungce.hoodFanSpeed", "settableMaxFanSpeed") or 5
        cur = val_of(status, "hood", "samsungce.hoodFanSpeed", "hoodFanSpeed")
        add(
            "number",
            f"{did}_hood_samsungce.hoodFanSpeed_hoodFanSpeed_hoodFanSpeed",
            int(cur) if cur is not None else None,
            comp="hood",
            name="Hood fan speed",
            min_value=float(mn),
            max_value=float(mx),
            step=1.0,
            mode="slider",
            entity_category="config",
            kind="hood_number",
        )
    for comp, label in (
        ("cooler", "Fridge temperature"),
        ("freezer", "Freezer temperature"),
        ("onedoor", "Target temperature"),
    ):
        if (
            comp in status
            and "thermostatCoolingSetpoint" in status[comp]
            and (
                rng := val_of(
                    status, comp, "thermostatCoolingSetpoint", "coolingSetpointRange"
                )
            )
            is not None
        ):
            cur = val_of(status, comp, "thermostatCoolingSetpoint", "coolingSetpoint")
            add(
                "number",
                f"{did}_{comp}_thermostatCoolingSetpoint_coolingSetpoint_coolingSetpoint",
                int(cur) if cur is not None else None,
                comp=comp,
                name=label,
                device_class="temperature",
                unit_of_measurement=unit_of(
                    status, comp, "thermostatCoolingSetpoint", "coolingSetpoint"
                ),
                min_value=float(rng["minimum"]),
                max_value=float(rng["maximum"]),
                step=float(rng["step"]),
                entity_category="config",
                kind="fridge_number",
            )

    # --- Button ---
    for cap, label, cmd, cid, comps, arg, ecat, req_rc, req_dw in BUTTON_SPECS:
        for comp in comps:
            if comp in status and cap in status[comp]:
                uid = f"{did}_{comp}_{cap}_{cmd}" + (f"_{cid}" if cid else "")
                add(
                    "button",
                    uid,
                    "unknown",
                    comp=comp,
                    name=label,
                    entity_category=ecat,
                    kind="button",
                    meta={
                        "cap": cap,
                        "cmd": cmd,
                        "arg": arg,
                        "req_rc": req_rc,
                        "req_dw": req_dw,
                    },
                )
    if "samsungce.dishwasherOperation" in main:
        for label, cmd, cid, arg, req_rc, req_dw in DISHWASHER_BUTTON_SPECS:
            uid = f"{did}_{MAIN}_samsungce.dishwasherOperation_{cmd}" + (
                f"_{cid}" if cid else ""
            )
            add(
                "button",
                uid,
                "unknown",
                name=label,
                kind="button",
                meta={
                    "cap": "samsungce.dishwasherOperation",
                    "cmd": cmd,
                    "arg": arg,
                    "req_rc": req_rc,
                    "req_dw": req_dw,
                },
            )
    if cat == "Dishwasher" and "custom.supportedOptions" in main:
        add(
            "button",
            f"{did}_{MAIN}_custom.supportedOptions_setCourse_89",
            "unknown",
            name="Cancel and drain",
            kind="button",
            meta={
                "cap": "custom.supportedOptions",
                "cmd": "setCourse",
                "arg": "89",
                "req_rc": True,
                "req_dw": None,
            },
        )

    # --- Fan ---
    if (
        "switch" in main
        and any(c in main for c in ("fanSpeed", "airConditionerFanMode"))
        and "thermostatCoolingSetpoint" not in main
    ):
        feats = 16 | 32 | (1 if "fanSpeed" in main else 0) | (
            8 if "airConditionerFanMode" in main else 0
        )
        pmodes = (
            val_of(status, MAIN, "airConditionerFanMode", "supportedAcFanModes")
            if "airConditionerFanMode" in main
            else None
        )
        pct = (
            ranged_to_pct((1, 3), val_of(status, MAIN, "fanSpeed", "fanSpeed"))
            if "fanSpeed" in main
            else None
        )
        fattrs: dict[str, Any] = {}
        if pct is not None:
            fattrs["percentage"] = pct
        if "airConditionerFanMode" in main:
            fattrs["preset_mode"] = val_of(status, MAIN, "airConditionerFanMode", "fanMode")
        add(
            "fan",
            f"{did}_{MAIN}",
            val_of(status, MAIN, "switch", "switch") == "on",
            name=None,
            supported_features=feats,
            speed_count=3,
            preset_modes=pmodes,
            attrs=fattrs,
            kind="fan",
            meta={"has_speed": "fanSpeed" in main},
        )
    if (
        "switch" in main
        and "samsungce.hoodFanSpeed" in main
        and val_of(status, MAIN, "samsungce.hoodFanSpeed", "settableMinFanSpeed") == 14
    ):
        hood_speeds = [
            s
            for s in (
                val_of(
                    status, MAIN, "samsungce.hoodFanSpeed", "supportedHoodFanSpeed"
                )
                or []
            )
            if s != 14
        ]
        cur_hs = val_of(status, MAIN, "samsungce.hoodFanSpeed", "hoodFanSpeed")
        hattrs: dict[str, Any] = {
            "preset_mode": "smart" if cur_hs == 14 else None,
            "percentage": None
            if cur_hs in (None, 14) or not hood_speeds
            else ordered_list_to_pct(hood_speeds, cur_hs),
        }
        add(
            "fan",
            f"{did}_{MAIN}",
            val_of(status, MAIN, "switch", "switch") == "on",
            name=None,
            supported_features=1 | 8 | 16 | 32,
            speed_count=max(1, len(hood_speeds)),
            preset_modes=["smart"],
            attrs=hattrs,
            kind="hood_fan",
            meta={"speeds": hood_speeds},
        )

    # --- Cover ---
    for cap in ("windowShade", "doorControl"):
        if cap in main:
            attr = "windowShade" if cap == "windowShade" else "door"
            cstate = COVER_STATES.get(val_of(status, MAIN, cap, attr))
            has_pos = "windowShadeLevel" in main or "switchLevel" in main
            feats = 1 | 2 | (4 if has_pos else 0)
            pos = (
                val_of(status, MAIN, "switchLevel", "level")
                if "switchLevel" in main
                else val_of(status, MAIN, "windowShadeLevel", "shadeLevel")
                if "windowShadeLevel" in main
                else None
            )
            cattrs_cov: dict[str, Any] = {}
            if pos is not None:
                cattrs_cov["current_position"] = pos
            if "battery" in main:
                cattrs_cov["battery_level"] = val_of(status, MAIN, "battery", "battery")
            lvl_cap = "windowShadeLevel" if "windowShadeLevel" in main else "switchLevel"
            lvl_cmd = "setShadeLevel" if "windowShadeLevel" in main else "setLevel"
            add(
                "cover",
                f"{did}_{MAIN}",
                cstate,
                name=None,
                device_class="door" if cap == "doorControl" else "shade",
                supported_features=feats,
                attrs=cattrs_cov,
                kind="cover",
                meta={"cap": cap, "lvl_cap": lvl_cap, "lvl_cmd": lvl_cmd},
            )

    # --- Lock ---
    if "lock" in main:
        lval = val_of(status, MAIN, "lock", "lock")
        ldata = data_of(status, MAIN, "lock", "lock")
        lattrs_lock: dict[str, Any] = {}
        if lval:
            lattrs_lock["lock_state"] = lval
        if isinstance(ldata, dict):
            for sk, hk in LOCK_ATTR_MAP.items():
                if ldata.get(sk) is not None:
                    lattrs_lock[hk] = ldata[sk]
        add(
            "lock",
            f"{did}_{MAIN}",
            "locked" if lval == "locked" else "unlocked",
            name=None,
            attrs=lattrs_lock,
            kind="lock",
        )

    # --- Vacuum ---
    if "samsungce.robotCleanerOperatingState" in main:
        has_turbo = "robotCleanerTurboMode" in main
        feats = 4 | 16 | 4096 | 8192 | (32 if has_turbo else 0)
        act = VAC_ACTIVITY.get(
            val_of(
                status,
                MAIN,
                "samsungce.robotCleanerOperatingState",
                "operatingState",
            )
        )
        vattrs: dict[str, Any] = {}
        if has_turbo:
            fs = TURBO_TO_FAN_SPEED.get(
                val_of(status, MAIN, "robotCleanerTurboMode", "robotCleanerTurboMode")
            )
            if fs is not None:
                vattrs["fan_speed"] = fs
        add(
            "vacuum",
            f"{did}_{MAIN}",
            act,
            name=None,
            supported_features=feats,
            fan_speed_list=list(TURBO_TO_FAN_SPEED.values()) if has_turbo else None,
            attrs=vattrs,
            kind="vacuum",
        )

    # --- Media Player ---
    if all(c in main for c in MEDIA_PLAYER_CAPS):
        feats = 4 | 8 | 1024
        if "mediaPlayback" in main:
            cmds = (
                val_of(status, MAIN, "mediaPlayback", "supportedPlaybackCommands") or []
            )
            for sc, bit in (
                ("play", 16384),
                ("pause", 1),
                ("stop", 4096),
                ("rewind", 16),
                ("fastForward", 32),
            ):
                if sc in cmds:
                    feats |= bit
        if "switch" in main:
            feats |= 128 | 256
        has_vd_src = "samsungvd.mediaInputSource" in main
        if has_vd_src or "mediaInputSource" in main:
            feats |= 2048
        if "mediaPlaybackShuffle" in main:
            feats |= 32768
        if "mediaPlaybackRepeat" in main:
            feats |= 262144
        raw_sources: list[str] | None = None
        if has_vd_src:
            smap = val_of(
                status, MAIN, "samsungvd.mediaInputSource", "supportedInputSourcesMap"
            )
            raw_sources = [s["id"] for s in smap] if smap else None
        elif "mediaInputSource" in main:
            raw_sources = val_of(
                status, MAIN, "mediaInputSource", "supportedInputSources"
            )
        elif "samsungvd.audioInputSource" in main:
            raw_sources = val_of(
                status, MAIN, "samsungvd.audioInputSource", "supportedInputSources"
            )
        src_map = {
            MEDIA_SOURCE_TO_HA.get(sid, sid): sid for sid in (raw_sources or [])
        }
        src_cap = (
            "samsungvd.mediaInputSource"
            if has_vd_src
            else "mediaInputSource"
            if "mediaInputSource" in main
            else "samsungvd.audioInputSource"
            if "samsungvd.audioInputSource" in main
            else None
        )
        raw_cur_src = val_of(status, MAIN, src_cap, "inputSource") if src_cap else None
        cur_src = (
            MEDIA_SOURCE_TO_HA.get(raw_cur_src, raw_cur_src)
            if raw_cur_src is not None
            else None
        )
        pb = val_of(status, MAIN, "mediaPlayback", "playbackStatus")
        if "switch" in main:
            if val_of(status, MAIN, "switch", "switch") == "on":
                if (
                    "mediaPlayback" in main
                    and cur_src in ("bluetooth", "wifi")
                    and pb in MEDIA_PLAYBACK_STATES
                ):
                    mp_state = MEDIA_PLAYBACK_STATES[pb]
                else:
                    mp_state = "on"
            else:
                mp_state = "off"
        else:
            mp_state = MEDIA_PLAYBACK_STATES.get(pb, "idle")
        vol = val_of(status, MAIN, "audioVolume", "volume")
        mp_attrs: dict[str, Any] = {
            "is_volume_muted": val_of(status, MAIN, "audioMute", "mute") == "muted",
            "volume_level": (vol / 100) if vol is not None else None,
            "source": cur_src,
        }
        if "mediaPlaybackShuffle" in main:
            mp_attrs["shuffle"] = (
                val_of(status, MAIN, "mediaPlaybackShuffle", "playbackShuffle")
                == "enabled"
            )
        if "mediaPlaybackRepeat" in main:
            rep = val_of(status, MAIN, "mediaPlaybackRepeat", "playbackRepeatMode")
            mp_attrs["repeat"] = REPEAT_TO_HA.get(rep)
        if "audioTrackData" in main:
            td = val_of(status, MAIN, "audioTrackData", "audioTrackData")
            if isinstance(td, dict):
                mp_attrs["media_title"] = td.get("title")
                mp_attrs["media_artist"] = td.get("artist")
        add(
            "media_player",
            f"{did}_{MAIN}",
            mp_state,
            name=None,
            device_class=MEDIA_DEVICE_CLASS.get(cat),
            supported_features=feats,
            source_list=list(src_map) if src_map else None,
            attrs=mp_attrs,
            kind="media_player",
            meta={"src_map": src_map, "has_vd_src": has_vd_src},
        )

    # --- Event (Buttons) ---
    for comp, caps in status.items():
        if "button" in caps:
            raw_bvals = val_of(status, comp, "button", "supportedButtonValues")
            etypes = [
                t
                for t in (raw_bvals or DEFAULT_BUTTON_EVENTS)
                if t not in ("unknown", "unavailable")
            ]
            if etypes:
                comp_obj = (getattr(dev, "components", None) or {}).get(comp)
                label = getattr(comp_obj, "label", None) or comp.capitalize()
                add(
                    "event",
                    f"{did}_{comp}_button",
                    "unknown",
                    comp=comp,
                    name=label,
                    device_class="button",
                    event_types=etypes,
                    kind="event",
                    meta={"event_types": etypes},
                )

    # --- Binary Sensors ---
    for (
        cap,
        attr,
        label,
        dclass,
        on_key,
        ecat,
        req_cats,
        comp_names,
        exists_fn,
        sup_states_attr,
    ) in BINARY_SPECS:
        for comp in status:
            if cap not in status[comp]:
                continue
            if comp != MAIN and (not comp_names or comp not in comp_names):
                continue
            if exists_fn is not None and not exists_fn(comp, status):
                continue
            if req_cats is not None and cat not in req_cats:
                continue
            if sup_states_attr is not None:
                sup_opts = val_of(status, comp, cap, sup_states_attr)
                if not (isinstance(sup_opts, list) and len(sup_opts) == 2):
                    continue
            bs_dc = (
                CONTACT_CATEGORY_CLASS.get(cat, dclass)
                if cap == "contactSensor"
                else dclass
            )
            bs_name = (
                None
                if (cap == "contactSensor" and cat in CONTACT_CATEGORY_CLASS)
                else (comp_names.get(comp, label) if comp_names else label)
            )
            add(
                "binary_sensor",
                f"{did}_{comp}_{cap}_{attr}_{attr}",
                val_of(status, comp, cap, attr) == on_key,
                comp=comp,
                name=bs_name,
                device_class=bs_dc,
                entity_category=ecat,
            )

    # --- Sensors ---
    pres_id = getattr(dev, "presentation_id", None) or ""
    for spec in SENSOR_SPECS:
        for comp, caps in status.items():
            if spec.cap not in caps or spec.attr not in caps[spec.cap]:
                continue
            if spec.ignore_caps and any(
                all(ic in main for ic in cap_group) for cap_group in spec.ignore_caps
            ):
                continue
            if spec.exists_fn is not None and not (
                comp == MAIN and spec.exists_fn(main[spec.cap][spec.attr])
            ):
                continue
            if not (
                comp == MAIN
                or (spec.component_fn is not None and spec.component_fn(comp))
            ):
                continue
            if spec.deprecated_fn is not None and spec.deprecated_fn(main):
                continue
            raw_v = val_of(status, comp, spec.cap, spec.attr)
            if spec.options_map is not None:
                val = spec.options_map.get(raw_v)
            elif spec.value_fn is not None:
                val = spec.value_fn(raw_v)
            else:
                val = raw_v
            if spec.presentation_fn is not None:
                val = spec.presentation_fn(pres_id, val)
            unit_cap = "temperatureMeasurement" if spec.use_temp_unit else spec.cap
            unit_attr = "temperature" if spec.use_temp_unit else spec.attr
            resolved_unit = sensor_unit_of(
                status, comp, unit_cap, unit_attr, spec.unit
            )
            if spec.device_class == "temperature" and resolved_unit in ("°C", "°F"):
                if (
                    val is not None
                    and not isinstance(val, bool)
                    and isinstance(val, (int, float))
                    and resolved_unit != home_tsym
                ):
                    val = f"{convert_temp(float(val), resolved_unit, home_tu):.15g}"
                resolved_unit = home_tsym
            elif spec.device_class == "water" and resolved_unit == "gal" and home_tu == "C":
                # HA VolumeConverter uses US gallons (231 cubic inches).
                if isinstance(val, (int, float)):
                    val = f"{val * 3.785411784:.15g}"
                resolved_unit = "L"
            s_label = spec.label
            if spec.label_fn is not None:
                s_label = spec.label_fn(comp)
            elif spec.component_labels and comp != MAIN:
                s_label = spec.component_labels.get(comp, s_label)
            sattrs: dict[str, Any] = {}
            if spec.state_class:
                sattrs["state_class"] = spec.state_class
            if spec.options_attr is not None:
                raw_opts = val_of(status, comp, spec.cap, spec.options_attr)
                if raw_opts is None:
                    sattrs["options"] = []
                elif spec.options_map is not None:
                    sattrs["options"] = [
                        spec.options_map[o] for o in raw_opts if o in spec.options_map
                    ]
                else:
                    sattrs["options"] = [str(o).lower() for o in raw_opts]
            elif spec.options is not None:
                sattrs["options"] = list(spec.options)
            if spec.extra_attrs_fn is not None:
                sattrs.update(spec.extra_attrs_fn(raw_v))
            add(
                "sensor",
                f"{did}_{comp}_{spec.cap}_{spec.attr}_{spec.key}",
                val,
                comp=comp,
                name=s_label,
                device_class=spec.device_class,
                unit_of_measurement=resolved_unit,
                entity_category=spec.entity_category,
                attrs=sattrs,
            )

    return subdevices, out


class TokenStore:
    """Persist rotated OAuth2 refresh tokens and SSE subscription IDs mode 0600."""

    def __init__(self, data_dir: str | None) -> None:
        self.root = Path(data_dir) if data_dir else None

    def _entry_path(self, entry_id: str) -> Path | None:
        if not self.root or not SAFE_ID_RE.match(entry_id):
            return None
        return self.root / "entries" / f"{entry_id}.json"

    def oauth_credentials(self, data: dict[str, Any]) -> tuple[str | None, str | None]:
        cid = data.get("client_id") or os.environ.get("HARS_SMARTTHINGS_CLIENT_ID")
        csec = data.get("client_secret") or os.environ.get("HARS_SMARTTHINGS_CLIENT_SECRET")
        if cid and csec:
            return str(cid), str(csec)
        if self.root and (oauth_file := self.root / "oauth.json").is_file():
            try:
                raw = json.loads(oauth_file.read_text())
                if raw.get("client_id") and raw.get("client_secret"):
                    return str(raw["client_id"]), str(raw["client_secret"])
            except Exception:  # noqa: BLE001
                return None, None
        return None, None

    @staticmethod
    def _seed_hash(seed_refresh: str | None) -> str:
        return hashlib.sha256((seed_refresh or "").encode()).hexdigest()

    def load(
        self, entry_id: str, location_id: str | None, seed_refresh: str | None
    ) -> dict[str, Any]:
        path = self._entry_path(entry_id)
        if not path or not path.is_file():
            return {}
        try:
            saved = json.loads(path.read_text())
        except Exception:  # noqa: BLE001
            return {}
        if location_id and saved.get("location_id") != location_id:
            return {}
        if seed_refresh and saved.get("seed_hash") not in (
            None,
            self._seed_hash(seed_refresh),
        ):
            return {}
        return saved

    def save(
        self,
        entry_id: str,
        location_id: str | None,
        seed_refresh: str | None,
        payload: dict[str, Any],
    ) -> None:
        path = self._entry_path(entry_id)
        if not path:
            return
        path.parent.mkdir(parents=True, exist_ok=True)
        record = {
            **payload,
            "location_id": location_id,
            "seed_hash": self._seed_hash(seed_refresh),
        }
        fd, tmp = tempfile.mkstemp(dir=path.parent, prefix=".st-", suffix=".tmp")
        try:
            os.fchmod(fd, 0o600)
            with os.fdopen(fd, "w", encoding="utf-8") as handle:
                json.dump(record, handle)
            os.replace(tmp, path)
        except Exception:
            if os.path.exists(tmp):
                os.unlink(tmp)
            raise


class AccountRuntime:
    """Manages one SmartThings location config entry."""

    def __init__(self, plugin: Plugin, params: dict[str, Any]) -> None:
        self.plugin = plugin
        self.entry_id = params["entry_id"]
        self.title = params.get("title", "SmartThings")
        self.data = dict(params.get("data") or {})
        self.options = dict(params.get("options") or {})
        self.closed = False
        self.lock = asyncio.Lock()
        self.token_lock = asyncio.Lock()
        self.client: Any = None
        self.access_token: str = ""
        self.refresh_token: str | None = None
        self.expires_at: float | None = None
        self.client_id: str | None = None
        self.client_secret: str | None = None
        self.location_id: str | None = None
        self.seed_refresh: str | None = None
        self.subscription_id: str | None = None
        self.home_temp_unit: str = self.plugin.home_temp_unit(self.options)
        self.rooms: dict[str, str] = {}
        self.devices: dict[str, Any] = {}
        self.status: dict[str, dict[str, dict[str, Any]]] = {}
        self.online: dict[str, bool] = {}
        self.scenes: dict[str, Any] = {}
        self.light_modes: dict[tuple[str, str], str] = {}
        self.bindings: dict[str, BoundEntity] = {}
        self.last_devices: dict[str, dict[str, Any]] = {}
        self.last_upserts: dict[str, dict[str, Any]] = {}
        self.last_states: dict[str, tuple[str, dict[str, Any]]] = {}
        self.call_tasks: set[asyncio.Task[Any]] = set()
        self.bg_task: asyncio.Task[Any] | None = None
        self.task = asyncio.create_task(self.run())

    def emit(self, method: str, **params: Any) -> None:
        if not self.closed:
            self.plugin.emit(method=method, params={"entry_id": self.entry_id, **params})

    def emit_device(self, identifier: str, **meta: Any) -> None:
        payload = {"identifier": identifier, **meta}
        if self.last_devices.get(identifier) == payload:
            return
        self.last_devices[identifier] = payload
        self.emit("device.upsert", **payload)

    def emit_entity(
        self,
        upsert: dict[str, Any],
        state_msg: dict[str, Any],
        binding: BoundEntity,
    ) -> None:
        wid = binding.wire_id
        self.bindings[wid] = binding
        upsert_changed = self.last_upserts.get(wid) != upsert
        if upsert_changed:
            self.last_upserts[wid] = upsert
            self.emit("entity.upsert", **upsert)
        sig = (state_msg["state"], state_msg["attributes"])
        if upsert_changed or self.last_states.get(wid) != sig:
            self.last_states[wid] = sig
            self.emit("state.set", **state_msg)

    def publish_device(self, device_id: str) -> None:
        dev = self.devices.get(device_id)
        st = self.status.get(device_id)
        if not dev or not st or MAIN not in st:
            return
        subs, entities = build_device_entities(
            dev,
            st,
            self.online.get(device_id, True),
            self.light_modes,
            self.home_temp_unit,
        )
        for sub in subs:
            self.emit_device(**sub)
        for up, st_msg, bind in entities:
            self.emit_entity(up, st_msg, bind)

    def _on_device_event(self, event: Any) -> None:
        if self.closed:
            return
        did = event.device_id
        comp = str_key(event.component_id)
        cap = str_key(event.capability)
        attr = str_key(event.attribute)
        st = self.status.get(did)
        if st and comp in st and cap in st[comp] and attr in st[comp][cap]:
            slot = st[comp][cap][attr]
            slot.value = event.value
            if hasattr(slot, "data"):
                slot.data = getattr(event, "data", None)
        if cap in ("colorControl", "colorTemperature"):
            self.light_modes[(did, comp)] = (
                "hs" if cap == "colorControl" else "color_temp"
            )
        if cap == "button" and attr == "button":
            wid = f"event:{did}_{comp}_button"
            bind = self.bindings.get(wid)
            if bind and event.value in bind.meta.get("event_types", ()):
                self.emit(
                    "state.set",
                    unique_id=wid,
                    state=str(event.value),
                    attributes=getattr(event, "data", None) or {},
                )
                return
        self.publish_device(did)

    def _on_health_event(self, event: Any) -> None:
        if self.closed:
            return
        did = event.device_id
        status_val = str_key(getattr(event, "status", ""))
        self.online[did] = status_val.lower() != "offline"
        self.publish_device(did)

    def _on_deleted_device(self, device_id: str) -> None:
        if self.closed:
            return
        self.online[device_id] = False
        self.publish_device(device_id)

    def _persist_tokens(self) -> None:
        self.plugin.store.save(
            self.entry_id,
            self.location_id,
            self.seed_refresh,
            {
                "access_token": self.access_token,
                "refresh_token": self.refresh_token,
                "expires_at": self.expires_at,
                "subscription_id": self.subscription_id,
            },
        )

    def _has_refresh_creds(self) -> bool:
        return bool(self.refresh_token and self.client_id and self.client_secret)

    async def _do_refresh_locked(self) -> str:
        # A single-use token may already be consumed when unload cancels
        # the caller. Keep the lock until the bounded exchange is persisted.
        rotation = asyncio.create_task(self._rotate_token())
        try:
            return await asyncio.shield(rotation)
        except asyncio.CancelledError:
            # Unload and the RPC deadline can both cancel the same caller.
            while not rotation.done():
                try:
                    await asyncio.shield(rotation)
                except asyncio.CancelledError:
                    continue
            rotation.result()
            raise

    async def _rotate_token(self) -> str:
        if not (self.refresh_token and self.client_id and self.client_secret):
            raise SmartThingsAuthError("Missing OAuth2 refresh credentials")
        refreshed = await self.plugin.backend.refresh_oauth_token(
            self.client_id, self.client_secret, self.refresh_token
        )
        self.access_token = refreshed["access_token"]
        self.refresh_token = refreshed.get("refresh_token") or self.refresh_token
        expires_in = float(refreshed.get("expires_in", 86400))
        self.expires_at = self.plugin.now() + expires_in
        self._persist_tokens()
        if self.client is not None:
            self.client.authenticate(self.access_token)
        return self.access_token

    async def ensure_token(self) -> str:
        async with self.token_lock:
            if not self.closed and self._has_refresh_creds() and (
                self.expires_at is None
                or self.plugin.now() >= float(self.expires_at) - 60
            ):
                return await self._do_refresh_locked()
            return self.access_token

    async def _refresh_after_auth_failure(self, failed_token: str) -> str:
        async with self.token_lock:
            if self.closed:
                raise asyncio.CancelledError("SmartThings entry unloaded")
            if self.access_token and self.access_token != failed_token:
                return self.access_token
            return await self._do_refresh_locked()

    async def _api_call(self, fn: Callable[..., Any], *args: Any, **kwargs: Any) -> Any:
        if self.closed:
            raise asyncio.CancelledError("SmartThings entry unloaded")
        used_token = await self.ensure_token()
        if self.closed:
            raise asyncio.CancelledError("SmartThings entry unloaded")
        try:
            return await fn(*args, **kwargs)
        except Exception as exc:
            if (
                exc.__class__.__name__ == "SmartThingsAuthenticationFailedError"
                and self._has_refresh_creds()
            ):
                await self._refresh_after_auth_failure(used_token)
                if self.closed:
                    raise asyncio.CancelledError("SmartThings entry unloaded")
                return await fn(*args, **kwargs)
            raise

    async def run(self) -> None:
        token_obj = self.data.get("token")
        raw_access = (
            token_obj.get("access_token")
            if isinstance(token_obj, dict)
            else self.data.get("access_token")
        )
        seed_refresh = (
            token_obj.get("refresh_token")
            if isinstance(token_obj, dict)
            else self.data.get("refresh_token")
        )
        location_id = self.data.get("location_id")
        client_id, client_secret = self.plugin.store.oauth_credentials(self.data)
        if not location_id or (
            not raw_access and not (seed_refresh and client_id and client_secret)
        ):
            self.emit(
                "entry.status",
                state="setup_error",
                reason="SmartThings entry is missing a token or location_id.",
            )
            return
        self.location_id = location_id
        self.seed_refresh = seed_refresh
        self.client_id = client_id
        self.client_secret = client_secret
        saved = self.plugin.store.load(self.entry_id, location_id, seed_refresh)
        self.access_token = saved.get("access_token") or raw_access or ""
        self.refresh_token = saved.get("refresh_token") or seed_refresh
        self.expires_at = saved.get("expires_at")
        if self.expires_at is None and isinstance(token_obj, dict):
            self.expires_at = token_obj.get("expires_at")
        installed_app_id = (
            (token_obj.get("installed_app_id") if isinstance(token_obj, dict) else None)
            or self.data.get("installed_app_id")
        )
        old_sub = saved.get("subscription_id") or self.data.get("subscription_id")
        max_conn_triggered = False

        try:
            await self.ensure_token()
            client = self.plugin.backend.create_client()
            self.client = client
            client.authenticate(self.access_token)
            client.refresh_token_function = self.ensure_token

            def on_sub_id(sub_id: str | None) -> None:
                self.subscription_id = sub_id
                self._persist_tokens()

            def on_max_connections() -> None:
                nonlocal max_conn_triggered
                if self.closed or max_conn_triggered:
                    return
                max_conn_triggered = True
                self._mark_all_unavailable()
                self.emit(
                    "entry.status",
                    state="setup_retry",
                    reason="SmartThings subscription limit reached; scheduling retry.",
                )
                if self.bg_task is not None and not self.bg_task.done():
                    self.bg_task.cancel()

            client.new_subscription_id_callback = on_sub_id
            client.max_connections_reached_callback = on_max_connections

            initial_sub = None
            if installed_app_id:
                if old_sub:
                    await self._api_call(client.delete_subscription, old_sub)
                    self.subscription_id = None
                    self._persist_tokens()
                initial_sub = await self._api_call(
                    client.create_subscription, location_id, installed_app_id
                )
                on_sub_id(initial_sub.subscription_id)

            rooms = await self._api_call(client.get_rooms, location_id=location_id)
            self.rooms = {r.room_id: r.name for r in rooms}
            raw_devices = await self._api_call(
                client.get_devices, location_ids=[location_id]
            )
            devices = [
                d
                for d in raw_devices
                if getattr(d, "location_id", location_id) == location_id
            ]
            for d in sorted(
                devices, key=lambda x: getattr(x, "parent_device_id", None) or ""
            ):
                self.devices[d.device_id] = d
                if main_category(d) == "BluetoothTracker":
                    self.status[d.device_id] = {}
                    self.online[d.device_id] = True
                    self.emit_device(
                        d.device_id, **device_metadata(d, {}, self.rooms)
                    )
                    continue
                st = process_status(
                    await self._api_call(client.get_device_status, d.device_id)
                )
                health = await self._api_call(client.get_device_health, d.device_id)
                hstate = str_key(getattr(health, "state", "ONLINE"))
                self.status[d.device_id] = st
                self.online[d.device_id] = hstate.upper() == "ONLINE"
                self.emit_device(d.device_id, **device_metadata(d, st, self.rooms))
                self.publish_device(d.device_id)

            for sc in await self._api_call(
                client.get_scenes, location_id=location_id
            ):
                self.scenes[sc.scene_id] = sc
                wid = f"scene:{sc.scene_id}"
                self.emit_entity(
                    {"unique_id": wid, "domain": "scene", "name": sc.name},
                    {
                        "unique_id": wid,
                        "state": "unknown",
                        "attributes": {
                            k: v
                            for k, v in {
                                "icon": getattr(sc, "icon", None),
                                "color": getattr(sc, "color", None),
                                "location_id": getattr(sc, "location_id", location_id),
                            }.items()
                            if v is not None
                        },
                    },
                    BoundEntity(wid, "scene", None, MAIN, "scene", {"scene_id": sc.scene_id}),
                )

            self.emit("entry.status", state="loaded")
            if installed_app_id and initial_sub is not None:
                self.plugin.backend.attach_listeners(
                    client,
                    list(self.devices),
                    self.status,
                    self._on_device_event,
                    self._on_health_event,
                    self._on_deleted_device,
                )
                self.bg_task = asyncio.create_task(
                    client.subscribe(location_id, installed_app_id, initial_sub)
                )
                try:
                    await self.bg_task
                except asyncio.CancelledError:
                    if max_conn_triggered and not self.closed:
                        return
                    raise
                if not self.closed and not max_conn_triggered:
                    self._mark_all_unavailable()
                    self.emit(
                        "entry.status",
                        state="setup_retry",
                        reason="SmartThings event stream ended; scheduling retry.",
                    )
            else:
                interval = max(15.0, float(self.options.get("poll_interval", 60.0)))
                self.bg_task = asyncio.create_task(self._poll_loop(interval))
                await self.bg_task
        except asyncio.CancelledError:
            raise
        except SmartThingsAuthError:
            self._mark_all_unavailable()
            self.emit(
                "entry.status",
                state="setup_error",
                reason="SmartThings authentication failed; update credentials.",
            )
        except Exception as exc:  # noqa: BLE001
            if exc.__class__.__name__ in (
                "SmartThingsAuthenticationFailedError",
                "SmartThingsForbiddenError",
            ):
                self._mark_all_unavailable()
                self.emit(
                    "entry.status",
                    state="setup_error",
                    reason="SmartThings authentication failed; update credentials.",
                )
                return
            self._mark_all_unavailable()
            self.emit(
                "entry.status",
                state="setup_retry",
                reason="Temporary SmartThings connection failure.",
            )

    def _mark_all_unavailable(self) -> None:
        for wid in list(self.bindings):
            sig = ("unavailable", {})
            if self.last_states.get(wid) != sig:
                self.last_states[wid] = sig
                self.emit("state.set", unique_id=wid, state="unavailable", attributes={})

    async def _poll_loop(self, interval: float) -> None:
        while not self.closed:
            await asyncio.sleep(interval)
            async with self.lock:
                for did in list(self.devices):
                    if main_category(self.devices[did]) == "BluetoothTracker":
                        continue
                    st = process_status(
                        await self._api_call(self.client.get_device_status, did)
                    )
                    health = await self._api_call(self.client.get_device_health, did)
                    hstate = str_key(getattr(health, "state", "ONLINE"))
                    self.status[did] = st
                    self.online[did] = hstate.upper() == "ONLINE"
                    self.publish_device(did)

    async def _exec(
        self,
        did: str,
        cap: str,
        cmd: str,
        comp: str = MAIN,
        arg: Any = None,
    ) -> None:
        kwargs = {"argument": arg} if arg is not None else {}
        await self._api_call(
            self.client.execute_device_command, did, cap, cmd, comp, **kwargs
        )

    async def _set_ac_hvac_mode_locked(
        self,
        did: str,
        comp: str,
        kind: str,
        meta: dict[str, Any],
        st: dict[str, Any],
        hm: str,
    ) -> None:
        if hm == "off":
            await self._exec(did, "switch", "off", comp)
            return
        if val_of(st, comp, "switch", "switch") == "off":
            await self._exec(did, "switch", "on", comp)
        mode = (
            HVAC_TO_HEAT_PUMP_MODE[hm] if kind == "heat_pump" else HVAC_TO_AC_MODE[hm]
        )
        if kind == "ac" and hm == "fan_only":
            for fm in ("wind", "fan"):
                if fm in meta["supported_ac_modes"]:
                    mode = fm
                    break
        await self._exec(
            did, "airConditionerMode", "setAirConditionerMode", comp, mode
        )

    @staticmethod
    def _thermostat_hvac_modes(st: dict[str, Any], comp: str) -> list[str]:
        raw_tmodes = (
            val_of(st, comp, "thermostatMode", "supportedThermostatModes") or []
        )
        hvac_modes: list[str] = []
        for m in raw_tmodes:
            if (hm := MODE_TO_HVAC.get(m)) and hm not in hvac_modes:
                hvac_modes.append(hm)
        return hvac_modes

    @staticmethod
    def _thermostat_turn_on_mode(hvac_modes: list[str]) -> str:
        if len(hvac_modes) == 2 and "off" in hvac_modes:
            for mode in hvac_modes:
                if mode != "off":
                    if mode not in HVAC_TO_MODE:
                        raise ValueError(f"Unsupported thermostat turn_on mode {mode}")
                    return mode
        for candidate in ("heat_cool", "heat", "cool"):
            if candidate in hvac_modes:
                return candidate
        raise ValueError("Thermostat has no supported turn_on HVAC mode")

    def _check_remote_control(self, did: str, comp: str = MAIN) -> None:
        if (
            val_of(self.status[did], comp, "remoteControlStatus", "remoteControlEnabled")
            == "false"
        ):
            raise ValueError("Remote control is disabled on the appliance")

    async def call(self, p: dict[str, Any]) -> None:
        if self.closed:
            raise asyncio.CancelledError("SmartThings entry unloaded")
        cur_task = asyncio.current_task()
        if cur_task is not None:
            self.call_tasks.add(cur_task)
        try:
            await self._call_inner(p)
        finally:
            if cur_task is not None:
                self.call_tasks.discard(cur_task)

    async def _call_inner(self, p: dict[str, Any]) -> None:
        async with self.lock:
            if self.closed or not self.client:
                raise ConnectionError("SmartThings entry not connected")
            wid = p["unique_id"]
            bind = self.bindings[wid]
            service = p["service"]
            data = p.get("data") or {}
            did = bind.device_id
            comp = bind.component
            kind = bind.kind
            meta = bind.meta

            if kind == "scene":
                await self._api_call(self.client.execute_scene, meta["scene_id"])
                return
            assert did is not None
            st = self.status[did]

            if kind == "cap_switch":
                cmd = meta["on_cmd"] if service == "turn_on" else meta["off_cmd"]
                await self._exec(did, meta["cap"], cmd, comp)
            elif kind == "cmd_switch":
                arg = meta["on_key"] if service == "turn_on" else meta["off_key"]
                await self._exec(did, meta["cap"], meta["cmd"], comp, arg)
            elif kind == "dw_switch":
                self._check_remote_control(did, comp)
                if (
                    val_of(st, comp, "dishwasherOperatingState", "machineState")
                    != "stop"
                ):
                    raise ValueError("Dishwasher must be stopped to change options")
                selected_course = val_of(
                    st, comp, "samsungce.dishwasherWashingCourse", "washingCourse"
                )
                courses = (
                    val_of(
                        st,
                        comp,
                        "samsungce.dishwasherWashingCourseDetails",
                        "predefinedCourses",
                    )
                    or []
                )
                settable = next(
                    (
                        c.get("options", {}).get(meta["attr"], {}).get("settable", [])
                        for c in courses
                        if c.get("courseName") == selected_course
                    ),
                    [],
                )
                if not settable:
                    raise ValueError("Option is not supported by selected cycle")
                await self._exec(
                    did,
                    "samsungce.dishwasherWashingOptions",
                    meta["cmd"],
                    comp,
                    service == "turn_on",
                )
            elif kind == "light":
                if service == "turn_off":
                    if "transition" in data and meta["has_level"]:
                        await self._exec(
                            did,
                            "switchLevel",
                            "setLevel",
                            comp,
                            [0, int(data["transition"])],
                        )
                    else:
                        await self._exec(did, "switch", "off", comp)
                else:
                    if "color_temp_kelvin" in data:
                        self.light_modes[(did, comp)] = "color_temp"
                        kelvin = max(1, min(30000, int(data["color_temp_kelvin"])))
                        await self._exec(
                            did, "colorTemperature", "setColorTemperature", comp, kelvin
                        )
                    if "hs_color" in data:
                        self.light_modes[(did, comp)] = "hs"
                        hs = data["hs_color"]
                        hue = max(0.0, min(100.0, convert_scale(float(hs[0]), 360, 100)))
                        sat = max(0.0, min(100.0, float(hs[1])))
                        await self._exec(
                            did,
                            "colorControl",
                            "setColor",
                            comp,
                            {"hue": hue, "saturation": sat},
                        )
                    if "brightness" in data and meta["has_level"]:
                        b = int(data["brightness"])
                        lvl = int(convert_scale(b, 255, 100, 0))
                        if lvl == 0 and b > 0:
                            lvl = 1
                        lvl = max(0, min(100, lvl))
                        await self._exec(
                            did,
                            "switchLevel",
                            "setLevel",
                            comp,
                            [lvl, int(data.get("transition", 0))],
                        )
                    else:
                        await self._exec(did, "switch", "on", comp)
            elif kind == "lamp":
                levels = [x for x in meta["levels"] if x != "off"]
                if service == "turn_off":
                    if meta["use_switch"]:
                        await self._exec(did, "switch", "off", comp)
                    else:
                        await self._exec(
                            did, "samsungce.lamp", "setBrightnessLevel", comp, "off"
                        )
                elif "brightness" in data or not meta["use_switch"]:
                    b = int(data.get("brightness", 255))
                    item = pct_to_ordered_list(levels, round(b * 100 / 255))
                    await self._exec(
                        did, "samsungce.lamp", "setBrightnessLevel", comp, item
                    )
                    if (
                        meta["use_switch"]
                        and b > 0
                        and val_of(st, comp, "switch", "switch") != "on"
                    ):
                        await self._exec(did, "switch", "on", comp)
                else:
                    await self._exec(did, "switch", "on", comp)
            elif kind in ("ac", "heat_pump"):
                if service == "turn_on":
                    await self._exec(did, "switch", "on", comp)
                elif service == "turn_off":
                    await self._exec(did, "switch", "off", comp)
                elif service == "toggle":
                    is_off = val_of(st, comp, "switch", "switch") == "off"
                    await self._exec(
                        did, "switch", "on" if is_off else "off", comp
                    )
                elif service == "set_fan_mode":
                    await self._exec(
                        did, "airConditionerFanMode", "setFanMode", comp, data["fan_mode"]
                    )
                elif service == "set_swing_mode":
                    await self._exec(
                        did,
                        "fanOscillationMode",
                        "setFanOscillationMode",
                        comp,
                        SWING_TO_ST[data["swing_mode"]],
                    )
                elif service == "set_preset_mode":
                    await self._exec(
                        did,
                        "custom.airConditionerOptionalMode",
                        "setAcOptionalMode",
                        comp,
                        HA_TO_PRESET[data["preset_mode"]],
                    )
                elif service == "set_hvac_mode":
                    await self._set_ac_hvac_mode_locked(
                        did, comp, kind, meta, st, data["hvac_mode"]
                    )
                elif service == "set_temperature":
                    if hm := data.get("hvac_mode"):
                        await self._set_ac_hvac_mode_locked(
                            did, comp, kind, meta, st, hm
                        )
                    target = command_climate_temp(
                        data["temperature"],
                        self.home_temp_unit,
                        dev_climate_unit(st, comp),
                    )
                    await self._exec(
                        did,
                        "thermostatCoolingSetpoint",
                        "setCoolingSetpoint",
                        comp,
                        target,
                    )
                else:
                    raise ValueError(f"Unsupported climate service {service}")
            elif kind == "thermostat":
                hvac_modes = self._thermostat_hvac_modes(st, comp)
                if service == "set_fan_mode":
                    await self._exec(
                        did,
                        "thermostatFanMode",
                        "setThermostatFanMode",
                        comp,
                        data["fan_mode"],
                    )
                elif service in ("set_hvac_mode", "turn_off", "turn_on", "toggle"):
                    if service == "toggle":
                        cur_hm = MODE_TO_HVAC.get(
                            val_of(st, comp, "thermostatMode", "thermostatMode")
                        )
                        service = "turn_on" if cur_hm == "off" else "turn_off"
                    if service == "turn_off":
                        if hvac_modes and "off" not in hvac_modes:
                            raise ValueError("Thermostat does not support off")
                        hm = "off"
                    elif service == "turn_on":
                        hm = self._thermostat_turn_on_mode(hvac_modes)
                    else:
                        hm = data["hvac_mode"]
                    await self._exec(
                        did,
                        "thermostatMode",
                        "setThermostatMode",
                        comp,
                        HVAC_TO_MODE[hm],
                    )
                elif service == "set_temperature":
                    cur_hm = MODE_TO_HVAC.get(
                        val_of(st, comp, "thermostatMode", "thermostatMode")
                    )
                    if hm := data.get("hvac_mode"):
                        await self._exec(
                            did,
                            "thermostatMode",
                            "setThermostatMode",
                            comp,
                            HVAC_TO_MODE[hm],
                        )
                        cur_hm = hm
                    heat_sp = (
                        data.get("temperature")
                        if cur_hm == "heat"
                        else data.get("target_temp_low")
                        if cur_hm != "cool"
                        else None
                    )
                    cool_sp = (
                        data.get("temperature")
                        if cur_hm == "cool"
                        else data.get("target_temp_high")
                        if cur_hm != "heat"
                        else None
                    )
                    th_nu = dev_climate_unit(st, comp)
                    if heat_sp is not None:
                        await self._exec(
                            did,
                            "thermostatHeatingSetpoint",
                            "setHeatingSetpoint",
                            comp,
                            command_climate_temp(
                                heat_sp, self.home_temp_unit, th_nu, round_digits=3
                            ),
                        )
                    if cool_sp is not None:
                        await self._exec(
                            did,
                            "thermostatCoolingSetpoint",
                            "setCoolingSetpoint",
                            comp,
                            command_climate_temp(
                                cool_sp, self.home_temp_unit, th_nu, round_digits=3
                            ),
                        )
                else:
                    raise ValueError(f"Unsupported thermostat service {service}")
            elif kind == "select":
                if meta["req_rc"]:
                    self._check_remote_control(did, comp)
                opt: Any = data["option"]
                if omap := meta["omap"]:
                    opt = next((k for k, v in omap.items() if v == opt), opt)
                if meta["is_int"]:
                    opt = int(opt)
                await self._exec(did, meta["cap"], meta["cmd"], comp, opt)
            elif kind == "dw_select":
                self._check_remote_control(did, comp)
                if (
                    val_of(st, comp, "dishwasherOperatingState", "machineState")
                    != "stop"
                ):
                    raise ValueError("Dishwasher must be stopped to change options")
                selected_course = val_of(
                    st, comp, "samsungce.dishwasherWashingCourse", "washingCourse"
                )
                supported_dw = (
                    val_of(
                        st, comp, "samsungce.dishwasherWashingOptions", "supportedList"
                    )
                    or []
                )
                opts_payload = {
                    o: (
                        val_of(st, comp, "samsungce.dishwasherWashingOptions", o) or {}
                    ).get("value")
                    for o in supported_dw
                }
                opts_payload[meta["attr"]] = data["option"]
                await self._exec(
                    did, "samsungce.dishwasherOperation", "cancel", comp, False
                )
                await self._exec(
                    did,
                    "samsungce.dishwasherWashingCourse",
                    "setWashingCourse",
                    comp,
                    selected_course,
                )
                await self._exec(
                    did,
                    "samsungce.dishwasherWashingOptions",
                    "setOptions",
                    comp,
                    opts_payload,
                )
            elif kind == "rinse_number":
                await self._exec(
                    did,
                    "custom.washerRinseCycles",
                    "setWasherRinseCycles",
                    comp,
                    str(int(data["value"])),
                )
            elif kind == "hood_number":
                await self._exec(
                    did,
                    "samsungce.hoodFanSpeed",
                    "setHoodFanSpeed",
                    comp,
                    int(data["value"]),
                )
            elif kind == "fridge_number":
                await self._exec(
                    did,
                    "thermostatCoolingSetpoint",
                    "setCoolingSetpoint",
                    comp,
                    int(data["value"]),
                )
            elif kind == "button":
                if meta["req_rc"]:
                    self._check_remote_control(did, comp)
                if req_dw := meta["req_dw"]:
                    mstate = val_of(
                        st, comp, "dishwasherOperatingState", "machineState"
                    )
                    if mstate not in req_dw:
                        raise ValueError("Invalid dishwasher machine state")
                await self._exec(did, meta["cap"], meta["cmd"], comp, meta["arg"])
            elif kind == "fan":
                if service == "turn_off":
                    await self._exec(did, "switch", "off", comp)
                elif service == "set_preset_mode":
                    await self._exec(
                        did,
                        "airConditionerFanMode",
                        "setFanMode",
                        comp,
                        data["preset_mode"],
                    )
                elif service == "set_percentage" or (
                    service == "turn_on"
                    and meta["has_speed"]
                    and data.get("percentage") is not None
                ):
                    pct = int(data["percentage"])
                    if pct == 0:
                        await self._exec(did, "switch", "off", comp)
                    else:
                        spd = math.ceil(pct_to_ranged((1, 3), pct))
                        await self._exec(did, "fanSpeed", "setFanSpeed", comp, spd)
                else:
                    await self._exec(did, "switch", "on", comp)
            elif kind == "hood_fan":
                if service == "turn_off":
                    await self._exec(did, "switch", "off", comp)
                elif service == "set_preset_mode":
                    await self._exec(
                        did, "samsungce.hoodFanSpeed", "setHoodFanSpeed", comp, 14
                    )
                elif service == "set_percentage":
                    pct = int(data["percentage"])
                    if pct == 0:
                        await self._exec(did, "switch", "off", comp)
                    else:
                        spd = pct_to_ordered_list(meta["speeds"], pct)
                        await self._exec(
                            did, "samsungce.hoodFanSpeed", "setHoodFanSpeed", comp, spd
                        )
                else:
                    await self._exec(did, "switch", "on", comp)
            elif kind == "cover":
                if service == "open_cover":
                    await self._exec(did, meta["cap"], "open", comp)
                elif service == "close_cover":
                    await self._exec(did, meta["cap"], "close", comp)
                elif service == "set_cover_position":
                    await self._exec(
                        did,
                        meta["lvl_cap"],
                        meta["lvl_cmd"],
                        comp,
                        int(data["position"]),
                    )
            elif kind == "lock":
                await self._exec(
                    did, "lock", "lock" if service == "lock" else "unlock", comp
                )
            elif kind == "vacuum":
                if service == "start":
                    await self._exec(
                        did, "samsungce.robotCleanerOperatingState", "start", comp
                    )
                elif service == "pause":
                    await self._exec(
                        did, "samsungce.robotCleanerOperatingState", "pause", comp
                    )
                elif service == "return_to_base":
                    await self._exec(
                        did,
                        "samsungce.robotCleanerOperatingState",
                        "returnToHome",
                        comp,
                    )
                elif service == "set_fan_speed":
                    await self._exec(
                        did,
                        "robotCleanerTurboMode",
                        "setRobotCleanerTurboMode",
                        comp,
                        FAN_SPEED_TO_TURBO[data["fan_speed"]],
                    )
            elif kind == "media_player":
                if service in ("turn_on", "turn_off"):
                    await self._exec(
                        did, "switch", "on" if service == "turn_on" else "off", comp
                    )
                elif service == "volume_mute":
                    await self._exec(
                        did,
                        "audioMute",
                        "setMute",
                        comp,
                        "muted" if data["is_volume_muted"] else "unmuted",
                    )
                elif service == "volume_set":
                    await self._exec(
                        did,
                        "audioVolume",
                        "setVolume",
                        comp,
                        int(float(data["volume_level"]) * 100),
                    )
                elif service in ("volume_up", "volume_down"):
                    await self._exec(
                        did,
                        "audioVolume",
                        "volumeUp" if service == "volume_up" else "volumeDown",
                        comp,
                    )
                elif service in (
                    "media_play",
                    "media_pause",
                    "media_stop",
                    "media_previous_track",
                    "media_next_track",
                ):
                    cmd_map = {
                        "media_play": "play",
                        "media_pause": "pause",
                        "media_stop": "stop",
                        "media_previous_track": "rewind",
                        "media_next_track": "fastForward",
                    }
                    await self._exec(did, "mediaPlayback", cmd_map[service], comp)
                elif service == "select_source":
                    raw = meta["src_map"].get(data["source"], data["source"])
                    cap_s = (
                        "samsungvd.mediaInputSource"
                        if meta["has_vd_src"]
                        else "mediaInputSource"
                    )
                    await self._exec(did, cap_s, "setInputSource", comp, raw)
                elif service == "shuffle_set":
                    await self._exec(
                        did,
                        "mediaPlaybackShuffle",
                        "setPlaybackShuffle",
                        comp,
                        "enabled" if data["shuffle"] else "disabled",
                    )
                elif service == "repeat_set":
                    await self._exec(
                        did,
                        "mediaPlaybackRepeat",
                        "setPlaybackRepeatMode",
                        comp,
                        data["repeat"],
                    )
                else:
                    raise ValueError(f"Unsupported service {service}")
            else:
                raise ValueError(f"Unsupported entity kind {kind}")

    async def close(self) -> None:
        self.closed = True
        to_cancel = [
            t
            for t in (self.bg_task, self.task, *list(self.call_tasks))
            if t is not None and t is not asyncio.current_task()
        ]
        for t in to_cancel:
            t.cancel()
        if to_cancel:
            await asyncio.gather(*to_cancel, return_exceptions=True)
        if self.client and self.subscription_id:
            sub_id = self.subscription_id
            self.subscription_id = None
            try:
                async with asyncio.timeout(2):
                    await self.client.delete_subscription(sub_id)
            except Exception:  # noqa: BLE001
                pass


def user_form(error: str | None = None) -> dict[str, Any]:
    return {
        "type": "form",
        "step_id": "user",
        "schema": [
            {"name": "access_token", "required": False, "default": ""},
            {"name": "installed_app_id", "required": False, "default": ""},
            {"name": "refresh_token", "required": False, "default": ""},
            {"name": "client_id", "required": False, "default": ""},
            {"name": "client_secret", "required": False, "default": ""},
        ],
        "errors": {"base": error} if error else {},
    }


def location_form(
    locations: list[tuple[str, str]], error: str | None = None
) -> dict[str, Any]:
    return {
        "type": "form",
        "step_id": "location",
        "schema": [
            {
                "name": "location_id",
                "required": True,
                "kind": {"type": "select", "options": locations},
            }
        ],
        "errors": {"base": error} if error else {},
    }


class Plugin:
    def __init__(
        self,
        backend: Any,
        emit: Any = send,
        time_fn: Callable[[], float] | None = None,
    ) -> None:
        self.backend = backend
        self.emit = emit
        self.time_fn = time_fn
        self.store = TokenStore(None)
        self.default_temp_unit = "C"
        self.entries: dict[str, AccountRuntime] = {}
        self.pending: dict[str, asyncio.Task[Any]] = {}
        self.flow_state: dict[str, dict[str, Any]] = {}

    def now(self) -> float:
        return self.time_fn() if self.time_fn is not None else time.time()

    def home_temp_unit(self, options: dict[str, Any] | None = None) -> str:
        if options and (opt_u := options.get("temperature_unit")):
            return normalize_temp_unit(str(opt_u))
        if root := self.store.root:
            for base in (root, *root.parents):
                cfg_path = base / ".storage" / "core.config"
                if cfg_path.is_file():
                    try:
                        raw = json.loads(cfg_path.read_text())
                        data = raw.get("data") if isinstance(raw, dict) else None
                        if isinstance(data, dict):
                            if data.get("unit_system_v2") == "us_customary":
                                return "F"
                            if data.get("temperature_unit") in ("°F", "F"):
                                return "F"
                            return "C"
                    except Exception:  # noqa: BLE001
                        break
        return self.default_temp_unit

    def _is_configured(self, location_id: str) -> bool:
        return any(
            rt.data.get("location_id") == location_id for rt in self.entries.values()
        )

    @staticmethod
    def _build_entry(
        loc_id: str, loc_name: str, state: dict[str, Any]
    ) -> dict[str, Any]:
        token: dict[str, Any] = {"access_token": state["access_token"]}
        for k in ("installed_app_id", "refresh_token", "expires_at"):
            if state.get(k):
                token[k] = state[k]
        data: dict[str, Any] = {"location_id": loc_id, "token": token}
        for k in ("client_id", "client_secret"):
            if state.get(k):
                data[k] = state[k]
        return {
            "type": "create_entry",
            "title": loc_name or loc_id,
            "unique_id": loc_id,
            "data": data,
        }

    async def flow(self, p: dict[str, Any]) -> dict[str, Any]:
        fid = p["flow_id"]
        inp = p.get("input")
        if fid in self.flow_state and (
            p.get("step_id") == "location" or (inp and "location_id" in inp)
        ):
            st = self.flow_state[fid]
            if inp is None:
                return location_form(st["locations"])
            chosen = str(inp.get("location_id") or "").strip()
            loc_map = dict(st["locations"])
            if chosen not in loc_map:
                return location_form(st["locations"], "invalid_location")
            self.flow_state.pop(fid, None)
            if self._is_configured(chosen):
                return {"type": "abort", "reason": "already_configured"}
            return self._build_entry(chosen, loc_map[chosen], st)

        if inp is None:
            return user_form()
        access = str(inp.get("access_token") or "").strip()
        refresh = str(inp.get("refresh_token") or "").strip()
        cid = str(inp.get("client_id") or "").strip()
        csec = str(inp.get("client_secret") or "").strip()
        app_id = str(inp.get("installed_app_id") or "").strip()
        if not access and not (refresh and cid and csec):
            return user_form("invalid_auth")

        self.pending[fid] = asyncio.current_task()  # type: ignore[assignment]
        try:
            expires_at = None
            if refresh and cid and csec:
                refreshed = await self.backend.refresh_oauth_token(cid, csec, refresh)
                access = refreshed["access_token"]
                refresh = refreshed.get("refresh_token") or refresh
                expires_at = self.now() + float(refreshed.get("expires_in", 86400))
            client = self.backend.create_client()
            client.authenticate(access)
            locations = await client.get_locations()
            if not locations:
                return user_form("no_locations")
            st = {
                "access_token": access,
                "installed_app_id": app_id or None,
                "refresh_token": refresh or None,
                "expires_at": expires_at,
                "client_id": cid or None,
                "client_secret": csec or None,
                "locations": [
                    (loc.location_id, loc.name or loc.location_id) for loc in locations
                ],
            }
            if len(locations) == 1:
                loc = locations[0]
                if self._is_configured(loc.location_id):
                    return {"type": "abort", "reason": "already_configured"}
                return self._build_entry(loc.location_id, loc.name, st)
            self.flow_state[fid] = st
            return location_form(st["locations"])
        except SmartThingsAuthError:
            return user_form("invalid_auth")
        except Exception as exc:  # noqa: BLE001
            if exc.__class__.__name__ in (
                "SmartThingsAuthenticationFailedError",
                "SmartThingsForbiddenError",
            ):
                return user_form("invalid_auth")
            return user_form("cannot_connect")
        finally:
            self.pending.pop(fid, None)

    async def handle(self, method: str, p: dict[str, Any]) -> dict[str, Any]:
        if method == "initialize":
            self.store = TokenStore(p.get("data_dir"))
            if u := (p.get("temperature_unit") or p.get("unit_system")):
                self.default_temp_unit = normalize_temp_unit(str(u))
            return {"protocol_version": 1, "plugin_version": "0.1.0"}
        if method == "flow.step":
            if p["flow_id"] in self.pending:
                return {"type": "abort", "reason": "already_in_progress"}
            return await self.flow(p)
        if method == "flow.cancel":
            fid = p["flow_id"]
            self.flow_state.pop(fid, None)
            if task := self.pending.get(fid):
                task.cancel()
        elif method == "entry.setup":
            eid = p["entry_id"]
            if old := self.entries.pop(eid, None):
                await old.close()
            self.entries[eid] = AccountRuntime(self, p)
        elif method == "entry.unload":
            if rt := self.entries.pop(p["entry_id"], None):
                await rt.close()
        elif method == "entity.call":
            await self.entries[p["entry_id"]].call(p)
        elif method != "shutdown":
            raise ValueError("Unknown method")
        return {}

    async def close(self) -> None:
        # Stop admission on every entry before yielding. A poll or SSE
        # reconnect must not start another rotation during the drain.
        for rt in self.entries.values():
            rt.closed = True
        await asyncio.gather(*(rt.close() for rt in self.entries.values()))
        self.entries.clear()


class LiveBackend:
    """Production backend wrapping `pysmartthings.SmartThings` and `aiohttp`."""

    def __init__(self, session: Any, token_url: str = TOKEN_URL) -> None:
        self.session = session
        self.token_url = token_url

    def create_client(self) -> Any:
        from pysmartthings import SmartThings

        return SmartThings(session=self.session)

    async def refresh_oauth_token(
        self, client_id: str, client_secret: str, refresh_token: str
    ) -> dict[str, Any]:
        from aiohttp import BasicAuth

        async with asyncio.timeout(10):
            resp = await self.session.post(
                self.token_url,
                data={"grant_type": "refresh_token", "refresh_token": refresh_token},
                auth=BasicAuth(client_id, client_secret),
                allow_redirects=False,
            )
            if 300 <= resp.status < 400:
                raise PermissionError(
                    "Refusing redirect on SmartThings OAuth token endpoint"
                )
            if resp.status in (400, 401, 403):
                raise SmartThingsAuthError("OAuth2 refresh rejected")
            resp.raise_for_status()
            return await resp.json()

    @staticmethod
    def attach_listeners(
        client: Any,
        device_ids: list[str],
        status_by_device: dict[str, dict[str, dict[str, Any]]],
        on_event: Any,
        on_health: Any,
        on_delete: Any,
    ) -> None:
        from pysmartthings import Lifecycle

        for did in device_ids:
            client.add_device_availability_event_listener(did, on_health)
            for comp, caps in status_by_device.get(did, {}).items():
                for cap in caps:
                    client.add_device_capability_event_listener(
                        did, comp, cap, on_event
                    )
        client.add_device_lifecycle_event_listener(Lifecycle.DELETE, on_delete)


async def respond(plugin: Plugin, msg: dict[str, Any]) -> None:
    try:
        async with asyncio.timeout(28):
            result = await plugin.handle(msg["method"], msg.get("params", {}))
        reply: dict[str, Any] = {"result": result}
    except (asyncio.CancelledError, Exception):  # noqa: BLE001 - never leak tokens or raw cloud errors
        reply = {"error": {"code": -32000, "message": "SmartThings request failed"}}
    if "id" in msg:
        plugin.emit(id=msg["id"], **reply)


async def serve(plugin: Plugin) -> None:
    reader = asyncio.StreamReader(limit=256 * 1024)
    await asyncio.get_running_loop().connect_read_pipe(
        lambda: asyncio.StreamReaderProtocol(reader), sys.stdin.buffer
    )
    tasks: set[asyncio.Task[Any]] = set()

    shutdown = None
    try:
        while line := await reader.readline():
            msg = json.loads(line)
            if "method" not in msg:
                continue
            if msg["method"] == "shutdown":
                shutdown = msg
                break
            task = asyncio.create_task(respond(plugin, msg))
            tasks.add(task)
            task.add_done_callback(tasks.discard)
    finally:
        for task in tasks:
            task.cancel()
        # Cancelled requests drain concurrently with the active entries.
        # Detached unload requests are still in tasks until they finish.
        await plugin.close()
        await asyncio.gather(*tasks, return_exceptions=True)
    # A shutdown reply permits the host to kill the child. Drain even
    # already-detached entry.unload requests before acknowledging it.
    if shutdown is not None:
        await respond(plugin, shutdown)


async def main() -> None:
    import aiohttp

    trace = aiohttp.TraceConfig()
    trace.on_request_redirect.append(reject_redirect)
    async with aiohttp.ClientSession(
        cookie_jar=aiohttp.DummyCookieJar(), trace_configs=[trace]
    ) as session:
        await serve(Plugin(LiveBackend(session)))


if __name__ == "__main__":
    asyncio.run(main())
