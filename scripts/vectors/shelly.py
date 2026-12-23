#!/usr/bin/env python3
"""Vectors for `shelly` (Gen2/Gen3/Gen4 local RPC + WebSocket push): entities,
services, push updates, events, SHA-256 Digest auth, disconnect/reconnect,
and config flow, as Home Assistant 2026.6.1 runs them.

    python3.14 -m venv .venv-shelly
    .venv-shelly/bin/pip install homeassistant==2026.6.1 aioshelly==13.26.1 \
        aiousbwatcher==1.1.2 bleak==3.0.2 bleak-retry-connector==4.6.1 \
        bluetooth-adapters==2.3.0 bluetooth-auto-recovery==1.6.4 \
        bluetooth-data-tools==1.29.18 dbus-fast==5.0.16 habluetooth==6.8.1 \
        ifaddr==0.2.0 serialx==1.8.0 zeroconf==0.149.16
    .venv-shelly/bin/python -I scripts/vectors/shelly.py
    cargo test -p ha-integrations shelly

Writes:
- crates/ha-integrations/src/shelly/vectors/device.json
- crates/ha-integrations/src/shelly/vectors/config_flow.json

All device addresses, MACs, passwords and names are made up. Run twice: output
must be identical.
"""

import asyncio
import copy
import hashlib
import importlib.metadata
import json
import pathlib
import socket
import sys
import tempfile
from unittest.mock import patch

from aiohttp import web

PINNED = {"homeassistant": "2026.6.1", "aioshelly": "13.26.1"}
ROOT = pathlib.Path(__file__).resolve().parents[2]
OUT = ROOT / "crates/ha-integrations/src/shelly/vectors"


def check_versions():
    for pkg, want in PINNED.items():
        have = importlib.metadata.version(pkg)
        if have != want:
            sys.exit(f"{pkg} is {have}; these vectors are made with {want}")


def write(name, data):
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / name).write_text(json.dumps(data, indent=1, ensure_ascii=False) + "\n")


def sha256_hex(s: str) -> str:
    return hashlib.sha256(s.encode("utf-8")).hexdigest()


HA2 = sha256_hex("dummy_method:dummy_uri")


class FakeShellyDevice:
    """In-process fake Shelly Gen2/Gen3/Gen4 HTTP (/shelly) + WebSocket (/rpc) server."""

    def __init__(
        self,
        *,
        info: dict,
        config: dict,
        status: dict,
        password: str | None = None,
        methods: list[str] | None = None,
    ):
        self.info = copy.deepcopy(info)
        self.config = copy.deepcopy(config)
        self.status = copy.deepcopy(status)
        self.password = password
        self.methods = methods or [
            "Shelly.GetDeviceInfo",
            "Shelly.GetConfig",
            "Shelly.GetStatus",
            "Shelly.ListMethods",
            "Shelly.Reboot",
            "Switch.Set",
            "Light.Set",
            "CCT.Set",
            "RGB.Set",
            "RGBW.Set",
            "RGBCCT.Set",
            "Cover.Open",
            "Cover.Close",
            "Cover.Stop",
            "Cover.GoToPosition",
            "Cover.GetStatus",
        ]
        self.nonce = "1700000001"
        self.received_rpcs: list[dict] = []
        self._sockets: list[web.WebSocketResponse] = []
        self.runner: web.AppRunner | None = None
        self.port = 0
        self.connected_event = asyncio.Event()
        self.reject_ws = False

    async def start(self):
        app = web.Application()
        app.router.add_get("/shelly", self._handle_shelly)
        app.router.add_get("/rpc", self._handle_rpc_ws)
        self.runner = web.AppRunner(app)
        await self.runner.setup()
        site = web.TCPSite(self.runner, "127.0.0.1", 0)
        await site.start()
        self.port = site._server.sockets[0].getsockname()[1]

    async def stop(self):
        await self.drop_connections()
        if self.runner:
            await self.runner.cleanup()

    async def drop_connections(self):
        for ws in list(self._sockets):
            await ws.close()
        self._sockets.clear()
        self.connected_event.clear()

    async def push_notify_status(self, delta: dict):
        for k, v in delta.items():
            if isinstance(v, dict) and isinstance(self.status.get(k), dict):
                self.status[k].update(v)
            else:
                self.status[k] = copy.deepcopy(v)
        frame = {
            "src": self.info["id"],
            "dst": "user_1",
            "method": "NotifyStatus",
            "params": {"ts": 1700000100.0, **delta},
        }
        for ws in list(self._sockets):
            await ws.send_json(frame)

    async def push_notify_event(self, events: list[dict]):
        frame = {
            "src": self.info["id"],
            "dst": "user_1",
            "method": "NotifyEvent",
            "params": {"ts": 1700000200.0, "events": events},
        }
        for ws in list(self._sockets):
            await ws.send_json(frame)

    async def _handle_shelly(self, _request: web.Request) -> web.Response:
        return web.json_response(self.info)

    def _verify_auth(self, auth: dict | None) -> bool:
        if not self.password:
            return True
        if not isinstance(auth, dict):
            return False
        realm = self.info.get("auth_domain") or self.info["id"]
        if auth.get("realm") != realm or auth.get("username") != "admin":
            return False
        if str(auth.get("nonce")) != self.nonce:
            return False
        ha1 = sha256_hex(f"admin:{realm}:{self.password}")
        expected = sha256_hex(
            f"{ha1}:{self.nonce}:{auth.get('nc')}:{auth.get('cnonce')}:auth:{HA2}"
        )
        return auth.get("response") == expected

    async def _handle_rpc_ws(self, request: web.Request) -> web.WebSocketResponse:
        if self.reject_ws:
            raise web.HTTPServiceUnavailable()
        ws = web.WebSocketResponse()
        await ws.prepare(request)
        self._sockets.append(ws)
        self.connected_event.set()
        try:
            async for msg in ws:
                if msg.type != web.WSMsgType.TEXT:
                    continue
                req = json.loads(msg.data)
                req_id = req.get("id")
                method = req.get("method")
                params = req.get("params") or {}
                src = req.get("src")

                if method != "Shelly.GetDeviceInfo" and self.password:
                    if not self._verify_auth(req.get("auth")):
                        realm = self.info.get("auth_domain") or self.info["id"]
                        challenge = json.dumps(
                            {
                                "auth_type": "digest",
                                "nonce": int(self.nonce),
                                "nc": 1,
                                "realm": realm,
                                "algorithm": "SHA-256",
                            }
                        )
                        await ws.send_json(
                            {
                                "id": req_id,
                                "src": self.info["id"],
                                "dst": src,
                                "error": {"code": 401, "message": challenge},
                            }
                        )
                        continue

                if method not in (
                    "Shelly.GetDeviceInfo",
                    "Shelly.GetConfig",
                    "Shelly.GetStatus",
                    "Shelly.ListMethods",
                    "Shelly.GetComponents",
                ):
                    self.received_rpcs.append({"method": method, "params": params})

                result = self._dispatch(method, params)
                await ws.send_json(
                    {
                        "id": req_id,
                        "src": self.info["id"],
                        "dst": src,
                        "result": result,
                    }
                )
        finally:
            if ws in self._sockets:
                self._sockets.remove(ws)
        return ws

    def _dispatch(self, method: str, params: dict):
        if method == "Shelly.GetDeviceInfo":
            return copy.deepcopy(self.info)
        if method == "Shelly.GetConfig":
            return copy.deepcopy(self.config)
        if method == "Shelly.GetStatus":
            return copy.deepcopy(self.status)
        if method == "Shelly.ListMethods":
            return {"methods": list(self.methods)}
        if method == "Shelly.GetComponents":
            return {"components": [], "cfg_rev": 1, "offset": 0, "total": 0}
        if method == "Shelly.Reboot":
            return None
        if method == "Switch.Set":
            key = f"switch:{params['id']}"
            was_on = bool(self.status[key]["output"])
            self.status[key]["output"] = bool(params["on"])
            return {"was_on": was_on}
        if method in ("Light.Set", "CCT.Set", "RGB.Set", "RGBW.Set", "RGBCCT.Set"):
            prefix = method.split(".")[0].lower()
            key = f"{prefix}:{params['id']}"
            st = self.status[key]
            if "on" in params:
                st["output"] = bool(params["on"])
            if "brightness" in params:
                st["brightness"] = params["brightness"]
            if "ct" in params:
                st["ct"] = params["ct"]
            if "rgb" in params:
                st["rgb"] = params["rgb"]
            if "white" in params:
                st["white"] = params["white"]
            if "mode" in params:
                st["mode"] = params["mode"]
            return None
        if method == "Cover.Open":
            key = f"cover:{params['id']}"
            self.status[key]["state"] = "open"
            self.status[key]["current_pos"] = 100
            return None
        if method == "Cover.Close":
            key = f"cover:{params['id']}"
            self.status[key]["state"] = "closed"
            self.status[key]["current_pos"] = 0
            return None
        if method == "Cover.Stop":
            key = f"cover:{params['id']}"
            self.status[key]["state"] = "stopped"
            return None
        if method == "Cover.GoToPosition":
            key = f"cover:{params['id']}"
            if "pos" in params:
                self.status[key]["current_pos"] = params["pos"]
                self.status[key]["state"] = "closed" if params["pos"] == 0 else "open"
            if "slat_pos" in params:
                self.status[key]["slat_pos"] = params["slat_pos"]
            return None
        if method == "Cover.GetStatus":
            return copy.deepcopy(self.status[f"cover:{params['id']}"])
        return {}


def normalize_state(s):
    attrs = dict(s.attributes)
    if "event_types" in attrs and isinstance(attrs["event_types"], list):
        attrs["event_types"] = sorted(attrs["event_types"])
    # Remove non-deterministic timestamps if any, preserve structure
    val = s.state
    if s.domain == "button" and val not in ("unknown", "unavailable"):
        val = "<timestamp>"
    if s.domain == "event" and val not in ("unknown", "unavailable"):
        val = "<timestamp>"
    return {"state": val, "attributes": attrs}


def snapshot_states(hass, entry_id: str) -> dict:
    from homeassistant.helpers import entity_registry as er

    ent_reg = er.async_get(hass)
    entries = er.async_entries_for_config_entry(ent_reg, entry_id)
    out = {}
    for e in sorted(entries, key=lambda x: x.entity_id):
        # Skip platforms hars doesn't implement (update, text, etc.)
        if e.domain in ("update", "text", "valve", "climate", "media_player", "number", "select"):
            continue
        st = hass.states.get(e.entity_id)
        if st is not None:
            out[e.entity_id] = normalize_state(st)
    return out


def snapshot_registries(hass, entry_id: str, port: int) -> dict:
    from homeassistant.helpers import device_registry as dr, entity_registry as er

    dev_reg = dr.async_get(hass)
    ent_reg = er.async_get(hass)
    devices = []
    id_to_key = {}
    for d in sorted(
        dr.async_entries_for_config_entry(dev_reg, entry_id),
        key=lambda x: (sorted(x.identifiers), sorted(x.connections)),
    ):
        key = sorted(d.identifiers)[0][1] if d.identifiers else sorted(d.connections)[0][1]
        id_to_key[d.id] = key
        cfg_url = d.configuration_url
        if cfg_url:
            cfg_url = cfg_url.replace(f":{port}", ":<port>")
        devices.append(
            {
                "name": d.name,
                "manufacturer": d.manufacturer,
                "model": d.model,
                "model_id": d.model_id,
                "sw_version": d.sw_version,
                "hw_version": d.hw_version,
                "configuration_url": cfg_url,
                "connections": sorted([list(c) for c in d.connections]),
                "identifiers": sorted([list(i) for i in d.identifiers]),
                "via_device": id_to_key.get(d.via_device_id) if d.via_device_id else None,
            }
        )
    entities = []
    for e in sorted(
        er.async_entries_for_config_entry(ent_reg, entry_id),
        key=lambda x: x.entity_id,
    ):
        if e.domain in ("update", "text", "valve", "climate", "media_player", "number", "select"):
            continue
        entities.append(
            {
                "entity_id": e.entity_id,
                "unique_id": e.unique_id,
                "device": id_to_key.get(e.device_id) if e.device_id else None,
                "original_name": e.original_name,
                "original_device_class": e.original_device_class,
                "entity_category": e.entity_category.value if e.entity_category else None,
                "unit_of_measurement": e.unit_of_measurement,
                "disabled_by": e.disabled_by.value if e.disabled_by else None,
                "has_entity_name": e.has_entity_name,
                "translation_key": e.translation_key,
                "options": dict(e.options),
            }
        )
    return {"devices": devices, "entities": entities}


async def boot_hass(tmpdir: str):
    from homeassistant import bootstrap, core, loader
    from homeassistant.auth import auth_manager_from_config
    from homeassistant.components import zeroconf as ha_zc
    from homeassistant.config_entries import ConfigEntries
    from homeassistant.setup import async_setup_component

    tmp = pathlib.Path(tmpdir)
    (tmp / "configuration.yaml").write_text("")
    hass = core.HomeAssistant(str(tmp))
    hass.config.skip_pip = True
    await hass.config.async_load()
    hass.config.time_zone = "Europe/London"
    loader.async_setup(hass)
    hass.config_entries = ConfigEntries(hass, {})
    await hass.config_entries.async_initialize()
    await bootstrap.async_load_base_functionality(hass)
    hass.auth = await auth_manager_from_config(hass, [{"type": "homeassistant"}], [])

    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    http_port = s.getsockname()[1]
    s.close()
    conf = {"http": {"server_port": http_port, "server_host": "127.0.0.1"}}
    for domain in ("homeassistant", "http", "network"):
        assert await async_setup_component(hass, domain, conf), domain

    # Stub bluetooth & zeroconf so nothing opens real radios or mDNS sockets
    from zeroconf.asyncio import AsyncZeroconf

    class DummyZC(AsyncZeroconf):
        def __init__(self):
            self.zeroconf = self

        def async_add_listener(self, *a, **kw):
            pass

        def async_remove_listener(self, *a, **kw):
            pass

        async def async_get_service_info(self, *a, **kw):
            return None

        def get_service_info(self, *a, **kw):
            return None

    dummy_zc = DummyZC()

    async def fake_zc(_hass):
        return dummy_zc

    ha_zc.async_get_instance = fake_zc
    ha_zc.async_get_async_instance = fake_zc
    hass.config.components.add("bluetooth")
    return hass


def fixture_plus_1pm():
    info = {
        "name": "Hallway Plug",
        "id": "shellyplus1pm-aa11bb22cc01",
        "mac": "AA11BB22CC01",
        "model": "SNSW-001P16EU",
        "gen": 2,
        "fw_id": "20241011-114455/1.4.4-g6d2a586",
        "ver": "1.4.4",
        "app": "Plus1PM",
        "auth_en": False,
        "auth_domain": None,
    }
    config = {
        "sys": {
            "device": {"name": "Hallway Plug", "mac": "AA11BB22CC01", "fw_id": info["fw_id"]},
            "ui_data": {},
        },
        "wifi": {
            "ap": {"enable": False},
            "sta": {"enable": True, "ssid": "FakeSSID"},
            "sta1": {"enable": False},
        },
        "cloud": {"enable": False},
        "ws": {"enable": False, "server": None},
        "input:0": {"id": 0, "name": None, "type": "button", "enable": True},
        "switch:0": {"id": 0, "name": None},
    }
    status = {
        "sys": {
            "mac": "AA11BB22CC01",
            "restart_required": False,
            "uptime": 3600,
            "available_updates": {},
        },
        "wifi": {"sta_ip": "192.0.2.10", "status": "got ip", "ssid": "FakeSSID", "rssi": -58},
        "cloud": {"connected": False},
        "input:0": {"id": 0, "state": None},
        "switch:0": {
            "id": 0,
            "source": "init",
            "output": True,
            "apower": 42.5,
            "voltage": 231.4,
            "current": 0.184,
            "freq": 50.0,
            "aenergy": {"total": 1250.5, "by_minute": [0.0, 0.0, 0.0], "minute_ts": 1700000000},
            "temperature": {"tC": 38.2, "tF": 100.8},
        },
    }
    return info, config, status


def fixture_plus_2pm_switch_light():
    info = {
        "name": "Living Room Relay",
        "id": "shellyplus2pm-aa11bb22cc02",
        "mac": "AA11BB22CC02",
        "model": "SNSW-002P16EU",
        "gen": 2,
        "fw_id": "20241011-114455/1.4.4-g6d2a586",
        "ver": "1.4.4",
        "app": "Plus2PM",
        "profile": "switch",
        "auth_en": False,
        "auth_domain": None,
    }
    config = {
        "sys": {
            "device": {"name": "Living Room Relay", "mac": "AA11BB22CC02", "fw_id": info["fw_id"]},
            "ui_data": {"consumption_types": ["lights", ""]},
        },
        "wifi": {
            "ap": {"enable": False},
            "sta": {"enable": True, "ssid": "FakeSSID"},
            "sta1": {"enable": False},
        },
        "cloud": {"enable": False},
        "ws": {"enable": False, "server": None},
        "input:0": {"id": 0, "name": None, "type": "switch", "enable": True},
        "input:1": {"id": 1, "name": "Wall Switch", "type": "button", "enable": True},
        "switch:0": {"id": 0, "name": "Ceiling Lamp"},
        "switch:1": {"id": 1, "name": None},
    }
    status = {
        "sys": {
            "mac": "AA11BB22CC02",
            "restart_required": False,
            "uptime": 7200,
            "available_updates": {},
        },
        "wifi": {"sta_ip": "192.0.2.11", "status": "got ip", "ssid": "FakeSSID", "rssi": -62},
        "cloud": {"connected": False},
        "input:0": {"id": 0, "state": True},
        "input:1": {"id": 1, "state": None},
        "switch:0": {
            "id": 0,
            "output": False,
            "apower": 0.0,
            "voltage": 230.2,
            "current": 0.0,
            "aenergy": {"total": 500.0},
            "temperature": {"tC": 35.0, "tF": 95.0},
        },
        "switch:1": {
            "id": 1,
            "output": True,
            "apower": 15.3,
            "voltage": 230.2,
            "current": 0.07,
            "aenergy": {"total": 250.25},
            "temperature": {"tC": 36.1, "tF": 97.0},
        },
    }
    return info, config, status


def fixture_plus_2pm_cover():
    info = {
        "name": "Bedroom Shutter",
        "id": "shellyplus2pm-aa11bb22cc03",
        "mac": "AA11BB22CC03",
        "model": "SNSW-002P16EU",
        "gen": 2,
        "fw_id": "20241011-114455/1.4.4-g6d2a586",
        "ver": "1.4.4",
        "app": "Plus2PM",
        "profile": "cover",
        "auth_en": False,
        "auth_domain": None,
    }
    config = {
        "sys": {
            "device": {"name": "Bedroom Shutter", "mac": "AA11BB22CC03", "fw_id": info["fw_id"]},
            "ui_data": {},
        },
        "wifi": {
            "ap": {"enable": False},
            "sta": {"enable": True, "ssid": "FakeSSID"},
            "sta1": {"enable": False},
        },
        "cloud": {"enable": False},
        "ws": {"enable": False, "server": None},
        "cover:0": {"id": 0, "name": None, "slat": {"enable": True}},
    }
    status = {
        "sys": {
            "mac": "AA11BB22CC03",
            "restart_required": False,
            "uptime": 1200,
            "available_updates": {},
        },
        "wifi": {"sta_ip": "192.0.2.12", "status": "got ip", "ssid": "FakeSSID", "rssi": -60},
        "cloud": {"connected": False},
        "cover:0": {
            "id": 0,
            "state": "open",
            "apower": 0.0,
            "voltage": 230.0,
            "current": 0.0,
            "aenergy": {"total": 50.0},
            "temperature": {"tC": 33.5, "tF": 92.3},
            "pos_control": True,
            "current_pos": 75,
            "slat_pos": 40,
        },
    }
    return info, config, status


def fixture_lights_and_sensors():
    info = {
        "name": "Studio Light",
        "id": "shellyprorgbwwpm-aa11bb22cc04",
        "mac": "AA11BB22CC04",
        "model": "SPDC-0D5PE16EU",
        "gen": 2,
        "fw_id": "20241011-114455/1.4.4-g6d2a586",
        "ver": "1.4.4",
        "app": "ProRGBWWPM",
        "auth_en": False,
        "auth_domain": None,
    }
    config = {
        "sys": {
            "device": {"name": "Studio Light", "mac": "AA11BB22CC04", "fw_id": info["fw_id"]},
            "ui_data": {},
        },
        "wifi": {
            "ap": {"enable": False},
            "sta": {"enable": True, "ssid": "FakeSSID"},
            "sta1": {"enable": False},
        },
        "cloud": {"enable": False},
        "ws": {"enable": False, "server": None},
        "light:0": {"id": 0, "name": "Desk Dimmer"},
        "cct:0": {"id": 0, "name": "Overhead CCT", "ct_range": [2700, 6500]},
        "rgb:0": {"id": 0, "name": "Accent RGB"},
        "rgbw:0": {"id": 0, "name": "Strip RGBW"},
        "rgbcct:0": {"id": 0, "name": "Lamp RGBCCT"},
        "pm1:0": {"id": 0, "name": None},
        "voltmeter:100": {"id": 100, "name": None},
        "voltmeter:101": {"id": 101, "name": "Battery Sense"},
        "temperature:100": {"id": 100, "name": "Probe"},
        "humidity:100": {"id": 100, "name": "Probe"},
        "illuminance:0": {"id": 0, "name": None},
        "devicepower:0": {"id": 0},
        "smoke:0": {"id": 0, "name": None},
        "flood:0": {"id": 0, "name": None},
    }
    status = {
        "sys": {
            "mac": "AA11BB22CC04",
            "restart_required": False,
            "uptime": 500,
            "available_updates": {},
        },
        "wifi": {"sta_ip": "192.0.2.13", "status": "got ip", "ssid": "FakeSSID", "rssi": -55},
        "cloud": {"connected": False},
        "light:0": {
            "id": 0,
            "output": True,
            "brightness": 50,
            "apower": 12.0,
            "voltage": 230.0,
            "current": 0.05,
            "aenergy": {"total": 100.0},
            "temperature": {"tC": 32.0, "tF": 89.6},
        },
        "cct:0": {
            "id": 0,
            "output": True,
            "brightness": 80,
            "ct": 4000,
            "apower": 9.5,
            "voltage": 24.0,
            "current": 0.4,
            "aenergy": {"total": 250.0},
            "temperature": {"tC": 33.5, "tF": 92.3},
        },
        "rgb:0": {
            "id": 0,
            "output": True,
            "brightness": 100,
            "rgb": [255, 128, 0],
            "apower": 14.2,
            "voltage": 24.1,
            "current": 0.59,
            "aenergy": {"total": 310.0},
            "temperature": {"tC": 34.0, "tF": 93.2},
        },
        "rgbw:0": {
            "id": 0,
            "output": True,
            "brightness": 60,
            "rgb": [10, 20, 30],
            "white": 200,
            "apower": 18.6,
            "voltage": 24.2,
            "current": 0.77,
            "aenergy": {"total": 420.0},
            "temperature": {"tC": 35.2, "tF": 95.4},
        },
        "rgbcct:0": {
            "id": 0,
            "output": True,
            "brightness": 75,
            "mode": "rgb",
            "rgb": [0, 255, 128],
            "ct": 3500,
        },
        "pm1:0": {
            "id": 0,
            "apower": 85.4,
            "voltage": 232.1,
            "current": 0.37,
            "freq": 50.0,
            "aenergy": {"total": 2400.0},
        },
        "voltmeter:100": {"id": 100, "voltage": 12.34},
        "voltmeter:101": {"id": 101, "voltage": None},
        "temperature:100": {"id": 100, "tC": 22.4, "tF": 72.3},
        "humidity:100": {"id": 100, "rh": 48.5},
        "illuminance:0": {"id": 0, "lux": 320, "illumination": "bright"},
        "devicepower:0": {
            "id": 0,
            "battery": {"V": 3.0, "percent": 85},
            "external": {"present": True},
        },
        "smoke:0": {"id": 0, "alarm": False, "mute": False},
        "flood:0": {"id": 0, "alarm": False, "mute": False},
    }
    return info, config, status


def fixture_gen3_auth():
    info = {
        "name": None,
        "id": "shelly1pmg3-aa11bb22cc05",
        "mac": "AA11BB22CC05",
        "model": "S3SW-001P16EU",
        "gen": 3,
        "fw_id": "20241011-114455/1.4.4-g6d2a586",
        "ver": "1.4.4",
        "app": "S1PMG3",
        "auth_en": True,
        "auth_domain": "shelly1pmg3-aa11bb22cc05",
    }
    config = {
        "sys": {
            "device": {"name": None, "mac": "AA11BB22CC05", "fw_id": info["fw_id"]},
            "ui_data": {},
        },
        "wifi": {
            "ap": {"enable": False},
            "sta": {"enable": True, "ssid": "FakeSSID"},
            "sta1": {"enable": False},
        },
        "cloud": {"enable": False},
        "ws": {"enable": False, "server": None},
        "switch:0": {"id": 0, "name": None},
    }
    status = {
        "sys": {
            "mac": "AA11BB22CC05",
            "restart_required": False,
            "uptime": 100,
            "available_updates": {},
        },
        "wifi": {"sta_ip": "192.0.2.14", "status": "got ip", "ssid": "FakeSSID", "rssi": -50},
        "cloud": {"connected": False},
        "switch:0": {
            "id": 0,
            "output": False,
            "apower": 0.0,
            "voltage": 230.0,
            "current": 0.0,
            "aenergy": {"total": 10.0},
            "temperature": {"tC": 30.0, "tF": 86.0},
        },
    }
    return info, config, status


async def run_device_scenarios():
    from homeassistant.config_entries import ConfigEntry

    scenarios = {}

    # 1. Shelly Plus 1PM
    info, config, status = fixture_plus_1pm()
    fake = FakeShellyDevice(info=info, config=config, status=status)
    await fake.start()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            hass = await boot_hass(tmp)
            try:
                clicks = []
                hass.bus.async_listen("shelly.click", lambda ev: clicks.append(dict(ev.data)))
                entry = ConfigEntry(
                    version=1,
                    minor_version=3,
                    domain="shelly",
                    title="Hallway Plug",
                    data={
                        "host": "127.0.0.1",
                        "port": fake.port,
                        "sleep_period": 0,
                        "model": info["model"],
                        "gen": info["gen"],
                    },
                    options={},
                    source="user",
                    unique_id=info["mac"],
                    discovery_keys={},
                    subentries_data=(),
                )
                await hass.config_entries.async_add(entry)
                await hass.async_block_till_done()

                initial = snapshot_states(hass, entry.entry_id)
                regs = snapshot_registries(hass, entry.entry_id, fake.port)

                # Service calls
                service_results = []
                for domain, svc, data in [
                    ("switch", "turn_off", {"entity_id": "switch.hallway_plug"}),
                    ("switch", "turn_on", {"entity_id": "switch.hallway_plug"}),
                    ("button", "press", {"entity_id": "button.hallway_plug_restart"}),
                ]:
                    fake.received_rpcs.clear()
                    await hass.services.async_call(domain, svc, data, blocking=True)
                    await hass.async_block_till_done()
                    service_results.append(
                        {
                            "call": f"{domain}.{svc}",
                            "data": data,
                            "rpcs": copy.deepcopy(fake.received_rpcs),
                        }
                    )

                # Push NotifyStatus
                await fake.push_notify_status(
                    {
                        "switch:0": {
                            "output": False,
                            "apower": 0.0,
                            "aenergy": {"total": 1300.0},
                            "errors": ["overpower"],
                        }
                    }
                )
                await asyncio.sleep(0.1)
                await hass.async_block_till_done()
                after_push = snapshot_states(hass, entry.entry_id)

                # Push NotifyEvent
                await fake.push_notify_event(
                    [{"component": "input:0", "id": 0, "event": "single_push", "ts": 1700000200.0}]
                )
                await asyncio.sleep(0.1)
                await hass.async_block_till_done()
                after_event = snapshot_states(hass, entry.entry_id)
                click_events = [
                    {k: ("<device_id>" if k == "device_id" else v) for k, v in c.items()}
                    for c in clicks
                ]

                # Disconnect (reject reconnects so entities become unavailable)
                fake.reject_ws = True
                await fake.drop_connections()
                await asyncio.sleep(0.2)
                await hass.async_block_till_done()
                after_disconnect = snapshot_states(hass, entry.entry_id)

                scenarios["plus_1pm"] = {
                    "info": info,
                    "config": config,
                    "status": status,
                    "registries": regs,
                    "initial_states": initial,
                    "services": service_results,
                    "after_push": after_push,
                    "after_event": after_event,
                    "click_events": click_events,
                    "after_disconnect": after_disconnect,
                }
            finally:
                await hass.async_stop()
    finally:
        await fake.stop()

    # 2. Shelly Plus 2PM (switch + switch-as-light + sub-devices)
    info, config, status = fixture_plus_2pm_switch_light()
    fake = FakeShellyDevice(info=info, config=config, status=status)
    await fake.start()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            hass = await boot_hass(tmp)
            try:
                entry = ConfigEntry(
                    version=1,
                    minor_version=3,
                    domain="shelly",
                    title="Living Room Relay",
                    data={
                        "host": "127.0.0.1",
                        "port": fake.port,
                        "sleep_period": 0,
                        "model": info["model"],
                        "gen": info["gen"],
                    },
                    options={},
                    source="user",
                    unique_id=info["mac"],
                    discovery_keys={},
                    subentries_data=(),
                )
                await hass.config_entries.async_add(entry)
                await hass.async_block_till_done()

                initial = snapshot_states(hass, entry.entry_id)
                regs = snapshot_registries(hass, entry.entry_id, fake.port)

                service_results = []
                for domain, svc, data in [
                    ("light", "turn_on", {"entity_id": "light.ceiling_lamp"}),
                    ("switch", "turn_off", {"entity_id": "switch.living_room_relay_output_1"}),
                ]:
                    fake.received_rpcs.clear()
                    await hass.services.async_call(domain, svc, data, blocking=True)
                    await hass.async_block_till_done()
                    service_results.append(
                        {
                            "call": f"{domain}.{svc}",
                            "data": data,
                            "rpcs": copy.deepcopy(fake.received_rpcs),
                        }
                    )

                scenarios["plus_2pm_switch_light"] = {
                    "info": info,
                    "config": config,
                    "status": status,
                    "registries": regs,
                    "initial_states": initial,
                    "services": service_results,
                }
            finally:
                await hass.async_stop()
    finally:
        await fake.stop()

    # 3. Shelly Plus 2PM Cover
    info, config, status = fixture_plus_2pm_cover()
    fake = FakeShellyDevice(info=info, config=config, status=status)
    await fake.start()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            hass = await boot_hass(tmp)
            try:
                entry = ConfigEntry(
                    version=1,
                    minor_version=3,
                    domain="shelly",
                    title="Bedroom Shutter",
                    data={
                        "host": "127.0.0.1",
                        "port": fake.port,
                        "sleep_period": 0,
                        "model": info["model"],
                        "gen": info["gen"],
                    },
                    options={},
                    source="user",
                    unique_id=info["mac"],
                    discovery_keys={},
                    subentries_data=(),
                )
                await hass.config_entries.async_add(entry)
                await hass.async_block_till_done()

                initial = snapshot_states(hass, entry.entry_id)
                regs = snapshot_registries(hass, entry.entry_id, fake.port)

                service_results = []
                for domain, svc, data in [
                    ("cover", "close_cover", {"entity_id": "cover.bedroom_shutter"}),
                    ("cover", "open_cover", {"entity_id": "cover.bedroom_shutter"}),
                    ("cover", "stop_cover", {"entity_id": "cover.bedroom_shutter"}),
                    ("cover", "set_cover_position", {"entity_id": "cover.bedroom_shutter", "position": 50}),
                    ("cover", "set_cover_tilt_position", {"entity_id": "cover.bedroom_shutter", "tilt_position": 80}),
                    ("cover", "open_cover_tilt", {"entity_id": "cover.bedroom_shutter"}),
                    ("cover", "close_cover_tilt", {"entity_id": "cover.bedroom_shutter"}),
                    ("cover", "stop_cover_tilt", {"entity_id": "cover.bedroom_shutter"}),
                ]:
                    fake.received_rpcs.clear()
                    await hass.services.async_call(domain, svc, data, blocking=True)
                    await hass.async_block_till_done()
                    service_results.append(
                        {
                            "call": f"{domain}.{svc}",
                            "data": data,
                            "rpcs": copy.deepcopy(fake.received_rpcs),
                        }
                    )

                scenarios["plus_2pm_cover"] = {
                    "info": info,
                    "config": config,
                    "status": status,
                    "registries": regs,
                    "initial_states": initial,
                    "services": service_results,
                }
            finally:
                await hass.async_stop()
    finally:
        await fake.stop()

    # 4. Lights (dimmer, cct, rgb, rgbw, rgbcct) + external sensors
    info, config, status = fixture_lights_and_sensors()
    fake = FakeShellyDevice(info=info, config=config, status=status)
    await fake.start()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            hass = await boot_hass(tmp)
            try:
                entry = ConfigEntry(
                    version=1,
                    minor_version=3,
                    domain="shelly",
                    title="Studio Light",
                    data={
                        "host": "127.0.0.1",
                        "port": fake.port,
                        "sleep_period": 0,
                        "model": info["model"],
                        "gen": info["gen"],
                    },
                    options={},
                    source="user",
                    unique_id=info["mac"],
                    discovery_keys={},
                    subentries_data=(),
                )
                await hass.config_entries.async_add(entry)
                await hass.async_block_till_done()

                initial = snapshot_states(hass, entry.entry_id)
                regs = snapshot_registries(hass, entry.entry_id, fake.port)

                service_results = []
                for domain, svc, data in [
                    ("light", "turn_on", {"entity_id": "light.desk_dimmer", "brightness": 128, "transition": 0.2}),
                    ("light", "turn_off", {"entity_id": "light.desk_dimmer", "transition": 2.0}),
                    ("light", "turn_on", {"entity_id": "light.overhead_cct", "color_temp_kelvin": 3200, "brightness": 200}),
                    ("light", "turn_on", {"entity_id": "light.accent_rgb", "rgb_color": [12, 34, 56], "brightness": 255}),
                    ("light", "turn_on", {"entity_id": "light.strip_rgbw", "rgbw_color": [10, 20, 30, 180]}),
                    ("light", "turn_on", {"entity_id": "light.studio_light_lamp_rgbcct", "color_temp_kelvin": 4500}),
                    ("light", "turn_on", {"entity_id": "light.studio_light_lamp_rgbcct", "rgb_color": [255, 0, 128]}),
                ]:
                    fake.received_rpcs.clear()
                    await hass.services.async_call(domain, svc, data, blocking=True)
                    await hass.async_block_till_done()
                    service_results.append(
                        {
                            "call": f"{domain}.{svc}",
                            "data": data,
                            "rpcs": copy.deepcopy(fake.received_rpcs),
                        }
                    )

                scenarios["lights_and_sensors"] = {
                    "info": info,
                    "config": config,
                    "status": status,
                    "registries": regs,
                    "initial_states": initial,
                    "services": service_results,
                }
            finally:
                await hass.async_stop()
    finally:
        await fake.stop()

    # 5. Gen3 authenticated device
    info, config, status = fixture_gen3_auth()
    fake = FakeShellyDevice(info=info, config=config, status=status, password="secret123")
    await fake.start()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            hass = await boot_hass(tmp)
            try:
                entry = ConfigEntry(
                    version=1,
                    minor_version=3,
                    domain="shelly",
                    title="shelly1pmg3-aa11bb22cc05",
                    data={
                        "host": "127.0.0.1",
                        "port": fake.port,
                        "username": "admin",
                        "password": "secret123",
                        "sleep_period": 0,
                        "model": info["model"],
                        "gen": info["gen"],
                    },
                    options={},
                    source="user",
                    unique_id=info["mac"],
                    discovery_keys={},
                    subentries_data=(),
                )
                await hass.config_entries.async_add(entry)
                await hass.async_block_till_done()

                initial = snapshot_states(hass, entry.entry_id)
                regs = snapshot_registries(hass, entry.entry_id, fake.port)

                fake.received_rpcs.clear()
                await hass.services.async_call(
                    "switch",
                    "turn_on",
                    {"entity_id": "switch.shelly1pmg3_aa11bb22cc05"},
                    blocking=True,
                )
                await hass.async_block_till_done()
                rpcs = copy.deepcopy(fake.received_rpcs)

                scenarios["gen3_auth"] = {
                    "info": info,
                    "config": config,
                    "status": status,
                    "password": "secret123",
                    "registries": regs,
                    "initial_states": initial,
                    "turn_on_rpcs": rpcs,
                }
            finally:
                await hass.async_stop()
    finally:
        await fake.stop()

    # 6. Pro 3EM + PM1 + Switch ret_aenergy (em, emdata, a/b/c_voltage, ret_energy, ret_energy_pm1)
    info = {
        "name": "Main Meter",
        "id": "shellypro3em-aa11bb22cc06",
        "mac": "AA11BB22CC06",
        "slot": 0,
        "model": "SPEM-003CEBEU",
        "gen": 2,
        "fw_id": "20241011-114455/1.4.4-g6d2a586",
        "ver": "1.4.4",
        "app": "Pro3EM",
        "auth_en": False,
        "auth_domain": None,
    }
    config = {
        "sys": {
            "device": {
                "name": "Main Meter",
                "mac": "AA11BB22CC06",
                "fw_id": "20241011-114455/1.4.4-g6d2a586",
            }
        },
        "em:0": {"id": 0},
        "em1:0": {"id": 0, "name": "Heat Pump"},
        "pm1:0": {"id": 0, "name": "Solar Feed"},
        "switch:0": {"id": 0, "name": "Inverter Relay"},
        "wifi": {"sta": {"enable": True}},
        "cloud": {"enable": False},
    }
    status = {
        "sys": {"mac": "AA11BB22CC06", "restart_required": False, "uptime": 7200},
        "wifi": {"sta_ip": "127.0.0.1", "status": "got ip", "rssi": -58},
        "cloud": {"connected": False},
        "em:0": {
            "id": 0,
            "a_current": 2.21,
            "a_voltage": 231.4,
            "a_act_power": 510.0,
            "a_aprt_power": 511.4,
            "a_pf": 0.99,
            "a_freq": 50.0,
            "b_current": 2.65,
            "b_voltage": 232.1,
            "b_act_power": 610.5,
            "b_aprt_power": 615.1,
            "b_pf": 0.99,
            "b_freq": 50.0,
            "c_current": 1.78,
            "c_voltage": 229.8,
            "c_act_power": 400.0,
            "c_aprt_power": 409.0,
            "c_pf": 0.98,
            "c_freq": 50.0,
            "n_current": 0.12,
            "total_current": 6.64,
            "total_act_power": 1520.5,
            "total_aprt_power": 1535.5,
        },
        "emdata:0": {
            "id": 0,
            "total_act": 2500.0,
            "total_act_ret": 500.0,
            "a_total_act_energy": 1000.0,
            "b_total_act_energy": 800.0,
            "c_total_act_energy": 700.0,
            "a_total_act_ret_energy": 200.0,
            "b_total_act_ret_energy": 150.0,
            "c_total_act_ret_energy": 150.0,
        },
        "em1:0": {
            "id": 0,
            "current": 4.2,
            "voltage": 230.5,
            "act_power": 920.0,
            "aprt_power": 968.1,
            "pf": 0.95,
            "freq": 50.0,
        },
        "em1data:0": {
            "id": 0,
            "total_act_energy": 4100.0,
            "total_act_ret_energy": 100.0,
        },
        "pm1:0": {
            "id": 0,
            "apower": -420.5,
            "voltage": 231.0,
            "current": 1.82,
            "freq": 50.0,
            "aenergy": {"total": 1200.0},
            "ret_aenergy": {"total": 3450.0},
        },
        "switch:0": {
            "id": 0,
            "output": True,
            "apower": 150.0,
            "aenergy": {"total": 800.0},
            "ret_aenergy": {"total": 250.0},
            "errors": [],
        },
    }
    fake = FakeShellyDevice(info=info, config=config, status=status)
    await fake.start()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            hass = await boot_hass(tmp)
            try:
                entry = ConfigEntry(
                    version=1,
                    minor_version=3,
                    domain="shelly",
                    title="Main Meter",
                    data={
                        "host": "127.0.0.1",
                        "port": fake.port,
                        "sleep_period": 0,
                        "model": info["model"],
                        "gen": info["gen"],
                    },
                    options={},
                    source="user",
                    unique_id=info["mac"],
                    discovery_keys={},
                    subentries_data=(),
                )
                await hass.config_entries.async_add(entry)
                await hass.async_block_till_done()

                initial = snapshot_states(hass, entry.entry_id)
                regs = snapshot_registries(hass, entry.entry_id, fake.port)

                scenarios["pro_3em_and_pm1"] = {
                    "info": info,
                    "config": config,
                    "status": status,
                    "registries": regs,
                    "initial_states": initial,
                }
            finally:
                await hass.async_stop()
    finally:
        await fake.stop()

    return scenarios


def clean_flow_result(res: dict, port: int | None = None) -> dict:
    out = {
        "type": str(res["type"]),
        "step_id": res.get("step_id"),
        "reason": res.get("reason"),
        "errors": res.get("errors"),
        "title": res.get("title"),
    }
    if "data" in res and res["data"] is not None:
        d = dict(res["data"])
        if port is not None and d.get("port") == port:
            d["port"] = "<port>"
        out["data"] = d
    if "result" in res and res["result"] is not None:
        entry = res["result"]
        out["unique_id"] = entry.unique_id
        out["version"] = entry.version
        out["minor_version"] = entry.minor_version
    return out


async def run_config_flow_scenarios():
    from homeassistant.config_entries import SOURCE_USER

    scenarios = {}

    # Unauth + duplicate
    info, config, status = fixture_plus_1pm()
    fake = FakeShellyDevice(info=info, config=config, status=status)
    await fake.start()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            hass = await boot_hass(tmp)
            try:
                with (
                    patch("homeassistant.components.shelly.async_setup_entry", return_value=True),
                    patch("homeassistant.components.shelly.async_unload_entry", return_value=True),
                    patch(
                        "homeassistant.components.shelly.config_flow.async_discover_devices",
                        return_value=[],
                    ),
                    patch(
                        "homeassistant.components.shelly.config_flow.async_discovered_service_info",
                        return_value=[],
                    ),
                ):
                    r1 = await hass.config_entries.flow.async_init(
                        "shelly", context={"source": SOURCE_USER}
                    )
                    r2 = await hass.config_entries.flow.async_configure(
                        r1["flow_id"], {"host": "127.0.0.1", "port": fake.port}
                    )
                    # Duplicate
                    r3 = await hass.config_entries.flow.async_init(
                        "shelly", context={"source": SOURCE_USER}
                    )
                    r4 = await hass.config_entries.flow.async_configure(
                        r3["flow_id"], {"host": "127.0.0.1", "port": fake.port}
                    )
                    scenarios["unauth_and_duplicate"] = {
                        "init": clean_flow_result(r1, fake.port),
                        "submit": clean_flow_result(r2, fake.port),
                        "duplicate": clean_flow_result(r4, fake.port),
                    }
            finally:
                await hass.async_stop()
    finally:
        await fake.stop()

    # Auth: bad password then good password
    info, config, status = fixture_gen3_auth()
    fake = FakeShellyDevice(info=info, config=config, status=status, password="secret123")
    await fake.start()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            hass = await boot_hass(tmp)
            try:
                with (
                    patch("homeassistant.components.shelly.async_setup_entry", return_value=True),
                    patch("homeassistant.components.shelly.async_unload_entry", return_value=True),
                    patch(
                        "homeassistant.components.shelly.config_flow.async_discover_devices",
                        return_value=[],
                    ),
                    patch(
                        "homeassistant.components.shelly.config_flow.async_discovered_service_info",
                        return_value=[],
                    ),
                ):
                    r1 = await hass.config_entries.flow.async_init(
                        "shelly", context={"source": SOURCE_USER}
                    )
                    r2 = await hass.config_entries.flow.async_configure(
                        r1["flow_id"], {"host": "127.0.0.1", "port": fake.port}
                    )
                    r3 = await hass.config_entries.flow.async_configure(
                        r1["flow_id"], {"password": "wrong"}
                    )
                    r4 = await hass.config_entries.flow.async_configure(
                        r1["flow_id"], {"password": "secret123"}
                    )
                    scenarios["auth_bad_then_good"] = {
                        "init": clean_flow_result(r1, fake.port),
                        "after_host": clean_flow_result(r2, fake.port),
                        "bad_password": clean_flow_result(r3, fake.port),
                        "good_password": clean_flow_result(r4, fake.port),
                    }
            finally:
                await hass.async_stop()
    finally:
        await fake.stop()

    # Cannot connect (closed port)
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    closed_port = s.getsockname()[1]
    s.close()
    with tempfile.TemporaryDirectory() as tmp:
        hass = await boot_hass(tmp)
        try:
            with (
                patch(
                    "homeassistant.components.shelly.config_flow.async_discover_devices",
                    return_value=[],
                ),
                patch(
                    "homeassistant.components.shelly.config_flow.async_discovered_service_info",
                    return_value=[],
                ),
            ):
                r1 = await hass.config_entries.flow.async_init(
                    "shelly", context={"source": SOURCE_USER}
                )
                r2 = await hass.config_entries.flow.async_configure(
                    r1["flow_id"], {"host": "127.0.0.1", "port": closed_port}
                )
                scenarios["cannot_connect"] = {
                    "init": clean_flow_result(r1),
                    "submit": clean_flow_result(r2),
                }
        finally:
            await hass.async_stop()

    return scenarios


async def async_main():
    device = await run_device_scenarios()
    flow = await run_config_flow_scenarios()
    write("device.json", device)
    write("config_flow.json", flow)
    print(f"Wrote {OUT / 'device.json'} and {OUT / 'config_flow.json'}")


def main():
    check_versions()
    asyncio.run(async_main())


if __name__ == "__main__":
    main()
