#!/usr/bin/env python3
"""Vectors for `esphome`: protocol (plaintext & Noise), entities, services,
disconnect/reconnect, and config flow, as Home Assistant 2026.6.1 runs them.

    python3.14 -m venv .venv-esphome
    .venv-esphome/bin/pip install homeassistant==2026.6.1 aioesphomeapi==45.3.1 \
        esphome-dashboard-api==1.3.0 bleak-esphome==3.9.1 aiohasupervisor==0.4.3 \
        aiousbwatcher==1.1.2 bleak==3.0.2 bleak-retry-connector==4.6.1 \
        bluetooth-adapters==2.3.0 bluetooth-auto-recovery==1.6.4 \
        bluetooth-data-tools==1.29.18 dbus-fast==5.0.16 ha-ffmpeg==3.2.2 \
        habluetooth==6.8.1 hassil==3.5.0 home-assistant-intents==2026.6.1 \
        ifaddr==0.2.0 mutagen==1.47.0 pymicro-vad==1.0.1 pyspeex-noise==1.0.2 \
        serialx==1.8.0 zeroconf==0.149.16
    .venv-esphome/bin/python -I scripts/vectors/esphome.py
    cargo test -p ha-integrations esphome

Writes:
- crates/ha-integrations/src/esphome/vectors/device.json
- crates/ha-integrations/src/esphome/vectors/config_flow.json

All device addresses, MACs, keys and names are made up. Run twice: output
must be identical.
"""

import asyncio
import base64
import importlib.metadata
import json
import math
import pathlib
import socket
import struct
import sys
import tempfile
from unittest.mock import patch

from aioesphomeapi import api_pb2
from aioesphomeapi._frame_helper.noise_encryption import ESPHOME_NOISE_BACKEND
from aioesphomeapi.core import MESSAGE_TYPE_TO_PROTO
from google.protobuf.json_format import MessageToDict
from noise.connection import NoiseConnection

PINNED = {"homeassistant": "2026.6.1", "aioesphomeapi": "45.3.1"}
ROOT = pathlib.Path(__file__).resolve().parents[2]
OUT = ROOT / "crates/ha-integrations/src/esphome/vectors"

PROTO_TO_ID = {cls: mid for mid, cls in MESSAGE_TYPE_TO_PROTO.items()}
TEST_PSK = base64.b64encode(bytes(range(1, 33))).decode()


def check_versions():
    for pkg, want in PINNED.items():
        have = importlib.metadata.version(pkg)
        if have != want:
            sys.exit(f"{pkg} is {have}; these vectors are made with {want}")


def write(name, data):
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / name).write_text(json.dumps(data, indent=1, ensure_ascii=False) + "\n")


def encode_varint(n: int) -> bytes:
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def read_varint(buf: bytearray, pos: int) -> tuple[int, int] | None:
    res = 0
    shift = 0
    while pos < len(buf):
        b = buf[pos]
        pos += 1
        res |= (b & 0x7F) << shift
        if not (b & 0x80):
            return res, pos
        shift += 7
    return None


def make_plaintext_frame(msg) -> bytes:
    mid = PROTO_TO_ID[type(msg)]
    payload = msg.SerializeToString()
    return b"\x00" + encode_varint(len(payload)) + encode_varint(mid) + payload


def make_noise_frame(noise_conn: NoiseConnection, msg) -> bytes:
    mid = PROTO_TO_ID[type(msg)]
    payload = msg.SerializeToString()
    plain = struct.pack(">HH", mid, len(payload)) + payload
    ct = noise_conn.encrypt(plain)
    return struct.pack(">BH", 0x01, len(ct)) + ct


class FakeESPHomeDevice:
    """In-process fake ESPHome native API server (plaintext or Noise)."""

    def __init__(
        self,
        *,
        device_info: api_pb2.DeviceInfoResponse,
        entities: list,
        initial_states: list,
        noise_psk: str | None = None,
        password: str = "",
    ):
        self.device_info = device_info
        self.entities = entities
        self.initial_states = initial_states
        self.noise_psk = noise_psk
        self.password = password
        self.server = None
        self.port = 0
        self.received_commands: list[dict] = []
        self._active_writers: list[tuple[asyncio.StreamWriter, NoiseConnection | None]] = []
        self.connected_event = asyncio.Event()
        self.subscribed_event = asyncio.Event()
        self.reject_connections = False

    async def start(self):
        self.server = await asyncio.start_server(self._handle, "127.0.0.1", 0)
        self.port = self.server.sockets[0].getsockname()[1]

    async def stop(self):
        for w, _ in list(self._active_writers):
            w.close()
        self._active_writers.clear()
        if self.server:
            self.server.close()
            await self.server.wait_closed()

    async def drop_connections(self):
        for w, _ in list(self._active_writers):
            w.close()
            try:
                await w.wait_closed()
            except Exception:
                pass
        self._active_writers.clear()
        self.subscribed_event.clear()

    def push_message(self, msg):
        for w, nc in list(self._active_writers):
            if not w.is_closing():
                frame = (
                    make_noise_frame(nc, msg) if nc else make_plaintext_frame(msg)
                )
                w.write(frame)

    async def flush(self):
        for w, _ in list(self._active_writers):
            if not w.is_closing():
                await w.drain()

    async def _send(self, writer, nc, msg):
        frame = make_noise_frame(nc, msg) if nc else make_plaintext_frame(msg)
        writer.write(frame)
        await writer.drain()

    async def _handle(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter):
        if self.reject_connections:
            writer.close()
            try:
                await writer.wait_closed()
            except Exception:
                pass
            return
        nc: NoiseConnection | None = None
        buf = bytearray()
        try:
            if self.noise_psk is not None:
                # Expect client hello: \x01\x00\x00
                hello = await reader.readexactly(3)
                if hello[0] == 0x00:
                    # Plaintext client connecting to encrypted server -> send 0x01 frame
                    # so client raises RequiresEncryptionAPIError.
                    writer.write(b"\x01\x00\x00")
                    await writer.drain()
                    return
                if hello != b"\x01\x00\x00":
                    return
                # Send ServerHello: 0x01 + name + 0x00 + mac + 0x00
                mac_no_colons = self.device_info.mac_address.replace(":", "").lower()
                sh = (
                    b"\x01"
                    + self.device_info.name.encode()
                    + b"\x00"
                    + mac_no_colons.encode()
                    + b"\x00"
                )
                writer.write(struct.pack(">BH", 0x01, len(sh)) + sh)
                await writer.drain()

                # Read client handshake frame
                hdr = await reader.readexactly(3)
                if hdr[0] != 0x01:
                    return
                flen = (hdr[1] << 8) | hdr[2]
                hs_frame = await reader.readexactly(flen)
                if not hs_frame or hs_frame[0] != 0x00:
                    return

                nc = NoiseConnection.from_name(
                    b"Noise_NNpsk0_25519_ChaChaPoly_SHA256",
                    backend=ESPHOME_NOISE_BACKEND,
                )
                nc.set_as_responder()
                nc.set_psks(base64.b64decode(self.noise_psk))
                nc.set_prologue(b"NoiseAPIInit\x00\x00")
                nc.start_handshake()
                try:
                    nc.read_message(hs_frame[1:])
                    resp_hs = nc.write_message()
                except Exception:
                    err_body = b"\x01Handshake MAC failure"
                    writer.write(struct.pack(">BH", 0x01, len(err_body)) + err_body)
                    await writer.drain()
                    return
                ok_body = b"\x00" + resp_hs
                writer.write(struct.pack(">BH", 0x01, len(ok_body)) + ok_body)
                await writer.drain()

            entry = (writer, nc)
            self._active_writers.append(entry)
            self.connected_event.set()

            while True:
                if nc is not None:
                    hdr = await reader.readexactly(3)
                    if hdr[0] != 0x01:
                        break
                    flen = (hdr[1] << 8) | hdr[2]
                    ct = await reader.readexactly(flen)
                    plain = nc.decrypt(ct)
                    mid = (plain[0] << 8) | plain[1]
                    payload = plain[4:]
                else:
                    chunk = await reader.read(4096)
                    if not chunk:
                        break
                    buf.extend(chunk)
                    pending = []
                    while len(buf) >= 3:
                        if buf[0] == 0x01:
                            # Noise client connecting to plaintext server -> respond with 0x00
                            writer.write(b"\x00\x00\x00")
                            await writer.drain()
                            return
                        if buf[0] != 0x00:
                            return
                        r1 = read_varint(buf, 1)
                        if r1 is None:
                            break
                        plen, pos = r1
                        r2 = read_varint(buf, pos)
                        if r2 is None:
                            break
                        mid, pos = r2
                        if len(buf) < pos + plen:
                            break
                        payload = bytes(buf[pos : pos + plen])
                        del buf[: pos + plen]
                        pending.append((mid, payload))
                    # If HelloRequest + invalid AuthenticationRequest arrive together,
                    # deliver invalid AuthenticationResponse first so aioesphomeapi's
                    # connect(login=True) observes InvalidAuthAPIError before resolving.
                    if (
                        len(pending) >= 2
                        and pending[0][0] == 1
                        and pending[1][0] == 3
                        and self.password
                    ):
                        auth_msg = api_pb2.AuthenticationRequest()
                        auth_msg.ParseFromString(pending[1][1])
                        if auth_msg.password != self.password:
                            pending[0], pending[1] = pending[1], pending[0]
                    for mid, payload in pending:
                        self._on_message(writer, nc, mid, payload)
                    await writer.drain()
                    continue

                self._on_message(writer, nc, mid, payload)
                await writer.drain()
        except (asyncio.IncompleteReadError, ConnectionResetError, BrokenPipeError):
            pass
        finally:
            self._active_writers = [e for e in self._active_writers if e[0] is not writer]
            if not writer.is_closing():
                writer.close()

    def _write_msg(self, writer, nc, msg):
        frame = make_noise_frame(nc, msg) if nc else make_plaintext_frame(msg)
        writer.write(frame)

    def _on_message(self, writer, nc, mid: int, payload: bytes):
        cls = MESSAGE_TYPE_TO_PROTO.get(mid)
        if cls is None:
            return
        msg = cls()
        msg.ParseFromString(payload)

        if mid == 1:  # HelloRequest
            self._write_msg(
                writer,
                nc,
                api_pb2.HelloResponse(
                    api_version_major=1,
                    api_version_minor=10,
                    server_info="esphome v2026.5.0",
                    name=self.device_info.name,
                ),
            )
        elif mid == 3:  # AuthenticationRequest
            invalid = bool(self.password) and msg.password != self.password
            self._write_msg(
                writer,
                nc,
                api_pb2.AuthenticationResponse(invalid_password=invalid),
            )
        elif mid == 5:  # DisconnectRequest
            self._write_msg(writer, nc, api_pb2.DisconnectResponse())
            writer.close()
        elif mid == 7:  # PingRequest
            self._write_msg(writer, nc, api_pb2.PingResponse())
        elif mid == 9:  # DeviceInfoRequest
            self._write_msg(writer, nc, self.device_info)
        elif mid == 11:  # ListEntitiesRequest
            for e in self.entities:
                self._write_msg(writer, nc, e)
            self._write_msg(writer, nc, api_pb2.ListEntitiesDoneResponse())
        elif mid == 20:  # SubscribeStatesRequest
            for st in self.initial_states:
                self._write_msg(writer, nc, st)
            self.subscribed_event.set()
        elif mid in (30, 31, 32, 33, 51, 54, 60, 62):  # Commands
            self.received_commands.append(
                {
                    "type": cls.__name__,
                    "msg_id": mid,
                    "fields": MessageToDict(msg, preserving_proto_field_name=True),
                }
            )
            # Echo back updated state as a real ESPHome device does
            if mid == 30:  # CoverCommandRequest
                self._write_msg(
                    writer,
                    nc,
                    api_pb2.CoverStateResponse(
                        key=msg.key,
                        device_id=msg.device_id,
                        position=msg.position if msg.has_position else 0.5,
                        tilt=msg.tilt if msg.has_tilt else 0.0,
                        current_operation=0,
                    ),
                )
            elif mid == 31:  # FanCommandRequest
                self._write_msg(
                    writer,
                    nc,
                    api_pb2.FanStateResponse(
                        key=msg.key,
                        device_id=msg.device_id,
                        state=msg.state if msg.has_state else True,
                        oscillating=msg.oscillating if msg.has_oscillating else False,
                        speed=msg.speed if msg.has_speed else 0,
                        direction=msg.direction if msg.has_direction else 0,
                        speed_level=msg.speed_level if msg.has_speed_level else 2,
                        preset_mode=msg.preset_mode if msg.has_preset_mode else "",
                    ),
                )
            elif mid == 60:  # LockCommandRequest
                lock_state = {0: 2, 1: 1, 2: 7}.get(msg.command, 0)
                self._write_msg(
                    writer,
                    nc,
                    api_pb2.LockStateResponse(
                        key=msg.key,
                        device_id=msg.device_id,
                        state=lock_state,
                    ),
                )
            elif mid == 33:  # SwitchCommandRequest
                self._write_msg(
                    writer,
                    nc,
                    api_pb2.SwitchStateResponse(
                        key=msg.key, state=msg.state, device_id=msg.device_id
                    ),
                )
            elif mid == 51:  # NumberCommandRequest
                self._write_msg(
                    writer,
                    nc,
                    api_pb2.NumberStateResponse(
                        key=msg.key, state=msg.state, device_id=msg.device_id
                    ),
                )
            elif mid == 54:  # SelectCommandRequest
                self._write_msg(
                    writer,
                    nc,
                    api_pb2.SelectStateResponse(
                        key=msg.key, state=msg.state, device_id=msg.device_id
                    ),
                )
            elif mid == 32:  # LightCommandRequest
                st = api_pb2.LightStateResponse(
                    key=msg.key,
                    device_id=msg.device_id,
                    state=msg.state if msg.has_state else True,
                    brightness=msg.brightness if msg.has_brightness else 1.0,
                    color_mode=msg.color_mode if msg.has_color_mode else 35,
                    color_brightness=msg.color_brightness if msg.has_color_brightness else 1.0,
                    red=msg.red if msg.has_rgb else 1.0,
                    green=msg.green if msg.has_rgb else 1.0,
                    blue=msg.blue if msg.has_rgb else 1.0,
                    white=msg.white if msg.has_white else 0.0,
                    color_temperature=msg.color_temperature if msg.has_color_temperature else 333.0,
                    cold_white=msg.cold_white if msg.has_cold_white else 0.0,
                    warm_white=msg.warm_white if msg.has_warm_white else 0.0,
                    effect=msg.effect if msg.has_effect else "None",
                )
                self._write_msg(writer, nc, st)


def sample_device_fixture():
    device_info = api_pb2.DeviceInfoResponse(
        uses_password=False,
        name="livingroom-node",
        mac_address="AA:BB:CC:DD:EE:01",
        esphome_version="2026.5.0",
        compilation_time="May 10 2026, 12:00:00",
        model="esp32-s3-devkitc-1",
        manufacturer="Espressif",
        friendly_name="Living Room Node",
        webserver_port=80,
        suggested_area="Living Room",
        devices=[api_pb2.DeviceInfo(device_id=101, name="Desk Sub", area_id=1)],
        areas=[api_pb2.AreaInfo(area_id=1, name="Study")],
    )
    entities = [
        api_pb2.ListEntitiesSensorResponse(
            object_id="temperature",
            key=1001,
            name="Temperature",
            unit_of_measurement="°C",
            accuracy_decimals=1,
            force_update=False,
            device_class="temperature",
            state_class=1,  # MEASUREMENT
        ),
        api_pb2.ListEntitiesSensorResponse(
            object_id="total_energy",
            key=1002,
            name="Total Energy",
            unit_of_measurement="kWh",
            accuracy_decimals=2,
            device_class="energy",
            state_class=1,  # MEASUREMENT + legacy AUTO -> total_increasing
            legacy_last_reset_type=2,
        ),
        api_pb2.ListEntitiesSensorResponse(
            object_id="wifi_signal",
            key=1003,
            name="WiFi Signal",
            unit_of_measurement="dBm",
            accuracy_decimals=0,
            device_class="signal_strength",
            state_class=1,
            entity_category=2,  # DIAGNOSTIC
            disabled_by_default=True,
        ),
        api_pb2.ListEntitiesSensorResponse(
            object_id="sub_humidity",
            key=1004,
            name="Humidity",
            unit_of_measurement="%",
            accuracy_decimals=0,
            device_class="humidity",
            state_class=1,
            device_id=101,
        ),
        api_pb2.ListEntitiesTextSensorResponse(
            object_id="firmware_info",
            key=2001,
            name="Firmware Info",
            icon="mdi:chip",
            entity_category=2,  # DIAGNOSTIC
        ),
        api_pb2.ListEntitiesTextSensorResponse(
            object_id="last_boot",
            key=2002,
            name="Last Boot",
            device_class="timestamp",
        ),
        api_pb2.ListEntitiesBinarySensorResponse(
            object_id="motion",
            key=3001,
            name="Motion",
            device_class="motion",
        ),
        api_pb2.ListEntitiesBinarySensorResponse(
            object_id="status",
            key=3002,
            name="Status",
            device_class="connectivity",
            is_status_binary_sensor=True,
            entity_category=2,  # DIAGNOSTIC
        ),
        api_pb2.ListEntitiesSwitchResponse(
            object_id="relay",
            key=4001,
            name="Relay",
            device_class="outlet",
            assumed_state=False,
        ),
        api_pb2.ListEntitiesSwitchResponse(
            object_id="assumed_relay",
            key=4002,
            name="Assumed Relay",
            assumed_state=True,
        ),
        api_pb2.ListEntitiesButtonResponse(
            object_id="restart",
            key=5001,
            name="Restart",
            device_class="restart",
            entity_category=1,  # CONFIG
        ),
        api_pb2.ListEntitiesNumberResponse(
            object_id="brightness_limit",
            key=6001,
            name="Brightness Limit",
            min_value=10.0,
            max_value=100.0,
            step=5.0,
            unit_of_measurement="%",
            mode=2,  # SLIDER
            entity_category=1,  # CONFIG
        ),
        api_pb2.ListEntitiesNumberResponse(
            object_id="gain_ratio",
            key=6002,
            name="Gain Ratio",
            min_value=0.0,
            max_value=0.7,
            step=0.1,
            mode=1,  # BOX
        ),
        api_pb2.ListEntitiesSelectResponse(
            object_id="operating_mode",
            key=7001,
            name="Operating Mode",
            options=["Auto", "Manual", "Sleep"],
            entity_category=1,  # CONFIG
        ),
        api_pb2.ListEntitiesLightResponse(
            object_id="ceiling_lamp",
            key=8001,
            name="Ceiling Lamp",
            supported_color_modes=[35, 11],  # RGB, COLOR_TEMPERATURE
            min_mireds=153.0,
            max_mireds=500.0,
            effects=["None", "Pulse", "Rainbow"],
        ),
        api_pb2.ListEntitiesLightResponse(
            object_id="porch_bulb",
            key=8002,
            name="Porch Bulb",
            supported_color_modes=[1],  # ON_OFF
        ),
        api_pb2.ListEntitiesCoverResponse(
            object_id="living_blinds",
            key=10001,
            name="Living Blinds",
            device_class="blind",
            supports_position=True,
            supports_tilt=True,
            supports_stop=True,
            assumed_state=False,
        ),
        api_pb2.ListEntitiesCoverResponse(
            object_id="garage_door",
            key=10002,
            name="Garage Door",
            device_class="garage",
            supports_position=False,
            supports_tilt=False,
            supports_stop=False,
            assumed_state=True,
        ),
        api_pb2.ListEntitiesFanResponse(
            object_id="ceiling_fan",
            key=11001,
            name="Ceiling Fan",
            supports_oscillation=True,
            supports_speed=True,
            supports_direction=True,
            supported_speed_count=3,
            supported_preset_modes=["Auto", "Sleep", "Breeze"],
        ),
        api_pb2.ListEntitiesFanResponse(
            object_id="exhaust_fan",
            key=11002,
            name="Exhaust Fan",
            supports_oscillation=False,
            supports_speed=False,
            supports_direction=False,
            supported_speed_count=0,
        ),
        api_pb2.ListEntitiesLockResponse(
            object_id="front_door",
            key=12001,
            name="Front Door",
            supports_open=True,
            requires_code=True,
            code_format=r"^\d{4}$",
            assumed_state=False,
        ),
        api_pb2.ListEntitiesLockResponse(
            object_id="side_gate",
            key=12002,
            name="Side Gate",
            supports_open=False,
            requires_code=False,
            assumed_state=True,
        ),
        api_pb2.ListEntitiesEventResponse(
            object_id="keypad", key=13001, name="Keypad", device_id=101,
            device_class="button", event_types=["press", "hold"],
        ),
    ]
    initial_states = [
        api_pb2.SensorStateResponse(key=1001, state=21.3),
        api_pb2.SensorStateResponse(key=1002, state=14.25),
        api_pb2.SensorStateResponse(key=1004, state=52.0, device_id=101),
        api_pb2.TextSensorStateResponse(key=2001, state="2026.5.0-s3"),
        api_pb2.TextSensorStateResponse(key=2002, state="2026-06-01T12:30:00.250000+01:00"),
        api_pb2.BinarySensorStateResponse(key=3001, state=True),
        api_pb2.BinarySensorStateResponse(key=3002, state=True),
        api_pb2.SwitchStateResponse(key=4001, state=False),
        api_pb2.SwitchStateResponse(key=4002, state=True),
        api_pb2.NumberStateResponse(key=6001, state=75.0),
        api_pb2.NumberStateResponse(key=6002, state=0.3),
        api_pb2.SelectStateResponse(key=7001, state="Auto"),
        api_pb2.LightStateResponse(
            key=8001,
            state=True,
            brightness=0.5,
            color_mode=35,  # RGB
            color_brightness=1.0,
            red=1.0,
            green=0.5,
            blue=0.0,
            effect="None",
        ),
        api_pb2.LightStateResponse(key=8002, state=False, color_mode=1),
        api_pb2.CoverStateResponse(key=10001, position=0.5, tilt=0.25, current_operation=0),
        api_pb2.CoverStateResponse(key=10002, position=0.0, current_operation=0),
        api_pb2.FanStateResponse(
            key=11001,
            state=True,
            oscillating=False,
            direction=0,
            speed_level=2,
            preset_mode="",
        ),
        api_pb2.FanStateResponse(key=11002, state=False),
        api_pb2.LockStateResponse(key=12001, state=1),  # LOCKED
        api_pb2.LockStateResponse(key=12002, state=0),  # NONE -> unknown
    ]
    return device_info, entities, initial_states


def snapshot_states(hass, entry_id: str) -> dict:
    from homeassistant.helpers import entity_registry as er

    ent_reg = er.async_get(hass)
    ours = {e.entity_id for e in er.async_entries_for_config_entry(ent_reg, entry_id)}
    out = {}
    for st in sorted(hass.states.async_all(), key=lambda s: s.entity_id):
        if st.entity_id not in ours:
            continue
        if st.entity_id.startswith(("button.", "event.")) and st.state not in ("unknown", "unavailable"):
            state_val = "<timestamp>"
        else:
            state_val = st.state
        out[st.entity_id] = {
            "state": state_val,
            "attributes": dict(st.attributes),
        }
    return out


def snapshot_registries(hass, entry_id: str) -> dict:
    from homeassistant.helpers import device_registry as dr, entity_registry as er

    dev_reg = dr.async_get(hass)
    ent_reg = er.async_get(hass)
    devices = []
    for d in sorted(
        dr.async_entries_for_config_entry(dev_reg, entry_id),
        key=lambda x: (sorted(x.connections), sorted(x.identifiers)),
    ):
        devices.append(
            {
                "name": d.name,
                "manufacturer": d.manufacturer,
                "model": d.model,
                "sw_version": d.sw_version,
                "configuration_url": d.configuration_url,
                "connections": sorted([list(c) for c in d.connections]),
                "identifiers": sorted([list(i) for i in d.identifiers]),
                "has_via_device": d.via_device_id is not None,
                "area_id": d.area_id,
            }
        )
    entities = []
    for e in sorted(
        er.async_entries_for_config_entry(ent_reg, entry_id),
        key=lambda x: x.entity_id,
    ):
        entities.append(
            {
                "entity_id": e.entity_id,
                "unique_id": e.unique_id,
                "original_name": e.original_name,
                "original_icon": e.original_icon,
                "original_device_class": e.original_device_class,
                "entity_category": e.entity_category.value if e.entity_category else None,
                "unit_of_measurement": e.unit_of_measurement,
                "disabled_by": e.disabled_by.value if e.disabled_by else None,
                "has_entity_name": e.has_entity_name,
                "options": dict(e.options),
                **({"capabilities": e.capabilities} if e.domain == "event" else {}),
            }
        )
    return {"devices": devices, "entities": entities}


async def boot_hass(tmpdir: str):
    import serialx.common
    from homeassistant import bootstrap, core, loader
    from homeassistant.auth import auth_manager_from_config
    from homeassistant.components import zeroconf as ha_zc
    from homeassistant.config_entries import ConfigEntries
    from homeassistant.setup import async_setup_component

    for scheme in [k for k in serialx.common._REGISTERED_URI_HANDLERS if k.startswith("esphome-hass")]:
        serialx.common._REGISTERED_URI_HANDLERS.pop(scheme, None)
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
    for domain in ("homeassistant", "http"):
        assert await async_setup_component(hass, domain, conf), domain

    # Stub zeroconf so nothing opens real mDNS sockets (reuse one instance per hass)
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
    return hass


async def run_device_scenarios():
    from datetime import datetime
    from homeassistant.config_entries import ConfigEntry

    scenarios = {}

    # --- Scenario 1: Plaintext full device ---
    device_info, entities, initial_states = sample_device_fixture()
    fake = FakeESPHomeDevice(
        device_info=device_info,
        entities=entities,
        initial_states=initial_states,
    )
    await fake.start()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            hass = await boot_hass(tmp)
            try:
                entry = ConfigEntry(
                    version=1,
                    minor_version=1,
                    domain="esphome",
                    title="Living Room Node",
                    data={
                        "host": "127.0.0.1",
                        "port": fake.port,
                        "password": "",
                        "noise_psk": "",
                        "device_name": "livingroom-node",
                    },
                    options={"allow_service_calls": False},
                    source="user",
                    unique_id="aa:bb:cc:dd:ee:01",
                    discovery_keys={},
                    subentries_data=(),
                )
                await hass.config_entries.async_add(entry)
                await asyncio.wait_for(fake.subscribed_event.wait(), timeout=10)
                await asyncio.sleep(0.3)
                await hass.async_block_till_done()

                initial_snap = snapshot_states(hass, entry.entry_id)
                registries = snapshot_registries(hass, entry.entry_id)

                # Step 2: Push sensor/binary_sensor updates (including missing & NaN)
                fake.push_message(api_pb2.SensorStateResponse(key=1001, state=22.7))
                fake.push_message(api_pb2.SensorStateResponse(key=1002, missing_state=True))
                fake.push_message(api_pb2.SensorStateResponse(key=1004, state=float("nan"), device_id=101))
                fake.push_message(api_pb2.BinarySensorStateResponse(key=3001, state=False))
                fake.push_message(api_pb2.TextSensorStateResponse(key=2001, state="2026.5.1-s3"))
                fake.push_message(api_pb2.TextSensorStateResponse(key=2002, state="not-a-timestamp"))
                fake.push_message(
                    api_pb2.LightStateResponse(
                        key=8001,
                        state=True,
                        brightness=0.9,
                        color_mode=35,
                        color_brightness=1.0,
                        red=1.0,
                        green=0.5,
                        blue=0.0,
                        effect="None",
                    )
                )
                fake.push_message(
                    api_pb2.CoverStateResponse(
                        key=10001, position=0.0, tilt=0.0, current_operation=2
                    )
                )
                fake.push_message(
                    api_pb2.CoverStateResponse(
                        key=10002, position=1.0, current_operation=1
                    )
                )
                fake.push_message(
                    api_pb2.FanStateResponse(
                        key=11001,
                        state=True,
                        oscillating=True,
                        direction=1,
                        speed_level=3,
                        preset_mode="Breeze",
                    )
                )
                # Freeze just EventEntity's clock to check millisecond truncation.
                occurred = "2026-06-01T11:00:00.012987Z"
                with patch("homeassistant.components.event.dt_util") as event_clock:
                    event_clock.utcnow.return_value = datetime.fromisoformat(occurred)
                    fake.push_message(api_pb2.EventResponse(key=13001, device_id=101, event_type="hold"))
                    fake.push_message(api_pb2.LockStateResponse(key=12001, state=3))  # JAMMED
                    fake.push_message(api_pb2.LockStateResponse(key=12002, state=4))  # LOCKING
                    await fake.flush()
                    await asyncio.sleep(0.2)
                    await hass.async_block_till_done()
                after_updates = snapshot_states(hass, entry.entry_id)

                event_id = "event.study_desk_sub_keypad"
                event_state = hass.states.get(event_id).state

                # Step 3: Call services across switch, button, number, select, light, cover, fan, lock
                service_calls = [
                    ("switch", "turn_on", {"entity_id": "switch.living_room_living_room_node_relay"}),
                    ("switch", "toggle", {"entity_id": "switch.living_room_living_room_node_relay"}),
                    ("button", "press", {"entity_id": "button.living_room_living_room_node_restart"}),
                    ("number", "set_value", {"entity_id": "number.living_room_living_room_node_brightness_limit", "value": 85.0}),
                    ("number", "set_value", {"entity_id": "number.living_room_living_room_node_gain_ratio", "value": 0.7}),
                    ("select", "select_option", {"entity_id": "select.living_room_living_room_node_operating_mode", "option": "Sleep"}),
                    (
                        "light",
                        "turn_on",
                        {
                            "entity_id": "light.living_room_living_room_node_ceiling_lamp",
                            "brightness": 200,
                            "rgb_color": [255, 128, 0],
                            "transition": 2.5,
                        },
                    ),
                    (
                        "light",
                        "turn_on",
                        {
                            "entity_id": "light.living_room_living_room_node_ceiling_lamp",
                            "color_temp_kelvin": 3000,
                            "effect": "Pulse",
                        },
                    ),
                    (
                        "light",
                        "turn_off",
                        {
                            "entity_id": "light.living_room_living_room_node_ceiling_lamp",
                            "transition": 1.0,
                        },
                    ),
                    (
                        "light",
                        "turn_on",
                        {
                            "entity_id": "light.living_room_living_room_node_porch_bulb",
                            "flash": "short",
                        },
                    ),
                    (
                        "cover",
                        "open_cover",
                        {"entity_id": "cover.living_room_living_room_node_living_blinds"},
                    ),
                    (
                        "cover",
                        "set_cover_position",
                        {
                            "entity_id": "cover.living_room_living_room_node_living_blinds",
                            "position": 40,
                        },
                    ),
                    (
                        "cover",
                        "set_cover_tilt_position",
                        {
                            "entity_id": "cover.living_room_living_room_node_living_blinds",
                            "tilt_position": 75,
                        },
                    ),
                    (
                        "cover",
                        "open_cover_tilt",
                        {"entity_id": "cover.living_room_living_room_node_living_blinds"},
                    ),
                    (
                        "cover",
                        "close_cover_tilt",
                        {"entity_id": "cover.living_room_living_room_node_living_blinds"},
                    ),
                    (
                        "cover",
                        "stop_cover",
                        {"entity_id": "cover.living_room_living_room_node_living_blinds"},
                    ),
                    (
                        "cover",
                        "close_cover",
                        {"entity_id": "cover.living_room_living_room_node_living_blinds"},
                    ),
                    (
                        "fan",
                        "set_percentage",
                        {
                            "entity_id": "fan.living_room_living_room_node_ceiling_fan",
                            "percentage": 33,
                        },
                    ),
                    (
                        "fan",
                        "increase_speed",
                        {"entity_id": "fan.living_room_living_room_node_ceiling_fan"},
                    ),
                    (
                        "fan",
                        "oscillate",
                        {
                            "entity_id": "fan.living_room_living_room_node_ceiling_fan",
                            "oscillating": False,
                        },
                    ),
                    (
                        "fan",
                        "set_direction",
                        {
                            "entity_id": "fan.living_room_living_room_node_ceiling_fan",
                            "direction": "forward",
                        },
                    ),
                    (
                        "fan",
                        "set_preset_mode",
                        {
                            "entity_id": "fan.living_room_living_room_node_ceiling_fan",
                            "preset_mode": "Sleep",
                        },
                    ),
                    (
                        "fan",
                        "set_percentage",
                        {
                            "entity_id": "fan.living_room_living_room_node_ceiling_fan",
                            "percentage": 0,
                        },
                    ),
                    (
                        "fan",
                        "turn_on",
                        {
                            "entity_id": "fan.living_room_living_room_node_ceiling_fan",
                            "percentage": 100,
                        },
                    ),
                    (
                        "fan",
                        "turn_off",
                        {"entity_id": "fan.living_room_living_room_node_ceiling_fan"},
                    ),
                    (
                        "lock",
                        "unlock",
                        {
                            "entity_id": "lock.living_room_living_room_node_front_door",
                            "code": "1234",
                        },
                    ),
                    (
                        "lock",
                        "open",
                        {
                            "entity_id": "lock.living_room_living_room_node_front_door",
                            "code": "1234",
                        },
                    ),
                    (
                        "lock",
                        "lock",
                        {
                            "entity_id": "lock.living_room_living_room_node_front_door",
                            "code": "1234",
                        },
                    ),
                ]
                service_results = []
                for domain, service, data in service_calls:
                    fake.received_commands.clear()
                    await hass.services.async_call(domain, service, data, blocking=True)
                    await asyncio.sleep(0.15)
                    await hass.async_block_till_done()
                    eid = data["entity_id"]
                    st = hass.states.get(eid)
                    st_val = "<timestamp>" if domain == "button" and st and st.state not in ("unknown", "unavailable") else (st.state if st else None)
                    service_results.append(
                        {
                            "call": {"domain": domain, "service": service, "data": data},
                            "commands": list(fake.received_commands),
                            "entity_state": {
                                "state": st_val,
                                "attributes": dict(st.attributes) if st else {},
                            },
                        }
                    )

                # Step 4: Disconnect -> unavailable (except status binary_sensor!)
                fake.reject_connections = True
                await fake.drop_connections()
                await asyncio.sleep(0.4)
                await hass.async_block_till_done()
                after_disconnect = snapshot_states(hass, entry.entry_id)

                # Allow reconnect
                fake.reject_connections = False
                await asyncio.wait_for(fake.subscribed_event.wait(), timeout=15)
                await asyncio.sleep(0.3)
                await hass.async_block_till_done()
                after_reconnect = snapshot_states(hass, entry.entry_id)

                assert hass.states.get(event_id).state == event_state
                scenarios["plaintext_device"] = {
                    "event": {"occurred": occurred, "state": event_state},
                    "registries": registries,
                    "initial_states": initial_snap,
                    "after_updates": after_updates,
                    "service_results": service_results,
                    "after_disconnect": after_disconnect,
                    "after_reconnect": after_reconnect,
                }
            finally:
                await hass.async_stop()
    finally:
        await fake.stop()

    # --- Scenario 2: Noise encrypted device ---
    enc_info = api_pb2.DeviceInfoResponse(
        uses_password=False,
        name="kitchen-plug",
        mac_address="AA:BB:CC:DD:EE:02",
        esphome_version="2026.5.0",
        model="esp8266",
        project_name="esphome.smart-plug",
        project_version="1.2.0",
        friendly_name="Kitchen Plug",
    )
    enc_entities = [
        api_pb2.ListEntitiesSensorResponse(
            object_id="power",
            key=9001,
            name="Power",
            unit_of_measurement="W",
            accuracy_decimals=1,
            device_class="power",
            state_class=1,
        ),
        api_pb2.ListEntitiesSwitchResponse(
            object_id="plug",
            key=9002,
            name="Plug",
            device_class="outlet",
        ),
    ]
    enc_states = [
        api_pb2.SensorStateResponse(key=9001, state=42.5),
        api_pb2.SwitchStateResponse(key=9002, state=True),
    ]
    fake_enc = FakeESPHomeDevice(
        device_info=enc_info,
        entities=enc_entities,
        initial_states=enc_states,
        noise_psk=TEST_PSK,
    )
    await fake_enc.start()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            hass = await boot_hass(tmp)
            try:
                entry = ConfigEntry(
                    version=1,
                    minor_version=1,
                    domain="esphome",
                    title="Kitchen Plug",
                    data={
                        "host": "127.0.0.1",
                        "port": fake_enc.port,
                        "password": "",
                        "noise_psk": TEST_PSK,
                        "device_name": "kitchen-plug",
                    },
                    options={"allow_service_calls": False},
                    source="user",
                    unique_id="aa:bb:cc:dd:ee:02",
                    discovery_keys={},
                    subentries_data=(),
                )
                await hass.config_entries.async_add(entry)
                await asyncio.wait_for(fake_enc.subscribed_event.wait(), timeout=10)
                await asyncio.sleep(0.3)
                await hass.async_block_till_done()

                enc_regs = snapshot_registries(hass, entry.entry_id)
                enc_initial = snapshot_states(hass, entry.entry_id)

                fake_enc.received_commands.clear()
                await hass.services.async_call(
                    "switch",
                    "turn_off",
                    {"entity_id": "switch.kitchen_plug_plug"},
                    blocking=True,
                )
                await asyncio.sleep(0.2)
                await hass.async_block_till_done()
                enc_after_off = snapshot_states(hass, entry.entry_id)

                scenarios["noise_encrypted"] = {
                    "noise_psk": TEST_PSK,
                    "registries": enc_regs,
                    "initial_states": enc_initial,
                    "commands": list(fake_enc.received_commands),
                    "after_off": enc_after_off,
                }
            finally:
                await hass.async_stop()
    finally:
        await fake_enc.stop()

    return scenarios


def clean_flow_result(res: dict, port_map: dict[int, str]) -> dict:
    import voluptuous_serialize as vs

    out = {"type": str(res["type"].value if hasattr(res["type"], "value") else res["type"])}
    if "step_id" in res and res["step_id"] is not None:
        out["step_id"] = res["step_id"]
    if "reason" in res and res["reason"] is not None:
        out["reason"] = res["reason"]
    if "errors" in res and res["errors"] is not None:
        out["errors"] = dict(res["errors"])
    if "description_placeholders" in res and res["description_placeholders"] is not None:
        out["description_placeholders"] = dict(res["description_placeholders"])
    if "data_schema" in res and res["data_schema"] is not None:
        schema = vs.convert(res["data_schema"])
        for field in schema:
            if field.get("name") == "port" and field.get("default") in port_map:
                field["default"] = port_map[field["default"]]
        out["data_schema"] = schema
    if "title" in res and res["title"] is not None:
        out["title"] = res["title"]
    if "data" in res and res["data"] is not None:
        data = dict(res["data"])
        if data.get("port") in port_map:
            data["port"] = port_map[data["port"]]
        out["data"] = data
    if "options" in res and res["options"] is not None:
        out["options"] = dict(res["options"])
    if "result" in res and res["result"] is not None:
        ent = res["result"]
        out["unique_id"] = ent.unique_id
        out["version"] = ent.version
        out["minor_version"] = ent.minor_version
    return out


async def run_config_flow_scenarios():
    from homeassistant.config_entries import SOURCE_USER

    scenarios = {}

    # Plaintext device
    d1 = FakeESPHomeDevice(
        device_info=api_pb2.DeviceInfoResponse(
            name="plain-node",
            friendly_name="Plain Node",
            mac_address="AA:BB:CC:DD:EE:11",
            esphome_version="2026.5.0",
            model="esp32",
        ),
        entities=[],
        initial_states=[],
    )
    # Encrypted device
    d2 = FakeESPHomeDevice(
        device_info=api_pb2.DeviceInfoResponse(
            name="enc-node",
            friendly_name="Encrypted Node",
            mac_address="AA:BB:CC:DD:EE:12",
            esphome_version="2026.5.0",
            model="esp32",
        ),
        entities=[],
        initial_states=[],
        noise_psk=TEST_PSK,
    )
    # Password device
    d3 = FakeESPHomeDevice(
        device_info=api_pb2.DeviceInfoResponse(
            uses_password=True,
            name="pw-node",
            friendly_name="Password Node",
            mac_address="AA:BB:CC:DD:EE:13",
            esphome_version="2026.5.0",
            model="esp32",
        ),
        entities=[],
        initial_states=[],
        password="secret-password",
    )
    await d1.start()
    await d2.start()
    await d3.start()
    # Closed port for connection_error
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    closed_port = s.getsockname()[1]
    s.close()

    port_map = {
        d1.port: "<port_plain>",
        d2.port: "<port_enc>",
        d3.port: "<port_pw>",
        closed_port: "<port_closed>",
    }

    try:
        with tempfile.TemporaryDirectory() as tmp:
            hass = await boot_hass(tmp)
            try:
                # Prevent actual entry setup during flow tests so we isolate flow replies
                async def noop_setup(_hass, _entry):
                    return True

                with (
                    patch(
                        "homeassistant.components.esphome.async_setup_entry",
                        side_effect=noop_setup,
                    ),
                    patch(
                        "homeassistant.components.esphome.async_unload_entry",
                        side_effect=noop_setup,
                    ),
                ):
                    # 1. Plaintext + duplicate abort
                    r0 = await hass.config_entries.flow.async_init(
                        "esphome", context={"source": SOURCE_USER}
                    )
                    r1 = await hass.config_entries.flow.async_configure(
                        r0["flow_id"], {"host": "127.0.0.1", "port": d1.port}
                    )
                    r_dup0 = await hass.config_entries.flow.async_init(
                        "esphome", context={"source": SOURCE_USER}
                    )
                    r_dup1 = await hass.config_entries.flow.async_configure(
                        r_dup0["flow_id"], {"host": "127.0.0.1", "port": d1.port}
                    )
                    scenarios["plaintext_and_duplicate"] = [
                        clean_flow_result(r0, port_map),
                        clean_flow_result(r1, port_map),
                        clean_flow_result(r_dup1, port_map),
                    ]

                    # 2. Encrypted: bad PSK then good PSK
                    e0 = await hass.config_entries.flow.async_init(
                        "esphome", context={"source": SOURCE_USER}
                    )
                    e1 = await hass.config_entries.flow.async_configure(
                        e0["flow_id"], {"host": "127.0.0.1", "port": d2.port}
                    )
                    bad_psk = base64.b64encode(bytes([0x55] * 32)).decode()
                    e2 = await hass.config_entries.flow.async_configure(
                        e0["flow_id"], {"noise_psk": bad_psk}
                    )
                    e3 = await hass.config_entries.flow.async_configure(
                        e0["flow_id"], {"noise_psk": TEST_PSK}
                    )
                    scenarios["encrypted_bad_then_good_psk"] = [
                        clean_flow_result(e1, port_map),
                        clean_flow_result(e2, port_map),
                        clean_flow_result(e3, port_map),
                    ]

                    # 3. Password auth: wrong then right
                    p0 = await hass.config_entries.flow.async_init(
                        "esphome", context={"source": SOURCE_USER}
                    )
                    p1 = await hass.config_entries.flow.async_configure(
                        p0["flow_id"], {"host": "127.0.0.1", "port": d3.port}
                    )
                    p2 = await hass.config_entries.flow.async_configure(
                        p0["flow_id"], {"password": "wrong"}
                    )
                    p3 = await hass.config_entries.flow.async_configure(
                        p0["flow_id"], {"password": "secret-password"}
                    )
                    scenarios["password_auth"] = [
                        clean_flow_result(p1, port_map),
                        clean_flow_result(p2, port_map),
                        clean_flow_result(p3, port_map),
                    ]

                    # 4. Connection error
                    c0 = await hass.config_entries.flow.async_init(
                        "esphome", context={"source": SOURCE_USER}
                    )
                    c1 = await hass.config_entries.flow.async_configure(
                        c0["flow_id"], {"host": "127.0.0.1", "port": closed_port}
                    )
                    scenarios["connection_error"] = [
                        clean_flow_result(c1, port_map),
                    ]
            finally:
                await hass.async_stop()
    finally:
        await d1.stop()
        await d2.stop()
        await d3.stop()

    return scenarios


async def main_async():
    device_vectors = await run_device_scenarios()
    write("device.json", device_vectors)
    flow_vectors = await run_config_flow_scenarios()
    write("config_flow.json", flow_vectors)


def main():
    check_versions()
    asyncio.run(main_async())
    print("Wrote ESPHome vectors to", OUT)


if __name__ == "__main__":
    main()
