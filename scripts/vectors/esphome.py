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
- crates/ha-integrations/src/esphome/vectors/reports.json
- crates/ha-integrations/src/esphome/vectors/climate.json
- crates/ha-integrations/src/esphome/vectors/media_player.json
- crates/ha-integrations/src/esphome/vectors/actions.json
- crates/ha-integrations/src/esphome/vectors/config_flow.json
- crates/ha-integrations/src/esphome/vectors/entry_flows.json
- crates/ha-integrations/src/esphome/vectors/logs.json

Name one or more of the files to write only those (each is independent).
All device addresses, MACs, keys and names are made up. Run twice: output
must be identical.
"""

import asyncio
import base64
import contextlib
import importlib.metadata
import json
import math
import pathlib
import socket
import struct
import sys
import tempfile
from types import MappingProxyType, SimpleNamespace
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
        api_minor: int = 10,
    ):
        self.api_minor = api_minor
        self.climate_states: dict = {}
        self.media_player_states: dict = {}
        # `ExecuteServiceResponse` fields by service key; no reply without one.
        self.action_replies: dict[int, dict] = {}
        # Every packet of these types the client sends, as `[id, hex]`.
        self.sent: list[list] = []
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
                    api_version_minor=self.api_minor,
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
        elif mid in (34, 38, 40, 42, 130):
            self.sent.append([mid, payload.hex()])
            if mid == 42 and (reply := self.action_replies.get(msg.key)) is not None:
                self._write_msg(
                    writer, nc, api_pb2.ExecuteServiceResponse(call_id=msg.call_id, **reply)
                )
        elif mid in (30, 31, 32, 33, 48, 51, 54, 60, 62, 65):  # Commands
            self.received_commands.append(
                {
                    "type": cls.__name__,
                    "msg_id": mid,
                    "fields": MessageToDict(msg, preserving_proto_field_name=True),
                }
            )
            # Echo back updated state as a real ESPHome device does
            if mid in (48, 65):  # ClimateCommandRequest, MediaPlayerCommandRequest
                apply = self._apply_climate if mid == 48 else self._apply_media_player
                reply = apply(msg)
                # The exact bytes, for the test to compare and to replay.
                self.received_commands[-1]["payload"] = payload.hex()
                self.received_commands[-1]["reply"] = reply.SerializeToString().hex()
                self._write_msg(writer, nc, reply)
            elif mid == 30:  # CoverCommandRequest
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


def _climate_fields():
    """(command flag, command field, state field) of `ClimateCommandRequest`."""
    for name in (
        "mode",
        "target_temperature",
        "target_temperature_low",
        "target_temperature_high",
        "fan_mode",
        "swing_mode",
        "custom_fan_mode",
        "preset",
        "custom_preset",
        "target_humidity",
    ):
        yield f"has_{name}", name


def _apply_climate(self, msg):
    key = (msg.key, msg.device_id)
    state = api_pb2.ClimateStateResponse()
    previous = self.climate_states.get(key) or next(
        (
            st
            for st in self.initial_states
            if isinstance(st, api_pb2.ClimateStateResponse)
            and (st.key, st.device_id) == key
        ),
        None,
    )
    if previous is not None:
        state.CopyFrom(previous)
    state.key, state.device_id = key
    for flag, name in _climate_fields():
        if getattr(msg, flag):
            setattr(state, name, getattr(msg, name))
    # A custom mode replaces the standard one, and the other way round.
    if msg.has_fan_mode:
        state.custom_fan_mode = ""
    if msg.has_preset:
        state.custom_preset = ""
    if msg.unused_has_legacy_away:
        state.unused_legacy_away = msg.unused_legacy_away
    self.climate_states[key] = state
    return state


FakeESPHomeDevice._apply_climate = _apply_climate


def _apply_media_player(self, msg):
    """The state a media player reports after a command."""
    key = (msg.key, msg.device_id)
    state = api_pb2.MediaPlayerStateResponse(key=msg.key, device_id=msg.device_id, state=1)
    if key in self.media_player_states:
        state.CopyFrom(self.media_player_states[key])
    if msg.has_command:
        # PLAY, PAUSE, STOP, TURN_ON, TURN_OFF
        state.state = {0: 2, 1: 3, 2: 1, 12: 6, 13: 5}.get(msg.command, state.state)
        state.muted = {3: True, 4: False}.get(msg.command, state.muted)
    if msg.has_volume:
        state.volume = msg.volume
    if msg.has_media_url:
        # PLAYING, for an announcement too, as the firmware reports it: HA
        # raises for ANNOUNCING.
        state.state = 2
    self.media_player_states[key] = state
    return state


FakeESPHomeDevice._apply_media_player = _apply_media_player


def climate_fixture():
    device_info = api_pb2.DeviceInfoResponse(
        name="climate-node",
        mac_address="AA:BB:CC:DD:EE:02",
        esphome_version="2026.5.0",
        model="esp32dev",
        manufacturer="Espressif",
        friendly_name="Climate Node",
    )
    entities = [
        api_pb2.ListEntitiesClimateResponse(
            object_id="bedroom_ac",
            key=14001,
            name="Bedroom AC",
            feature_flags=1 | 8 | 16 | 32,
            supported_modes=[0, 1, 2, 3, 4, 5, 6],
            supported_fan_modes=[2, 3, 4, 5, 9],
            supported_custom_fan_modes=["Turbo"],
            supported_swing_modes=[0, 2, 3, 1],
            supported_presets=[0, 1, 2, 5],
            supported_custom_presets=["Silent"],
            visual_min_temperature=16.0,
            visual_max_temperature=30.0,
            visual_target_temperature_step=0.5,
            visual_current_temperature_step=0.1,
            visual_min_humidity=30.0,
            visual_max_humidity=70.0,
        ),
        api_pb2.ListEntitiesClimateResponse(
            object_id="floor_heating",
            key=14002,
            name="Floor Heating",
            icon="mdi:heating-coil",
            feature_flags=1 | 2,
            supported_modes=[0, 3, 2, 6, 1],
            visual_min_temperature=5.0,
            visual_max_temperature=35.0,
            visual_target_temperature_step=0.5,
        ),
        api_pb2.ListEntitiesClimateResponse(
            object_id="dual_zone",
            key=14003,
            name="Dual Zone",
            feature_flags=1 | 4 | 32,
            supported_modes=[0, 1],
            visual_min_temperature=10.0,
            visual_max_temperature=32.0,
            visual_target_temperature_step=1.0,
        ),
        api_pb2.ListEntitiesClimateResponse(
            object_id="towel_rail",
            key=14004,
            name="Towel Rail",
            supported_modes=[3],
            visual_min_temperature=10.0,
            visual_max_temperature=40.0,
            visual_target_temperature_step=5.0,
        ),
    ]
    initial_states = [
        api_pb2.ClimateStateResponse(
            key=14001,
            mode=2,  # COOL
            action=2,  # COOLING
            current_temperature=23.45,
            target_temperature=21.0,
            current_humidity=45.5,
            target_humidity=50.0,
            fan_mode=2,  # AUTO
            swing_mode=0,
            preset=0,
        ),
        api_pb2.ClimateStateResponse(
            key=14002,
            mode=3,  # HEAT
            current_temperature=19.3,
            target_temperature=18.0,
            target_temperature_low=20.5,
            target_temperature_high=25.0,
        ),
        api_pb2.ClimateStateResponse(
            key=14003,
            mode=1,  # HEAT_COOL
            action=4,  # IDLE
            current_temperature=21.6,
            target_temperature_low=19.0,
            target_temperature_high=24.0,
        ),
        # The towel rail has no state yet.
    ]
    return device_info, entities, initial_states


def legacy_climate_fixture():
    """A node whose API predates `feature_flags` (1.13) and presets (1.5)."""
    device_info = api_pb2.DeviceInfoResponse(
        name="legacy-node",
        mac_address="AA:BB:CC:DD:EE:03",
        esphome_version="2024.1.0",
        friendly_name="Legacy Node",
    )
    entities = [
        api_pb2.ListEntitiesClimateResponse(
            object_id="thermostat",
            key=15001,
            name="Thermostat",
            supports_current_temperature=True,
            supports_two_point_target_temperature=True,
            supports_action=True,
            supported_modes=[0, 1],
            legacy_supports_away=True,
            supported_presets=[1, 6],
            visual_min_temperature=7.0,
            visual_max_temperature=28.0,
            visual_target_temperature_step=0.1,
        ),
    ]
    initial_states = [
        api_pb2.ClimateStateResponse(
            key=15001,
            mode=1,
            action=3,
            current_temperature=20.0,
            target_temperature_low=19.5,
            target_temperature_high=23.5,
            preset=6,  # SLEEP
        ),
    ]
    return device_info, entities, initial_states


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
                **(
                    {
                        "capabilities": e.capabilities,
                        "supported_features": e.supported_features,
                        "translation_key": e.translation_key,
                    }
                    if e.domain in ("climate", "media_player")
                    else {}
                ),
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


def wire(msg) -> list:
    return [PROTO_TO_ID[type(msg)], msg.SerializeToString(deterministic=True).hex()]


async def call_and_record(hass, fake, service: str, data: dict) -> dict:
    fake.received_commands.clear()
    domain = data["entity_id"].split(".")[0]
    out = {"call": {"domain": domain, "service": service, "data": data}}
    try:
        await hass.services.async_call(domain, service, data, blocking=True)
    except Exception as err:  # noqa: BLE001
        out["error"] = {
            "translation_domain": getattr(err, "translation_domain", None),
            "translation_key": getattr(err, "translation_key", None),
            "translation_placeholders": getattr(err, "translation_placeholders", None),
            "message": str(err),
        }
    await asyncio.sleep(0.15)
    await hass.async_block_till_done()
    st = hass.states.get(data["entity_id"])
    out["commands"] = list(fake.received_commands)
    out["entity_state"] = {"state": st.state, "attributes": dict(st.attributes)}
    return out


async def run_entity_scenario(
    fixture, *, api_minor: int, units: str, updates: list, calls: list
) -> dict:
    from homeassistant.config_entries import ConfigEntry
    from homeassistant.util.unit_system import METRIC_SYSTEM, US_CUSTOMARY_SYSTEM

    device_info, entities, initial_states = fixture()
    fake = FakeESPHomeDevice(
        device_info=device_info,
        entities=entities,
        initial_states=initial_states,
        api_minor=api_minor,
    )
    await fake.start()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            hass = await boot_hass(tmp)
            try:
                hass.config.internal_url = "http://192.0.2.5:8123"
                hass.config.units = (
                    US_CUSTOMARY_SYSTEM if units == "us_customary" else METRIC_SYSTEM
                )
                entry = ConfigEntry(
                    version=1,
                    minor_version=1,
                    domain="esphome",
                    title=device_info.friendly_name,
                    data={
                        "host": "127.0.0.1",
                        "port": fake.port,
                        "password": "",
                        "noise_psk": "",
                        "device_name": device_info.name,
                    },
                    options={"allow_service_calls": False},
                    source="user",
                    unique_id=device_info.mac_address.lower(),
                    discovery_keys={},
                    subentries_data=(),
                )
                await hass.config_entries.async_add(entry)
                await asyncio.wait_for(fake.subscribed_event.wait(), timeout=10)
                await asyncio.sleep(0.3)
                await hass.async_block_till_done()
                out = {
                    "api_minor": api_minor,
                    "units": units,
                    "device_info": device_info.SerializeToString().hex(),
                    "entities": [wire(e) for e in entities],
                    "states": [wire(s) for s in initial_states],
                    "updates": [wire(s) for s in updates],
                    "initial_states": snapshot_states(hass, entry.entry_id),
                    "registries": snapshot_registries(hass, entry.entry_id),
                }
                if updates:
                    for msg in updates:
                        fake.push_message(msg)
                        fake.climate_states[(msg.key, msg.device_id)] = msg
                        fake.media_player_states[(msg.key, msg.device_id)] = msg
                    await fake.flush()
                    await asyncio.sleep(0.2)
                    await hass.async_block_till_done()
                    out["after_updates"] = snapshot_states(hass, entry.entry_id)
                out["service_calls"] = [
                    await call_and_record(hass, fake, service, data)
                    for service, data in calls
                ]
                fake.reject_connections = True
                await fake.drop_connections()
                await asyncio.sleep(0.4)
                await hass.async_block_till_done()
                out["after_disconnect"] = snapshot_states(hass, entry.entry_id)
                fake.reject_connections = False
                await asyncio.wait_for(fake.subscribed_event.wait(), timeout=60)
                await asyncio.sleep(0.3)
                await hass.async_block_till_done()
                out["after_reconnect"] = snapshot_states(hass, entry.entry_id)
                return out
            finally:
                await hass.async_stop(force=True)
    finally:
        await fake.stop()


async def run_climate_scenarios() -> dict:
    ac = "climate.climate_node_bedroom_ac"
    floor = "climate.climate_node_floor_heating"
    dual = "climate.climate_node_dual_zone"
    rail = "climate.climate_node_towel_rail"
    legacy = "climate.legacy_node_thermostat"
    updates = [
        api_pb2.ClimateStateResponse(
            key=14001,
            mode=3,  # HEAT
            action=3,  # HEATING
            current_temperature=19.25,
            target_temperature=21.5,
            current_humidity=46.5,
            target_humidity=45.0,
            custom_fan_mode="Turbo",
            swing_mode=2,
            custom_preset="Silent",
        ),
        api_pb2.ClimateStateResponse(
            key=14002,
            mode=6,  # AUTO
            current_temperature=float("nan"),
            target_temperature=18.0,
            target_temperature_low=20.0,
            target_temperature_high=24.0,
        ),
        api_pb2.ClimateStateResponse(
            key=14003,
            mode=0,
            action=0,
            current_temperature=21.4,
            target_temperature_low=float("nan"),
            target_temperature_high=24.5,
        ),
    ]
    calls = [
        ("set_temperature", {"entity_id": ac, "temperature": 22.5}),
        ("set_temperature", {"entity_id": ac, "temperature": 23, "hvac_mode": "cool"}),
        ("set_temperature", {"entity_id": ac, "temperature": 31}),
        ("set_temperature", {"entity_id": ac, "temperature": 10}),
        ("set_hvac_mode", {"entity_id": ac, "hvac_mode": "dry"}),
        ("set_hvac_mode", {"entity_id": ac, "hvac_mode": "auto"}),
        ("set_hvac_mode", {"entity_id": ac, "hvac_mode": "off"}),
        ("turn_on", {"entity_id": ac}),
        ("turn_off", {"entity_id": ac}),
        ("toggle", {"entity_id": ac}),
        ("toggle", {"entity_id": ac}),
        ("set_fan_mode", {"entity_id": ac, "fan_mode": "quiet"}),
        ("set_fan_mode", {"entity_id": ac, "fan_mode": "Turbo"}),
        ("set_fan_mode", {"entity_id": ac, "fan_mode": "diffuse"}),
        ("set_preset_mode", {"entity_id": ac, "preset_mode": "away"}),
        ("set_preset_mode", {"entity_id": ac, "preset_mode": "Silent"}),
        ("set_preset_mode", {"entity_id": ac, "preset_mode": "boost"}),
        ("set_swing_mode", {"entity_id": ac, "swing_mode": "both"}),
        ("set_humidity", {"entity_id": ac, "humidity": 55}),
        ("set_humidity", {"entity_id": ac, "humidity": 71}),
        # Two points supported: one target goes to the mode's side.
        ("set_hvac_mode", {"entity_id": floor, "hvac_mode": "heat"}),
        ("set_temperature", {"entity_id": floor, "temperature": 21}),
        ("set_temperature", {"entity_id": floor, "temperature": 26, "hvac_mode": "cool"}),
        ("set_temperature", {"entity_id": floor, "temperature": 22, "hvac_mode": "heat_cool"}),
        ("set_temperature", {"entity_id": floor, "target_temp_low": 19, "target_temp_high": 23}),
        ("set_temperature", {"entity_id": floor, "target_temp_low": 24, "target_temp_high": 23}),
        ("set_temperature", {"entity_id": floor, "target_temp_low": 4, "target_temp_high": 23}),
        ("set_hvac_mode", {"entity_id": floor, "hvac_mode": "auto"}),
        ("set_temperature", {"entity_id": floor, "temperature": 20}),
        ("set_temperature", {"entity_id": dual, "target_temp_low": 18, "target_temp_high": 22}),
        ("set_temperature", {"entity_id": dual, "temperature": 20}),
        ("toggle", {"entity_id": dual}),
        ("set_fan_mode", {"entity_id": dual, "fan_mode": "low"}),
        ("set_hvac_mode", {"entity_id": dual, "hvac_mode": "cool"}),
        ("turn_on", {"entity_id": rail}),
        ("set_temperature", {"entity_id": rail, "temperature": 25}),
    ]
    us_calls = [
        ("set_temperature", {"entity_id": ac, "temperature": 70}),
        ("set_temperature", {"entity_id": ac, "temperature": 90}),
        ("set_temperature", {"entity_id": floor, "target_temp_low": 68, "target_temp_high": 75}),
        ("set_temperature", {"entity_id": floor, "temperature": 71, "hvac_mode": "heat"}),
        ("set_temperature", {"entity_id": dual, "target_temp_low": 61, "target_temp_high": 77}),
    ]
    legacy_calls = [
        ("set_preset_mode", {"entity_id": legacy, "preset_mode": "away"}),
        ("set_preset_mode", {"entity_id": legacy, "preset_mode": "home"}),
        ("set_temperature", {"entity_id": legacy, "target_temp_low": 18.3, "target_temp_high": 24}),
        ("set_temperature", {"entity_id": legacy, "temperature": 20}),
        ("toggle", {"entity_id": legacy}),
        ("turn_on", {"entity_id": legacy}),
    ]
    return {
        "metric": await run_entity_scenario(
            climate_fixture, api_minor=14, units="metric", updates=updates, calls=calls
        ),
        "us_customary": await run_entity_scenario(
            climate_fixture,
            api_minor=14,
            units="us_customary",
            updates=[],
            calls=us_calls,
        ),
        "legacy_api": await run_entity_scenario(
            legacy_climate_fixture,
            api_minor=4,
            units="metric",
            updates=[],
            calls=legacy_calls,
        ),
    }


def media_player_fixture():
    device_info = api_pb2.DeviceInfoResponse(
        name="speaker-node",
        mac_address="AA:BB:CC:DD:EE:04",
        esphome_version="2026.5.0",
        friendly_name="Speaker Node",
        devices=[api_pb2.DeviceInfo(device_id=7, name="Patio")],
    )
    entities = [
        api_pb2.ListEntitiesMediaPlayerResponse(
            object_id="kitchen_speaker",
            key=16001,
            name="Kitchen Speaker",
            icon="mdi:speaker",
            supports_pause=True,
            # PAUSE, VOLUME_SET, VOLUME_MUTE, TURN_ON, TURN_OFF, PLAY_MEDIA,
            # VOLUME_STEP, STOP, PLAY, BROWSE_MEDIA, GROUPING, MEDIA_ANNOUNCE
            feature_flags=(1 | 4 | 8 | 128 | 256 | 512 | 1024 | 4096 | 16384 | 131072 | 524288
                           | 1048576),
            supported_formats=[
                api_pb2.MediaPlayerSupportedFormat(
                    format="flac", sample_rate=48000, num_channels=2, purpose=0, sample_bytes=2
                ),
                api_pb2.MediaPlayerSupportedFormat(
                    format="flac", sample_rate=48000, num_channels=1, purpose=1, sample_bytes=2
                ),
            ],
        ),
        api_pb2.ListEntitiesMediaPlayerResponse(
            object_id="chime",
            key=16002,
            name="Chime",
            # A bit no client knows (64) is dropped.
            feature_flags=64 | 512 | 4096,
            device_id=7,
        ),
        api_pb2.ListEntitiesMediaPlayerResponse(
            object_id="silent",
            key=16003,
            name="Silent",
            # VOLUME_SET, PLAY_MEDIA, GROUPING
            feature_flags=4 | 512 | 524288,
            entity_category=1,
        ),
    ]
    initial_states = [
        api_pb2.MediaPlayerStateResponse(key=16001, state=1, volume=0.7),
        api_pb2.MediaPlayerStateResponse(key=16002, state=1, volume=float("nan"), device_id=7),
    ]
    return device_info, entities, initial_states


def legacy_media_player_fixture():
    """A node whose API predates `feature_flags` (1.11)."""
    device_info = api_pb2.DeviceInfoResponse(
        name="old-speaker",
        mac_address="AA:BB:CC:DD:EE:05",
        esphome_version="2025.6.0",
        friendly_name="Old Speaker",
    )
    entities = [
        api_pb2.ListEntitiesMediaPlayerResponse(
            object_id="pausing", key=17001, name="Pausing", supports_pause=True
        ),
        api_pb2.ListEntitiesMediaPlayerResponse(object_id="plain", key=17002, name="Plain"),
    ]
    initial_states = [
        api_pb2.MediaPlayerStateResponse(key=17001, state=2, volume=0.45, muted=True),
        api_pb2.MediaPlayerStateResponse(key=17002, state=1, volume=1.0),
    ]
    return device_info, entities, initial_states


async def run_media_player_scenarios() -> dict:
    kitchen = "media_player.speaker_node_kitchen_speaker"
    chime = "media_player.patio_chime"
    silent = "media_player.speaker_node_silent"
    pausing = "media_player.old_speaker_pausing"
    plain = "media_player.old_speaker_plain"
    raw = {"extra": {"bypass_proxy": True}}
    song = {"media_content_type": "music", "media_content_id": "http://192.0.2.9/a%20song.mp3?x=1"}
    updates = [
        api_pb2.MediaPlayerStateResponse(key=16001, state=5, volume=0.35, muted=True),
        api_pb2.MediaPlayerStateResponse(key=16002, state=3, volume=0.2, device_id=7),
    ]
    calls = [
        ("turn_on", {"entity_id": kitchen}),
        ("play_media", {"entity_id": kitchen, **song, **raw}),
        ("media_play_pause", {"entity_id": kitchen}),
        ("media_play_pause", {"entity_id": kitchen}),
        ("media_pause", {"entity_id": kitchen}),
        ("media_play", {"entity_id": kitchen}),
        ("media_stop", {"entity_id": kitchen}),
        ("volume_set", {"entity_id": kitchen, "volume_level": 0.33}),
        ("volume_set", {"entity_id": kitchen, "volume_level": 0}),
        ("volume_up", {"entity_id": kitchen}),
        ("volume_down", {"entity_id": kitchen}),
        ("volume_mute", {"entity_id": kitchen, "is_volume_muted": True}),
        ("volume_mute", {"entity_id": kitchen, "is_volume_muted": False}),
        ("play_media", {"entity_id": kitchen, **song, **raw, "announce": True}),
        ("play_media", {"entity_id": kitchen, **song, **raw, "announce": False}),
        ("toggle", {"entity_id": kitchen}),
        ("toggle", {"entity_id": kitchen}),
        ("turn_off", {"entity_id": kitchen}),
        ("media_next_track", {"entity_id": kitchen}),
        # It lists no formats: nothing to convert to, and no `bypass_proxy`.
        ("play_media", {"entity_id": chime, **song}),
        (
            "play_media",
            {
                "entity_id": chime,
                "media_content_type": "music",
                "media_content_id": "/local/ding.mp3",
            },
        ),
        (
            "play_media",
            {
                "entity_id": chime,
                "media_content_type": "music",
                "media_content_id": "beep:d=4,o=5,b=100:16e6",
            },
        ),
        ("media_pause", {"entity_id": chime}),
        # Nothing known of its volume or state yet.
        ("volume_set", {"entity_id": silent, "volume_level": 0.5}),
    ]
    legacy_calls = [
        ("media_play_pause", {"entity_id": pausing}),
        ("play_media", {"entity_id": pausing, **song, "announce": True}),
        ("media_pause", {"entity_id": plain}),
        ("turn_off", {"entity_id": plain}),
    ]
    return {
        "current": await run_entity_scenario(
            media_player_fixture, api_minor=14, units="metric", updates=updates, calls=calls
        ),
        "legacy_api": await run_entity_scenario(
            legacy_media_player_fixture,
            api_minor=10,
            units="metric",
            updates=[],
            calls=legacy_calls,
        ),
    }


class Node:
    """A fake node, set up as an `esphome` entry of a fresh Home Assistant."""

    def __init__(self, device_info, entities, states, *, api_minor=14, options=None):
        self.fake = FakeESPHomeDevice(
            device_info=device_info,
            entities=entities,
            initial_states=states,
            api_minor=api_minor,
        )
        self.options = {"allow_service_calls": False} if options is None else options

    async def __aenter__(self):
        from homeassistant.config_entries import ConfigEntry

        await self.fake.start()
        self.tmp = tempfile.TemporaryDirectory()
        self.hass = await boot_hass(self.tmp.name)
        info = self.fake.device_info
        self.entry = ConfigEntry(
            version=1,
            minor_version=1,
            domain="esphome",
            title=info.friendly_name,
            data={
                "host": "127.0.0.1",
                "port": self.fake.port,
                "password": "",
                "noise_psk": "",
                "device_name": info.name,
            },
            options=self.options,
            source="user",
            unique_id=info.mac_address.lower(),
            discovery_keys={},
            subentries_data=(),
        )
        await self.hass.config_entries.async_add(self.entry)
        await self.connected()
        return self

    async def __aexit__(self, *_):
        await self.hass.async_stop(force=True)
        await self.fake.stop()
        self.tmp.cleanup()

    async def connected(self):
        await asyncio.wait_for(self.fake.subscribed_event.wait(), timeout=60)
        await self.settle()

    async def settle(self, seconds=0.2):
        await self.fake.flush()
        await asyncio.sleep(seconds)
        await self.hass.async_block_till_done()

    async def push(self, *messages):
        for msg in messages:
            self.fake.push_message(msg)
        await self.settle()

    async def disconnect(self, *, expected):
        """Drop the connection; the client can't come back until `reconnect`."""
        self.fake.reject_connections = True
        self.fake.subscribed_event.clear()
        if expected:
            self.fake.push_message(api_pb2.DisconnectRequest())
            await self.fake.flush()
            await asyncio.sleep(0.1)
        await self.fake.drop_connections()
        await self.settle(0.4)

    async def reconnect(self):
        self.fake.reject_connections = False
        await self.connected()

    def take_sent(self):
        out, self.fake.sent = self.fake.sent, []
        return out


def raised(err: BaseException) -> dict:
    return {
        "type": type(err).__name__,
        "message": str(err),
        "translation_domain": getattr(err, "translation_domain", None),
        "translation_key": getattr(err, "translation_key", None),
        "translation_placeholders": getattr(err, "translation_placeholders", None),
    }


def action(key, name, *args, supports=0):
    """`ListEntitiesServicesResponse`; `args` are (name, wire type)."""
    return api_pb2.ListEntitiesServicesResponse(
        name=name,
        key=key,
        args=[api_pb2.ListEntitiesServicesArgument(name=n, type=t) for n, t in args],
        supports_response=supports,
    )


async def descriptions(hass) -> dict:
    from homeassistant.helpers.service import async_get_all_descriptions

    return dict((await async_get_all_descriptions(hass)).get("esphome", {}))


async def run_user_actions() -> dict:
    """User-defined actions: registration, schemas, calls and replies."""
    from aioesphomeapi import APIClient

    # The 30 s default is a keyword default; the vectors don't need to wait.
    APIClient.execute_service.__kwdefaults__["timeout"] = 0.3
    info = api_pb2.DeviceInfoResponse(
        name="garden-node",
        friendly_name="Garden Node",
        mac_address="AA:BB:CC:DD:EE:21",
        esphome_version="2026.5.0",
    )
    every = [
        ("flag", 0),
        ("count", 1),
        ("ratio", 2),
        ("text", 3),
        ("flags", 4),
        ("counts", 5),
        ("ratios", 6),
        ("texts", 7),
    ]
    first = [
        action(31, "every_type", *every),
        action(32, "no_args"),
        action(33, "optional", ("zone", 1), supports=1),
        action(34, "only", supports=2),
        action(35, "status", supports=100),
        action(36, "unknown_support", supports=7),
        action(37, "unknown_type", ("odd", 9)),
        action(38, "MixedCase", ("Zone", 3)),
        action(39, "refused", supports=100),
        action(40, "bad_json", supports=2),
        action(41, "not_an_object", supports=2),
        action(42, "silent", supports=100),
        action(43, "empty_reply", supports=2),
    ]
    replies = {
        33: {"success": True, "response_data": b'{"litres": 4.5, "open": true}'},
        34: {"success": True, "response_data": b'{"zones": [1, 2], "name": "Beet"}'},
        35: {"success": True, "response_data": b'{"ignored": 1}'},
        36: {"success": True},
        39: {"success": False, "error_message": "Valve is stuck"},
        40: {"success": True, "response_data": b"{nope"},
        41: {"success": True, "response_data": b"[1]"},
        43: {"success": True},
    }
    good = {
        "flag": True,
        "count": 7,
        "ratio": 1.5,
        "text": "hé",
        "flags": [True, False],
        "counts": [1, -2, 0],
        "ratios": [0.0, 2.5],
        "texts": ["a", ""],
    }
    calls = [
        ("garden_node_every_type", good, False),
        # Defaults are left off the wire; `cv` coerces what it can.
        (
            "garden_node_every_type",
            {
                "flag": "off",
                "count": "0",
                "ratio": "2",
                "text": 5,
                "flags": [],
                "counts": [],
                "ratios": [],
                "texts": [],
            },
            False,
        ),
        ("garden_node_every_type", {**good, "count": -3.9, "text": True}, False),
        ("garden_node_every_type", {**good, "count": 2147483647}, False),
        ("garden_node_every_type", {**good, "count": -2147483648}, False),
        ("garden_node_every_type", {**good, "count": 2147483648}, False),
        ("garden_node_every_type", {**good, "counts": [1, 4294967296]}, False),
        ("garden_node_every_type", {**good, "ratio": 1e300}, False),
        ("garden_node_every_type", {**good, "count": "seven"}, False),
        ("garden_node_every_type", {**good, "flag": "maybe"}, False),
        ("garden_node_every_type", {**good, "ratio": None}, False),
        ("garden_node_every_type", {**good, "text": ["a"]}, False),
        ("garden_node_every_type", {**good, "flags": True}, False),
        ("garden_node_every_type", {**good, "counts": [1, "x"]}, False),
        ("garden_node_every_type", {**good, "ratios": ["1.25", 2]}, False),
        ("garden_node_every_type", {**good, "texts": ["a", None]}, False),
        ("garden_node_every_type", {**good, "texts": "a"}, False),
        ("garden_node_every_type", {k: v for k, v in good.items() if k != "text"}, False),
        ("garden_node_every_type", {**good, "extra": 1}, False),
        ("garden_node_every_type", good, True),
        ("garden_node_no_args", {}, False),
        ("garden_node_optional", {"zone": 2}, False),
        ("garden_node_optional", {"zone": 2}, True),
        ("garden_node_only", {}, True),
        ("garden_node_only", {}, False),
        ("garden_node_status", {}, False),
        ("garden_node_status", {}, True),
        ("garden_node_unknown_support", {}, False),
        ("garden_node_unknown_type", {}, False),
        ("garden_node_mixedcase", {"Zone": "x"}, False),
        ("garden_node_mixedcase", {"zone": "x"}, False),
        ("garden_node_refused", {}, False),
        ("garden_node_bad_json", {}, True),
        ("garden_node_not_an_object", {}, True),
        ("garden_node_empty_reply", {}, True),
        ("garden_node_silent", {}, False),
    ]

    async def call(node, service, data, return_response):
        out = {"service": service, "data": data, "return_response": return_response}
        node.take_sent()
        try:
            out["response"] = await node.hass.services.async_call(
                "esphome", service, data, blocking=True, return_response=return_response
            )
        except Exception as err:  # noqa: BLE001
            out["error"] = raised(err)
        await node.settle(0.05)
        out["sent"] = [payload for _mid, payload in node.take_sent()]
        return out

    async with Node(info, first, []) as node:
        node.fake.action_replies = replies
        out = {
            "device_info": info.SerializeToString().hex(),
            "services": [wire(a) for a in first],
            "replies": {
                str(key): api_pb2.ExecuteServiceResponse(**reply).SerializeToString().hex()
                for key, reply in replies.items()
            },
            "descriptions": await descriptions(node.hass),
            "calls": [await call(node, *c) for c in calls],
        }
        await node.disconnect(expected=False)
        out["registered_offline"] = sorted(await descriptions(node.hass))
        out["call_offline"] = [
            await call(node, "garden_node_no_args", {}, False),
            await call(node, "garden_node_status", {}, False),
        ]
        # One action changes its arguments, one its name, two are gone and
        # one is new; the rest stay as they are.
        second = [
            action(31, "every_type", ("flag", 0)),
            action(32, "renamed"),
            *first[2:10],
            action(50, "added", ("zone", 1)),
        ]
        node.fake.entities = second
        await node.reconnect()
        out["services_later"] = [wire(a) for a in second]
        out["descriptions_later"] = await descriptions(node.hass)
        # The same list again: nothing changes.
        node.fake.sent = []

    # A node older than API 1.3 has its own integer field.
    old = api_pb2.DeviceInfoResponse(
        name="old-node",
        friendly_name="Old Node",
        mac_address="AA:BB:CC:DD:EE:22",
        esphome_version="1.15.0",
    )
    acts = [action(61, "ints", ("n", 1), ("ns", 5))]
    async with Node(old, acts, [], api_minor=2) as node:
        out["legacy"] = {
            "device_info": old.SerializeToString().hex(),
            "services": [wire(a) for a in acts],
            "calls": [await call(node, "old_node_ints", {"n": -5, "ns": [-5, 6]}, False)],
        }
    return out


def ha_action(service, data=None, *, template=None, variables=None, event=False, **rest):
    def pairs(items):
        return [
            api_pb2.HomeassistantServiceMap(key=k, value=v) for k, v in (items or {}).items()
        ]

    return api_pb2.HomeassistantActionRequest(
        service=service,
        data=pairs(data),
        data_template=pairs(template),
        variables=pairs(variables),
        is_event=event,
        **rest,
    )


def demo_services(hass):
    """Services for a node to call, in every way a call can end."""
    import voluptuous as vol
    from homeassistant.core import SupportsResponse
    from homeassistant.exceptions import HomeAssistantError, ServiceValidationError

    async def echo(call):
        return {"got": dict(call.data)} if call.return_response else None

    async def quiet(_call):
        return None

    async def fail(_call):
        raise HomeAssistantError("It broke.")

    async def refuse(_call):
        raise ServiceValidationError("Not like that")

    async def nested(_call):
        await hass.services.async_call("demo", "gone", {}, blocking=True)

    register = hass.services.async_register
    register("demo", "echo", echo, supports_response=SupportsResponse.OPTIONAL)
    register("demo", "only", echo, supports_response=SupportsResponse.ONLY)
    register("demo", "quiet", quiet)
    register("demo", "fail", fail, supports_response=SupportsResponse.OPTIONAL)
    register("demo", "refuse", refuse, supports_response=SupportsResponse.OPTIONAL)
    register("demo", "nested", nested, supports_response=SupportsResponse.OPTIONAL)
    register(
        "demo",
        "strict",
        echo,
        vol.Schema({vol.Required("level"): vol.Coerce(int)}),
        supports_response=SupportsResponse.OPTIONAL,
    )


async def run_device_calls() -> dict:
    """`homeassistant.action`, `homeassistant.event` and tag scans of a node."""
    from homeassistant.core import callback
    from homeassistant.helpers import device_registry as dr, issue_registry as ir

    info = api_pb2.DeviceInfoResponse(
        name="caller-node",
        friendly_name="Caller Node",
        mac_address="AA:BB:CC:DD:EE:23",
        esphome_version="2026.5.0",
    )
    requests = [
        ha_action("demo.quiet", {"a": "1", "b": ""}),
        ha_action("demo.echo", {"a": "1"}, call_id=1),
        ha_action("demo.echo", {"a": "1"}, call_id=2, wants_response=True),
        ha_action(
            "demo.echo",
            {"a": "plain", "both": "data"},
            template={
                "both": "{{ x }}",
                "n": "{{ x | int + 1 }}",
                "l": "{{ [x, 2] }}",
                "s": "text {{ x }}",
                "home": "{{ states('sensor.outside') }}",
                "missing": "{{ nothing }}",
            },
            variables={"x": "41"},
            call_id=3,
            wants_response=True,
        ),
        ha_action(
            "demo.echo",
            {"a": "7"},
            call_id=4,
            wants_response=True,
            response_template="{{ response.got.a | int * 2 }}",
        ),
        ha_action(
            "demo.echo",
            {"a": "7"},
            call_id=5,
            wants_response=True,
            response_template="{{ response }}",
        ),
        ha_action(
            "demo.echo",
            {},
            call_id=6,
            wants_response=True,
            response_template="{{ response.nope.a }}",
        ),
        ha_action(
            "demo.echo", {}, call_id=7, wants_response=True, response_template="{{ oops"
        ),
        ha_action("demo.only", {}, call_id=8),
        ha_action("demo.only", {}, call_id=9, wants_response=True),
        ha_action("demo.quiet", {}, call_id=10),
        ha_action("demo.quiet", {}, call_id=11, wants_response=True),
        ha_action("demo.gone", {}, call_id=12),
        ha_action("demo.gone", {}, call_id=13, wants_response=True),
        ha_action("demo.fail", {}, call_id=14),
        ha_action("demo.fail", {}, call_id=15, wants_response=True),
        ha_action("demo.refuse", {}, call_id=16),
        ha_action("demo.refuse", {}, call_id=17, wants_response=True),
        ha_action("demo.nested", {}, call_id=18),
        ha_action("demo.nested", {}, call_id=19, wants_response=True),
        ha_action("demo.strict", {"level": "5"}, call_id=20, wants_response=True),
        ha_action("demo.strict", {"level": "x"}, call_id=21),
        ha_action("demo.strict", {}, call_id=22, wants_response=True),
        ha_action("demo.strict", {"level": "1", "more": "2"}, call_id=23),
        # A bad template drops the call, whatever it asked for.
        ha_action("demo.echo", {}, template={"a": "{{ oops"}, call_id=24),
        ha_action("demo.echo", {}, template={"a": "{{ 1 / 0 }}"}, call_id=25),
        ha_action("demo.quiet", {}, wants_response=True),
        ha_action("Demo.Quiet", {}, call_id=26),
        # Events don't need permission, but only under `esphome.`.
        ha_action("esphome.pressed", {"button": "left"}, event=True),
        ha_action(
            "esphome.pressed",
            {"device_id": "mine"},
            template={"n": "{{ 1 + 1 }}"},
            event=True,
        ),
        ha_action("other.pressed", {"button": "left"}, event=True),
        ha_action("esphome.tag_scanned", {"tag_id": "74-10-37-94"}, event=True),
    ]

    async def run(options, reqs):
        async with Node(info, [], [], options=options) as node:
            hass = node.hass
            from homeassistant.setup import async_setup_component

            assert await async_setup_component(hass, "tag", {})
            demo_services(hass)
            hass.states.async_set("sensor.outside", "12.5")
            await hass.async_block_till_done()
            device = dr.async_entries_for_config_entry(
                dr.async_get(hass), node.entry.entry_id
            )[0]
            seen = []

            @callback
            def saw(event):
                if event.event_type == "call_service" or event.event_type.startswith(
                    ("esphome.", "other.", "tag_")
                ):
                    data = json.loads(
                        json.dumps(dict(event.data), default=str).replace(
                            device.id, "<device>"
                        )
                    )
                    seen.append([event.event_type, data])

            hass.bus.async_listen("*", saw)
            out = {"subscribed": node.take_sent(), "requests": []}
            for req in reqs:
                seen.clear()
                await node.push(req)
                out["requests"].append(
                    {
                        "request": wire(req)[1],
                        "events": list(seen),
                        "sent": [payload for _mid, payload in node.take_sent()],
                    }
                )
            out["issues"] = sorted(
                [i.issue_id, i.translation_key, i.translation_placeholders]
                for i in ir.async_get(hass).issues.values()
                if i.domain == "esphome" and "service_calls" in i.issue_id
            )
            return out

    few = [
        requests[i]
        for i in (0, 1, 2, 3, 12, 24)
    ] + requests[-4:]
    return {
        "device_info": info.SerializeToString().hex(),
        "allowed": await run({"allow_service_calls": True}, requests),
        "refused": await run({"allow_service_calls": False}, few),
        # An entry made before the option existed has no value for it.
        "default": await run({}, few[:3]),
    }


async def run_state_subscriptions() -> dict:
    """`homeassistant` sensors of a node: the states it asked for."""
    info = api_pb2.DeviceInfoResponse(
        name="watcher-node",
        friendly_name="Watcher Node",
        mac_address="AA:BB:CC:DD:EE:24",
        esphome_version="2026.5.0",
    )

    def sub(entity_id, attribute="", once=False):
        return api_pb2.SubscribeHomeAssistantStateResponse(
            entity_id=entity_id, attribute=attribute, once=once
        )

    async with Node(info, [], []) as node:
        hass = node.hass
        out = {
            "device_info": info.SerializeToString().hex(),
            "subscribed": node.take_sent(),
            "steps": [],
        }
        attrs = {
            "on": True,
            "off": False,
            "n": 3,
            "f": 2.0,
            "none": None,
            "list": [1, "a", None, True],
            "dict": {"k": 1.5},
            "text": "x",
        }

        async def step(what, *args):
            if what == "push":
                await node.push(*args)
                record = {"push": [wire(m)[1] for m in args]}
            elif what == "set":
                hass.states.async_set(*args)
                await node.settle(0.05)
                record = {"set": list(args)}
            else:
                hass.states.async_remove(*args)
                await node.settle(0.05)
                record = {"remove": list(args)}
            record["sent"] = [payload for _mid, payload in node.take_sent()]
            out["steps"].append(record)

        await step("set", "sensor.outside", "12.5", attrs)
        await step("push", sub("sensor.outside"), sub("sensor.later"))
        await step("push", *(sub("sensor.outside", a) for a in attrs), sub("sensor.outside", "zz"))
        await step("set", "sensor.outside", "12.5", {**attrs, "n": 4})
        await step("set", "sensor.outside", "13", {**attrs, "n": 4})
        await step("set", "sensor.outside", "13", {**attrs, "n": 4, "on": False, "zz": "new"})
        await step("set", "sensor.outside", "13", {"n": 4.0})
        await step("set", "sensor.other", "1", {})
        # New: there is no old state, so nothing is sent until it changes.
        await step("set", "sensor.later", "1", {})
        await step("set", "sensor.later", "2", {})
        await step("remove", "sensor.later")
        await step("set", "sensor.later", "3", {})
        await step("push", sub("sensor.outside", once=True), sub("sensor.gone", once=True))
        await step("push", sub("sensor.other", once=True))
        await step("set", "sensor.other", "2", {})
        # Case doesn't matter, and the first answer keeps the node's own.
        await step("push", sub("Sensor.Other"))
        await step("set", "sensor.other", "3", {})
        # Asked for twice, answered and followed twice.
        await step("push", sub("Sensor.Other"))
        await step("set", "sensor.other", "4", {})
        await node.disconnect(expected=False)
        await step("set", "sensor.other", "5", {})
        await node.reconnect()
        node.take_sent()
        await step("set", "sensor.other", "6", {})
    return out


async def run_action_scenarios() -> dict:
    return {
        "actions": await run_user_actions(),
        "calls": await run_device_calls(),
        "states": await run_state_subscriptions(),
    }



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


async def run_entry_flow_scenarios() -> dict:
    """Flows of an entry that exists: re-authenticate, reconfigure, options."""
    import voluptuous_serialize
    from homeassistant.helpers import config_validation as cv
    from homeassistant.helpers.json import json_dumps
    from homeassistant.config_entries import ConfigEntry

    def device(name, mac, **kwargs):
        password = kwargs.get("password", "")
        return FakeESPHomeDevice(
            device_info=api_pb2.DeviceInfoResponse(
                name=name,
                friendly_name=name.replace("-", " ").title(),
                mac_address=mac,
                esphome_version="2026.5.0",
                model="esp32",
                uses_password=bool(password),
            ),
            entities=[],
            initial_states=[],
            **kwargs,
        )

    mac = "AA:BB:CC:DD:EE:"
    devices = {
        "plain": device("plain-node", mac + "11"),
        "enc": device("enc-node", mac + "12", noise_psk=TEST_PSK),
        "pw": device("pw-node", mac + "13", password="secret-password"),
        "other": device("other-node", mac + "14"),
        # `plain`'s name on another board.
        "twin": device("plain-node", mac + "15"),
    }
    bad = base64.b64encode(bytes([0x55] * 32)).decode()
    out = {}
    async with contextlib.AsyncExitStack() as stack:
        for fake in devices.values():
            await fake.start()
            stack.push_async_callback(fake.stop)
        ports = {fake.port: f"<port_{name}>" for name, fake in devices.items()}
        tmp = stack.enter_context(tempfile.TemporaryDirectory())
        hass = await boot_hass(tmp)
        stack.push_async_callback(hass.async_stop)

        async def noop(_hass, entry):
            entry.runtime_data = SimpleNamespace(device_info=None)
            return True

        for step in ("async_setup_entry", "async_unload_entry"):
            stack.enter_context(
                patch(f"homeassistant.components.esphome.{step}", side_effect=noop)
            )

        def stored(at, last, name, title="Old Title", options=None, **data):
            """A stored entry: at which device's port, and as which device."""
            return {
                "data": {
                    "host": "127.0.0.1",
                    "port": devices[at].port,
                    "password": "",
                    "noise_psk": "",
                    "device_name": name,
                }
                | data,
                "options": {} if options is None else options,
                "title": title,
                "unique_id": (mac + last).lower(),
            }

        def clean(value):
            if isinstance(value, dict):
                return {k: clean(v) for k, v in value.items()}
            if isinstance(value, list):
                return [clean(v) for v in value]
            return ports.get(value, value) if type(value) is int else value

        def reply(result):
            """What the flow views send, but for the ids."""
            result = {k: v for k, v in result.items() if k not in ("data", "context")}
            del result["flow_id"], result["handler"]
            if "data_schema" in result:
                schema = result["data_schema"]
                result["data_schema"] = (
                    []
                    if schema is None
                    else voluptuous_serialize.convert(
                        schema, custom_serializer=cv.custom_serializer
                    )
                )
            return clean(json.loads(json_dumps(result)))

        async def scenario(name, source, entry, *answers, others=()):
            entries = []
            for e in (entry, *others):
                made = ConfigEntry(
                    version=1,
                    minor_version=1,
                    domain="esphome",
                    source="user",
                    discovery_keys=MappingProxyType({}),
                    subentries_data=(),
                    **e,
                )
                entries.append(made)
                await hass.config_entries.async_add(made)
            manager = (
                hass.config_entries.options
                if source == "options"
                else hass.config_entries.flow
            )
            steps, contexts = [], []

            def record(result):
                steps.append(reply(result))
                shown = [f["context"] for f in manager.async_progress()]
                keys = ("title_placeholders", "unique_id")
                contexts.append({k: shown[0].get(k) for k in keys} if shown else None)

            if source == "options":
                result = await manager.async_init(entries[0].entry_id)
            elif source == "reconfigure":
                result = await manager.async_init(
                    "esphome",
                    context={"source": source, "entry_id": entries[0].entry_id},
                )
            else:
                result = await manager.async_init(
                    "esphome",
                    context={
                        "source": source,
                        "entry_id": entries[0].entry_id,
                        "title_placeholders": {"name": entries[0].title},
                        "unique_id": entries[0].unique_id,
                    },
                    data=entries[0].data,
                )
            flow_id = result["flow_id"]
            record(result)
            for answer in answers:
                record(await manager.async_configure(flow_id, answer))
            await hass.async_block_till_done()
            out[name] = {
                "source": source,
                "entries": clean([entry, *others]),
                "answers": clean(list(answers)),
                "replies": steps,
                "contexts": contexts,
                "after": clean(
                    [
                        {
                            "data": dict(e.data),
                            "options": dict(e.options),
                            "title": e.title,
                            "unique_id": e.unique_id,
                        }
                        for e in entries
                    ]
                ),
            }
            for made in entries:
                await hass.config_entries.async_remove(made.entry_id)

        def at(name):
            return {"host": "127.0.0.1", "port": devices[name].port}

        good = {"noise_psk": TEST_PSK}
        plain = stored("plain", "11", "plain-node")
        enc = stored("enc", "12", "enc-node", noise_psk=bad)
        await scenario("reauth_key", "reauth", enc, {"noise_psk": bad}, good)
        await scenario(
            "reauth_password",
            "reauth",
            stored("pw", "13", "pw-node", password="old"),
            {"password": "wrong"},
            {"password": "secret-password"},
        )
        # Another device answers, and asks for a password too.
        await scenario(
            "reauth_password_other_device",
            "reauth",
            stored("pw", "11", "plain-node", password="old"),
            {"password": "wrong"},
            {"password": "secret-password"},
        )
        await scenario(
            "reauth_password_removed",
            "reauth",
            stored("plain", "11", "plain-node", password="old"),
        )
        await scenario(
            "reauth_encryption_removed",
            "reauth",
            stored("plain", "11", "plain-node", noise_psk=TEST_PSK),
            {},
        )
        await scenario(
            "reauth_encryption_removed_other_device",
            "reauth",
            stored("other", "11", "plain-node", noise_psk=TEST_PSK),
        )
        await scenario(
            "reauth_other_device",
            "reauth",
            stored("enc", "11", "plain-node", noise_psk=bad),
            good,
        )
        await scenario(
            "reauth_other_entry",
            "reauth",
            stored("enc", "11", "plain-node", noise_psk=bad),
            good,
            others=[enc | {"title": "Encrypted"}],
        )
        moved = stored("other", "11", "plain-node", options={"allow_service_calls": True})
        await scenario("reconfigure", "reconfigure", moved, at("plain"))
        await scenario(
            "reconfigure_key",
            "reconfigure",
            stored("plain", "12", "enc-node"),
            at("enc"),
            {"noise_psk": bad},
            good,
        )
        await scenario(
            "reconfigure_password",
            "reconfigure",
            stored("plain", "13", "pw-node"),
            at("pw"),
            {"password": "secret-password"},
        )
        await scenario("reconfigure_other_device", "reconfigure", plain, at("other"))
        await scenario(
            "reconfigure_other_entry",
            "reconfigure",
            plain,
            at("other"),
            others=[stored("plain", "14", "other-node", title="Other")],
        )
        await scenario(
            "reconfigure_name_conflict",
            "reconfigure",
            stored("plain", "14", "other-node", title="Other"),
            at("twin"),
            others=[plain],
        )
        for name, options in (
            ("options_new", {"allow_service_calls": False}),
            ("options_old", {}),
            ("options_kept", {"allow_service_calls": True, "subscribe_logs": True}),
        ):
            await scenario(
                name,
                "options",
                plain | {"options": options},
                {"allow_service_calls": True, "subscribe_logs": False},
            )
    return out


async def run_log_scenarios() -> list:
    """A node's log messages, and the lines `_async_on_log` makes of them."""
    from aioesphomeapi.log_parser import parse_log_message

    messages = [
        "",
        "\n",
        "[I][app:100]: Running",
        "\x1b[0;32m[I][app:100]: Running\x1b[0m",
        "\x1b[0;35m[C][wifi:600]: WiFi:\n  SSID: 'home'\n\n  Channel: 6\x1b[0m",
        "[C][a:1]: One\n  goes on\n[C][b:2]: Two\n  goes on\n",
        "[C][a:1]: One\n \n  goes on\nno prefix\n  goes on",
        "  starts late\n  goes on",
        "\x1b[1mbold\x1bM \x1b]odd \x9b31mred\x85 \x1b cut \x1b[31",
        "trailing\n\x1b[0m",
        "caf\u00e9 \u00a0]: x\n y",
    ]
    return [
        [m, list(parse_log_message(m, "", strip_ansi_escapes=True))] for m in messages
    ]


async def run_reports():
    """Exercise HA's dispatch filter, reconnect and availability callbacks."""
    from aioesphomeapi import (
        APIVersion, BinarySensorInfo, BinarySensorState, DeviceInfo,
        Event, SensorInfo, SensorState,
    )
    from homeassistant.components.esphome.binary_sensor import EsphomeBinarySensor
    from homeassistant.components.esphome.entry_data import RuntimeEntryData
    from homeassistant.components.esphome.manager import ESPHomeManager

    result = []
    for deep_sleep, expected in ((True, True), (True, False), (False, True)):
        entry = RuntimeEntryData("entry", "Test", None, None)
        manager = SimpleNamespace(entry_data=entry, host="node", hass=SimpleNamespace(is_stopping=False))
        device = DeviceInfo(name="node", has_deep_sleep=deep_sleep)
        entry.async_on_connect(manager.hass, device, APIVersion(1, 10))
        status = EsphomeBinarySensor(entry, BinarySensorInfo(key=1, is_status_binary_sensor=True), BinarySensorState)
        contact = EsphomeBinarySensor(entry, BinarySensorInfo(key=2), BinarySensorState)
        entry.info[SensorInfo] = {(0, 4): SensorInfo(key=4, force_update=True)}
        calls = []
        packets = [
            BinarySensorState(key=2, state=True),
            SensorState(key=3, state=10),
            SensorState(key=4, state=10),
            Event(key=5, event_type="press"),
        ]
        for state in packets:
            entry.state_subscriptions[type(state), 0, state.key] = lambda s=state: calls.append(s.key)
        for state in packets * 2:
            entry.async_update_state(state)
        contact._update_state_from_entry_data()
        await ESPHomeManager.on_disconnect(manager, expected)
        contact._on_entry_data_changed()
        status._on_entry_data_changed()
        result.append({
            "deep_sleep": deep_sleep, "expected": expected,
            "contact": contact.state if contact.available else "unavailable",
            "status": status.state, "reports": calls,
        })
        entry.async_on_connect(manager.hass, device, APIVersion(1, 10))
        if deep_sleep:
            await ESPHomeManager.on_disconnect(manager, True)
            contact._on_entry_data_changed()
            result[-1]["second_sleep"] = contact.state if contact.available else "unavailable"
            entry.async_on_connect(manager.hass, device, APIVersion(1, 10))
        for state in packets:
            entry.async_update_state(state)
        shared = []
        # A disabled entity has no subscription, but its packet still counts.
        result[-1]["child_enabled"] = deep_sleep
        for dev in ((0, 101) if result[-1]["child_enabled"] else (0,)):
            entry.state_subscriptions[SensorState, dev, 6] = lambda d=dev: shared.append(d)
        for dev in (0, 101, 101, 0, 0, 101):
            entry.async_update_state(SensorState(key=6, state=10, device_id=dev))
        result[-1]["shared"] = shared
    return result


SETS = {
    "reports.json": run_reports,
    "media_player.json": run_media_player_scenarios,
    "device.json": run_device_scenarios,
    "climate.json": run_climate_scenarios,
    "actions.json": run_action_scenarios,
    "config_flow.json": run_config_flow_scenarios,
    "entry_flows.json": run_entry_flow_scenarios,
    "logs.json": run_log_scenarios,
}


async def main_async(names):
    for name in names:
        write(name, await SETS[name]())


def main():
    check_versions()
    names = sys.argv[1:] or list(SETS)
    if unknown := [n for n in names if n not in SETS]:
        sys.exit(f"unknown set {unknown[0]}; choose from {', '.join(SETS)}")
    asyncio.run(main_async(names))
    print("Wrote", ", ".join(names), "to", OUT)


if __name__ == "__main__":
    main()
