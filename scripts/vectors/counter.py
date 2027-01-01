"""Run with target/reference/bin/python -I scripts/vectors/counter.py.

Exercise HA's real collection, services and WebSocket command handlers in
memory. Keep state and attributes, dropping timestamps and random context IDs.
"""
import asyncio
import gc
import importlib.metadata
import json
import logging
import subprocess
import sys
import tempfile
from pathlib import Path

import voluptuous as vol

from homeassistant import bootstrap, core, loader
from homeassistant.auth import auth_manager_from_config
from homeassistant.components.websocket_api.connection import ActiveConnection
from homeassistant.config_entries import ConfigEntries
from homeassistant.setup import async_setup_component

OUT = Path(__file__).resolve().parents[2] / "crates/ha-api/src/ws/vectors/counter.json"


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
    config = {"counter": {
        "ping": {"name": "Ping", "initial": 9, "maximum": 5, "minimum": -2, "step": 2},
        "plain": None,
    }}
    assert await async_setup_component(hass, "counter", config)
    from homeassistant.components import websocket_api
    from homeassistant.components.websocket_api.commands import handle_call_service
    websocket_api.async_register_command(hass, handle_call_service)
    user = await hass.auth.async_create_user("Admin", group_ids=["system-admin"])
    replies = asyncio.Queue()
    conn = ActiveConnection(logging.getLogger(__name__), hass, replies.put_nowait, user, None, None)
    from homeassistant.helpers.service import async_get_all_descriptions

    descriptions = (await async_get_all_descriptions(hass))["counter"]
    events = asyncio.Queue()
    subscriber = ActiveConnection(logging.getLogger(__name__), hass, events.put_nowait,
                                  user, None, None)
    subscriber.async_handle({"id": 1, "type": "counter/subscribe"})
    initial = [await events.get(), await events.get()]
    guest = await hass.auth.async_create_user("Guest", group_ids=["system-users"])
    other = ActiveConnection(logging.getLogger(__name__), hass, replies.put_nowait,
                             guest, None, None)
    denied = {"id": 1, "type": "counter/create", "name": "Note", "step": 1}
    other.async_handle(denied.copy())
    rejected = {"msg": denied, "reply": await asyncio.wait_for(replies.get(), 5)}
    from homeassistant.helpers import entity_registry
    registry = entity_registry.async_get(hass)
    steps = []
    for index, (action, data) in enumerate([
        ("create", {"name": "Ping", "icon": "mdi:bell", "initial": "2", "restore": False}),
        ("increment", {"entity_id": "all"}),
        ("decrement", {"entity_id": "counter.ping"}),
        ("set_value", {"entity_id": "counter.ping", "value": 3}),
        ("set_value", {"entity_id": "counter.ping", "value": 6}),
        ("set_value", {"entity_id": "counter.ping", "value": "2"}),
        ("reset", {"entity_id": "counter.ping"}),
        ("update", {"counter_id": "ping_2", "name": "Ring", "minimum": 1, "maximum": 1, "restore": False}),
        ("list", {}),
        ("create", {"name": "Invalid", "step": -1}),
        ("create", {"name": "Delete", "step": 0}),
        ("wire", {"entity_id": "counter.delete", "value": 0}),
        ("delete", {"counter_id": "delete"}),
        ("create", {"name": "Restore", "minimum": 2, "step": 3}),
        ("set_value", {"entity_id": "counter.ping_2", "value": 0}),
        ("increment", {"entity_id": "counter.restore"}),
        ("decrement", {"entity_id": "counter.plain"}),
        ("set_value", {"entity_id": "counter.plain", "value": -1}),
        ("wire", {"entity_id": "counter.ping", "value": 3}),
        ("wire", {"entity_id": "counter.ping", "value": -1}),
        ("create", {"name": "Invalid", "minimum": "foo"}),
        ("create", {"name": "Palette", "icon": {"color": "red"}}),
        ("rename", {"entity_id": "counter.restore", "new_entity_id": "counter.away"}),
        ("increment", {"entity_id": "counter.away"}),
        ("rename", {"entity_id": "counter.away", "new_entity_id": "counter.restore"}),
        ("create", {"name": "Largest", "initial": 2**64 - 1}),
        ("increment", {"entity_id": "counter.largest"}),
        ("rename", {"entity_id": "counter.ping_2", "new_entity_id": "counter.ring"}),
    ], 1):
        if action == "rename":
            registry.async_update_entity(**data)
            await hass.async_block_till_done()
            step = {"id": index, "rename": data}
        elif action in ("set_value", "increment", "decrement", "reset"):
            step = {"service": action, "data": data}
            try:
                await hass.services.async_call("counter", action, data.copy(), blocking=True)
            except (vol.Invalid, ValueError) as exc:
                step["error"] = str(exc)
        else:
            msg = {"id": index, "type": f"counter/{action}", **data}
            if action == "wire":
                msg = {"id": index, "type": "call_service", "domain": "counter",
                       "service": "set_value", "service_data": data}
            conn.async_handle(msg.copy())
            step = {"msg": msg, "reply": await asyncio.wait_for(replies.get(), 5)}
        if index in (1, 8, 11, 13, 14, 22, 26):
            step["event"] = await asyncio.wait_for(events.get(), 5)
        step["states"] = {s.entity_id: [s.state, dict(s.attributes)]
                          for s in hass.states.async_all("counter")}
        if index == 28:
            row = registry.async_get("counter.ring")
            step["metadata"] = [row.original_name, row.original_icon]
        if index in (1, 8):
            row = registry.async_get("counter.ping_2")
            step["metadata"] = [row.original_name, row.original_icon]
            step["capabilities"] = {s.entity_id: dict(registry.async_get(s.entity_id).capabilities or {})
                                    for s in hass.states.async_all("counter")}
        steps.append(step)
    from homeassistant.helpers import restore_state
    await restore_state.async_get(hass).async_dump_states()
    await hass.async_stop(force=True)
    store = json.loads((Path(directory) / ".storage/counter").read_text())
    restored = json.loads(subprocess.check_output(
        [sys.executable, "-I", __file__, directory, json.dumps(config)]))
    # orjson reads an integer above u64 in an existing file as a float.
    large = {"key": "counter", "version": 1, "minor_version": 1, "data": {"items": [
        {"id": "big", "name": "Big", "initial": 2**64, "step": 1, "minimum": None,
         "maximum": None, "restore": True},
        {"id": "floor", "name": "Floor", "initial": 0, "step": 1, "minimum": 2**64,
         "maximum": None, "restore": True},
        {"id": "near", "name": "Near", "initial": 2**64 - 1, "step": 2, "minimum": 2**64,
         "maximum": None, "restore": True}]}}
    large["data"]["items"].append({
        "id": "limited", "name": "Limited", "initial": 0, "step": 1,
        "minimum": None, "maximum": 1e38, "restore": True})
    raw = json.dumps(large)
    with tempfile.TemporaryDirectory() as old:
        path = Path(old) / ".storage"
        path.mkdir()
        (path / "counter").write_text(raw)
        big = json.loads(subprocess.check_output(
            [sys.executable, "-I", __file__, old, json.dumps({"counter":{"wide":{"initial":2**64+1}, "ceiling":{"maximum":2**127}, "giant":{"initial":2**127}}})]))
    result = {"large_store": raw, "large_states": big, "rejected": rejected,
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
    if "giant" in config["counter"]:
        from homeassistant.helpers import restore_state
        state = core.State("counter.limited", str(2**127))
        restore_state.async_get(fresh).last_states[state.entity_id] = (
            restore_state.StoredState(state, None, state.last_updated))
    assert await async_setup_component(fresh, "counter", config)
    restored = {s.entity_id: [s.state, dict(s.attributes)]
                for s in fresh.states.async_all("counter")}
    if "counter.big" in restored:
        before = {k: v[0] for k, v in restored.items()}
        await fresh.services.async_call("counter", "increment", {"entity_id": "all"}, blocking=True)
        restored = {"before": before, "after": {s.entity_id: s.state for s in fresh.states.async_all("counter")}}
        fresh.auth = await auth_manager_from_config(fresh, [{"type": "homeassistant"}], [])
        user = await fresh.auth.async_create_user("Admin", group_ids=["system-admin"])
        replies = asyncio.Queue()
        conn = ActiveConnection(logging.getLogger(__name__), fresh, replies.put_nowait, user, None, None)
        msg = {"id": 29, "type": "counter/create", "name": "Overflow", "initial": str(2**64)}
        conn.async_handle(msg.copy())
        restored["overflow"] = {"msg": msg, "reply": await asyncio.wait_for(replies.get(), 5)}
        retry = {"id": 30, "type": "counter/create", "name": "Overflow"}
        conn.async_handle(retry.copy())
        restored["retry"] = {"msg": retry, "reply": await asyncio.wait_for(replies.get(), 5)}
        from homeassistant.components.websocket_api.messages import message_to_json_bytes

        async def wire(queue):
            reply = await asyncio.wait_for(queue.get(), 5)
            return json.loads(reply if isinstance(reply, bytes) else message_to_json_bytes(reply))

        conn.async_handle({"id": 31, "type": "counter/list"})
        restored["list"] = await wire(replies)
        events = asyncio.Queue()
        sub = ActiveConnection(logging.getLogger(__name__), fresh, events.put_nowait, user, None, None)
        sub.async_handle({"id": 1, "type": "counter/subscribe"})
        restored["subscribe"] = [await wire(events), await wire(events)]
        for key, msg in [
            ("remove", {"id": 32, "type": "counter/delete", "counter_id": "overflow"}),
            ("again", {"id": 33, "type": "counter/create", "name": "Overflow"}),
        ]:
            conn.async_handle(msg.copy())
            restored[key] = {"msg": msg, "reply": await wire(replies), "event": await wire(events)}
    await fresh.async_block_till_done()
    await fresh.async_stop(force=True)
    print(json.dumps(restored, default=json.loads))


if len(sys.argv) == 3:
    asyncio.run(restart(sys.argv[1], json.loads(sys.argv[2])))
    # Avoid a CPython 3.14.7 crash collecting HA cycles during interpreter teardown.
    gc.freeze()
else:
    with tempfile.TemporaryDirectory() as tmp:
        asyncio.run(run(tmp))
    gc.freeze()
