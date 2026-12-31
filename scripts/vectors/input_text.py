"""Run with target/reference/bin/python -I scripts/vectors/input_text.py.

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

OUT = Path(__file__).resolve().parents[2] / "crates/ha-api/src/ws/vectors/input_text.json"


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
    config = {"input_text": {"ping": {"name": "Ping", "initial": "Hi", "min": 1, "max": 3, "unit_of_measurement": "words"}}}
    from homeassistant.components.input_text import CONFIG_SCHEMA

    blanks = {"input_text": {"sibling": {"initial": "ok"}, "flag": False,
                             "zero": 0, "empty_list": [], "empty_string": ""}}
    normalized = CONFIG_SCHEMA(blanks)
    assert await async_setup_component(hass, "input_text", config)
    user = await hass.auth.async_create_user("Admin", group_ids=["system-admin"])
    replies = asyncio.Queue()
    conn = ActiveConnection(logging.getLogger(__name__), hass, replies.put_nowait, user, None, None)
    from homeassistant.helpers.service import async_get_all_descriptions

    descriptions = (await async_get_all_descriptions(hass))["input_text"]
    events = asyncio.Queue()
    subscriber = ActiveConnection(logging.getLogger(__name__), hass, events.put_nowait,
                                  user, None, None)
    subscriber.async_handle({"id": 1, "type": "input_text/subscribe"})
    initial = [await events.get(), await events.get()]
    guest = await hass.auth.async_create_user("Guest", group_ids=["system-users"])
    other = ActiveConnection(logging.getLogger(__name__), hass, replies.put_nowait,
                             guest, None, None)
    denied = {"id": 1, "type": "input_text/create", "name": "Note", "min": 4, "max": 2}
    other.async_handle(denied.copy())
    rejected = {"msg": denied, "reply": await asyncio.wait_for(replies.get(), 5)}
    steps = []
    for index, (action, data) in enumerate([
        ("create", {"name": "Ping", "icon": "mdi:bell", "mode": "password", "pattern": "[a-z]+", "max": 2}),
        ("set_value", {"entity_id": "all", "value": "🎵猫"}),
        ("set_value", {"entity_id": "all", "value": "123"}),
        ("update", {"input_text_id": "ping_2", "name": "Ring", "initial": "ok"}),
        ("list", {}),
        ("create", {"max": 2, "min": 4, "mode": "text", "name": "Invalid"}),
        ("create", {"initial": "a", "max": 100, "min": 2, "mode": "text", "name": "Invalid"}),
        ("create", {"name": "Invalid", "max": 256}),
        ("create", {"name": "Invalid", "mode": "other"}),
        ("create", {"name": "Delete"}),
        ("delete", {"input_text_id": "delete"}),
        ("create", {"name": "Note", "initial": 123, "min": "2"}),
        ("set_value", {"entity_id": "all", "value": 42}),
        ("create", {"name": "Restore"}),
        ("set_value", {"entity_id": "input_text.restore", "value": "saved"}),
        ("update", {"input_text_id": "missing", "name": "Note", "min": 4, "max": 2}),
    ], 1):
        if action == "set_value":
            await hass.services.async_call("input_text", action, data.copy(), blocking=True)
            step = {"service": action, "data": data}
        else:
            msg = {"id": index, "type": f"input_text/{action}", **data}
            conn.async_handle(msg.copy())
            step = {"msg": msg, "reply": await asyncio.wait_for(replies.get(), 5)}
        if index in (1, 4, 10, 11, 12, 14):
            step["event"] = await asyncio.wait_for(events.get(), 5)
        step["states"] = {s.entity_id: [s.state, dict(s.attributes)]
                          for s in hass.states.async_all("input_text")}
        steps.append(step)
    from homeassistant.helpers import restore_state
    await restore_state.async_get(hass).async_dump_states()
    await hass.async_stop(force=True)
    store = json.loads((Path(directory) / ".storage/input_text").read_text())
    restored = json.loads(subprocess.check_output(
        [sys.executable, "-I", __file__, directory, json.dumps(config)]))
    result = {"blanks": blanks, "normalized": normalized, "rejected": rejected,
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
    assert await async_setup_component(fresh, "input_text", config)
    restored = {s.entity_id: [s.state, dict(s.attributes)]
                for s in fresh.states.async_all("input_text")}
    await fresh.async_stop(force=True)
    print(json.dumps(restored))


if len(sys.argv) == 3:
    asyncio.run(restart(sys.argv[1], json.loads(sys.argv[2])))
else:
    with tempfile.TemporaryDirectory() as tmp:
        asyncio.run(run(tmp))
