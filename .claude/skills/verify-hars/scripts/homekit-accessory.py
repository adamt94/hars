#!/usr/bin/env python3
"""A HomeKit bridge on 127.0.0.1, for `features/homekit.md` and `scripts/perf.sh`.

    homekit-accessory.py PORT CONFIG

Needs HAP-python 5.0.0 (`pip install HAP-python==5.0.0`), which is the
accessory's side of the protocol. It is paired from the start with a
made-up controller, and writes a `homekit_controller` entry with that
controller's keys to CONFIG/.storage/core.config_entries (a new or an empty
config directory). Nothing is advertised: no mDNS is sent.

It has a plug (its load is always in use), a lamp with brightness and
colours, a thermometer with a humidity sensor and a battery, a thermostat, a
blind (which is where it is told to go at once) and a button. Commands are
printed as they come. The warmth goes up by a tenth with each line read from
standard input; a line with a number sets it, and `press` presses the button.
"""

import asyncio
import json
import pathlib
import sys
import threading
import uuid
from unittest import mock

from cryptography.hazmat.primitives.asymmetric import ed25519
from pyhap.accessory import Accessory, Bridge
from pyhap.accessory_driver import AccessoryDriver
from pyhap.const import (
    CATEGORY_LIGHTBULB, CATEGORY_OUTLET, CATEGORY_PROGRAMMABLE_SWITCH, CATEGORY_SENSOR,
    CATEGORY_THERMOSTAT, CATEGORY_WINDOW_COVERING,
)

CONTROLLER = uuid.UUID("00000000-0000-4000-8000-000000000001")
MAC = "02:00:5E:10:00:01"


def entry(port, accessory_key, controller_key):
    data = {
        "AccessoryPairingID": MAC,
        "AccessoryLTPK": accessory_key.public_key().public_bytes_raw().hex(),
        "iOSPairingId": str(CONTROLLER),
        "iOSDeviceLTSK": controller_key.private_bytes_raw().hex(),
        "iOSDeviceLTPK": controller_key.public_key().public_bytes_raw().hex(),
        "AccessoryIP": "127.0.0.1",
        "AccessoryIPs": ["127.0.0.1"],
        "AccessoryPort": port,
        "Connection": "IP",
    }
    return {
        "created_at": "2026-06-01T00:00:00.000000+00:00", "data": data, "disabled_by": None,
        "discovery_keys": {}, "domain": "homekit_controller", "entry_id": "01HOMEKITSTANDIN0000000001",
        "minor_version": 1, "modified_at": "2026-06-01T00:00:00.000000+00:00", "options": {},
        "pref_disable_new_entities": False, "pref_disable_polling": False, "source": "zeroconf",
        "subentries": [], "title": "Stand-in Bridge", "unique_id": MAC.lower(), "version": 1,
    }


def printed(name):
    return lambda values: print(name, json.dumps(values), flush=True)


def main():
    port, config = int(sys.argv[1]), pathlib.Path(sys.argv[2])
    accessory_key = ed25519.Ed25519PrivateKey.from_private_bytes(bytes(range(32)))
    controller_key = ed25519.Ed25519PrivateKey.from_private_bytes(bytes(range(32, 64)))
    store = config / ".storage/core.config_entries"
    store.parent.mkdir(parents=True, exist_ok=True)
    if not store.exists():
        store.write_text(json.dumps({
            "version": 1, "minor_version": 5, "key": "core.config_entries",
            "data": {"entries": [entry(port, accessory_key, controller_key)]},
        }))

    loop = asyncio.new_event_loop()
    asyncio.set_event_loop(loop)
    driver = AccessoryDriver(
        address="127.0.0.1", port=port, mac=MAC, loop=loop, persist_file=str(config / "accessory.state"),
        async_zeroconf_instance=mock.AsyncMock(),
    )
    driver.state.private_key = accessory_key
    driver.state.public_key = accessory_key.public_key()
    public = controller_key.public_key().public_bytes_raw()
    driver.state.add_paired_client(str(CONTROLLER).encode(), public, b"\x01")

    bridge = Bridge(driver, "Stand-in Bridge")
    plug = Accessory(driver, "Plug", aid=2)
    plug.category = CATEGORY_OUTLET
    outlet = plug.add_preload_service("Outlet")
    outlet.configure_char("OutletInUse", value=True)
    outlet.setter_callback = printed("plug")
    lamp = Accessory(driver, "Lamp", aid=3)
    lamp.category = CATEGORY_LIGHTBULB
    lamp.add_preload_service(
        "Lightbulb", chars=["Brightness", "Hue", "Saturation"]).setter_callback = printed("lamp")
    room = Accessory(driver, "Room", aid=4)
    room.category = CATEGORY_SENSOR
    warmth = room.add_preload_service("TemperatureSensor").configure_char("CurrentTemperature", value=20.5)
    room.add_preload_service("HumiditySensor").configure_char("CurrentRelativeHumidity", value=48)
    battery = room.add_preload_service("BatteryService")
    battery.configure_char("BatteryLevel", value=83)
    heating = Accessory(driver, "Heating", aid=5)
    heating.category = CATEGORY_THERMOSTAT
    thermostat = heating.add_preload_service("Thermostat")
    thermostat.configure_char("CurrentTemperature", value=19.5)
    thermostat.configure_char("TargetTemperature", value=21)
    thermostat.setter_callback = printed("heating")
    blind = Accessory(driver, "Blind", aid=6)
    blind.category = CATEGORY_WINDOW_COVERING
    covering = blind.add_preload_service("WindowCovering")
    position = covering.configure_char("CurrentPosition", value=0)
    covering.configure_char("PositionState", value=2)
    covering.configure_char("TargetPosition", setter_callback=position.set_value)
    covering.setter_callback = printed("blind")
    remote = Accessory(driver, "Remote", aid=7)
    remote.category = CATEGORY_PROGRAMMABLE_SWITCH
    press = remote.add_preload_service("StatelessProgrammableSwitch").get_characteristic("ProgrammableSwitchEvent")
    for accessory in (plug, lamp, room, heating, blind, remote):
        bridge.add_accessory(accessory)
    driver.add_accessory(bridge)

    def warmer():
        for line in sys.stdin:
            if line.strip() == "press":
                loop.call_soon_threadsafe(press.set_value, 0)
                continue
            value = float(line) if line.strip() else round(warmth.value + 0.1, 1)
            loop.call_soon_threadsafe(warmth.set_value, value)

    threading.Thread(target=warmer, daemon=True).start()
    loop.run_until_complete(driver.async_start())
    print(f"HomeKit bridge on 127.0.0.1:{port}", flush=True)
    loop.run_forever()


if __name__ == "__main__":
    main()
