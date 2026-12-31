"""Run with target/reference/bin/python -I scripts/vectors/input_select.py.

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

OUT = Path(__file__).resolve().parents[2] / "crates/ha-api/src/ws/vectors/input_select.json"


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
    config = {"input_select": {"ping": {"name": "Ping", "options": ["Home", "Away", "Home", 3], "initial": "Away"}}}
    assert await async_setup_component(hass, "input_select", config)
    user = await hass.auth.async_create_user("Admin", group_ids=["system-admin"])
    replies = asyncio.Queue()
    conn = ActiveConnection(logging.getLogger(__name__), hass, replies.put_nowait, user, None, None)
    from homeassistant.helpers.service import async_get_all_descriptions

    descriptions = (await async_get_all_descriptions(hass))["input_select"]
    events = asyncio.Queue()
    subscriber = ActiveConnection(logging.getLogger(__name__), hass, events.put_nowait,
                                  user, None, None)
    subscriber.async_handle({"id": 1, "type": "input_select/subscribe"})
    initial = [await events.get(), await events.get()]
    guest = await hass.auth.async_create_user("Guest", group_ids=["system-users"])
    other = ActiveConnection(logging.getLogger(__name__), hass, replies.put_nowait,
                             guest, None, None)
    denied = {"id": 1, "type": "input_select/create", "name": "Note", "options": [1, "1"]}
    other.async_handle(denied.copy())
    rejected = {"msg": denied, "reply": await asyncio.wait_for(replies.get(), 5)}
    from homeassistant.helpers import entity_registry
    registry = entity_registry.async_get(hass)
    steps = []
    boundary = "界" * 255
    long_option = boundary + "!"
    for index, (action, data) in enumerate([
        ("create", {"name": "Ping", "icon": "mdi:bell", "options": ["A", "B", "C"]}),
        ("select_previous", {"entity_id": "all", "cycle": False}),
        ("select_previous", {"entity_id": "all"}),
        ("select_next", {"entity_id": "all", "cycle": False}),
        ("select_next", {"entity_id": "all"}),
        ("select_last", {"entity_id": "all"}),
        ("select_first", {"entity_id": "all"}),
        ("select_option", {"entity_id": "input_select.ping", "option": 3}),
        ("select_option", {"entity_id": "input_select.ping", "option": "missing"}),
        ("set_options", {"entity_id": "input_select.ping", "options": ["New", "3"]}),
        ("set_options", {"entity_id": "input_select.ping", "options": ["New", "New"]}),
        ("set_options", {"entity_id": "input_select.ping", "options": "Single"}),
        ("update", {"input_select_id": "ping_2", "name": "Ring", "options": ["X", "Y"]}),
        ("select_next", {"entity_id": "input_select.ping_2"}),
        ("list", {}),
        ("create", {"initial": "C", "name": "Invalid", "options": ["A", "B"]}),
        ("create", {"name": "Empty", "options": []}),
        ("create", {"name": "Invalid", "options": ["A", "A"]}),
        ("create", {"name": "Delete", "options": "only"}),
        ("delete", {"input_select_id": "delete"}),
        ("create", {"name": "Restore", "options": ["First", "Last"]}),
        ("select_option", {"entity_id": "input_select.restore", "option": "Last"}),
        ("create", {"name": "Invalid", "options": [True, 1]}),
        ("create", {"name": "Invalid", "options": [1, "1"]}),
        ("update", {"input_select_id": "missing", "name": "Missing", "options": [1, "1"]}),
        ("create", {"name": "Long", "options": [long_option, boundary, "Short"]}),
        ("select_next", {"entity_id": "input_select.long"}),
        ("select_first", {"entity_id": "input_select.long"}),
        ("select_first", {"entity_id": "input_select.long"}),
        ("select_previous", {"entity_id": "input_select.long"}),
        ("create", {"name": "Invalid", "options": [["A"]]}),
        ("create", {"name": "Invalid", "options": [{"name": "A"}]}),
        ("create", {"name": "Invalid", "options": {"name": "A"}}),
        ("create", {"name": "", "options": [[]]}),
        ("create", {"name": "A", "options": [[]], "icon": "bad"}),
        ("create", {"options": [[]], "unexpected": 1}),
        ("update", {"name": "", "options": [[]]}),
    ], 1):
        if action.startswith("select_") or action == "set_options":
            from homeassistant.exceptions import HomeAssistantError
            step = {"service": action, "data": data}
            if index == 29:
                changes = []
                @core.callback
                def changed(event):
                    if event.data["entity_id"] == "input_select.long":
                        changes.append(event)
                remove = hass.bus.async_listen("state_changed", changed)
                previous = hass.states.get("input_select.long")
            try:
                await hass.services.async_call("input_select", action, data.copy(), blocking=True)
            except HomeAssistantError as exc:
                step["error"] = str(exc)
            if index == 29:
                await hass.async_block_till_done()
                remove()
                current = hass.states.get("input_select.long")
                step["repeat"] = {"events": len(changes),
                                  "advanced": current.last_changed > previous.last_changed}
        else:
            msg = {"id": index, "type": f"input_select/{action}", **data}
            conn.async_handle(msg.copy())
            step = {"msg": msg, "reply": await asyncio.wait_for(replies.get(), 5)}
        if index in (1, 13, 19, 20, 21, 26):
            step["event"] = await asyncio.wait_for(events.get(), 5)
        step["states"] = {s.entity_id: [s.state, dict(s.attributes)]
                          for s in hass.states.async_all("input_select")}
        if index in (1, 10, 12, 13):
            step["capabilities"] = {s.entity_id: dict(registry.async_get(s.entity_id).capabilities or {})
                                    for s in hass.states.async_all("input_select")}
        steps.append(step)
    from homeassistant.helpers import restore_state
    await restore_state.async_get(hass).async_dump_states()
    await hass.async_stop(force=True)
    store = json.loads((Path(directory) / ".storage/input_select").read_text())
    restored = json.loads(subprocess.check_output(
        [sys.executable, "-I", __file__, directory, json.dumps(config)]))
    legacy = {"version": 1, "minor_version": 1, "key": "input_select", "data": {"items": [
        {"id": "legacy", "name": "Legacy", "options": ["A", "B", "A", "C", "B"]}]}}
    with tempfile.TemporaryDirectory() as old:
        storage = Path(old) / ".storage"
        storage.mkdir()
        path = storage / "input_select"
        path.write_text(json.dumps(legacy))
        subprocess.check_output([sys.executable, "-I", __file__, old, '{"input_select":{}}'])
        migrated = json.loads(path.read_text())
    result = {"legacy": legacy, "migrated": migrated, "rejected": rejected,
              "restored": restored, "config": config, "steps": steps, "initial": initial,
              "descriptions": descriptions, "store": store}
    OUT.write_text(json.dumps(result, indent=2, sort_keys=True, ensure_ascii=False, default=json.loads) + "\n")


async def restart(directory, config):
    # Reload the saved collection and restore state with a fresh core.
    fresh = core.HomeAssistant(directory)
    fresh.config.skip_pip = True
    await fresh.config.async_load()
    loader.async_setup(fresh)
    fresh.config_entries = ConfigEntries(fresh, {})
    await fresh.config_entries.async_initialize()
    await bootstrap.async_load_base_functionality(fresh)
    assert await async_setup_component(fresh, "input_select", config)
    restored = {s.entity_id: [s.state, dict(s.attributes)]
                for s in fresh.states.async_all("input_select")}
    await fresh.async_stop(force=True)
    print(json.dumps(restored))


if len(sys.argv) == 3:
    asyncio.run(restart(sys.argv[1], json.loads(sys.argv[2])))
else:
    with tempfile.TemporaryDirectory() as tmp:
        asyncio.run(run(tmp))
