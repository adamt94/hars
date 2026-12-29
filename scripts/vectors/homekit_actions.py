#!/usr/bin/env python3
"""Vectors for the actions of the HomeKit Bridge.

    .venv-homekit/bin/python -I scripts/vectors/homekit_actions.py
    cargo test -p ha-integrations --features homekit homekit::

Calls `homekit.reset_accessory`, `homekit.unpair` and `homekit.reload` of
Home Assistant 2026.6.1 on HAP-python 5.0.0, for a bridge and for an
accessory by itself. Nothing reaches the network: the server and its
announcement are left out. It writes
crates/ha-integrations/src/homekit/vectors/actions.json: for each of `RUNS`
the entry, the states it starts with, and for each step

- `error`: what the action raised, if it did;
- `told`: each time the announcement changed, the accessories by entity in
  their order, how much the version (`c#`) went up in all, and whether it is
  paired;
- `shown`: how often the code was shown;
- `slept`: how long the action waited.

Run it twice: the output must not change.
"""

import asyncio
import importlib.metadata
import json
import pathlib
import tempfile
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch
from uuid import UUID

PINNED = {"homeassistant": "2026.6.1", "HAP-python": "5.0.0"}
OUT = (pathlib.Path(__file__).resolve().parents[2]
       / "crates/ha-integrations/src/homekit/vectors/actions.json")
STATES = {"switch.lamp": "off", "switch.other": "on", "switch.third": "off", "sun.sun": "x"}


def call(service, **data):
    return {"call": service, "data": data}


def reset(entities, **more):
    return {**call("reset_accessory", entity_id=entities), **more}


PAIR = {"pair": True}
UNPAIR = call("unpair", device_id=["bridge"])
RUNS = {
    "bridge": [
        reset("switch.lamp"),
        reset("switch.third, switch.LAMP"),
        reset(["switch.none", "sun.sun"]),
        reset(["switch.none", "switch.other", "switch.other"]),
        # It goes while the bridge waits.
        reset(["switch.other", "switch.lamp"], gone="switch.other"),
        reset("switch.other"),
        reset("all"),
        reset("nonsense"),
        reset([]),
        call("reset_accessory"),
        PAIR, UNPAIR, UNPAIR,
        call("unpair", device_id="bridge"),
        call("unpair", device_id=["none such"]),
        call("unpair", device_id=["other"]),
        call("unpair", device_id=[1]),
        call("unpair", device_id=[]),
        call("unpair"),
        call("unpair", area_id=["x"], device_id=["bridge"]),
        call("reload", more=1),
        call("reload"),
    ],
    "accessory": [
        reset("switch.lamp"), reset("switch.other"), PAIR, UNPAIR,
        reset("switch.lamp", gone="switch.lamp"),
    ],
}


def check_versions():
    for name, version in PINNED.items():
        got = importlib.metadata.version(name)
        assert got == version, f"{name} is {got}, not {version}"


async def run(mode, steps):
    import voluptuous as vol
    from homeassistant import bootstrap, core, loader
    from homeassistant.components import homekit
    from homeassistant.config_entries import ConfigEntries, ConfigEntry
    from homeassistant.exceptions import HomeAssistantError
    from homeassistant.helpers import device_registry as dr

    with tempfile.TemporaryDirectory() as tmp:
        hass = core.HomeAssistant(tmp)
        hass.config.skip_pip = True
        await hass.config.async_load()
        loader.async_setup(hass)
        hass.config_entries = ConfigEntries(hass, {})
        await hass.config_entries.async_initialize()
        await bootstrap.async_load_base_functionality(hass)
        hass.set_state(core.CoreState.running)
        hass.data[homekit.PERSIST_LOCK_DATA] = asyncio.Lock()
        for entity, value in STATES.items():
            hass.states.async_set(entity, value)

        def config_entry(domain, entry_id, data, options):
            entry = ConfigEntry(
                version=1, minor_version=1, domain=domain, title="Test", data=data,
                source="user", options=options, unique_id=None, discovery_keys={},
                subentries_data=(), entry_id=entry_id)
            hass.config_entries._entries[entry_id] = entry
            return entry

        config_entry("hue", "hue", {}, {})
        other = dr.async_get(hass).async_get_or_create(
            config_entry_id="hue", identifiers={("hue", "x")},
            connections={("mac", "11:22:33:44:55:66")})
        filter_ = ({"include_domains": ["switch"]} if mode == "bridge"
                   else {"include_entities": ["switch.lamp"]})
        data = {"name": "Test", "port": 21064}
        options = {"mode": mode, "filter": filter_}
        entry = config_entry("homekit", "bridge", data, options)
        slept, shown, told = [], [], []
        ends = []

        async def sleep(seconds):
            slept.append(seconds)
            for entity in ends:
                hass.states.async_remove(entity)

        with (
            patch.object(homekit, "asyncio", SimpleNamespace(
                sleep=sleep, gather=asyncio.gather, Lock=asyncio.Lock)),
            patch.object(homekit.zeroconf, "async_get_async_instance", AsyncMock()),
            patch.object(homekit, "async_show_setup_message", lambda *of: shown.append(of)),
            patch.object(homekit, "async_integration_yaml_config", AsyncMock(return_value={})),
            patch.object(ConfigEntries, "async_reload", AsyncMock()) as again,
            patch("pyhap.accessory_driver.AccessoryDriver.async_start", AsyncMock()),
            patch("pyhap.accessory_driver.AccessoryDriver.async_persist"),
            patch("pyhap.accessory_driver.AccessoryDriver.persist"),
            patch("pyhap.util.generate_mac", lambda: "AA:BB:CC:DD:EE:FF"),
            patch("pyhap.accessory_driver.AccessoryDriver.async_update_advertisement",
                  lambda driver: told.append(now(driver))),
        ):
            it = homekit.HomeKit(
                hass, "Test", 21064, "127.0.0.1", homekit.FILTER_SCHEMA(filter_), False, {},
                mode, ["127.0.0.1"], "bridge", "Test")
            entry.runtime_data = SimpleNamespace(homekit=it)
            hass.http = SimpleNamespace(register_view=lambda view: None)
            homekit._async_register_events_and_services(hass)
            await it.async_start()
            state = it.driver.state
            state.set_accessories_hash(it.driver.accessories_hash)
            first = state.config_version
            row = dr.async_get(hass).async_get_device({("homekit", "bridge", "homekit.bridge")})
            ids = {"bridge": row.id, "other": other.id}

            def now(driver):
                all_ = driver.accessory
                all_ = all_.accessories.values() if it.bridge else [all_]
                return [[a.entity_id for a in all_], state.config_version - first, state.paired]

            shown.clear()
            out = []
            for step in steps:
                got = dict(step)
                if "pair" in step:
                    state.add_paired_client(b"5C5E3F5E-0000-4000-8000-000000000001", bytes(32),
                                            b"\x01")
                    out.append(got)
                    continue
                ends[:] = [step["gone"]] if "gone" in step and mode == "bridge" else []
                if "gone" in step and mode != "bridge":
                    hass.states.async_remove(step["gone"])
                data = dict(step["data"])
                if isinstance(asked := data.get("device_id"), list):
                    data["device_id"] = [ids.get(one, one) for one in asked]
                elif asked:
                    data["device_id"] = ids[asked]
                try:
                    await hass.services.async_call("homekit", step["call"], data, blocking=True)
                except (HomeAssistantError, vol.Invalid) as e:
                    got["error"] = [type(e).__name__, str(e).replace(other.id, "other")]
                await hass.async_block_till_done()
                got |= {"told": told[:], "shown": len(shown), "slept": slept[:]}
                for one in (told, shown, slept):
                    one.clear()
                out.append(got)
            assert not again.called
        await hass.async_stop(force=True)
    return {"entry": {"entry_id": "bridge", "title": "Test", "data": {"name": "Test"},
                      "options": options}, "steps": out}


async def main():
    out = {"states": STATES, "runs": {mode: await run(mode, steps) for mode, steps in RUNS.items()}}
    OUT.write_text(json.dumps(out, ensure_ascii=False, sort_keys=True, indent=1) + "\n")
    print(f"wrote {OUT}")


if __name__ == "__main__":
    check_versions()
    asyncio.run(main())
