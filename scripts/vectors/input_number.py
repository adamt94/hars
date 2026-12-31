"""Run with target/reference/bin/python -I scripts/vectors/input_number.py.

Exercise HA's real collection, services and WebSocket command handlers in
memory. Keep state and attributes, dropping timestamps and random context IDs.
"""
import asyncio
import importlib.metadata
import json
import logging
import subprocess
import sys
import tempfile
from pathlib import Path

from homeassistant import bootstrap, core, loader
from homeassistant.auth import auth_manager_from_config
from homeassistant.components.websocket_api.connection import ActiveConnection
from homeassistant.config_entries import ConfigEntries
from homeassistant.setup import async_setup_component

OUT = Path(__file__).resolve().parents[2] / "crates/ha-api/src/ws/vectors/input_number.json"


async def run(directory):
    assert importlib.metadata.version("homeassistant") == "2026.6.1"
    hass = core.HomeAssistant(directory)
    hass.config.skip_pip = True
    await hass.config.async_load()
    loader.async_setup(hass)
    hass.config_entries = ConfigEntries(hass, {})
    await hass.config_entries.async_initialize()
    await bootstrap.async_load_base_functionality(hass)
    hass.auth = await auth_manager_from_config(hass, [{"type": "homeassistant"}], [])
    config = {"input_number": {"ping": {"name": "Ping", "initial": 1.25, "min": -2,
                                       "max": 3, "step": 0.25, "unit_of_measurement": "m"}}}
    assert await async_setup_component(hass, "input_number", config)
    user = await hass.auth.async_create_user("Admin", group_ids=["system-admin"])
    replies = asyncio.Queue()
    conn = ActiveConnection(logging.getLogger(__name__), hass, replies.put_nowait, user, None, None)
    from homeassistant.helpers.service import async_get_all_descriptions

    descriptions = (await async_get_all_descriptions(hass))["input_number"]
    events = asyncio.Queue()
    subscriber = ActiveConnection(logging.getLogger(__name__), hass, events.put_nowait,
                                  user, None, None)
    subscriber.async_handle({"id": 1, "type": "input_number/subscribe"})
    initial = [await events.get(), await events.get()]
    guest = await hass.auth.async_create_user("Guest", group_ids=["system-users"])
    other = ActiveConnection(logging.getLogger(__name__), hass, replies.put_nowait,
                             guest, None, None)
    denied = {"id": 1, "type": "input_number/create", "name": "Note", "min": 4, "max": 2}
    other.async_handle(denied.copy())
    rejected = {"msg": denied, "reply": await asyncio.wait_for(replies.get(), 5)}
    steps = []
    for index, (action, data) in enumerate([
        ("create", {"name": "Ping", "icon": "mdi:bell", "mode": "box", "min": "-1", "max": 2}),
        ("increment", {"entity_id": "all"}),
        ("decrement", {"entity_id": "all"}),
        ("decrement", {"entity_id": "input_number.ping_2"}),
        ("set_value", {"entity_id": "all", "value": "1.9"}),
        ("increment", {"entity_id": "input_number.ping_2"}),
        ("set_value", {"entity_id": "input_number.ping", "value": 4}),
        ("update", {"input_number_id": "ping_2", "name": "Ring", "initial": 0, "min": -1, "max": 1}),
        ("list", {}),
        ("create", {"max": 2, "min": 2, "mode": "slider", "name": "Invalid", "step": 1}),
        ("create", {"initial": 102, "max": 100, "min": 2, "mode": "box", "name": "Invalid", "step": 1}),
        ("create", {"name": "Invalid", "max": 256, "min": 0, "step": 0}),
        ("create", {"name": "Invalid", "min": 1}),
        ("create", {"name": "Delete", "min": 0, "max": 5}),
        ("delete", {"input_number_id": "delete"}),
        ("create", {"name": "Restore", "min": -2, "max": 5, "initial": 3}),
        ("set_value", {"entity_id": "input_number.restore", "value": 0}),
        ("update", {"input_number_id": "missing", "name": "Note", "min": 4, "max": 2}),
        ("update", {"input_number_id": "ping_2", "name": "Ring", "initial": 0,
                    "min": -1, "max": 2, "mode": "slider", "step": 1}),
    ], 1):
        if action in ("set_value", "increment", "decrement"):
            import voluptuous as vol
            step = {"service": action, "data": data}
            try:
                await hass.services.async_call("input_number", action, data.copy(), blocking=True)
            except vol.Invalid as exc:
                step["error"] = str(exc)
        else:
            msg = {"id": index, "type": f"input_number/{action}", **data}
            conn.async_handle(msg.copy())
            step = {"msg": msg, "reply": await asyncio.wait_for(replies.get(), 5)}
        if index in (1, 8, 14, 15, 16, 19):
            step["event"] = await asyncio.wait_for(events.get(), 5)
        step["states"] = {s.entity_id: [s.state, dict(s.attributes)]
                          for s in hass.states.async_all("input_number")}
        steps.append(step)
    from homeassistant.components.config import entity_registry
    entity_registry.async_setup(hass)
    query = {"id": 20, "type": "config/entity_registry/get", "entity_id": "input_number.ping_2"}
    # Keep the wire order of the bounds-only update for the collection hash.
    steps[-1]["batch"] = json.dumps([steps[-1]["msg"], query])
    conn.async_handle(query)
    registry = await asyncio.wait_for(replies.get(), 5)
    if isinstance(registry, bytes):
        registry = json.loads(registry)
    assert registry["success"], registry
    options = registry["result"]["options"]
    from homeassistant.helpers import restore_state
    await restore_state.async_get(hass).async_dump_states()
    await hass.async_stop(force=True)
    store = json.loads((Path(directory) / ".storage/input_number").read_text())
    restored = json.loads(subprocess.check_output(
        [sys.executable, "-I", __file__, directory, json.dumps(config)]))
    collision = {"input_number": {"restore": {"min": 20, "max": 30}}}
    lifecycle = json.loads(subprocess.check_output(
        [sys.executable, "-I", __file__, directory, json.dumps(collision)]))
    result = {"options": options, "collision": collision, "lifecycle": lifecycle, "rejected": rejected,
              "restored": restored, "config": config, "steps": steps, "initial": initial,
              "descriptions": descriptions, "store": store}
    OUT.write_text(json.dumps(result, indent=2, sort_keys=True, default=json.loads) + "\n")


async def restart(directory, config):
    # Reload the saved collection and restore state with a fresh core.
    fresh = core.HomeAssistant(directory)
    fresh.config.skip_pip = True
    await fresh.config.async_load()
    loader.async_setup(fresh)
    fresh.config_entries = ConfigEntries(fresh, {})
    await fresh.config_entries.async_initialize()
    await bootstrap.async_load_base_functionality(fresh)
    if "restore" in config["input_number"]:
        from homeassistant.helpers import entity_registry
        registry = entity_registry.async_get(fresh)
        disabled = "input_number.ping_2"
        registry.async_update_entity(disabled, disabled_by=entity_registry.RegistryEntryDisabler.USER)
        fresh.auth = await auth_manager_from_config(fresh, [{"type": "homeassistant"}], [])
    assert await async_setup_component(fresh, "input_number", config)
    restored = {s.entity_id: [s.state, dict(s.attributes)]
                for s in fresh.states.async_all("input_number")}
    if "restore" in config["input_number"]:
        from unittest.mock import patch
        def snapshot():
            state = fresh.states.get("input_number.restore")
            return {"state": state.state if state else None,
                    "registered": registry.async_get("input_number.restore") is not None}

        restored = {"before": snapshot()}
        with patch("homeassistant.helpers.entity_component.conf_util.async_hass_config_yaml",
                   return_value={"input_number": {}}):
            await fresh.services.async_call("input_number", "reload", {}, blocking=True)
        await fresh.async_block_till_done()
        restored["after"] = snapshot()
        user = await fresh.auth.async_create_user("Operator", group_ids=["system-admin"])
        replies = asyncio.Queue()
        conn = ActiveConnection(logging.getLogger(__name__), fresh, replies.put_nowait,
                                user, None, None)
        conn.async_handle({"id": 1, "type": "input_number/subscribe"})
        await replies.get()
        await replies.get()
        msg = {"id": 2, "type": "input_number/update", "input_number_id": "ping_2",
               "name": "Offline", "icon": "mdi:bell", "min": 1, "max": 6}

        def disabled_snapshot():
            row = registry.async_get(disabled)
            return {"name": row.original_name, "icon": row.original_icon,
                    "options": dict(row.options), "live": fresh.states.get(disabled) is not None}

        before = disabled_snapshot()
        conn.async_handle(msg.copy())
        result = {}
        for _ in range(2):
            reply = await asyncio.wait_for(replies.get(), 5)
            if isinstance(reply, bytes):
                reply = json.loads(reply)
            result[reply["type"]] = reply
        restored["disabled"] = {"msg": msg, "before": before, "after": disabled_snapshot(),
                                "replies": result}
    await fresh.async_stop(force=True)
    print(json.dumps(restored, default=dict))


if len(sys.argv) == 3:
    asyncio.run(restart(sys.argv[1], json.loads(sys.argv[2])))
else:
    with tempfile.TemporaryDirectory() as tmp:
        asyncio.run(run(tmp))
