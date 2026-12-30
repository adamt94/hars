"""Run with target/reference/bin/python -I scripts/vectors/input_boolean.py.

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

OUT = Path(__file__).resolve().parents[2] / "crates/ha-api/src/ws/vectors/input_boolean.json"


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
    config = {"input_boolean": {"quiet": {"initial": True}, "blank": None}}
    assert await async_setup_component(hass, "input_boolean", config)
    user = await hass.auth.async_create_user("Admin", group_ids=["system-admin"])
    replies = asyncio.Queue()
    conn = ActiveConnection(logging.getLogger(__name__), hass, replies.put_nowait, user, None, None)
    from homeassistant.helpers.service import async_get_all_descriptions

    descriptions = (await async_get_all_descriptions(hass))["input_boolean"]
    events = asyncio.Queue()
    subscriber = ActiveConnection(logging.getLogger(__name__), hass, events.put_nowait,
                                  user, None, None)
    subscriber.async_handle({"id": 1, "type": "input_boolean/subscribe"})
    initial = [await events.get(), await events.get()]
    steps = []
    for index, (action, data) in enumerate([
        ("list", {}),
        ("create", {"name": "Quiet", "icon": "mdi:bell", "initial": "yes"}),
        ("create", {"name": "Quiet"}),
        ("toggle", {"entity_id": "input_boolean.quiet_2"}),
        ("update", {"input_boolean_id": "quiet_2", "name": "New", "initial": True}),
        ("turn_on", {"entity_id": "all"}),
        ("turn_off", {"entity_id": ["input_boolean.quiet", "input_boolean.quiet_3"]}),
        ("list", {}),
        ("delete", {"input_boolean_id": "quiet_2"}),
        ("delete", {"input_boolean_id": "quiet"}),
        ("update", {"input_boolean_id": "missing", "name": "Missing"}),
        ("create", {"name": ""}),
        ("create", {"name": "Test", "icon": "invalid"}),
        ("create", {"name": "Test", "initial": "bad"}),
        ("list", {}),
    ], 1):
        if action in ("turn_on", "turn_off", "toggle"):
            await hass.services.async_call("input_boolean", action, data.copy(), blocking=True)
            step = {"service": action, "data": data}
        else:
            msg = {"id": index, "type": f"input_boolean/{action}", **data}
            conn.async_handle(msg.copy())
            await hass.async_block_till_done()
            # HA sends both an error and a null result on a missing delete.
            count = 2 if index == 10 else 1
            step = {"msg": msg, "replies": [await asyncio.wait_for(replies.get(), 5)
                                            for _ in range(count)]}
        if index in (2, 3, 5, 9):
            step["event"] = await asyncio.wait_for(events.get(), 5)
        step["states"] = {s.entity_id: [s.state, dict(s.attributes)]
                          for s in hass.states.async_all("input_boolean")}
        steps.append(step)
    from homeassistant.config import merge_packages_config

    packaged = {"input_boolean": {"flag": {"name": "Flag"}}}
    await merge_packages_config(hass, packaged, {
        "invalid_domain": {None: {}, "input_boolean": {"invalid_helper": {"initial": True}}},
        "Night Shift": {"input_boolean": {"rejected": {"initial": True}}},
        "flags": {"input_boolean": {"gate": {"initial": True}}},
    })

    from homeassistant.helpers import entity_registry

    (Path(directory) / "configuration.yaml").write_text(json.dumps(packaged))
    await hass.services.async_call("input_boolean", "reload", blocking=True)
    row = entity_registry.async_get(hass).async_get("input_boolean.flag")
    ids = [row.suggested_object_id, row.object_id_base]
    await hass.async_stop(force=True)
    store = json.loads((Path(directory) / ".storage/input_boolean").read_text())
    result = {"flag_ids": ids, "merged": packaged["input_boolean"], "config": config, "steps": steps, "initial": initial,
              "descriptions": descriptions, "store": store}
    OUT.write_text(json.dumps(result, indent=2, sort_keys=True, default=json.loads) + "\n")


with tempfile.TemporaryDirectory() as tmp:
    asyncio.run(run(tmp))
