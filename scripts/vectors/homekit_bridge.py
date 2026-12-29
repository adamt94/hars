#!/usr/bin/env python3
"""Vectors for the HomeKit Bridge (`homekit`) and what it serves (`hap`).

    .venv-homekit/bin/python -I scripts/vectors/homekit_bridge.py
    cargo test -p ha-integrations --features homekit homekit::

Runs Home Assistant 2026.6.1's `homekit` on HAP-python 5.0.0 (the packages
of its `requirements`, and those of `switch`, `light` and `ffmpeg`). Nothing
reaches the network: the server and its announcement are left out. It writes

- crates/ha-integrations/src/hap/served.txt: HAP-python's characteristics
  and services that `homekit` uses;
- crates/ha-integrations/src/homekit/vectors/*.json: for each of `RUNS` the
  entry, the registries, the states it starts with, what it then serves
  (`accessories`, their `hash`, the `aids` and `iids` it keeps), and for
  each step (a state, a write, a read, or what was due later) the answer,
  the news for the controller that wrote (`own`) and for another (`news`),
  the actions called, and the version (`c#`).

Run it twice: the output must not change.
"""

import asyncio
import importlib.metadata
import json
import pathlib
import tempfile
from datetime import UTC, datetime
from unittest.mock import AsyncMock, patch

PINNED = {"homeassistant": "2026.6.1", "HAP-python": "5.0.0"}
SRC = pathlib.Path(__file__).resolve().parents[2] / "crates/ha-integrations/src"
HAP, OUT = SRC / "hap", SRC / "homekit/vectors"


def check_versions():
    for name, version in PINNED.items():
        got = importlib.metadata.version(name)
        assert got == version, f"{name} is {got}, not {version}"


def short(uuid):
    base = "-0000-1000-8000-0026BB765291"
    assert uuid.endswith(base), uuid
    return uuid.removesuffix(base).lstrip("0")


def served():
    """HAP-python's characteristics and services that `homekit` uses."""
    from homeassistant.components.homekit import const
    from pyhap.loader import get_loader

    loader = get_loader()
    lines = []
    services = {v for k, v in vars(const).items() if k.startswith("SERV_")}
    chars = {v for k, v in vars(const).items() if k.startswith("CHAR_")}
    # Of every accessory, and of the bridge itself.
    chars |= {"Version"}
    for name in services & set(loader.serv_types):
        chars |= set(loader.serv_types[name]["RequiredCharacteristics"])
    letters = {"pr": "r", "pw": "w", "ev": "e", "wr": "a"}
    # `const` names some that HAP-python doesn't know, and nothing uses.
    for name in sorted(chars & set(loader.char_types)):
        c = loader.char_types[name]
        limits = (c.get("minValue"), c.get("maxValue"), c.get("minStep"), c.get("unit"))
        lines.append("|".join([
            name, short(c["UUID"]), c["Format"], "".join(letters[p] for p in c["Permissions"]),
            *("" if v is None else str(v) for v in limits),
            ",".join(str(v) for v in sorted(c.get("ValidValues", {}).values())),
        ]))
    lines.append("")
    for name in sorted(services & set(loader.serv_types)):
        s = loader.serv_types[name]
        lines.append("|".join([name, short(s["UUID"]), ",".join(s["RequiredCharacteristics"])]))
    (HAP / "served.txt").write_text("\n".join(lines) + "\n")
    print(f"wrote {HAP / 'served.txt'}")


NOW = datetime(2026, 6, 15, 12, 0, tzinfo=UTC)
COLOR = {"supported_features": 0, "min_color_temp_kelvin": 2000, "max_color_temp_kelvin": 6535}


def light(modes, mode=None, **more):
    return {"supported_color_modes": modes, "color_mode": mode, **COLOR, **more}


def sensor(cls, unit=None, **more):
    return {**({"device_class": cls} if cls else {}),
            **({"unit_of_measurement": unit} if unit else {}), **more}


# Entity id: state, attributes.
HOUSE = {
    "automation.night": ("on", {"friendly_name": "Night"}),
    "binary_sensor.co": ("off", sensor("carbon_monoxide")),
    "binary_sensor.door": ("on", sensor("door", friendly_name="Front_Door!")),
    "binary_sensor.leak": ("off", sensor("moisture")),
    "binary_sensor.motion": ("unavailable", sensor("motion")),
    "binary_sensor.plain": ("on", {}),
    "binary_sensor.smoke": ("unknown", sensor("smoke")),
    "button.go": ("unknown", {"friendly_name": "Go"}),
    "device_tracker.phone": ("home", {"battery_level": 15, "battery_charging": False}),
    "input_boolean.flag": ("off", {}),
    "input_button.press": ("unknown", {}),
    "input_select.mode": ("Away_now", {"options": ["Home", "Away_now", "Zzz!"]}),
    "lawn_mower.robot": ("docked", {"supported_features": 7}),
    "light.bright": ("on", light(["brightness"], "brightness", brightness=2)),
    "light.color": ("on", light(["hs", "color_temp"], "hs", brightness=128,
                                hs_color=(30.4, 70.6), color_temp_kelvin=None)),
    "light.onoff": ("off", light(["onoff"])),
    "light.rgbw": ("on", light(["rgbw"], "rgbw", brightness=255, hs_color=(10, 20))),
    "light.rgbww": ("on", light(["rgbww"], "rgbww", brightness=200, hs_color=(10, 20))),
    "light.tunable": ("on", light(["color_temp"], "color_temp", brightness=60,
                                  color_temp_kelvin=3000)),
    "light.white": ("on", light(["rgb", "white"], "white", brightness=60)),
    "lock.gate": ("locked", {}),
    "person.sam": ("not_home", {}),
    "remote.plain": ("on", {"supported_features": 0}),
    "scene.movie": ("2026-01-01T00:00:00+00:00", {}),
    "script.tidy": ("off", {"friendly_name": ""}),
    "select.speed": ("fast", {"options": ["slow", "fast"]}),
    "sensor.air_gas": ("40", {}),
    "sensor.co": ("30.5", sensor("carbon_monoxide", "ppm")),
    "sensor.co2_room": ("900", {}),
    "sensor.humid": ("55.6", sensor("humidity", "%")),
    "sensor.lux": ("x", sensor("illuminance", "lx")),
    "sensor.lux_low": ("0", sensor("illuminance", "lx")),
    "sensor.no2": ("61", sensor("nitrogen_dioxide", "µg/m³")),
    "sensor.other": ("5", sensor("energy", "kWh")),
    "sensor.pm10": ("54", sensor("pm10", "µg/m³")),
    "sensor.pm25": ("35.5", sensor("pm25", "µg/m³")),
    "sensor.temp_c": ("21.55", sensor("temperature", "°C")),
    "sensor.temp_f": ("70", sensor("temperature", "°F")),
    "sensor.temp_k": ("300", sensor("temperature", "K")),
    "sensor.voc": ("3000.5", sensor("volatile_organic_compounds", "µg/m³")),
    "sensor.watch": ("20", sensor("temperature", "°C")),
    "sensor.watch_battery": ("19.4", sensor("battery", "%")),
    "sun.sun": ("above_horizon", {}),
    "switch.faucet": ("on", {}),
    "switch.outlet": ("on", {"device_class": "outlet"}),
    "switch.plain": ("off", {"friendly_name": "A very long name for a switch that goes on "
                                              "and on until it is too long for Apple"}),
    "switch.shower": ("off", {}),
    "switch.sprinkler": ("off", {}),
    "switch.typed_outlet": ("off", {}),
    "switch.valve": ("off", {}),
    "vacuum.bot": ("docked", {"supported_features": 8192 | 16}),
    "vacuum.old": ("on", {"supported_features": 0}),
    "valve.main": ("open", {}),
    # What the accessories above are linked with, and what can't be served.
    "binary_sensor.watch_charging": ("on", sensor("battery_charging")),
    "input_datetime.hidden": ("x", {}),
    "input_number.run": ("90", {"min": 10, "max": 600, "step": 5}),
    "sensor.run_ends": ("2026-06-15T12:01:30+00:00", {}),
    "sensor.diagnostic": ("1", sensor("temperature", "°C")),
    "sensor.hidden": ("1", sensor("temperature", "°C")),
    "sensor.named": ("1", sensor("temperature", "°C")),
}
CONFIG = {
    "lock.gate": {"code": "1234"},
    "sensor.co": {"co_threshold": 35},
    "sensor.co2_room": {"name": "Living: room"},
    "switch.faucet": {"type": "faucet"},
    "switch.shower": {"type": "shower"},
    "switch.sprinkler": {"type": "sprinkler", "linked_valve_duration": "input_number.run",
                         "linked_valve_end_time": "sensor.run_ends"},
    "switch.typed_outlet": {"type": "outlet"},
    "switch.valve": {"type": "valve", "linked_valve_duration": "input_number.run"},
    "device_tracker.phone": {"low_battery_threshold": 10},
}


def written(entity, *what):
    """By the name of the characteristic, of the first service with it."""
    return {"write": [{"entity": entity, **w} for w in what]}


def to(name, value, **more):
    return {"char": name, "value": value, **more}


def state(entity, state, **attributes):
    return {"state": [entity, state, attributes]}


DUE = {"due": True}
STEPS = [
    # Valves first: later the two clocks differ.
    *(written(e, to("Active", v)) for e in ("switch.faucet", "valve.main", "switch.sprinkler")
      for v in (1, 0)),
    written("switch.sprinkler", to("SetDuration", 42)),
    state("switch.sprinkler", "on"),
    state("switch.valve", "on"),
    {"read": [["switch.sprinkler", "RemainingDuration"], ["switch.valve", "SetDuration"]]},
    state("valve.main", "closing"),
    state("valve.main", "closed"),
    state("sensor.run_ends", "unknown"),
    {"read": [["switch.sprinkler", "RemainingDuration"]]},
    # Switches of all kinds.
    *(written(e, to("On", v)) for e in (
        "switch.plain", "switch.outlet", "automation.night", "input_boolean.flag", "remote.plain",
        "vacuum.bot", "vacuum.old", "lawn_mower.robot") for v in (True, 0)),
    written("switch.plain", to("On", 1)),
    written("switch.plain", to("On", 1)),
    *(step for e in ("button.go", "input_button.press", "scene.movie", "script.tidy")
      for step in (written(e, to("On", True)), written(e, to("On", False)),
                   written(e, to("On", True)), DUE, DUE)),
    state("switch.plain", "on"),
    state("switch.plain", "unavailable"),
    {"read": [["switch.plain", "On"], ["switch.outlet", "On"]]},
    state("switch.plain", "off"),
    {"read": [["switch.plain", "On"], ["switch.outlet", "On"]]},
    {"gone": "switch.outlet"},
    {"read": [["switch.outlet", "On"]]},
    state("vacuum.bot", "cleaning", supported_features=8192 | 16),
    state("lawn_mower.robot", "mowing", supported_features=7),
    state("lawn_mower.robot", "paused", supported_features=7),
    # Choices.
    state("select.speed", "slow", options=["slow", "fast"]),
    written("select.speed", to("On", True, nth=1)),
    written("select.speed", to("On", False, nth=1)),
    state("input_select.mode", "Home", options=["Home", "Away_now", "Zzz!"]),
    # Locks.
    *(state("lock.gate", s) for s in ("unlocking", "unlocked", "locking", "jammed", "locked",
                                      "opening", "unknown", "open")),
    written("lock.gate", to("LockTargetState", 0)),
    written("lock.gate", to("LockTargetState", 1)),
    # Sensors.
    *(state("binary_sensor.motion", s, device_class="motion") for s in ("on", "off")),
    state("binary_sensor.smoke", "on", device_class="smoke"),
    state("person.sam", "home"),
    *(state("sensor.temp_c", s, **sensor("temperature", "°C"))
      for s in ("-300", "1200", "20.04", "x", "1e-05")),
    *(state("sensor.temp_f", s, **sensor("temperature", "°F")) for s in ("71.3", "-40")),
    *(state("sensor.humid", s, **sensor("humidity", "%")) for s in ("120", "-1", "44.5", "45.5")),
    *(state("sensor.lux", s, **sensor("illuminance", "lx")) for s in ("3.14159", "200000", "0")),
    *(state("sensor.co", s, **sensor("carbon_monoxide", "ppm")) for s in ("35", "36", "10")),
    *(state("sensor.co2_room", s) for s in ("1000", "1000.5")),
    *(state("sensor.pm25", s, **sensor("pm25", "µg/m³"))
      for s in ("9", "9.1", "55.5", "125.5", "2000")),
    *(state("sensor.air_gas", s) for s in ("9", "130")),
    *(state("sensor.pm10", s, **sensor("pm10", "µg/m³")) for s in ("55", "155", "255", "355")),
    *(state("sensor.no2", s, **sensor("nitrogen_dioxide", "µg/m³")) for s in ("30", "81", "91")),
    *(state("sensor.voc", s, **sensor("volatile_organic_compounds", "µg/m³"))
      for s in ("250", "501", "9000")),
    # Batteries: the entity's own, and another entity of its device.
    state("device_tracker.phone", "home", battery_level=9, battery_charging=True),
    state("device_tracker.phone", "home", battery_level="x"),
    state("sensor.watch_battery", "50.6", **sensor("battery", "%")),
    state("binary_sensor.watch_charging", "off", **sensor("battery_charging")),
    # Lights.
    written("light.onoff", to("On", 1)), DUE,
    written("light.onoff", to("On", 0)), DUE,
    written("light.bright", to("On", 1), to("Brightness", 30)), DUE,
    written("light.bright", to("Brightness", 40)),
    written("light.bright", to("Brightness", 45)), DUE,
    written("light.bright", to("Brightness", 0)), DUE,
    written("light.color", to("Hue", 120), to("Saturation", 50)), DUE,
    written("light.color", to("Hue", 121.5)), DUE,
    written("light.color", to("ColorTemperature", 300)), DUE,
    written("light.color", to("Hue", 10), to("Saturation", 9)),
    written("light.color", to("ColorTemperature", 200)), DUE,
    written("light.color", to("ColorTemperature", 200)),
    written("light.color", to("Hue", 11), to("Saturation", 8)), DUE,
    *(step for e in ("light.rgbw", "light.rgbww", "light.white", "light.tunable")
      for step in (written(e, to("ColorTemperature", 250)), DUE,
                   written(e, to("ColorTemperature", 400), to("Brightness", 33)), DUE)),
    written("light.white", to("Hue", 5), to("Saturation", 6), to("Brightness", 70)), DUE,
    state("light.color", "on", **light(["hs", "color_temp"], "color_temp", brightness=128,
                                       hs_color=(28.1, 65.9), color_temp_kelvin=2700)),
    state("light.color", "on", **light(["hs", "color_temp"], "hs", brightness=1,
                                       hs_color=(200, 10))),
    state("light.color", "off", **light(["hs", "color_temp"])),
    state("light.white", "on", **light(["rgb", "white"], "rgb", brightness=61, hs_color=(5, 6))),
    state("light.white", "on", **light(["rgb", "white"], "white", brightness=61)),
    state("light.tunable", "on", **light(["color_temp"], "color_temp", brightness=0,
                                         color_temp_kelvin=6000)),
    # Made anew.
    state("light.bright", "on", **light(["brightness", "color_temp"], "color_temp",
                                        brightness=3, color_temp_kelvin=4000)),
    state("binary_sensor.plain", "on", device_class="window"),
    written("light.bright", to("Brightness", 80)), DUE,
    # What makes little sense.
    written("switch.plain", to("On", None)),
    written("switch.plain", {"char": "On", "ev": False}),
    written("light.bright", to("Brightness", "x")),
    written("light.bright", to("Brightness", 400)), DUE,
    written("valve.main", to("Active", 7)),
    {**written("switch.plain", to("On", True)), "pid": 5},
    {"prepare": {"pid": 6, "ttl": 60000}},
    {**written("switch.plain", to("On", True)), "pid": 6},
    {**written("switch.plain", to("On", True)), "pid": 6},
    {"prepare": {"pid": 6}},
    {"accessories": True},
]



def cover(cls, features, position=None, tilt=None, **more):
    return {"device_class": cls, "supported_features": features, "current_position": position,
            "current_tilt_position": tilt, **more}


def fan(features, percentage=None, step=1, **more):
    return {"supported_features": features, "percentage": percentage, "percentage_step": step,
            **more}


MODES = {"preset_modes": ["Auto", "Sleep!", "turbo"], "preset_mode": "Auto"}
WET = {"min_humidity": 30, "max_humidity": 80}
# What moves, blows and guards.
RIG = {
    "alarm_control_panel.any": ("disarmed", {}),
    "alarm_control_panel.away": ("arming", {"supported_features": 32, "code_format": "number"}),
    "alarm_control_panel.home": ("armed_home", {"supported_features": 1 | 4 | 8}),
    "alarm_control_panel.new": ("unknown", {"supported_features": 63}),
    "cover.blind": ("open", cover("blind", 1 | 2 | 4 | 8 | 128, 45, 25)),
    "cover.curtain": ("closed", cover("curtain", 1 | 2)),
    "cover.door": ("closed", cover("door", 1 | 2 | 4, 0)),
    "cover.garage": ("closed", cover("garage", 1 | 2)),
    "cover.garage_position": ("open", cover("garage", 4, 70.6)),
    "cover.gate": ("opening", cover("gate", 1, **{"obstruction-detected": True})),
    "cover.lost": ("unavailable", cover("shutter", 1 | 2 | 4 | 8)),
    "cover.none": ("open", cover("shade", 16)),
    "cover.shutter": ("closing", cover(None, 1 | 2 | 8 | 128, None, 100)),
    "cover.slats": ("open", cover("blind", 128, None, 33)),
    "cover.unsure": ("unknown", cover("garage", 1 | 2, **{"obstruction-detected": True})),
    "cover.window": ("opening", cover("window", 1 | 2 | 4 | 8, 20)),
    "cover.window_basic": ("open", cover("window", 1 | 2)),
    "fan.basic": ("off", {"supported_features": 48}),
    "fan.ceiling": ("on", fan(1 | 2 | 4 | 48, 0, 33.333333333333336, direction="reverse",
                              oscillating=True)),
    "fan.lost": ("unavailable", fan(1 | 48)),
    "fan.modes": ("on", fan(1 | 8 | 48, 50, **MODES)),
    "fan.one": ("on", fan(1 | 8 | 48, 30, 10, preset_modes=["smart"], preset_mode="smart")),
    "fan.linked": ("on", fan(1 | 8 | 48, 40, 20, **MODES)),
    "fan.pure": ("on", fan(1 | 8 | 48, 40, 20, **MODES)),
    "fan.pure_one": ("off", fan(8 | 48, preset_modes=["auto"], preset_mode=None)),
    "fan.pure_plain": ("on", fan(1 | 48, 10)),
    "humidifier.dry": ("off", {"device_class": "dehumidifier", "humidity": 50.5, **WET}),
    "humidifier.lost": ("unavailable", {"device_class": "humidifier", **WET}),
    "humidifier.odd": ("on", {"device_class": "other", **WET}),
    "humidifier.wet": ("on", {"humidity": 55, "current_humidity": 41, **WET}),
    # What they are linked with.
    "binary_sensor.blocked": ("on", {}),
    "binary_sensor.filter": ("on", {}),
    "sensor.life": ("9", {}),
    "sensor.life_too": ("60", {}),
    "sensor.fan_humidity": ("47.2", sensor("humidity", "%")),
    "sensor.fan_pm25": ("40", sensor("pm25", "µg/m³")),
    "sensor.fan_temperature": ("70", sensor("temperature", "°F")),
    "sensor.zero": ("0", {}),
}
RIG_CONFIG = {
    "alarm_control_panel.home": {"code": "4321"},
    "cover.garage": {"linked_obstruction_sensor": "binary_sensor.blocked"},
    "cover.unsure": {"linked_obstruction_sensor": "sensor.zero"},
    "fan.pure": {"type": "air_purifier", "linked_humidity_sensor": "sensor.fan_humidity",
                 "linked_pm25_sensor": "sensor.fan_pm25",
                 "linked_temperature_sensor": "sensor.fan_temperature",
                 "linked_filter_change_indication_binary_sensor": "binary_sensor.filter",
                 "linked_filter_life_level_sensor": "sensor.life"},
    "fan.pure_one": {"type": "air_purifier",
                     "linked_filter_life_level_sensor": "sensor.life_too"},
    "fan.pure_plain": {"type": "air_purifier", "linked_pm25_sensor": "sensor.zero"},
    "fan.one": {"type": "fan"},
    "humidifier.dry": {"linked_humidity_sensor": "sensor.fan_humidity"},
    "humidifier.wet": {"linked_humidity_sensor": "sensor.fan_humidity"},
}


def shown(entity, value, **attributes):
    """A state with the attributes that it had."""
    return state(entity, value, **{**RIG[entity][1], **attributes})


RIG_STEPS = [
    # Alarms.
    *(written(e, to("SecuritySystemTargetState", v))
      for e in ("alarm_control_panel.any", "alarm_control_panel.home") for v in (0, 1, 2, 3, 4)),
    *(shown("alarm_control_panel.any", s) for s in (
        "armed_home", "armed_away", "armed_night", "armed_vacation", "arming", "pending",
        "disarming", "triggered", "armed_custom_bypass", "unknown", "disarmed")),
    # Covers.
    *(step for e in ("cover.garage", "cover.gate")
      for step in (written(e, to("TargetDoorState", 0)), written(e, to("TargetDoorState", 1)),
                   *(shown(e, s) for s in ("opening", "open", "closing", "closed", "stopped")),
                   written(e, to("TargetDoorState", 1)))),
    *(state("binary_sensor.blocked", s) for s in ("off", "on", "unavailable")),
    shown("cover.gate", "open", **{"obstruction-detected": False}),
    *(step for e in ("cover.blind", "cover.door", "cover.window", "cover.garage_position")
      for step in (written(e, to("TargetPosition", 30)),
                   shown(e, "closing", current_position=60),
                   shown(e, "opening", current_position=80),
                   shown(e, "open", current_position=99.9),
                   shown(e, "open", current_position=None))),
    *(step for e in ("cover.shutter", "cover.curtain", "cover.window_basic")
      for step in (*(written(e, to("TargetPosition", v)) for v in (0, 29, 30, 50, 70, 71, 100)),
                   *(shown(e, s) for s in ("opening", "open", "closing", "closed", "unknown")))),
    *(written(e, to("HoldPosition", v)) for e in ("cover.blind", "cover.shutter")
      for v in (True, 1, False)),
    *(written(e, to("TargetHorizontalTiltAngle", v)) for e in ("cover.blind", "cover.slats")
      for v in (-90, -89, 0, 44, 90)),
    written("cover.slats", to("TargetPosition", 50)),
    *(shown("cover.slats", "open", current_tilt_position=t) for t in (0, 50, 77, 100, "x")),
    shown("cover.lost", "open", current_position=10),
    # Fans.
    *(step for e in ("fan.basic", "fan.ceiling", "fan.one", "fan.modes", "fan.pure",
                     "fan.pure_one", "fan.pure_plain")
      for step in (written(e, to("Active", 1)), written(e, to("Active", 0)),
                   written(e, to("Active", True)), shown(e, "off"), shown(e, "on"))),
    *(step for e in ("fan.ceiling", "fan.modes", "fan.pure")
      for step in (written(e, to("Active", 1), to("RotationSpeed", 60)),
                   written(e, to("RotationSpeed", 33.3)),
                   written(e, to("Active", 0), to("RotationSpeed", 0)),
                   *(shown(e, "on", percentage=p) for p in (0, 100, 12, None)),
                   shown(e, "off", percentage=0))),
    written("fan.ceiling", to("SwingMode", 1), to("RotationDirection", 0),
            to("RotationSpeed", 70), to("Active", 1)),
    written("fan.ceiling", to("SwingMode", 0), to("RotationDirection", 1)),
    shown("fan.ceiling", "on", oscillating=False, direction="forward"),
    shown("fan.ceiling", "on", oscillating=None, direction=None),
    written("fan.one", to("TargetFanState", 0)),
    written("fan.one", to("TargetFanState", 1)),
    shown("fan.one", "on", preset_mode=None, percentage=None),
    written("fan.one", to("TargetFanState", 0)),
    *(written(e, to("On", v, nth=n)) for e in ("fan.modes", "fan.pure")
      for n in (0, 1) for v in (True, False)),
    *(shown(e, "on", preset_mode=m) for e in ("fan.modes", "fan.pure", "fan.pure_one")
      for m in ("Sleep!", "Auto", None)),
    *(written(e, to("TargetAirPurifierState", v))
      for e in ("fan.pure", "fan.pure_one", "fan.pure_plain") for v in (1, 0)),
    written("fan.pure", to("Active", 0), to("TargetAirPurifierState", 1)),
    shown("fan.lost", "on", percentage=5),
    # Their sensors.
    *(state(e, s, **RIG[e][1])
      for e in ("sensor.fan_humidity", "sensor.fan_pm25", "sensor.fan_temperature", "sensor.life",
                "sensor.life_too", "sensor.zero")
      for s in ("60.04", "5", "unknown", "unavailable", "x", "0", "150")),
    *(state("binary_sensor.filter", s) for s in ("off", "unavailable", "on")),
    # Humidifiers.
    *(step for e, name in (("humidifier.wet", "RelativeHumidityHumidifierThreshold"),
                           ("humidifier.dry", "RelativeHumidityDehumidifierThreshold"))
      for step in (written(e, to("Active", 1)), written(e, to("Active", False)),
                   *(written(e, to(name, v)) for v in (50, 44.5, 45.5, 10, 95)),
                   written(e, to("Active", 1), to(name, 60),
                           to("TargetHumidifierDehumidifierState", 1)),
                   written(e, to("TargetHumidifierDehumidifierState", 2)),
                   shown(e, "off"), shown(e, "on", humidity=33.3, current_humidity=20),
                   shown(e, "on", humidity=None, current_humidity=None))),
    shown("humidifier.lost", "on"),
    # Equal in Python: the speed stays.
    shown("fan.modes", "on", percentage=60),
    shown("fan.modes", "off", percentage=0, percentage_step=1.0),
    shown("fan.basic", "off", preset_modes=None),
    # Made anew.
    shown("fan.basic", "on", percentage_step=1),
    shown("fan.modes", "on", preset_modes=["a"]),
    shown("fan.modes", "on", preset_modes=None, preset_mode=None),
    shown("humidifier.wet", "on", max_humidity=70),
    shown("cover.blind", "open", supported_features=1 | 2),
    shown("cover.curtain", "open", device_class="garage"),
    {"accessories": True},
    # What is gone can't be asked for its limits.
    {"gone": "humidifier.wet"},
    written("humidifier.wet", to("Active", 0),
            to("RelativeHumidityHumidifierThreshold", 41)),
    written("humidifier.wet", to("Active", 1)),
]

def warm(features, modes=None, low=None, high=None, **more):
    return {"supported_features": features, **({"hvac_modes": modes} if modes else {}),
            "target_temp_low": low, "target_temp_high": high, "temperature": None,
            "current_temperature": 20.5, "min_temp": 7, "max_temp": 35, **more}


def player(cls, features, **more):
    return {**({"device_class": cls} if cls else {}), "supported_features": features, **more}


# A television: all but what it can't do on its own.
TV = 1 | 4 | 8 | 128 | 256 | 1024 | 2048 | 16384
INPUTS = ["HDMI 1", "TV/Tuner", "Net_flix!", "HDMI 1"]
FULL = {"fan_modes": ["Auto", "Low", "medium", "HIGH", "off"], "fan_mode": "medium",
        "swing_modes": ["vertical", "horizontal", "off"], "swing_mode": "off",
        "hvac_action": "heating", "current_humidity": 44, "humidity": 40, "min_humidity": 20,
        "max_humidity": 70}
ROOMS = {
    "climate.dry": ("dry", warm(1, ["dry", "fan_only", "off"], temperature=22)),
    "climate.full": ("heat_cool", warm(
        1 | 2 | 4 | 8 | 32, ["off", "heat", "cool", "heat_cool", "auto", "dry"], 18, 25, **FULL)),
    "climate.fan": ("cool", warm(1 | 8, ["cool", "off"], temperature=30, fan_modes=["on", "auto"],
                                 fan_mode="on")),
    "climate.heat": ("heat", warm(1, ["heat", "off"], temperature=21, min_temp=5.3, max_temp=30)),
    "climate.auto": ("auto", warm(1, ["auto", "off"], temperature=21)),
    "climate.lost": ("unavailable", warm(1, ["heat", "off"])),
    "climate.odd": ("warming", {"supported_features": 1, "hvac_modes": ["warming"]}),
    "climate.old": ("off", {"supported_features": 1, "temperature": 0, "min_temp": 0}),
    "climate.range": ("heat", warm(2, ["heat", "cool", "off"], 18, 26, min_temp=60, max_temp=40)),
    "climate.swing": ("off", warm(1 | 32, ["off", "heat"], swing_modes=["on", "off"],
                                  swing_mode="on")),
    "event.bell": ("2026-06-15T11:00:00.000+00:00", {"device_class": "doorbell"}),
    "binary_sensor.bell": ("on", {}),
    "event.door": ("unknown", {"device_class": "doorbell"}),
    "lock.bell": ("locked", {}),
    "lock.door": ("locked", {}),
    "lock.event": ("unlocked", {}),
    "lock.lonely": ("locked", {}),
    "media_player.all": ("playing", player("speaker", TV | 4096, is_volume_muted=True)),
    "media_player.none": ("idle", player(None, 2)),
    "media_player.power": ("standby", player(None, 128)),
    "media_player.receiver": ("on", player("receiver", 1024 | 2048, source="Many 95",
                                           source_list=[f"Many {i}" for i in range(97)])),
    "media_player.some": ("idle", player(None, TV)),
    "media_player.tv": ("on", player("tv", TV, source="TV/Tuner", source_list=INPUTS,
                                     is_volume_muted=False)),
    "media_player.tv_plain": ("off", player("tv", 128)),
    "media_player.wrong": ("idle", player(None, 128)),
    "remote.hub": ("on", {"supported_features": 4, "current_activity": "Watch: TV",
                          "activity_list": ["Listen", "Watch: TV"]}),
    "water_heater.modes": ("eco", {"supported_features": 1 | 2, "operation_list": ["off", "eco"],
                                   "operation_mode": "eco", "temperature": 45,
                                   "current_temperature": 40.2, "min_temp": 30, "max_temp": 65}),
    "water_heater.plain": ("off", {"supported_features": 1, "temperature": 62,
                                   "current_temperature": None}),
    "water_heater.switch": ("off", {"supported_features": 1 | 8, "temperature": 55}),
}
ROOMS_CONFIG = {
    "lock.bell": {"linked_doorbell_sensor": "binary_sensor.bell"},
    "lock.event": {"linked_doorbell_sensor": "event.bell"},
    "lock.lonely": {"linked_doorbell_sensor": "event.none"},
    "media_player.some": {"feature_list": {"play_pause": {}, "toggle_mute": {}}},
    "media_player.wrong": {"feature_list": {"play_stop": {}}},
}


def now_(entity, value, **attributes):
    return state(entity, value, **{**ROOMS[entity][1], **attributes})


WARMTH = "TargetTemperature"
HEATS, COOLS = "HeatingThresholdTemperature", "CoolingThresholdTemperature"
MODE = "TargetHeatingCoolingState"
CLIMATE_STEPS = [
    *(written(e, to(MODE, v)) for e in (
        "climate.full", "climate.heat", "climate.dry", "climate.auto", "climate.range",
        "climate.old") for v in (0, 1, 2, 3)),
    written("climate.heat", to(MODE, 3), to(WARMTH, 15)),
    written("climate.range", to(MODE, 3), to(WARMTH, 15)),
    written("climate.range", to(MODE, 3), to(WARMTH, 30)),
    now_("climate.heat", "heat", temperature=21.5),
    *(written(e, to(WARMTH, v)) for e in ("climate.heat", "climate.full", "climate.range")
      for v in (22.2, 5, 40, 21)),
    now_("climate.range", "cool"),
    written("climate.range", to(WARMTH, 24)),
    now_("climate.range", "off"),
    written("climate.range", to(WARMTH, 24)),
    *(written(e, to(HEATS, low), to(COOLS, high)) for e in ("climate.full", "climate.range")
      for low, high in ((20, 24), (19.5, 23.5))),
    *(written("climate.full", to(name, v)) for name in (HEATS, COOLS) for v in (17, 28, 12)),
    written("climate.full", to(MODE, 1), to(WARMTH, 21.5), to(HEATS, 20), to("TargetRelativeHumidity", 45)),
    *(now_("climate.full", s, hvac_action=a, current_temperature=t) for s, a, t in (
        ("heat", "preheating", 19.96), ("cool", "cooling", 30), ("dry", "drying", None),
        ("fan_only", "fan", "x"), ("auto", "idle", 21), ("heat_cool", "defrosting", 21.04),
        ("off", "off", -3), ("heat", None, 20), ("strange", "heating", 20),
        ("unknown", "off", 20))),
    now_("climate.full", "heat", current_humidity=51.4, humidity=None),
    now_("climate.full", "heat", current_humidity=None, humidity=33),
    now_("climate.full", "heat_cool", target_temp_low=16.2, target_temp_high=27.7),
    now_("climate.range", "heat", target_temp_low=17.5),
    now_("climate.range", "cool", target_temp_high=29),
    now_("climate.old", "heat", temperature=0),
    now_("climate.lost", "heat", temperature=23),
    # Their fans.
    *(written("climate.full", to("Fan Mode", v)) for v in (0, 20, 33, 34, 50, 67, 100)),
    *(written(e, to("Active", v)) for e in ("climate.full", "climate.fan", "climate.swing")
      for v in (0, 1)),
    *(written(e, to("Fan Auto", v)) for e in ("climate.full", "climate.fan") for v in (1, 0)),
    *(written(e, to("Swing Mode", v)) for e in ("climate.full", "climate.swing") for v in (1, 0)),
    *(now_("climate.full", "heat", fan_mode=f, swing_mode=s) for f, s in (
        ("Low", "vertical"), ("HIGH", "off"), ("Auto", "both"), ("off", None), ("turbo", "on"),
        (None, ""))),
    now_("climate.fan", "off", fan_mode="auto"),
    now_("climate.fan", "cool", fan_mode="auto"),
    # Water heaters.
    *(written(e, to(MODE, v))
      for e in ("water_heater.modes", "water_heater.plain", "water_heater.switch")
      for v in (0, 1)),
    now_("water_heater.modes", "off", operation_mode="off", current_temperature=70),
    written("water_heater.modes", to(MODE, 1)),
    now_("water_heater.modes", "eco", operation_list=["off"], operation_mode=None),
    written("water_heater.modes", to(MODE, 1)),
    *(written("water_heater.modes", to(WARMTH, v)) for v in (50, 48.3, 90)),
    now_("water_heater.switch", "on", temperature=51.2),
    now_("water_heater.plain", "off", temperature=None, current_temperature=12.34),
    # Made anew.
    now_("climate.heat", "heat", max_temp=28),
    now_("climate.fan", "cool", fan_modes=["on"]),
    now_("water_heater.plain", "on", min_temp=20),
    {"accessories": True},
    # Nothing is known of what is gone.
    {"gone": "climate.full"},
    written("climate.full", to(MODE, 1), to(WARMTH, 23), to("Fan Mode", 60)),
    written("climate.full", to(HEATS, 19)),
    written("climate.full", to("Fan Mode", 20)),
]
KEY = "RemoteKey"
MEDIA_STEPS = [
    # Doorbells.
    *(state("binary_sensor.bell", s) for s in ("on", "off", "on", "unavailable", "on")),
    *(state("event.bell", s) for s in (
        "2026-06-15T11:00:00.000+00:00", "2026-06-15T11:01:00.000+00:00", "unavailable",
        "2026-06-15T11:01:00.000+00:00", "unknown", "2026-06-15T11:02:00.000+00:00")),
    state("event.door", "2026-06-15T11:03:00.000+00:00"),
    written("lock.bell", to("LockTargetState", 0)),
    # Players.
    *(written(e, to("On", v, nth=n)) for e, all_ in (
        ("media_player.all", 4), ("media_player.power", 1), ("media_player.some", 2))
      for n in range(all_) for v in (True, False)),
    *(now_("media_player.all", s, is_volume_muted=m) for s, m in (
        ("paused", False), ("off", None), ("playing", True), ("idle", 0), ("standby", 1),
        ("buffering", False), ("None", False), ("unknown", True))),
    # Televisions.
    *(written(e, to("Active", v)) for e in (
        "media_player.tv", "media_player.tv_plain", "media_player.receiver", "remote.hub")
      for v in (1, 0)),
    *(written(e, to("ActiveIdentifier", v)) for e in (
        "media_player.tv", "media_player.receiver", "remote.hub") for v in (0, 1)),
    written("media_player.receiver", to("ActiveIdentifier", 89)),
    *(written("media_player.tv", to(KEY, v)) for v in (*range(12), 15, 13)),
    *(step for s in ("playing", "paused", "off") for step in (
        now_("media_player.tv", s), written("media_player.tv", to(KEY, 11)))),
    *(written(e, to(KEY, v)) for e in ("media_player.tv_plain", "remote.hub") for v in (11, 4)),
    *(written(e, to("Mute", v)) for e in ("media_player.tv", "media_player.receiver")
      for v in (True, False)),
    *(written(e, to("VolumeSelector", v)) for e in ("media_player.tv", "media_player.receiver")
      for v in (0, 1)),
    written("media_player.tv", to("Volume", 35)),
    written("media_player.tv", to("Active", 0, nth=1)),
    *(now_("media_player.tv", "on", source=s, is_volume_muted=m) for s, m in (
        ("HDMI 1", True), ("Net_flix!", False), ("Other", False), (None, None), ("TV/Tuner", 1))),
    *(now_("media_player.receiver", s, source=i) for s, i in (
        ("on", "Many 3"), ("standby", "Many 92"), ("on", "Many 89"))),
    *(now_("remote.hub", s, current_activity=a) for s, a in (
        ("on", "Listen"), ("off", None), ("on", "Watch: TV"))),
    # One request, in order.
    written("media_player.tv", to("Active", 1), to(KEY, 4), to("Mute", True)),
    # It keeps what it could do when it was made.
    now_("media_player.tv_plain", "unavailable"),
    now_("media_player.tv_plain", "on", supported_features=128 | 1 | 16384),
    written("media_player.tv_plain", to(KEY, 11)),
    # Inputs that change while it is away: it is made with the old ones.
    now_("media_player.tv", "unavailable"),
    now_("media_player.tv", "on", source="New", source_list=["New", "HDMI 1"]),
    written("media_player.tv", to("ActiveIdentifier", 0)),
    # Made anew.
    now_("media_player.tv", "on", source="New", source_list=["New", "HDMI 2"]),
    now_("remote.hub", "on", activity_list=["One"]),
    now_("media_player.all", "playing", source_list=["Not", "looked", "at"]),
    {"accessories": True},
    # Whether what is gone plays can't be told.
    {"gone": "media_player.tv"},
    written("media_player.tv", to(KEY, 11), to(KEY, 4)),
    written("media_player.tv", to(KEY, 4), to(KEY, 11)),
    written("media_player.tv", to(KEY, 11), to("Mute", False)),
    written("media_player.tv", to(KEY, 4)),
]


def rooms(name, port, domains, steps, **more):
    """With the types that are best alone."""
    return {
        "entry": {
            "title": f"{name}:{port}",
            "data": {"name": name, "port": port},
            "options": {"mode": "bridge", "entity_config": ROOMS_CONFIG,
                        "filter": {**INCLUDE, "include_domains": domains}},
        },
        "states": ROOMS,
        "steps": steps,
        **more,
    }


INCLUDE = {"include_domains": [], "include_entities": [], "include_entity_globs": [],
           "exclude_domains": [], "exclude_entities": [], "exclude_entity_globs": []}
RUNS = {
    "house": {
        "entry": {
            "title": "HASS Bridge:21064",
            "data": {"name": "HASS Bridge", "port": 21064},
            "options": {
                "mode": "bridge",
                "filter": {**INCLUDE,
                           "include_domains": sorted({e.split(".")[0] for e in HOUSE}),
                           "include_entities": ["sensor.named"],
                           "exclude_entities": ["binary_sensor.watch_charging",
                                                "sensor.watch_battery"]},
                "entity_config": CONFIG,
            },
        },
        "states": HOUSE,
        "steps": STEPS,
    },
    "gate": {
        "entry": {
            "title": "Gate:21065",
            "data": {"name": "Gate", "port": 21065, "exclude_accessory_mode": True},
            "options": {"mode": "accessory",
                        "filter": {**INCLUDE, "include_entities": ["lock.gate"]}},
        },
        "states": HOUSE,
        "steps": [state("lock.gate", "unavailable"), {"read": [["lock.gate", "LockTargetState"]]},
                  state("lock.gate", "unlocked"), written("lock.gate", to("LockTargetState", 1)),
                  {"accessories": True}],
    },
    "rig": {
        "entry": {
            "title": "Rig:21067",
            "data": {"name": "Rig", "port": 21067, "exclude_accessory_mode": True},
            "options": {"mode": "bridge", "entity_config": RIG_CONFIG,
                        "filter": {**INCLUDE, "include_domains": [
                            "alarm_control_panel", "cover", "fan", "humidifier"]}},
        },
        "states": RIG,
        "steps": RIG_STEPS,
    },
    "climate": rooms("Warm", 21068, ["climate", "water_heater"], CLIMATE_STEPS),
    # The same numbers, but they are °F.
    "climate_us": rooms("Warm", 21069, ["climate", "water_heater"], [
        now_("climate.heat", "heat", temperature=70, current_temperature=68.5, min_temp=45,
             max_temp=95),
        *(written(e, to(WARMTH, v)) for e in ("climate.heat", "water_heater.switch")
          for v in (22.2, 21, 45)),
        now_("climate.full", "heat_cool", target_temp_low=66, target_temp_high=77),
        written("climate.full", to(HEATS, 20), to(COOLS, 24.5)),
        now_("water_heater.switch", "on", temperature=122, current_temperature=110),
        {"accessories": True},
    ], units="us_customary"),
    "media": rooms("Media", 21070, ["lock", "media_player", "remote"], MEDIA_STEPS),
    "without_locks": {
        "entry": {
            "title": "Some",
            "data": {"name": "Some", "port": 21066, "exclude_accessory_mode": True},
            "options": {"filter": {**INCLUDE,
                                   "include_domains": ["lock", "media_player", "remote"],
                                   "include_entity_globs": ["sensor.temp_*"]}},
        },
        "states": {**HOUSE, **ROOMS},
        "steps": [],
    },
}


def config_entry(hass, domain, entry_id, title="", data=None, options=None):
    from homeassistant.config_entries import ConfigEntry

    entry = ConfigEntry(
        version=1, minor_version=1, domain=domain, title=title, data=data or {}, source="user",
        options=options or {}, unique_id=None, discovery_keys={}, subentries_data=(),
        entry_id=entry_id)
    hass.config_entries._entries[entry_id] = entry
    return entry


async def registries(hass):
    from homeassistant.helpers import device_registry as dr, entity_registry as er
    from homeassistant.helpers.json import json_bytes

    entry = config_entry(hass, "hue", "hue-entry")
    devices, entities = dr.async_get(hass), er.async_get(hass)

    def device(name, **more):
        return devices.async_get_or_create(
            config_entry_id=entry.entry_id, identifiers={("hue", name)}, name=name, **more).id

    watch = device("watch", manufacturer="Acme " * 20, model="W_1", sw_version="v1.2.3-beta 4",
                   hw_version="7")
    lamp = device("lamp", model="Bulb", sw_version="garbage")

    def row(entity_id, unique, device=None, platform="hue", cls=None, **more):
        domain, name = entity_id.split(".")
        got = entities.async_get_or_create(
            domain, platform, unique, suggested_object_id=name, config_entry=entry,
            device_id=device, original_device_class=cls, **more)
        assert got.entity_id == entity_id, got

    row("sensor.watch", "w-t", watch, cls="temperature")
    row("sensor.watch_battery", "w-b", watch, cls="battery")
    row("binary_sensor.watch_charging", "w-c", watch, cls="battery_charging")
    row("light.color", "l-1", lamp)
    row("light.tunable", "l-2", platform="tuya")
    row("switch.plain", "s-1", platform="not_an_integration")
    air = device("air")
    row("fan.linked", "f", air)
    row("sensor.fan_humidity", "f-h", air, cls="humidity")
    row("sensor.fan_pm25", "f-p", air, cls="pm25")
    row("sensor.fan_temperature", "f-t", air, cls="temperature")
    door = device("door")
    row("lock.door", "d-l", door)
    row("event.door", "d-e", door, cls="doorbell")
    row("sensor.diagnostic", "d", entity_category=er.EntityCategory.DIAGNOSTIC)
    row("sensor.hidden", "h", hidden_by=er.RegistryEntryHider.USER)
    row("sensor.named", "n", entity_category=er.EntityCategory.DIAGNOSTIC)
    ids = {}

    def fixed(value, key=None):
        """Without random ids and the time."""
        if isinstance(value, dict):
            return {k: fixed(v, k) for k, v in value.items()}
        if isinstance(value, list):
            return [fixed(v) for v in value]
        if key in ("id", "device_id") and value:
            return ids.setdefault(value, f"id-{len(ids)}")
        return NOW.isoformat() if key in ("created_at", "modified_at") else value

    return fixed({
        "devices": json.loads(json_bytes(devices._data_to_save())),
        "entities": json.loads(json_bytes(entities._data_to_save())),
    })


async def bridge(name, plan):
    from homeassistant import bootstrap, core, loader
    from homeassistant.components import homekit
    from homeassistant.components.homekit import const, type_lights, type_switches
    from homeassistant.config_entries import ConfigEntries
    from homeassistant.helpers import device_registry as dr
    from homeassistant.util import unit_system

    out = {"entry": {"entry_id": "bridge", "domain": "homekit", **plan["entry"]}}
    later = []

    def call_later(hass, delay, action):
        item = [action]
        later.append(item)
        return item.clear

    with tempfile.TemporaryDirectory() as tmp:
        hass = core.HomeAssistant(tmp)
        hass.config.skip_pip = True
        await hass.config.async_load()
        loader.async_setup(hass)
        hass.config_entries = ConfigEntries(hass, {})
        await hass.config_entries.async_initialize()
        await bootstrap.async_load_base_functionality(hass)
        hass.set_state(core.CoreState.running)
        if units := plan.get("units"):
            out["units"] = units
            hass.config.units = unit_system.get_unit_system(units)
        hass.data[homekit.PERSIST_LOCK_DATA] = asyncio.Lock()
        out["registries"] = await registries(hass)
        states = sorted(plan["states"].items())
        for entity, (value, attributes) in states:
            hass.states.async_set(entity, value, attributes)
        out["states"] = [[e, s, a] for e, (s, a) in states]
        calls = []

        async def called(call):
            pass

        for domain in ("switch", "automation", "input_boolean", "remote", "light"):
            for service in ("turn_on", "turn_off"):
                hass.services.async_register(domain, service, called)
        for domain, *services in (
            ("vacuum", "start", "return_to_base", "turn_on", "turn_off"),
            ("lawn_mower", "start_mowing", "dock"), ("button", "press"),
            ("input_button", "press"), ("scene", "turn_on"), ("script", "tidy"),
            ("valve", "open_valve", "close_valve"), ("input_number", "set_value"),
            ("select", "select_option"), ("input_select", "select_option"),
            ("lock", "lock", "unlock"),
            ("alarm_control_panel", "alarm_arm_home", "alarm_arm_away", "alarm_arm_night",
             "alarm_disarm"),
            ("cover", "open_cover", "close_cover", "stop_cover", "set_cover_position",
             "set_cover_tilt_position"),
            ("fan", "turn_on", "turn_off", "set_percentage", "set_preset_mode", "oscillate",
             "set_direction"),
            ("humidifier", "turn_on", "turn_off", "set_humidity"),
            ("climate", "set_hvac_mode", "set_temperature", "set_humidity", "set_fan_mode",
             "set_swing_mode"),
            ("water_heater", "turn_on", "turn_off", "set_operation_mode", "set_temperature"),
            ("media_player", "turn_on", "turn_off", "media_play", "media_pause", "media_stop",
             "media_play_pause", "volume_mute", "volume_up", "volume_down", "volume_set",
             "select_source")):
            for service in services:
                hass.services.async_register(domain, service, called)
        contexts = {}

        @core.callback
        def heard(event):
            context = contexts.setdefault(event.context.id, len(contexts))
            data = {k: v for k, v in event.data.items()}
            calls.append([event.event_type, context, data])

        hass.bus.async_listen(core.EVENT_CALL_SERVICE, heard)
        hass.bus.async_listen(const.EVENT_HOMEKIT_CHANGED, heard)
        hass.bus.async_listen(const.EVENT_HOMEKIT_TV_REMOTE_KEY_PRESSED, heard)

        entry = plan["entry"]
        config_entry(hass, "homekit", "bridge", **entry)
        data, options = entry["data"], entry["options"]
        with (
            patch.object(type_switches, "async_call_later", call_later),
            patch.object(type_lights, "async_call_later", call_later),
            patch("homeassistant.util.dt.utcnow", lambda: NOW),
            patch.object(homekit.zeroconf, "async_get_async_instance", AsyncMock()),
            patch.object(homekit, "async_show_setup_message"),
            patch("pyhap.accessory_driver.AccessoryDriver.async_start", AsyncMock()),
            patch("pyhap.accessory_driver.AccessoryDriver.async_update_advertisement"),
            patch("pyhap.accessory_driver.AccessoryDriver.async_persist"),
            patch("pyhap.accessory_driver.AccessoryDriver.persist"),
            patch("pyhap.util.generate_mac", lambda: "AA:BB:CC:DD:EE:FF"),
        ):
            it = homekit.HomeKit(
                hass, data["name"], data["port"], "127.0.0.1",
                homekit.FILTER_SCHEMA(options["filter"]),
                data.get("exclude_accessory_mode", False), dict(options.get("entity_config", {})),
                options.get("mode", "bridge"), ["127.0.0.1"], "bridge", entry["title"])
            # Its config is the entry's: a copy is written out.
            out["entry"] = json.loads(json.dumps(out["entry"]))
            await it.async_start()
            driver = it.driver
            row = dr.async_get(hass).async_get_device({("homekit", "bridge", "homekit.bridge")})
            keep = ("connections", "entry_type", "identifiers", "manufacturer", "model", "name")
            row = json.loads(json.dumps(row.dict_repr))
            out["device"] = {k: v for k, v in row.items() if k in keep}
            driver.state.set_accessories_hash(driver.accessories_hash)
            news = {"own": {}, "news": {}}

            def publish(data, sender=None, immediate=False):
                said = [data["aid"], data["iid"]]
                for who in news:
                    if who == "news" or sender is None:
                        news[who][tuple(said)] = [*said, data["value"], immediate]

            driver.publish = publish
            for accessory in getattr(driver.accessory, "accessories", {}).values():
                accessory.run()
            if not it.bridge:
                driver.accessory.run()
            await hass.async_block_till_done()

            def all_():
                got = driver.get_accessories()
                return json.loads(json.dumps(got["accessories"]))

            out["accessories"] = all_()
            out["hash"] = driver.state.accessories_hash
            out["version"] = driver.state.config_version
            out["aids"] = dict(it.aid_storage.allocations)
            out["iids"] = json.loads(json.dumps(it.iid_storage.allocations))
            for who in news.values():
                who.clear()

            def find(entity, char, nth=0):
                all_accs = it.bridge.accessories.values() if it.bridge else [driver.accessory]
                acc = next(a for a in all_accs if a.entity_id == entity)
                found = [c for s in acc.services for c in s.characteristics
                         if c.display_name == char and s.display_name != "AccessoryInformation"]
                return acc.aid, acc.iid_manager.get_iid(found[nth])

            steps = []
            for step in plan["steps"]:
                step = dict(step)
                answer = None
                if "state" in step:
                    entity, value, attributes = step["state"]
                    hass.states.async_set(entity, value, attributes)
                elif "gone" in step:
                    hass.states.async_remove(step["gone"])
                elif "due" in step:
                    ready, later[:] = [i[0] for i in later if i], []
                    for action in ready:
                        action(NOW)
                elif "read" in step:
                    ids = [find(*what) for what in step["read"]]
                    ids = step["read"] = [f"{a}.{i}" for a, i in ids]
                    answer = driver.get_characteristics(ids)
                elif "prepare" in step:
                    answer = driver.prepare(step["prepare"], "own")
                elif "write" in step:
                    sent = []
                    for one in step["write"]:
                        aid, iid = find(one["entity"], one["char"], one.get("nth", 0))
                        rest = {k: v for k, v in one.items() if k in ("value", "ev")}
                        sent.append({"aid": aid, "iid": iid, **rest})
                    step["write"] = {"characteristics": sent}
                    if "pid" in step:
                        step["write"]["pid"] = step.pop("pid")
                    answer = driver.set_characteristics(step["write"], "own")
                else:
                    answer = all_()
                await hass.async_block_till_done()
                step["answer"] = json.loads(json.dumps(answer))
                for who, said in news.items():
                    step[who] = json.loads(json.dumps(list(said.values())))
                    said.clear()
                step["calls"] = json.loads(json.dumps(calls))
                calls.clear()
                step["version"] = driver.state.config_version
                steps.append({k: v for k, v in step.items() if v != []})
            out["steps"] = steps
        await hass.async_stop(force=True)
    OUT.mkdir(exist_ok=True)
    text = json.dumps(out, ensure_ascii=False, sort_keys=True, indent=1)
    (OUT / f"{name}.json").write_text(text + "\n")
    print(f"wrote {OUT / name}.json: {len(out['accessories'])} accessories")


async def main():
    for name, plan in RUNS.items():
        await bridge(name, plan)


if __name__ == "__main__":
    check_versions()
    served()
    asyncio.run(main())
