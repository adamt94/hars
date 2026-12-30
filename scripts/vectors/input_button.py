"""Run with target/reference/bin/python -I scripts/vectors/input_button.py.

Exercise HA's real collection, services and WebSocket command handlers in
memory. Keep state and attributes, dropping timestamps and random context IDs.
"""
import asyncio
import importlib.metadata
import json
import logging
import tempfile
from pathlib import Path

from homeassistant import bootstrap, core, loader
from homeassistant.auth import auth_manager_from_config
from homeassistant.components.websocket_api.connection import ActiveConnection
from homeassistant.config_entries import ConfigEntries
from homeassistant.setup import async_setup_component

OUT = Path(__file__).resolve().parents[2] / "crates/ha-api/src/ws/vectors/input_button.json"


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
    config = {"input_button": {"ping": {"name": "Ping"}}}
    assert await async_setup_component(hass, "input_button", config)
    user = await hass.auth.async_create_user("Admin", group_ids=["system-admin"])
    replies = asyncio.Queue()
    conn = ActiveConnection(logging.getLogger(__name__), hass, replies.put_nowait, user, None, None)
    from homeassistant.helpers.service import async_get_all_descriptions

    descriptions = (await async_get_all_descriptions(hass))["input_button"]
    events = asyncio.Queue()
    subscriber = ActiveConnection(logging.getLogger(__name__), hass, events.put_nowait,
                                  user, None, None)
    subscriber.async_handle({"id": 1, "type": "input_button/subscribe"})
    initial = [await events.get(), await events.get()]
    steps = []
    from datetime import datetime
    from unittest.mock import patch

    when = "2026-06-01T12:00:00.123456+00:00"
    groups = {"group.buttons": ["group.nested", "input_button.ping"],
              "group.nested": ["input_button.ping", "input_button.ping_2"]}
    for group, members in groups.items():
        hass.states.async_set(group, "on", {"entity_id": members})
    for index, (action, data) in enumerate([
        ("create", {"name": "Ping", "icon": "mdi:bell"}),
        ("press", {"entity_id": "group.buttons"}),
        ("update", {"input_button_id": "ping_2", "name": "Ring"}),
        ("list", {}),
        ("create", {"name": "Invalid", "initial": True}),
        ("create", {"name": "Delete"}),
        ("delete", {"input_button_id": "delete"}),
        ("create", {"name": "你好"}),
        ("create", {"name": "Журнал"}),
        ("create", {"name": "你好"}),
        ("create", {"name": "ボタン"}),
        ("create", {"name": "Щётка"}),
        ("create", {"name": "한글"}),
    ], 1):
        if action == "press":
            with patch("homeassistant.components.button.dt_util.utcnow",
                       return_value=datetime.fromisoformat(when)):
                await hass.services.async_call("input_button", action, data.copy(), blocking=True)
            step = {"service": action, "data": data}
        else:
            msg = {"id": index, "type": f"input_button/{action}", **data}
            conn.async_handle(msg.copy())
            step = {"msg": msg, "reply": await asyncio.wait_for(replies.get(), 5)}
        if index in (1, 3, 6, 7, 8, 9, 10, 11, 12, 13):
            step["event"] = await asyncio.wait_for(events.get(), 5)
        step["states"] = {s.entity_id: [s.state, dict(s.attributes)]
                          for s in hass.states.async_all("input_button")}
        steps.append(step)
    from homeassistant.helpers import entity_registry

    registry = entity_registry.async_get(hass)
    old, new = "input_button.ping_2", "input_button.ring"
    registry.async_update_entity(old, new_entity_id=new)
    await hass.async_block_till_done()
    second = "2026-06-02T12:00:00.123456+00:00"
    with patch("homeassistant.components.button.dt_util.utcnow",
               return_value=datetime.fromisoformat(second)):
        await hass.services.async_call("input_button", "press", {"entity_id": new}, blocking=True)
    registry.async_update_entity(new, new_entity_id=old)
    await hass.async_block_till_done()
    returned = hass.states.get(old).state
    await hass.async_stop(force=True)
    store = json.loads((Path(directory) / ".storage/input_button").read_text())
    result = {"returned": returned, "second": second, "groups": groups, "config": config, "steps": steps, "initial": initial, "when": when,
              "descriptions": descriptions, "store": store}
    OUT.write_text(json.dumps(result, indent=2, sort_keys=True, default=json.loads) + "\n")


with tempfile.TemporaryDirectory() as tmp:
    asyncio.run(run(tmp))
