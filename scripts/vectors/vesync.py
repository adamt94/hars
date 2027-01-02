"""Generate the VeSync purifier vectors with HA 2026.6.1 and pyvesync 3.4.2.

    python -I scripts/vectors/vesync.py

Writes `scripts/vectors/vesync.json`. Runs HA's `components/vesync` fan,
sensor and switch entities on pyvesync's own devices. Only VeSync's cloud is
faked: the replies follow pyvesync's sanitised test data, with made-up ids.
"""

import asyncio
import json
from importlib.metadata import version
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import patch

from homeassistant.components.vesync import fan, sensor, switch
from homeassistant.const import __version__
from homeassistant.exceptions import HomeAssistantError
from pyvesync import VeSync

assert __version__ == "2026.6.1"
assert version("pyvesync") == "3.4.2"

COMPONENT = Path(fan.__file__).parent
STRINGS = json.loads((COMPONENT / "strings.json").read_text())["entity"]
CLASS_NAMES = json.loads(
    (COMPONENT.parent / "sensor/strings.json").read_text()
)["entity_component"]
STATE = (
    "connection_status device_status mode fan_level filter_life air_quality_string "
    "pm1 pm10 pm25 display_status display_set_status child_lock nightlight_status "
    "active_time"
).split()
METHODS = (
    "turn_on turn_off set_manual_mode set_auto_mode set_sleep_mode set_turbo_mode "
    "set_pet_mode set_fan_speed toggle_display toggle_child_lock"
).split()


def core(**changes):
    return {
        "enabled": True,
        "filter_life": 80,
        "mode": "manual",
        "level": 1,
        "air_quality": 1,
        "air_quality_value": 3,
        "display": True,
        "child_lock": False,
        "configuration": {
            "display": True,
            "display_forever": True,
            "auto_preference": {"type": "default", "room_size": 0},
        },
        "extension": {"schedule_count": 0, "timer_remain": 0},
        "device_error_code": 0,
        **changes,
    }


CORE_200S = core(night_light="dim")
del CORE_200S["air_quality"], CORE_200S["air_quality_value"]
EVEREST = {
    "fanRotateAngle": 45,
    "filterOpenState": 0,
    "powerSwitch": 1,
    "filterLifePercent": 80,
    "workMode": "turbo",
    "manualSpeedLevel": 2,
    "fanSpeedLevel": 3,
    "AQLevel": 2,
    "AQPercent": 75,
    "PM25": 3,
    "PM1": 10,
    "PM10": 5,
    "screenState": 1,
    "childLockSwitch": 1,
    "screenSwitch": 1,
    "lightDetectionSwitch": 0,
    "environmentLightState": 1,
    "autoPreference": {"autoPreferenceType": "default", "roomSize": 0},
    "routine": {"routineType": "normal", "runSeconds": 0},
    "scheduleCount": 0,
    "timerRemain": 0,
    "efficientModeTimeRemain": 0,
    "ecoModeRunTime": 0,
    "errorCode": 0,
}
OFFLINE = None
CASES = {
    "manual": ("LAP-C601S-WEU", core()),
    "top_speed": ("LAP-C601S-WEU", core(level=4, child_lock=True)),
    "auto": ("LAP-C601S-WEU", core(mode="auto", level=2, air_quality=4)),
    "sleep": ("LAP-C601S-WEU", core(mode="sleep", display=False)),
    "off": ("LAP-C601S-WEU", core(enabled=False, level=0, filter_life=0)),
    "offline": ("LAP-C601S-WEU", OFFLINE),
    "night_light": ("Core200S", CORE_200S),
    "particles": ("LAP-EL551S-WUS", EVEREST),
}
CALLS = [
    ("fan", "turn_on", {}),
    ("fan", "turn_on", {"percentage": 50}),
    ("fan", "turn_on", {"preset_mode": "auto"}),
    ("fan", "turn_off", {}),
    *(("fan", "set_percentage", {"percentage": p}) for p in (0, 1, 25, 26, 75, 100)),
    ("fan", "set_preset_mode", {"preset_mode": "auto"}),
    ("fan", "set_preset_mode", {"preset_mode": "sleep"}),
    *(
        (key, service, {})
        for key in ("display", "child_lock")
        for service in ("turn_on", "turn_off")
    ),
]


class Cloud:
    """Answers pyvesync in place of VeSync, and keeps what it was sent."""

    def __init__(self, model, details):
        self.model = model
        self.details = details
        self.requests = []
        self.refuse = False

    async def call(self, api, method, json_object=None, headers=None, device=None):
        if api.endswith("/devices"):
            item = {
                "deviceRegion": "EU",
                "isOwner": True,
                "deviceName": "Bedroom purifier",
                "cid": "fake-cid",
                "connectionType": "WiFi+BTOnboarding+BTNotify",
                "deviceType": self.model,
                "type": "wifi-air",
                "configModule": "fake-module",
                "uuid": "fake-uuid",
                "macID": "02:00:00:00:00:01",
                "deviceStatus": "on",
                "connectionStatus": "online",
            }
            result = {"total": 1, "pageSize": 100, "pageNo": 1, "list": [item]}
            return {"code": 0, "msg": "ok", "traceId": "0", "result": result}, 200
        body = json_object if isinstance(json_object, dict) else json_object.to_dict()
        payload = body["payload"]
        if payload["method"] == "getPurifierStatus":
            if self.details is OFFLINE:
                return {"code": -11300030, "msg": "device offline", "traceId": "0"}, 200
            result = self.details
        else:
            self.requests.append([payload["method"], payload["data"]])
            if self.refuse:
                return {"code": -11300030, "msg": "device offline", "traceId": "0"}, 200
            result = {}
        result = {"code": 0, "traceId": "0", "result": result}
        return {"code": 0, "msg": "ok", "traceId": "0", "result": result}, 200


async def build(model, details):
    cloud = Cloud(model, details)

    class Manager(VeSync):
        async def async_call_api(self, *args, **kwargs):
            return await cloud.call(*args, **kwargs)

    manager = Manager("user@example.com", "fake-password")
    manager.auth._token = "fake-token"
    manager.auth._account_id = "fake-account"
    manager.enabled = True
    await manager.update()
    (device,) = manager.devices.air_purifiers
    coordinator = NS(last_update_success=True, manager=manager)
    found = []

    def add(new, update_before_add=False):
        found.extend(new)

    for platform in (fan, sensor, switch):
        platform._setup_entities([device], add, coordinator)
    return cloud, device, found


def plain(value):
    return json.loads(json.dumps(value, default=str))


def describe(entity):
    domain = type(entity).__module__.rsplit(".", 1)[-1]
    row = {"domain": domain, "unique_id": entity.unique_id}
    if domain == "fan":
        row["registration"] = {
            "supported_features": int(entity.supported_features),
            "speed_count": entity.speed_count,
            "preset_modes": entity.preset_modes,
        }
    else:
        desc = entity.entity_description
        name = (
            STRINGS[domain][desc.translation_key]["name"]
            if desc.translation_key
            else CLASS_NAMES[desc.device_class]["name"]
        )
        row["registration"] = {
            key: value
            for key, value in {
                "name": name,
                "device_class": desc.device_class,
                "unit_of_measurement": getattr(
                    desc, "native_unit_of_measurement", None
                ),
                "state_class": getattr(desc, "state_class", None),
                "entity_category": desc.entity_category,
            }.items()
            if value is not None
        }
    row["state"], row["attributes"] = reading(entity, domain)
    return row


def reading(entity, domain):
    if not entity.available:
        return "unavailable", {}
    if domain == "sensor":
        value = entity.native_value
        return ("unknown" if value is None else str(value)), {}
    if domain == "switch":
        return ("on" if entity.is_on else "off"), {}
    attributes = {**entity.state_attributes, **entity.extra_state_attributes}
    # The host works these out from the registration.
    attributes.pop("percentage_step")
    return entity.state, attributes


def snapshot(device):
    return {name: getattr(device.state, name, None) for name in STATE}


def watch(device, log):
    """Record the library calls HA makes, not the ones they make in turn."""
    depth = 0

    def wrap(name, method):
        async def call(_, *args):
            nonlocal depth
            if not depth:
                log.append([name, *args])
            depth += 1
            try:
                return await method(*args)
            finally:
                depth -= 1

        return call

    return [
        patch.object(type(device), name, wrap(name, getattr(device, name)))
        for name in METHODS
        if hasattr(device, name)
    ]


async def command(case, target, service, data, refuse=False):
    cloud, device, found = await build(*CASES[case])
    suffix = "fake-cid" if target == "fan" else f"fake-cid-{target}"
    (entity,) = (e for e in found if e.unique_id == suffix)
    entity.async_write_ha_state = lambda: None
    cloud.refuse = refuse
    calls = []
    patches = watch(device, calls)
    for item in patches:
        item.start()
    failed = False
    try:
        await getattr(entity, f"async_{service}")(**data)
    except HomeAssistantError:
        failed = True
    finally:
        for item in patches:
            item.stop()
    domain = "fan" if target == "fan" else "switch"
    state, attributes = reading(entity, domain)
    return plain(
        {
            "case": case,
            "unique_id": suffix,
            "domain": domain,
            "service": service,
            "data": data,
            "refused": refuse,
            "failed": failed,
            "calls": calls,
            "requests": cloud.requests,
            "state": state,
            "attributes": attributes,
        }
    )


async def main():
    cases = {}
    for name, (model, details) in CASES.items():
        _, device, found = await build(model, details)
        cases[name] = plain(
            {
                "reply": details,
                "device": {
                    "cid": device.cid,
                    "sub_device_no": device.sub_device_no,
                    "device_name": device.device_name,
                    "device_type": device.device_type,
                    "current_firm_version": device.current_firm_version,
                    "modes": list(device.modes),
                    "fan_levels": list(device.fan_levels),
                    "state": snapshot(device),
                },
                "entities": [describe(entity) for entity in found],
            }
        )
    commands = [
        await command(case, *call) for case in ("manual", "auto", "off") for call in CALLS
    ]
    for call in (CALLS[0], CALLS[3], CALLS[8], CALLS[11], CALLS[12]):
        commands.append(await command("manual", *call, refuse=True))
    commands.append(
        await command("particles", "fan", "set_preset_mode", {"preset_mode": "turbo"})
    )
    path = Path(__file__).with_name("vesync.json")
    path.write_text(
        json.dumps({"cases": cases, "commands": commands}, indent=1, ensure_ascii=False)
        + "\n"
    )


if __name__ == "__main__":
    asyncio.run(main())
