#!/usr/bin/env python3
"""Vectors for `tplink`: the entities, states, commands, config flow and entry
migrations of Home Assistant 2026.6.1 on python-kasa 0.10.2.

    python3.14 -m venv .venv-tplink
    .venv-tplink/bin/pip install homeassistant==2026.6.1 python-kasa==0.10.2 \
        aiohasupervisor==0.4.3 hassil==3.5.0 home-assistant-intents==2026.6.1 \
        mutagen==1.47.0 ha-ffmpeg==3.2.2 PyTurboJPEG==1.8.3 pymicro-vad==1.0.1 \
        pyspeex-noise==1.0.2 zeroconf==0.149.16 ifaddr==0.2.0 serialx==1.8.0
    .venv-tplink/bin/python -I scripts/vectors/tplink.py
    cargo test -p ha-integrations --features tplink tplink

Writes to crates/ha-integrations/src/tplink/vectors/:

- identity.json: the unique ids of a P110M, for the TPAP plug.
- crypto.json: XOR frames, AES logins and payloads, and both KLAP handshakes and sessions.
- NAME.json: for each device in `.claude/skills/verify-hars/scripts/tplink-device.py`
  (and a few here) its replies, the registry rows and states HA makes, and
  steps. A step is a service call or a change to the device's replies; with
  it come the commands the device received, the error the call raised, the
  replies that changed and the states that changed.
- config_flow.json: the replies of the flow a user starts.
- migrate.json: old entries and what HA makes of them.

python-kasa is GPL-3.0-or-later, so none of its code, tables or fixtures may be
copied here or into the Rust; it only runs, against devices made up for
this repository. They listen on 127.0.0.1, broadcasts are stubbed out, and a
guard refuses any other address. Run twice: the output must be identical.
Give names of files to write only those.

    ... tplink.py --fixtures DIR OUT

is for a local check only, and must not be committed: it writes vectors for python-kasa's own
device dumps to OUT, for `HARS_TPLINK_VECTORS=OUT cargo test ...`.
"""

import asyncio
import base64
import concurrent.futures
import copy
import datetime
import importlib.metadata
import importlib.util
import json
import logging
import pathlib
import socket
import sys
import tempfile
from types import SimpleNamespace
from unittest.mock import patch

REPO = pathlib.Path(__file__).resolve().parents[2]
OUT = REPO / "crates/ha-integrations/src/tplink/vectors"
NOW = datetime.datetime(2026, 6, 14, 8, 26, 53, tzinfo=datetime.UTC)
PORT = 19999  # what a device's port becomes in the output

spec = importlib.util.spec_from_file_location(
    "tplink_device", REPO / ".claude/skills/verify-hars/scripts/tplink-device.py")
sys.dont_write_bytecode = True
sim = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sim)


def loopback_only():
    """No packet may leave this machine."""
    for name in ("connect", "connect_ex", "sendto"):
        real = getattr(socket.socket, name)

        def guarded(self, *args, real=real):
            address = args[-1]
            if self.family in (socket.AF_INET, socket.AF_INET6) and address[0] not in ("127.0.0.1", "::1"):
                raise OSError(f"blocked: {address}")
            return real(self, *args)

        # The C type cannot be patched, but the class over it can.
        setattr(socket.socket, name, guarded)


class Now(datetime.datetime):
    @classmethod
    def now(cls, tz=None):
        return cls(2026, 6, 14, 9, 26, 53) if tz is None else NOW.astimezone(tz)


# ---- identity.json ----


def identity():
    from homeassistant.components.tplink.entity import CoordinatedTPLinkFeatureEntity
    from homeassistant.components.tplink.sensor import SENSOR_DESCRIPTIONS
    from homeassistant.components.tplink.switch import SWITCH_DESCRIPTIONS
    from homeassistant.helpers.device_registry import format_mac

    device = SimpleNamespace(device_id="plug001", mac="02-00-00-00-00-AA")
    keys = {"state", "current_consumption", "consumption_today", "consumption_this_month"}
    rows = {
        desc.key: CoordinatedTPLinkFeatureEntity._get_feature_unique_id(device, desc)
        for desc in (*SWITCH_DESCRIPTIONS, *SENSOR_DESCRIPTIONS) if desc.key in keys
    }
    assert rows.keys() == keys
    return {"mac": format_mac(device.mac), "device_id": device.device_id, "entities": rows}


# ---- crypto.json ----


async def crypto():
    from kasa import Credentials, DeviceConfig
    from kasa.credentials import DEFAULT_CREDENTIALS, get_default_credentials
    from kasa.transports.klaptransport import KlapEncryptionSession, KlapTransport, KlapTransportV2
    from kasa.transports.xortransport import XorEncryption

    local, remote = bytes(range(16)), bytes(range(100, 116))
    text = '{"system":{"get_sysinfo":{}}}'
    out = {"xor": {"text": text, "frame": XorEncryption.encrypt(text).hex()}, "klap": []}
    for name, transport in (("v1", KlapTransport), ("v2", KlapTransportV2)):
        creds = Credentials(sim.USER, sim.PASSWORD)
        t = transport(config=DeviceConfig("127.0.0.1", credentials=creds))
        auth = transport.generate_auth_hash(creds)
        case = {
            "version": name, "username": creds.username, "password": creds.password,
            "credentials_hash": t.credentials_hash, "auth": auth.hex(),
            "defaults": [transport.generate_auth_hash(get_default_credentials(c)).hex()
                         for c in DEFAULT_CREDENTIALS.values()],
            "blank": transport.generate_auth_hash(Credentials()).hex(),
            "local": local.hex(), "remote": remote.hex(),
            "handshake1": transport.handshake1_seed_auth_hash(local, remote, auth).hex(),
            "handshake2": transport.handshake2_seed_auth_hash(local, remote, auth).hex(),
            "requests": [],
        }
        session = KlapEncryptionSession(local, remote, auth)
        case["seq"] = session._seq
        for body in (text, "x" * 16, "é"):
            payload, seq = session.encrypt(body.encode())
            assert session.decrypt(payload) == body
            case["requests"].append({"text": body, "seq": seq, "payload": payload.hex()})
        out["klap"].append(case)
    from kasa.transports.aestransport import AesTransport, AesEncyptionSession
    out["aes"] = []
    for version in (1, 2):
        config = DeviceConfig("127.0.0.1", credentials=creds)
        config.connection_type.login_version = version
        transport = AesTransport(config=config)
        aes = AesEncyptionSession(local, remote)
        out["aes"].append({"version": version, "credentials_hash": transport.credentials_hash,
                           "payload": aes.encrypt(text.encode()).decode()})
    return out


# ---- Home Assistant ----


async def boot_hass(tmpdir):
    from homeassistant import bootstrap, core, loader
    from homeassistant.auth import auth_manager_from_config
    from homeassistant.components import zeroconf as ha_zeroconf
    from homeassistant.config_entries import ConfigEntries
    from homeassistant.setup import async_setup_component

    tmp = pathlib.Path(tmpdir)
    (tmp / "configuration.yaml").write_text("")
    hass = core.HomeAssistant(str(tmp))
    hass.config.skip_pip = True
    await hass.config.async_load()
    await hass.config.async_set_time_zone("Europe/London")
    loader.async_setup(hass)
    hass.config_entries = ConfigEntries(hass, {})
    await hass.config_entries.async_initialize()
    await bootstrap.async_load_base_functionality(hass)
    hass.auth = await auth_manager_from_config(hass, [{"type": "homeassistant"}], [])
    # The manifest's dependencies would open sockets; none is used here.
    for domain in ("ffmpeg", "network", "stream", "dhcp"):
        hass.config.components.add(domain)
    assert await async_setup_component(hass, "homeassistant", {})
    # HA's DNS resolver takes a zeroconf instance; without one nothing opens an mDNS socket.
    ha_zeroconf.async_get_async_zeroconf = lambda _hass: SimpleNamespace(zeroconf=None)
    hass.data["ffmpeg"] = SimpleNamespace(binary="ffmpeg")
    return hass


def plain(value):
    return json.loads(json.dumps(value, default=lambda v: v.isoformat() if hasattr(v, "isoformat") else (
        sorted(v) if isinstance(v, (set, frozenset)) else str(v))))


def states(hass):
    out = {}
    for st in hass.states.async_all():
        if st.domain in ("switch", "light", "sensor", "binary_sensor", "number", "select", "button", "fan", "climate",
                         "siren", "vacuum", "camera"):
            state = "<now>" if st.domain == "button" and st.state != "unavailable" and st.state != "unknown" else st.state
            out[st.entity_id] = {"state": state, "attributes": plain(dict(st.attributes))}
    return dict(sorted(out.items()))


def registries(hass, entry_id):
    from homeassistant.helpers import device_registry as dr, entity_registry as er

    reg = dr.async_get(hass)
    ident = lambda i: i and sorted(reg.async_get(i).identifiers)[0][1]
    devices = [
        {"identifiers": sorted(map(list, d.identifiers)), "connections": sorted(map(list, d.connections)),
         "name": d.name, "manufacturer": d.manufacturer, "model": d.model, "model_id": d.model_id,
         "sw_version": d.sw_version, "hw_version": d.hw_version, "serial_number": d.serial_number,
         "configuration_url": d.configuration_url, "via_device": ident(d.via_device_id)}
        for d in dr.async_entries_for_config_entry(reg, entry_id)]
    entities = [
        {"entity_id": e.entity_id, "unique_id": e.unique_id, "device": ident(e.device_id),
         "original_name": e.original_name, "original_icon": e.original_icon,
         "original_device_class": e.original_device_class, "has_entity_name": e.has_entity_name,
         "object_id_base": e.object_id_base, "capabilities": e.capabilities,
         "supported_features": e.supported_features, "translation_key": e.translation_key,
         "unit_of_measurement": e.unit_of_measurement, "entity_category": e.entity_category,
         "disabled_by": e.disabled_by, "options": dict(e.options)}
        for e in er.async_entries_for_config_entry(er.async_get(hass), entry_id)]
    return {"devices": sorted(plain(devices), key=lambda d: d["identifiers"]),
            "entities": sorted(plain(entities), key=lambda e: e["entity_id"])}


def error_of(err):
    out = {"type": type(err).__name__, "message": str(err)}
    if getattr(err, "translation_key", None):
        out |= {"translation_key": err.translation_key, "translation_domain": err.translation_domain,
                "translation_placeholders": err.translation_placeholders}
    return out


def family(device):
    info = device.replies.get("get_device_info") or device.replies["system.get_sysinfo"]
    return info.get("type") or info.get("mic_type")


def entry_data(device):
    """An entry before HA has filled in what it learns from the device."""
    info = device.replies.get("get_device_info") or device.replies["system.get_sysinfo"]
    data = {"host": "127.0.0.1", "alias": None, "model": None, "port": device.port,
            "uses_http": device.protocol != "xor"}
    if device.protocol == "xor":
        data["connection_parameters"] = {"device_family": family(device), "encryption_type": "XOR", "https": False}
    else:
        from kasa import Credentials
        from kasa.transports.klaptransport import KlapTransport, KlapTransportV2

        t = KlapTransport if device.protocol == "klap1" else KlapTransportV2
        data["connection_parameters"] = {
            "device_family": family(device), "encryption_type": "KLAP", "https": False,
            "login_version": 1 if device.protocol == "klap1" else 2, "http_port": device.port}
        data["credentials_hash"] = base64.b64encode(
            t.generate_auth_hash(Credentials(sim.USER, sim.PASSWORD))).decode()
    mac = info.get("mac") or info["mic_mac"]
    mac = mac.replace(":", "").replace("-", "").lower()
    return data, ":".join(mac[i:i + 2] for i in range(0, 12, 2))


def changed(old, new):
    return {k: v for k, v in new.items() if old.get(k) != v}


def fixed_port(value, port):
    return json.loads(json.dumps(value).replace(f'"port": {port}', f'"port": {PORT}')
                      .replace(f'"http_port": {port}', f'"http_port": {PORT}')
                      .replace(f"127.0.0.1:{port}", f"127.0.0.1:{PORT}"))


async def refresh(entry):
    parent = entry.runtime_data.parent_coordinator
    for coordinator in (parent, *parent._child_coordinators.values()):
        await coordinator.async_refresh()


async def scenario(device, steps, enable=True):
    """Set the device up, enable everything, then take the steps."""
    from homeassistant.config_entries import SOURCE_USER, ConfigEntry
    from homeassistant.helpers import entity_registry as er
    from types import MappingProxyType

    servers = sim.listen(device)
    out = {"name": device.name, "protocol": device.protocol, "replies": json.loads(json.dumps(device.replies))}
    with tempfile.TemporaryDirectory() as tmp:
        hass = await boot_hass(tmp)
        data, mac = entry_data(device)
        entry = ConfigEntry(
            version=1, minor_version=5, domain="tplink", title="Test", data=data, options={}, source=SOURCE_USER,
            unique_id=mac, entry_id=device.name, discovery_keys=MappingProxyType({}), subentries_data=None)
        await hass.config_entries.async_add(entry)
        await hass.async_block_till_done()
        assert entry.state.value == "loaded", (device.name, entry.state, entry.reason)
        out["entry"] = {"unique_id": entry.unique_id, "before": data, "data": dict(entry.data)}
        async def name_wall_switch():
            # The KS240 parts share a MAC. Whichever platform finishes last
            # names the merged device. Use the parent name consistently.
            if device.name == "ks240":
                from homeassistant.helpers import device_registry as dr
                registry = dr.async_get(hass)
                row, = dr.async_entries_for_config_entry(registry, entry.entry_id)
                registry.async_update_device(row.id, name=entry.data["alias"])
                await hass.async_block_till_done()

        await name_wall_switch()
        out |= registries(hass, entry.entry_id)
        out["first_states"] = states(hass)
        reg = er.async_get(hass)
        if enable:
            for row in er.async_entries_for_config_entry(reg, entry.entry_id):
                if row.disabled_by:
                    reg.async_update_entity(row.entity_id, disabled_by=None)
            await hass.config_entries.async_reload(entry.entry_id)
            await hass.async_block_till_done()
        await name_wall_switch()
        out["states"] = last = states(hass)
        out["steps"] = []
        for step in steps:
            before = json.loads(json.dumps(device.replies))
            del device.log[:]
            record = {}
            if "set" in step:
                for key, value in step["set"].items():
                    device.replies.setdefault(key, {}).update(value)
                record["set"] = step["set"]
            else:
                device.reject = step.get("reject")
                domain, service, target, fields = step["call"]
                record["call"] = [domain, service, {"entity_id": target, **fields}]
                try:
                    await hass.services.async_call(domain, service, {"entity_id": target, **fields}, blocking=True)
                except Exception as err:  # noqa: BLE001
                    record["error"] = error_of(err)
                if step.get("reject"):
                    record["reject"] = step["reject"]
                device.reject = None
            record["log"] = json.loads(json.dumps(device.log))
            record["replies"] = changed(before, json.loads(json.dumps(device.replies)))
            await refresh(entry)
            await hass.async_block_till_done()
            now = states(hass)
            record["states"], last = changed(last, now), now
            out["steps"].append(record)
        await hass.config_entries.async_unload(entry.entry_id)
        await hass.async_stop()
    for server in servers:
        server.shutdown()
        server.server_close()
    return fixed_port(without_strip_effects(out), device.port)


def without_strip_effects(out):
    """HA offers a light strip's built-in effects from a table in python-kasa,
    which cannot be copied; hars leaves them out."""
    info = out["replies"].get("system.get_sysinfo") or out["replies"]["get_device_info"]
    if "lighting_effect_state" not in info and "lighting_effect" not in info:
        return out

    def drop(attributes):
        for key in ("effect", "effect_list"):
            attributes.pop(key, None)
        if "supported_features" in attributes:
            attributes["supported_features"] &= ~4

    for state in [s for group in (out["first_states"], out["states"], *(s["states"] for s in out["steps"]))
                  for key, s in group.items() if key.startswith("light.")]:
        drop(state["attributes"])
    for row in out["entities"]:
        if row["entity_id"].startswith("light."):
            row["supported_features"] &= ~4
            row["capabilities"].pop("effect_list")
    return out


# ---- the steps ----


def call(what, target, reject=None, **fields):
    domain, service = what.split(".")
    return {"call": [domain, service, target, fields], "reject": reject}


def steps_for(name):
    on, off = "turn_on", "turn_off"
    light = lambda e: [
        call("light.turn_off", e), call("light.turn_on", e), call("light.turn_on", e, brightness=128),
        call("light.turn_on", e, brightness=1), call("light.turn_on", e, brightness=255, transition=2.5),
        call("light.turn_on", e, transition=0), call("light.turn_off", e, transition=1),
        call("light.turn_on", e, brightness_pct=40), call("light.toggle", e), call("light.toggle", e)]
    colour = lambda e: [
        call("light.turn_on", e, color_temp_kelvin=4000), call("light.turn_on", e, color_temp_kelvin=9500),
        call("light.turn_on", e, color_temp_kelvin=1500, brightness=77),
        call("light.turn_on", e, hs_color=[210.7, 55.4]), call("light.turn_on", e, hs_color=[0, 100], brightness=200),
        call("light.turn_on", e, hs_color=[300, 20], transition=1.5), call("light.turn_on", e, rgb_color=[255, 128, 0]),
        call("light.turn_off", e), call("light.turn_on", e, color_temp_kelvin=3000, transition=4),
        call("light.turn_off", e), call("light.turn_on", e, hs_color=[33, 44])]
    return {
        "ks240": [
            call("fan.turn_off", "fan.hall_fan"),
            call("fan.turn_on", "fan.hall_fan"),
            call("fan.set_percentage", "fan.hall_fan", percentage=26),
            call("fan.decrease_speed", "fan.hall_fan"),
            call("fan.increase_speed", "fan.hall_fan"),
            call("fan.set_percentage", "fan.hall_fan", percentage=0),
            call("fan.turn_on", "fan.hall_fan", percentage=51),
            call("fan.toggle", "fan.hall_fan"),
            call("fan.turn_on", "fan.hall_fan", reject=-1008),
            call("fan.set_percentage", "fan.hall_fan", percentage=75, reject=-1008),
            call("switch.turn_on", "switch.hall_fan_fan_sleep_mode"),
            call("light.turn_off", "light.hall_lamp")],
        "plug": [
            call("switch.turn_off", "switch.desk_plug"), call("switch.turn_on", "switch.desk_plug"),
            call("switch.turn_off", "switch.desk_plug_led"), call("switch.turn_on", "switch.desk_plug_led"),
            call("button.press", "button.desk_plug_restart"),
            call("switch.turn_off", "switch.desk_plug", reject=-3), call("button.press", "button.desk_plug_restart", reject=-3),
            {"set": {"emeter.get_realtime": {"power_mw": 7349, "voltage_mv": 229949, "current_ma": 45, "total_wh": 98770},
                     "system.get_sysinfo": {"rssi": -60, "relay_state": 0, "on_time": 0},
                     "cnCloud.get_info": {"cld_connection": 0}}},
            {"set": {"emeter.get_daystat": {"day_list": []}, "emeter.get_monthstat": {"month_list": []}}},
            {"set": {"system.get_sysinfo": {"alias": "Renamed Plug"}}},
        ],
        "strip": [
            call("switch.turn_on", "switch.bench_strip_radio"), call("switch.turn_off", "switch.bench_strip_kettle"),
            call("switch.turn_off", "switch.bench_strip"), call("switch.turn_on", "switch.bench_strip"),
            call("switch.turn_off", "switch.bench_strip_led"), call("button.press", "button.bench_strip_restart"),
        ],
        "wall": [call("switch.turn_off", "switch.porch_switch"),
                 call("switch.turn_off", "switch.porch_switch_motion_sensor"),
                 call("switch.turn_on", "switch.porch_switch_motion_sensor")],
        "dimmer": light("light.stair_dimmer"),
        "bulb": light("light.reading_lamp") + colour("light.reading_lamp") + [
            call("select.select_option", "select.reading_lamp_light_preset", option="Light preset 2"),
            call("select.select_option", "select.reading_lamp_light_preset", option="Light preset 1"),
            call("select.select_option", "select.reading_lamp_light_preset", option="Not set"),
            call("light.turn_off", "light.reading_lamp", reject=-3)],
        "off_bulb": light("light.hall_lamp") + [
            call("select.select_option", "select.hall_lamp_light_preset", option="Light preset 1")],
        "light_strip": light("light.shelf_strip") + colour("light.shelf_strip") + [
            call("select.select_option", "select.shelf_strip_light_preset", option="Light preset 1")],
        "klap_plug": [call("switch.turn_on", "switch.fan_plug"), call("switch.turn_off", "switch.fan_plug")],
        "tapo_plug": [
            call("switch.turn_off", "switch.washer"), call("switch.turn_on", "switch.washer"),
            call("switch.turn_off", "switch.washer_led"), call("switch.turn_on", "switch.washer_led"),
            call("switch.turn_off", "switch.washer_auto_off_enabled"),
            call("switch.turn_on", "switch.washer_auto_off_enabled"),
            call("switch.turn_off", "switch.washer_auto_update_enabled"),
            call("switch.turn_on", "switch.washer_child_lock"),
            call("number.set_value", "number.washer_turn_off_in", value=45),
            call("number.set_value", "number.washer_power_protection", value=2000),
            call("number.set_value", "number.washer_power_protection", value=0),
            call("number.set_value", "number.washer_power_protection", value=1800),
            call("button.press", "button.washer_restart"),
            call("switch.turn_off", "switch.washer", reject=-1301), call("button.press", "button.washer_restart", reject=-1301),
            {"set": {"get_device_info": {"overheat_status": "overheated", "power_protection_status": "overloaded",
                                         "auto_off_status": "off", "auto_off_remain_time": 0, "signal_level": 1,
                                         "nickname": sim.b64("Dryer")},
                     "get_connect_cloud_state": {"status": 1}}},
        ],
        "tapo_strip": [
            call("switch.turn_off", "switch.media_strip_tv"), call("switch.turn_on", "switch.media_strip_console"),
            call("switch.turn_off", "switch.media_strip"), call("switch.turn_on", "switch.media_strip"),
            call("switch.turn_on", "switch.media_strip_tv_auto_off_enabled"),
            call("number.set_value", "number.media_strip_tv_turn_off_in", value=15),
            call("button.press", "button.media_strip_restart"),
        ],
        "tapo_bulb": light("light.table_lamp") + colour("light.table_lamp") + [
            call("light.turn_on", "light.table_lamp", effect="Party"), call("light.turn_on", "light.table_lamp", brightness=99),
            call("light.turn_on", "light.table_lamp", effect="Relax", brightness=30),
            call("light.turn_on", "light.table_lamp", effect="off"),
            call("light.turn_on", "light.table_lamp", effect="Party"),
            call("light.turn_on", "light.table_lamp", color_temp_kelvin=5000),
            call("light.turn_on", "light.table_lamp", effect="Relax"),
            call("light.turn_on", "light.table_lamp", hs_color=[120, 60]),
            call("light.turn_on", "light.table_lamp", effect="Relax"), call("light.turn_on", "light.table_lamp"),
            call("light.turn_off", "light.table_lamp"), call("light.turn_on", "light.table_lamp"),
            call("light.turn_on", "light.table_lamp", effect="Nope"),
            call("light.turn_on", "light.table_lamp", effect="off"),
            call("light.turn_on", "light.table_lamp", effect="off", brightness=50),
            call("switch.turn_off", "switch.table_lamp_smooth_transitions"),
            call("select.select_option", "select.table_lamp_light_preset", option="Light preset 2"),
            call("select.select_option", "select.table_lamp_light_preset", option="Light preset 1"),
            call("select.select_option", "select.table_lamp_light_preset", option="Not set")],
        "tapo_dimmer": light("light.den_dimmer") + [
            call("select.select_option", "select.den_dimmer_light_preset", option="Brightness preset 2"),
            call("select.select_option", "select.den_dimmer_light_preset", option="Not set"),
            call("number.set_value", "number.den_dimmer_smooth_on", value=0),
            call("number.set_value", "number.den_dimmer_smooth_on", value=9),
            call("number.set_value", "number.den_dimmer_smooth_off", value=30)],
        "tapo_light_strip": light("light.desk_strip") + colour("light.desk_strip"),
    }.get(name, [])


def odd_devices():
    """Devices with names, components or energy data missing."""
    p = "00:00:5E:00:53:"
    old = sim.energy(1500, 10, 200, 0, 0)
    del old["get_emeter_data"], old["get_emeter_vgain_igain"], old["get_current_power"]
    unnamed = sim.smart("", "P300", p + "20", "SMART.TAPOPLUG", {"child_device": 1, "led": 1}, {}, {
        "get_led_info": {**sim.LED, "led_rule": "never"}}, [
            {"alias": "", "on": True, "on_time": 5}, {"alias": "", "on": False, "on_time": 0}])
    wall = sim.smart("Hall", "KS240", p + "25", "SMART.KASASWITCH", {"child_device": 1}, {}, {}, [
        {"alias": "Fan", "on": True, "on_time": 20}, {"alias": "Lamp", "on": True, "on_time": 30}])
    for info, part, category, component, fields in zip(
        wall["get_child_device_list"]["child_device_list"],
        wall["get_child_device_component_list"]["child_component_list"],
        ("fan", "dimmer"), ("fan_control", "brightness"),
        ({"fan_speed_level": 2, "fan_sleep_mode_on": False}, {"brightness": 44}), strict=True,
    ):
        info.update(type="SMART.KASASWITCH", device_model="KS240", category=f"kasa.switch.outlet.sub-{category}", **fields)
        part["component_list"] = [{"id": key, "ver_code": 1} for key in ("device", component)]
    return {
        "ks240": ("klap2", wall),
        "unnamed_strip": ("klap2", unnamed),
        "unnamed_plug": ("xor", sim.iot("", "HS100(UK)", p + "21", "Wi-Fi Smart Plug")),
        "early_meter": ("klap2", sim.smart(
            "Freezer", "P110", p + "22", "SMART.TAPOPLUG", {"energy_monitoring": 1, "firmware": 1}, {}, old)),
        "old_meter": ("xor", sim.iot("Pump", "HS110(US)", p + "23", "Wi-Fi Smart Plug With Energy Monitoring", {
            "emeter.get_realtime": {"power": 12.5, "voltage": 229.9, "current": 0.0523, "total": 3.25},
            "emeter.get_daystat": {"day_list": [{"year": 2026, "month": 6, "day": 14, "energy": 0.0125}]},
            "emeter.get_monthstat": {"month_list": [{"year": 2026, "month": 6, "energy": 1.5}]}}, feature="TIM:ENE")),
        "plain_strip": ("xor", sim.iot(
            "Garden", "KP303(UK)", p + "24", "Kasa Smart Wi-Fi Power Strip", children=[
                {"alias": "", "state": 0, "on_time": 50}, {"alias": "Pond", "state": 1, "on_time": 9}])),
    }


# ---- config_flow.json ----


def clean(result, port):
    from voluptuous_serialize import convert
    import homeassistant.helpers.config_validation as cv

    result = dict(result)
    out = {k: plain(result[k]) for k in ("type", "step_id", "errors", "description_placeholders", "reason", "title")
           if result.get(k) is not None}
    if result.get("data_schema") is not None:
        out["data_schema"] = plain(convert(result["data_schema"], custom_serializer=cv.custom_serializer))
    if out["type"] == "create_entry":
        entry = result["result"]
        out |= {"data": plain(dict(entry.data)), "unique_id": entry.unique_id,
                "version": [entry.version, entry.minor_version]}
    return fixed_port(out, port)


async def flows():
    from homeassistant.components import tplink
    from homeassistant.config_entries import SOURCE_USER

    all_devices = sim.devices()
    out = []

    async def run(name, device_name, inputs, configured=False, away=False, discovered=()):
        device = sim.Device(device_name, *all_devices[device_name])
        servers = sim.listen(device)
        device.away = away
        found = {}
        for other in discovered:
            other = sim.Device(other, *all_devices[other])
            info = other.replies.get("get_device_info") or other.replies["system.get_sysinfo"]
            found[info["mac"]] = SimpleNamespace(
                alias=None if other.smart else info["alias"], model=info["model"].partition("(")[0], host="192.0.2.7",
                mac=info["mac"].replace("-", ":"))

        async def discover(*_, **__):
            return found

        with tempfile.TemporaryDirectory() as tmp, patch.object(tplink.Discover, "discover", discover):
            hass = await boot_hass(tmp)
            flow = hass.config_entries.flow
            replies = []
            for round_ in range(2 if configured else 1):
                result = await flow.async_init("tplink", context={"source": SOURCE_USER})
                replies.append(clean(result, device.port))
                for user in inputs:
                    if isinstance(user.get("host"), str):
                        user = {**user, "host": user["host"].replace("PORT", str(device.port))}
                    result = await flow.async_configure(result["flow_id"], user)
                    replies.append(clean(result, device.port))
                    if result["type"] in ("create_entry", "abort"):
                        break
                await hass.async_block_till_done()
            out.append({"name": name, "device": device_name, "away": away, "discovered": list(discovered),
                        "configured": configured, "inputs": inputs, "replies": replies})
            for entry in hass.config_entries.async_entries("tplink"):
                await hass.config_entries.async_unload(entry.entry_id)
            await hass.async_stop()
        for server in servers:
            server.shutdown()
            server.server_close()

    host = {"host": "127.0.0.1:PORT"}
    good = {"username": sim.USER, "password": sim.PASSWORD}
    await run("kasa", "plug", [host], configured=True)
    await run("kasa_bulb", "bulb", [host])
    await run("tapo", "tapo_plug", [host, {**good, "password": "wrong"}, good])
    await run("kasa_klap", "klap_plug", [host, good])
    await run("nothing_found", "plug", [{"host": ""}])
    await run("pick", "plug", [{"host": ""}], discovered=["strip", "tapo_plug"])
    return out


# ---- migrate.json ----


async def migrations():
    from homeassistant.config_entries import SOURCE_USER, ConfigEntry
    from types import MappingProxyType

    kind = {"device_family": "SMART.TAPOPLUG", "encryption_type": "KLAP", "login_version": 2, "https": False}
    config = {"host": "192.0.2.7", "timeout": 5, "connection_type": kind, "uses_http": True}
    cases = [
        (2, {"host": "192.0.2.7", "alias": "Plug", "model": "P115", "device_config": {
            **config, "credentials_hash": "aGFzaA=="}}),
        (3, {"host": "192.0.2.7", "alias": "Plug", "model": "P115", "device_config": {
            **config, "credentials_hash": "aGFzaA=="}}),
        (3, {"host": "192.0.2.7"}),
        (4, {"host": "192.0.2.7", "alias": "Plug", "model": "P115", "credentials_hash": "aGFzaA==",
             "device_config": config}),
        (4, {"host": "192.0.2.7", "alias": "Plug", "model": "HS100"}),
        (1, {"host": "192.0.2.7"}),
        (5, {"host": "192.0.2.7", "alias": "Plug", "model": "HS100"}),
    ]
    out = []
    with tempfile.TemporaryDirectory() as tmp:
        hass = await boot_hass(tmp)
        from homeassistant.components.tplink import async_migrate_entry

        for n, (minor, data) in enumerate(cases):
            entry = ConfigEntry(
                version=1, minor_version=minor, domain="tplink", title="Plug",
                data=copy.deepcopy(data), options={}, source=SOURCE_USER, unique_id=f"00:00:5e:00:53:4{n}", entry_id=f"old{n}",
                discovery_keys=MappingProxyType({}), subentries_data=None)
            hass.config_entries._entries[entry.entry_id] = entry
            assert await async_migrate_entry(hass, entry)
            out.append({"minor": minor, "data": data, "after": plain(dict(entry.data)),
                        "after_minor": entry.minor_version})
        await hass.async_stop()
    return out


# ---- python-kasa's fixtures (never committed) ----


def fixture_device(path):
    # Scrubbed ids that HA's unique ids can still tell apart.
    raw = json.loads(path.read_text().replace("SCRUBBED_CHILD_DEVICE_ID_", "SCRUBBEDCHILD"))
    if path.parent.name == "iot":
        replies = {f"{m}.{k}": v for m, methods in raw.items() if isinstance(methods, dict)
                   for k, v in methods.items() if isinstance(v, dict)}
        device_id = replies["system.get_sysinfo"].get("deviceId", "")
        for child in replies["system.get_sysinfo"].get("children", ()):
            for key, reply in list(replies.items()):
                if key.startswith("emeter."):
                    replies[f"{child['id']}/{key}"] = reply
        kind = replies["system.get_sysinfo"]
        kind.setdefault("mic_type", kind.get("type", "IOT.SMARTPLUGSWITCH"))
        return "xor", replies
    replies = {k: v for k, v in raw.items() if isinstance(v, dict) and k not in ("discovery_result", "child_devices")
               and "error_code" not in v}
    for child, methods in raw.get("child_devices", {}).items():
        for key, reply in methods.items():
            if isinstance(reply, dict) and "error_code" not in reply:
                replies[f"{child}/{key}"] = reply
    return "klap2", replies


def job(name, *args):
    """One vector file, in a process of its own."""
    from homeassistant.components import tplink
    from kasa.iot.modules import emeter, usage

    logging.basicConfig(level=logging.ERROR)
    loopback_only()
    emeter.datetime = usage.datetime = Now

    async def nothing(*_, **__):
        return {}

    async def broadcasts(_hass):
        return ["192.0.2.255"]

    tplink.PLATFORMS = [p for p in tplink.PLATFORMS if p != "camera"]
    with (patch.object(tplink.Discover, "discover", nothing),
          patch.object(tplink.network, "async_get_ipv4_broadcast_addresses", broadcasts)):
        if name == "migrate":
            return asyncio.run(migrations())
        if name == "config_flow":
            return asyncio.run(flows())
        return asyncio.run(scenario(sim.Device(name, *args), steps_for(name)))


def main():
    fixtures = pathlib.Path(sys.argv[2]) if len(sys.argv) > 3 else None
    out = pathlib.Path(sys.argv[3]) if fixtures else OUT
    out.mkdir(parents=True, exist_ok=True)

    def write(name, value, indent=1):
        (out / f"{name}.json").write_text(json.dumps(value, indent=indent, ensure_ascii=False) + "\n")

    if fixtures:
        paths = sorted([*fixtures.glob("iot/*.json"), *fixtures.glob("smart/*.json")])
        jobs = [(path.stem, *fixture_device(path)) for path in paths]
    else:
        write("identity", identity(), 2)
        write("crypto", asyncio.run(crypto()))
        jobs = [(name, *rest) for name, rest in {**sim.devices(), **odd_devices()}.items()]
        jobs += [("migrate",), ("config_flow",)]
        jobs = [j for j in jobs if len(sys.argv) == 1 or j[0] in sys.argv[1:]]
    failed = 0
    with concurrent.futures.ProcessPoolExecutor(4) as pool:
        for (name, *_), done in [(j, pool.submit(job, *j)) for j in jobs]:
            try:
                write(name, done.result())
            except Exception as err:  # noqa: BLE001
                failed += 1
                print(f"{name}: {type(err).__name__}: {str(err)[:400]}", str(err.__cause__)[-900:])
    return 1 if failed and not fixtures else 0


if __name__ == "__main__":
    assert importlib.metadata.version("homeassistant") == "2026.6.1"
    assert importlib.metadata.version("python-kasa") == "0.10.2"
    sys.exit(main())
