"""Run with target/reference/bin/python -I scripts/vectors/input_datetime.py.

Exercise HA's real collection, services and WebSocket command handlers in
memory. Keep state and attributes, dropping timestamps and random context IDs.
"""
import asyncio
import importlib.metadata
import json
import logging
import os
import subprocess
import sys
import tempfile
import time
from datetime import datetime
from pathlib import Path
from zoneinfo import ZoneInfo

import voluptuous as vol
from homeassistant.util import dt as dt_util

from homeassistant import bootstrap, core, loader
from homeassistant.auth import auth_manager_from_config
from homeassistant.components.websocket_api.connection import ActiveConnection
from homeassistant.config_entries import ConfigEntries
from homeassistant.setup import async_setup_component

OUT = Path(__file__).resolve().parents[2] / "crates/ha-api/src/ws/vectors/input_datetime.json"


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
    config = {"input_datetime": {
        "ping": {"name": "Ping", "has_date": True, "has_time": True, "initial": "2024-02-29T12:34:56+03:00"},
        "fresh": {"has_date": True, "has_time": True},
        "birthday": {"has_date": True, "initial": "2000-01-01"},
    }}
    dt_util.set_default_time_zone(ZoneInfo("America/New_York"))
    dt_util.now = lambda time_zone=None: datetime.fromtimestamp(
        1541332800, time_zone or dt_util.get_default_time_zone())
    assert await async_setup_component(hass, "input_datetime", config)
    user = await hass.auth.async_create_user("Admin", group_ids=["system-admin"])
    replies = asyncio.Queue()
    conn = ActiveConnection(logging.getLogger(__name__), hass, replies.put_nowait, user, None, None)
    from homeassistant.helpers.service import async_get_all_descriptions

    descriptions = (await async_get_all_descriptions(hass))["input_datetime"]
    events = asyncio.Queue()
    subscriber = ActiveConnection(logging.getLogger(__name__), hass, events.put_nowait,
                                  user, None, None)
    subscriber.async_handle({"id": 1, "type": "input_datetime/subscribe"})
    initial = [await events.get(), await events.get()]
    guest = await hass.auth.async_create_user("Guest", group_ids=["system-users"])
    other = ActiveConnection(logging.getLogger(__name__), hass, replies.put_nowait,
                             guest, None, None)
    denied = {"id": 1, "type": "input_datetime/create", "name": "Note", "has_time": True}
    other.async_handle(denied.copy())
    rejected = {"msg": denied, "reply": await asyncio.wait_for(replies.get(), 5)}
    from homeassistant.helpers import entity_registry
    registry = entity_registry.async_get(hass)
    steps = []
    for index, (action, data) in enumerate([
        ("create", {"name": "Ping", "icon": "mdi:bell", "has_time": True}),
        ("set_datetime", {"entity_id": "input_datetime.ping", "date": "2025-12-01"}),
        ("set_datetime", {"entity_id": "input_datetime.ping", "time": "03:45"}),
        ("set_datetime", {"entity_id": "all", "timestamp": 1700000000}),
        ("update", {"input_datetime_id": "ping_2", "name": "Ring", "has_time": True}),
        ("list", {}),
        ("create", {"has_date": False, "has_time": False, "name": "Invalid"}),
        ("create", {"name": "Delete", "has_time": "yes"}),
        ("delete", {"input_datetime_id": "delete"}),
        ("create", {"name": "Restore", "has_time": True}),
        ("set_datetime", {"entity_id": "input_datetime.restore", "datetime": "2020-04-03 07:08:09"}),
        ("set_datetime", {"entity_id": "input_datetime.ping", "date": "2025-02-29"}),
        ("set_datetime", {"entity_id": "input_datetime.ping", "time": "12:60"}),
        ("set_datetime", {"entity_id": "input_datetime.ping", "datetime": "invalid"}),
        ("set_datetime", {"entity_id": "input_datetime.ping"}),
        ("set_datetime", {"entity_id": "input_datetime.ping", "date": "2024-04-03", "timestamp": 0}),
        ("set_datetime", {"entity_id": "input_datetime.ping", "datetime": "2025-07-01T10:12:13+03:00"}),
        ("set_datetime", {"entity_id": "input_datetime.ping", "datetime": "2026-6-1 1:02:03"}),
        ("set_datetime", {"entity_id": "input_datetime.ping", "timestamp": 1730615400}),
        ("set_datetime", {"entity_id": "input_datetime.ping", "date": "2024-11-03"}),
        ("set_datetime", {"entity_id": "input_datetime.ping", "date": "2024-11-04"}),
        ("set_datetime", {"entity_id": "input_datetime.ping", "date": "2024-11-03"}),
        ("set_datetime", {"entity_id": "input_datetime.ping", "datetime": "2024-11-03 01:30:00"}),
        ("set_datetime", {"entity_id": "input_datetime.ping", "datetime": "2024-03-10 02:30:00"}),
    ], 1):
        if action == "set_datetime":
            step = {"service": action, "data": data}
            try:
                await hass.services.async_call("input_datetime", action, data.copy(), blocking=True)
            except vol.Invalid as exc:
                step["error"] = str(exc)
        else:
            msg = {"id": index, "type": f"input_datetime/{action}", **data}
            conn.async_handle(msg.copy())
            step = {"msg": msg, "reply": await asyncio.wait_for(replies.get(), 5)}
        if index in (1, 5, 8, 9, 10):
            step["event"] = await asyncio.wait_for(events.get(), 5)
        step["states"] = {s.entity_id: [s.state, dict(s.attributes)]
                          for s in hass.states.async_all("input_datetime")}
        if index in (1, 5):
            step["capabilities"] = {s.entity_id: dict(registry.async_get(s.entity_id).capabilities or {})
                                    for s in hass.states.async_all("input_datetime")}
        steps.append(step)
    from homeassistant.helpers import restore_state
    await restore_state.async_get(hass).async_dump_states()
    await hass.async_stop(force=True)
    store = json.loads((Path(directory) / ".storage/input_datetime").read_text())
    restored = json.loads(subprocess.check_output(
        [sys.executable, "-I", __file__, directory, json.dumps(config)]))
    result = {"now": "2018-11-04T12:00:00Z", "zone": "America/New_York", "rejected": rejected,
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
    dt_util.set_default_time_zone(ZoneInfo("America/New_York"))
    assert await async_setup_component(fresh, "input_datetime", config)
    restored = {s.entity_id: [s.state, dict(s.attributes)]
                for s in fresh.states.async_all("input_datetime")}
    await fresh.async_stop(force=True)
    print(json.dumps(restored))


# Midnight was skipped on this day. Naive midnight remains 00:00:00.
os.environ["TZ"] = "America/Sao_Paulo"
time.tzset()
if len(sys.argv) == 3:
    asyncio.run(restart(sys.argv[1], json.loads(sys.argv[2])))
else:
    with tempfile.TemporaryDirectory() as tmp:
        asyncio.run(run(tmp))
