#!/usr/bin/env python3
"""Vectors for `mqtt`: the client, discovery of sensors, binary sensors,
switches, basic, template and JSON lights, events, buttons, scenes, selects, numbers, locks, covers, fans,
climate, vacuums and notifications,
and the `mqtt.publish` action, as Home Assistant
2026.6.1 runs them.

    python3.14 -m venv .venv-mqtt
    .venv-mqtt/bin/pip install homeassistant==2026.6.1 paho-mqtt==2.1.0 \
        aiohasupervisor==0.4.3
    .venv-mqtt/bin/python -I scripts/vectors/mqtt.py          # everything
    .venv-mqtt/bin/python -I scripts/vectors/mqtt.py tables   # tables.rs only
    .venv-mqtt/bin/python -I scripts/vectors/mqtt.py actuators
    .venv-mqtt/bin/python -I scripts/vectors/mqtt.py cover_position
    .venv-mqtt/bin/python -I scripts/vectors/mqtt.py events
    .venv-mqtt/bin/python -I scripts/vectors/mqtt.py fan_controls
    .venv-mqtt/bin/python -I scripts/vectors/mqtt.py devices recovery climate
    .venv-mqtt/bin/python -I scripts/vectors/mqtt.py basic_lights template_lights
    cargo test -p ha-integrations mqtt

(`aiohasupervisor` because `mqtt`'s config flow imports `hassio`.)

Home Assistant 2026.6.1's `components/mqtt` on paho-mqtt 2.1.0 is started
with one `mqtt` config entry against a fake broker on 127.0.0.1 (in this
script: it speaks MQTT 3.1.1 and 5, answers every packet as mosquitto
would, keeps retained messages and records every packet Home Assistant
sends it). Nothing else is reached. Each scenario is a list of steps (the
broker publishes, drops the connection, time passes in real time, an
action is called) and, after each step, what Home Assistant did: the
packets it sent the broker (decoded), the states of the `mqtt` entities
that changed, and the WARNING and ERROR lines `mqtt` logged. At the end:
the entry as stored and the `mqtt` rows of the entity and device
registries.

The discovery payloads are what Zigbee2MQTT 2.6 publishes for an Aqara
temperature and humidity sensor (WSDCGQ11LM), an Aqara door and window
sensor (MCCGQ11LM) and its bridge, what Tasmota's legacy discovery
(`SetOption19 1`) publishes for a DS18B20 sensor and its status sensor, and
one device-based discovery message (`<prefix>/device/<id>/config`) of a
made-up weather station, what Zigbee2MQTT 2.6 publishes for an Aqara smart
plug (ZNCZ02LM: a switch and its power sensor) and a Philips Hue colour
bulb (a JSON light with xy and colour temperature), and an optimistic
switch and JSON light of a made-up maker; addresses, names and serial
numbers are made up.

It writes, in crates/ha-integrations/src/mqtt/vectors/:

- `v5.json`: an entry as 2026.6.1's config flow makes it (version 2.1,
  `protocol` 5) on a broker that speaks MQTT 5;
- `v311.json`: an entry from an older release (version 1.1, everything in
  `data`, no `protocol`: 3.1.1, a client id, keepalive, discovery prefix,
  birth and will of its own) on a broker that refuses MQTT 5: the entry is
  migrated to 1.2, the try at MQTT 5 fails, and 3.1.1 is used;
- `platforms.json`: the switches and lights on an MQTT 5 entry, with a
  `core.restore_state` written before Home Assistant starts (what the last
  run left for the optimistic ones); its steps call `switch.*` and
  `light.*` too;

- `climate.json` covers power, HVAC and fan modes, action and temperatures.
- `template_lights.json` covers command variables, state templates, colour modes and restore.
- `basic_lights.json` covers the default schema, topic ordering, templates and restore.
- `devices.json` covers vacuum commands and templated notification delivery.
- `recovery.json` covers expiring sensors, binary sensors and last reset.
- `events.json`: event types, attributes, retained replay, templates and restore.
- `actions.json`: button presses and scene activations on MQTT 5;
- `controls.json`: select and number reports, commands and optimistic restore.
- `actuators.json`: lock, cover and fan reports, service calls and rediscovery.
- `cover_position.json`: covers with position and tilt topics, ranges, templates, JSON position/tilt payloads, optimism and rediscovery.
- `fan_controls.json`: fans with percentage, speed range, preset modes, oscillation, direction, templates, per-feature optimism and rediscovery.
- `transport.json`: broker form settings and the first byte sent with and without TLS.

and the tables `hars` compiles in, from 2026.6.1's sources:

- `crates/ha-integrations/src/mqtt/tables.rs`: `abbreviations.py`'s
  three tables, `SUPPORTED_COMPONENTS`, and the English names of the
  `sensor` and `binary_sensor` device classes (what an unnamed entity is
  called, from those components' `strings.json`), and the device classes
  each accepts.

Packet ids, subscription identifiers, client ids and times are kept as Home
Assistant sent them (client ids are random: written as `<random>`); the
Rust test numbers ids by order of appearance on both sides. A step's
SUBSCRIBEs of plain topics, what the broker sent and the log lines are
sorted: HA's order there follows its tasks and Python's set order. Run it
twice: only times in `at` may change. The climate, template_lights, basic_lights, devices, recovery, events, actuators, cover_position and fan_controls scenarios omit `at`.
"""

import asyncio
import importlib.metadata
import json
import logging
import os
import pathlib
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
from types import MappingProxyType

PINNED = {"homeassistant": "2026.6.1", "paho-mqtt": "2.1.0", "aiohasupervisor": "0.4.3"}
ROOT = pathlib.Path(__file__).resolve().parents[2]
OUT = ROOT / "crates/ha-integrations/src/mqtt/vectors"
TABLES = ROOT / "crates/ha-integrations/src/mqtt/tables.rs"


def check_versions():
    for pkg, want in PINNED.items():
        have = importlib.metadata.version(pkg)
        if have != want:
            sys.exit(f"{pkg} is {have}; these vectors are made with {want}")


def write(name, data):
    (OUT / name).write_text(json.dumps(data, indent=1, ensure_ascii=False) + "\n")


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


# ---------------------------------------------------------------- the wire


def varint(n):
    out = bytearray()
    while True:
        b = n % 128
        n //= 128
        out.append(b | (0x80 if n else 0))
        if not n:
            return bytes(out)


def read_varint(buf, i):
    mult, value = 1, 0
    while True:
        b = buf[i]
        i += 1
        value += (b & 0x7F) * mult
        mult *= 128
        if not b & 0x80:
            return value, i


def str16(s):
    b = s.encode() if isinstance(s, str) else s
    return struct.pack("!H", len(b)) + b


def read16(buf, i):
    (n,) = struct.unpack_from("!H", buf, i)
    return bytes(buf[i + 2:i + 2 + n]), i + 2 + n


def props_decode(kind, buf, i):
    """MQTT 5 properties at `i`: as paho reads them, by paho's names."""
    from paho.mqtt.packettypes import PacketTypes
    from paho.mqtt.properties import Properties

    props = Properties(getattr(PacketTypes, kind))
    _, length = props.unpack(buf[i:])
    out = {}
    for name in props.names:
        compressed = name.replace(" ", "")
        if hasattr(props, compressed):
            out[compressed] = getattr(props, compressed)
    return out, i + length


def props_pack(kind, **values):
    from paho.mqtt.packettypes import PacketTypes
    from paho.mqtt.properties import Properties

    props = Properties(getattr(PacketTypes, kind))
    for k, v in values.items():
        setattr(props, k, v)
    return props.pack()


def text(b):
    try:
        return b.decode()
    except UnicodeDecodeError:
        return {"hex": b.hex()}


def decode(first, body, v5):
    """One packet Home Assistant sent, as data."""
    kind = first >> 4
    flags = first & 0x0F
    i = 0
    if kind == 1:
        name, i = read16(body, i)
        level, cflags, keepalive = struct.unpack_from("!BBH", body, i)
        i += 4
        out = {"type": "CONNECT", "protocol": name.decode(), "level": level,
               "clean": bool(cflags & 0x02), "keepalive": keepalive}
        is_v5 = level == 5
        if is_v5:
            out["properties"], i = props_decode("CONNECT", body, i)
        client_id, i = read16(body, i)
        out["client_id"] = client_id.decode()
        if cflags & 0x04:
            will = {"qos": (cflags >> 3) & 3, "retain": bool(cflags & 0x20)}
            if is_v5:
                will["properties"], i = props_decode("WILLMESSAGE", body, i)
            topic, i = read16(body, i)
            payload, i = read16(body, i)
            will |= {"topic": topic.decode(), "payload": text(payload)}
            out["will"] = will
        if cflags & 0x80:
            user, i = read16(body, i)
            out["username"] = user.decode()
        if cflags & 0x40:
            password, i = read16(body, i)
            out["password"] = password.decode()
        return out
    if kind == 3:
        qos = (flags >> 1) & 3
        topic, i = read16(body, i)
        out = {"type": "PUBLISH", "topic": topic.decode(), "qos": qos,
               "retain": bool(flags & 1), "dup": bool(flags & 8)}
        if qos:
            (out["packet_id"],) = struct.unpack_from("!H", body, i)
            i += 2
        if v5:
            out["properties"], i = props_decode("PUBLISH", body, i)
        out["payload"] = text(bytes(body[i:]))
        return out
    if kind in (4, 5, 6, 7):
        names = {4: "PUBACK", 5: "PUBREC", 6: "PUBREL", 7: "PUBCOMP"}
        (packet_id,) = struct.unpack_from("!H", body, 0)
        out = {"type": names[kind], "packet_id": packet_id}
        if len(body) > 2:
            out["reason"] = body[2]
        return out
    if kind == 8:
        (packet_id,) = struct.unpack_from("!H", body, 0)
        i = 2
        out = {"type": "SUBSCRIBE", "packet_id": packet_id}
        if v5:
            out["properties"], i = props_decode("SUBSCRIBE", body, i)
        topics = []
        while i < len(body):
            topic, i = read16(body, i)
            topics.append([topic.decode(), body[i]])
            i += 1
        out["topics"] = topics
        return out
    if kind == 10:
        (packet_id,) = struct.unpack_from("!H", body, 0)
        i = 2
        out = {"type": "UNSUBSCRIBE", "packet_id": packet_id}
        if v5:
            out["properties"], i = props_decode("UNSUBSCRIBE", body, i)
        topics = []
        while i < len(body):
            topic, i = read16(body, i)
            topics.append(topic.decode())
        out["topics"] = topics
        return out
    if kind == 12:
        return {"type": "PINGREQ"}
    if kind == 14:
        out = {"type": "DISCONNECT"}
        if body:
            out["reason"] = body[0]
        return out
    return {"type": f"unknown {kind}", "hex": bytes(body).hex()}


def matches(filter_, topic):
    f, t = filter_.split("/"), topic.split("/")
    for i, part in enumerate(f):
        if part == "#":
            return not (i == 0 and t[0].startswith("$"))
        if i >= len(t):
            return False
        if part == "+":
            if i == 0 and t[0].startswith("$"):
                return False
            continue
        if part != t[i]:
            return False
    return len(f) == len(t)


class Conn:
    def __init__(self, broker, index, reader, writer):
        self.broker, self.index = broker, index
        self.reader, self.writer = reader, writer
        self.v5 = False
        self.subs = {}  # filter -> (qos, subscription identifier)
        self.next_id = 0
        self.connected = False

    def send(self, data):
        if not self.writer.is_closing():
            self.writer.write(data)

    def packet_id(self):
        self.next_id = self.next_id % 65535 + 1
        return self.next_id

    def deliver(self, topic, payload, qos, retain, ids):
        self.broker.delivered.append({"conn": self.index, "topic": topic,
                                      "payload": text(payload), "qos": qos,
                                      "retain": retain, "ids": ids})
        props = b""
        if self.v5:
            props = props_pack("PUBLISH", SubscriptionIdentifier=ids) if ids else b"\x00"
        body = str16(topic)
        if qos:
            body += struct.pack("!H", self.packet_id())
        body += props + payload
        self.send(bytes([0x30 | (qos << 1) | int(retain)]) + varint(len(body)) + body)


class Broker:
    """A broker on 127.0.0.1 that records what it is sent."""

    def __init__(self, v5=True):
        self.v5_ok = v5
        self.port = free_port()
        self.conns = []
        self.retained = {}
        self.sent = []  # (connection index, seconds since start, packet)
        self.delivered = []  # what Home Assistant was sent
        self.start = time.monotonic()
        self.server = None

    async def run(self):
        self.server = await asyncio.start_server(self.handle, "127.0.0.1", self.port)

    async def close(self):
        for c in self.conns:
            c.writer.close()
        self.server.close()

    def live(self):
        return [c for c in self.conns if c.connected and not c.writer.is_closing()]

    def take(self):
        sent, self.sent = self.sent, []
        return sent

    def received(self):
        delivered, self.delivered = self.delivered, []
        return delivered

    async def handle(self, reader, writer):
        conn = Conn(self, len(self.conns), reader, writer)
        self.conns.append(conn)
        try:
            while True:
                first = (await reader.readexactly(1))[0]
                length, mult = 0, 1
                while True:
                    b = (await reader.readexactly(1))[0]
                    length += (b & 0x7F) * mult
                    mult *= 128
                    if not b & 0x80:
                        break
                body = await reader.readexactly(length)
                if first >> 4 == 1:
                    conn.v5 = body[6] == 5
                packet = decode(first, body, conn.v5)
                self.sent.append((conn.index, round(time.monotonic() - self.start, 1), packet))
                if not self.answer(conn, packet):
                    break
        except (asyncio.IncompleteReadError, ConnectionError):
            pass
        conn.connected = False
        writer.close()

    def answer(self, conn, p):
        t = p["type"]
        if t == "CONNECT":
            if conn.v5 and not self.v5_ok:
                # A 3.1.1 broker: "unacceptable protocol version", then gone.
                conn.send(b"\x20\x02\x00\x01")
                return False
            if conn.v5:
                props = props_pack("CONNACK", TopicAliasMaximum=10, ReceiveMaximum=20,
                                   RetainAvailable=1, MaximumQoS=2,
                                   WildcardSubscriptionAvailable=1,
                                   SubscriptionIdentifierAvailable=1,
                                   SharedSubscriptionAvailable=1)
                body = b"\x00\x00" + props
            else:
                body = b"\x00\x00"
            conn.send(b"\x20" + varint(len(body)) + body)
            conn.connected = True
        elif t == "SUBSCRIBE":
            ids = p.get("properties", {}).get("SubscriptionIdentifier", [])
            codes = bytes(opt & 3 for _, opt in p["topics"])
            body = struct.pack("!H", p["packet_id"]) + (b"\x00" if conn.v5 else b"") + codes
            conn.send(b"\x90" + varint(len(body)) + body)
            for topic, opt in p["topics"]:
                conn.subs[topic] = (opt & 3, ids[0] if ids else None)
            for topic, opt in p["topics"]:
                for rtopic, (payload, rqos) in list(self.retained.items()):
                    if matches(topic, rtopic):
                        conn.deliver(rtopic, payload, min(rqos, opt & 3), True,
                                     [ids[0]] if ids else [])
        elif t == "UNSUBSCRIBE":
            body = struct.pack("!H", p["packet_id"])
            if conn.v5:
                body += b"\x00" + b"\x00" * len(p["topics"])
            conn.send(b"\xb0" + varint(len(body)) + body)
            for topic in p["topics"]:
                conn.subs.pop(topic, None)
        elif t == "PUBLISH":
            payload = p["payload"].encode() if isinstance(p["payload"], str) else b""
            if p["qos"] == 1:
                conn.send(b"\x40\x02" + struct.pack("!H", p["packet_id"]))
            elif p["qos"] == 2:
                conn.send(b"\x50\x02" + struct.pack("!H", p["packet_id"]))
            self.route(p["topic"], payload, p["qos"], p["retain"])
        elif t == "PUBREL":
            conn.send(b"\x70\x02" + struct.pack("!H", p["packet_id"]))
        elif t == "PINGREQ":
            conn.send(b"\xd0\x00")
        elif t == "DISCONNECT":
            return False
        return True

    def route(self, topic, payload, qos, retain):
        if retain:
            if payload:
                self.retained[topic] = (payload, qos)
            else:
                self.retained.pop(topic, None)
        for conn in self.live():
            got = [(q, i) for f, (q, i) in conn.subs.items() if matches(f, topic)]
            if not got:
                continue
            conn.deliver(topic, payload, min(qos, max(q for q, _ in got)), False,
                         sorted(i for _, i in got if i is not None))

    def drop(self):
        for conn in self.live():
            conn.writer.close()


# ---------------------------------------------------------------- inputs

Z2M = "zigbee2mqtt"
BRIDGE = "0x00124b00a1b2c3d4"
THERMO = "0x00158d00a1b2c3e5"
DOOR = "0x00158d00a1b2c3f6"
Z2M_ORIGIN = {"name": "Zigbee2MQTT", "sw": "2.6.3", "url": "https://www.zigbee2mqtt.io"}


def z2m_availability(name):
    return [{"topic": f"{Z2M}/bridge/state", "value_template": "{{ value_json.state }}"},
            {"topic": f"{Z2M}/{name}/availability",
             "value_template": "{{ value_json.state }}"}]


def z2m_device(ieee, name, model, model_id, manufacturer, sw):
    return {"identifiers": [f"zigbee2mqtt_{ieee}"], "manufacturer": manufacturer,
            "model": model, "model_id": model_id, "name": name, "sw_version": sw,
            "via_device": f"zigbee2mqtt_bridge_{BRIDGE}"}


THERMO_DEVICE = z2m_device(THERMO, "Living room sensor", "Temperature and humidity sensor",
                           "WSDCGQ11LM", "Aqara", "3000-0001")
DOOR_DEVICE = z2m_device(DOOR, "Front door", "Door and window sensor", "MCCGQ11LM", "Aqara",
                         "3000-0001")


def z2m_sensor(ieee, device, key, **extra):
    return {"availability": z2m_availability(device["name"]), "availability_mode": "all",
            "device": device, "origin": Z2M_ORIGIN,
            "state_topic": f"{Z2M}/{device['name']}",
            "unique_id": f"{ieee}_{key}_zigbee2mqtt",
            "value_template": f"{{{{ value_json.{key} }}}}"} | extra


DISCOVERY_Z2M = [
    (f"homeassistant/binary_sensor/1221051039810110150109113116116_{BRIDGE}"
     "/connection_state/config",
     {"device": {"hw_version": "zStack3x0 20240710", "identifiers":
                 [f"zigbee2mqtt_bridge_{BRIDGE}"], "manufacturer": "Zigbee2MQTT",
                 "model": "Bridge", "name": "Zigbee2MQTT Bridge", "sw_version": "2.6.3",
                 "configuration_url": "http://192.0.2.20:8080/#/settings"},
      "origin": Z2M_ORIGIN, "device_class": "connectivity", "entity_category": "diagnostic",
      "name": "Connection state", "payload_on": "online", "payload_off": "offline",
      "state_topic": f"{Z2M}/bridge/state", "value_template": "{{ value_json.state }}",
      "unique_id": f"bridge_{BRIDGE}_connection_state_zigbee2mqtt",
      "default_entity_id": "binary_sensor.zigbee2mqtt_bridge_connection_state"}),
    (f"homeassistant/sensor/{THERMO}/temperature/config",
     z2m_sensor(THERMO, THERMO_DEVICE, "temperature", device_class="temperature",
                enabled_by_default=True, state_class="measurement",
                unit_of_measurement="°C",
                default_entity_id="sensor.living_room_sensor_temperature")),
    (f"homeassistant/sensor/{THERMO}/humidity/config",
     z2m_sensor(THERMO, THERMO_DEVICE, "humidity", device_class="humidity",
                enabled_by_default=True, state_class="measurement",
                unit_of_measurement="%")),
    (f"homeassistant/sensor/{THERMO}/pressure/config",
     z2m_sensor(THERMO, THERMO_DEVICE, "pressure", device_class="atmospheric_pressure",
                enabled_by_default=True, state_class="measurement",
                unit_of_measurement="hPa")),
    (f"homeassistant/sensor/{THERMO}/battery/config",
     z2m_sensor(THERMO, THERMO_DEVICE, "battery", device_class="battery",
                enabled_by_default=True, entity_category="diagnostic",
                state_class="measurement", unit_of_measurement="%")),
    (f"homeassistant/sensor/{THERMO}/voltage/config",
     z2m_sensor(THERMO, THERMO_DEVICE, "voltage", device_class="voltage",
                enabled_by_default=False, entity_category="diagnostic",
                state_class="measurement", unit_of_measurement="mV")),
    (f"homeassistant/sensor/{THERMO}/linkquality/config",
     z2m_sensor(THERMO, THERMO_DEVICE, "linkquality", enabled_by_default=False,
                entity_category="diagnostic", icon="mdi:signal", name="Linkquality",
                state_class="measurement", unit_of_measurement="lqi")),
    (f"homeassistant/binary_sensor/{DOOR}/contact/config",
     z2m_sensor(DOOR, DOOR_DEVICE, "contact", device_class="door", payload_off=True,
                payload_on=False)),
    (f"homeassistant/sensor/{DOOR}/battery/config",
     z2m_sensor(DOOR, DOOR_DEVICE, "battery", device_class="battery",
                enabled_by_default=True, entity_category="diagnostic",
                state_class="measurement", unit_of_measurement="%")),
]

TASMOTA = "A1B2C3"
TASMOTA_TOPIC = "tasmota_A1B2C3"
DISCOVERY_TASMOTA = [
    (f"homeassistant/sensor/{TASMOTA}_status/config",
     {"name": "Tasmota status", "stat_t": f"tele/{TASMOTA_TOPIC}/HASS_STATE",
      "avty_t": f"tele/{TASMOTA_TOPIC}/LWT", "pl_avail": "Online", "pl_not_avail": "Offline",
      "json_attr_t": f"tele/{TASMOTA_TOPIC}/HASS_STATE", "unit_of_meas": "%",
      "val_tpl": "{{value_json['RSSI']}}", "ic": "mdi:information-outline",
      "uniq_id": f"{TASMOTA}_status",
      "dev": {"ids": [TASMOTA], "name": "Tasmota", "mdl": "Sonoff Basic", "sw": "9.1.0(tasmota)",
              "mf": "Tasmota", "cns": [["mac", "02:00:00:A1:B2:C3"]]}}),
    (f"homeassistant/sensor/{TASMOTA}_DS18B20_Temperature/config",
     {"name": "Tasmota DS18B20 Temperature", "stat_t": f"tele/{TASMOTA_TOPIC}/SENSOR",
      "avty_t": f"tele/{TASMOTA_TOPIC}/LWT", "pl_avail": "Online", "pl_not_avail": "Offline",
      "uniq_id": f"{TASMOTA}_DS18B20_Temperature", "dev": {"ids": [TASMOTA]},
      "unit_of_meas": "°C", "dev_cla": "temperature", "frc_upd": True,
      "val_tpl": "{{value_json['DS18B20'].Temperature}}"}),
]

STATION = "acme_ws01"
STATION_CONFIG = {
    "dev": {"ids": STATION, "name": "Weather station", "mf": "Acme", "mdl": "WS-01",
            "sw": "1.0", "hw": "rev2", "sn": "WS01-0001"},
    "o": {"name": "acme2mqtt", "sw": "0.1", "url": "https://example.com/support"},
    "cmps": {
        "temp": {"p": "sensor", "dev_cla": "temperature", "unit_of_meas": "°C",
                 "stat_cla": "measurement", "val_tpl": "{{ value_json.temperature }}",
                 "uniq_id": "acme_ws01_temp", "exp_aft": 120},
        "rain": {"p": "binary_sensor", "dev_cla": "moisture", "name": "Rain",
                 "val_tpl": "{{ value_json.rain }}", "uniq_id": "acme_ws01_rain",
                 "off_dly": 30},
        "uptime": {"p": "sensor", "name": None, "stat_t": "acme/ws01/uptime",
                   "uniq_id": "acme_ws01_uptime", "ent_cat": "diagnostic"},
    },
    "stat_t": "acme/ws01/state", "avty_t": "acme/ws01/availability", "qos": 1,
}


def j(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def publish(topic, payload, retain=False, qos=0):
    return {"do": "publish", "topic": topic, "payload": payload, "retain": retain, "qos": qos}


def scenario_v5():
    thermo = f"{Z2M}/Living room sensor"
    door = f"{Z2M}/Front door"
    steps = [publish(t, j(c), retain=True) for t, c in DISCOVERY_Z2M + DISCOVERY_TASMOTA]
    steps += [
        publish(f"{Z2M}/bridge/state", j({"state": "online"}), retain=True),
        publish(f"{thermo}/availability", j({"state": "online"}), retain=True),
        publish(f"{door}/availability", j({"state": "online"}), retain=True),
        publish(f"tele/{TASMOTA_TOPIC}/LWT", "Online", retain=True),
    ]
    start = {"do": "start"}
    after = [
        publish(thermo, j({"battery": 91, "humidity": 52.84, "linkquality": 120,
                           "power_outage_count": 3, "pressure": 1013.4,
                           "temperature": 21.37, "voltage": 2995})),
        publish(door, j({"battery": 100, "contact": True, "linkquality": 87,
                         "voltage": 3025})),
        publish(door, j({"battery": 100, "contact": False, "linkquality": 87,
                         "voltage": 3025})),
        # A message without the key: the template renders "", which is
        # ignored.
        publish(thermo, j({"linkquality": 116})),
        publish(f"tele/{TASMOTA_TOPIC}/SENSOR",
                j({"Time": "2026-06-01T12:00:00", "DS18B20": {"Id": "01144A0CB2AA",
                                                            "Temperature": 19.4},
                   "TempUnit": "C"})),
        publish(f"tele/{TASMOTA_TOPIC}/HASS_STATE",
                j({"Version": "9.1.0(tasmota)", "BuildDateTime": "2020-11-23T09:00:00",
                   "Module or Template": "Sonoff Basic", "RestartReason": "Software/System restart",
                   "Uptime": "0T00:05:12", "Hostname": "tasmota-A1B2C3-0451",
                   "IPAddress": "192.0.2.30", "RSSI": "100", "Signal (dBm)": "-48",
                   "WiFi LinkCount": 1, "WiFi Downtime": "0T00:00:03",
                   "MqttCount": 1, "LoadAvg": 19})),
        # Force update: the same value again is written again.
        publish(f"tele/{TASMOTA_TOPIC}/SENSOR",
                j({"Time": "2026-06-01T12:00:00", "DS18B20": {"Id": "01144A0CB2AA",
                                                            "Temperature": 19.4},
                   "TempUnit": "C"})),
        # The device goes away, then comes back.
        publish(f"{thermo}/availability", j({"state": "offline"}), retain=True),
        publish(f"{thermo}/availability", j({"state": "online"}), retain=True),
        publish(f"tele/{TASMOTA_TOPIC}/LWT", "Offline", retain=True),
        publish(f"tele/{TASMOTA_TOPIC}/LWT", "Online", retain=True),
        # A non-numeric value for a numeric sensor.
        publish(thermo, j({"temperature": "warm"})),
        # Device-based discovery.
        publish(f"homeassistant/device/{STATION}/config", j(STATION_CONFIG), retain=True),
        publish("acme/ws01/availability", "online", retain=True),
        publish("acme/ws01/state", j({"temperature": 12.5, "rain": "ON"}), qos=1),
        publish("acme/ws01/uptime", "3600"),
        {"do": "wait", "seconds": 31},  # off_delay 30 s
        {"do": "wait", "seconds": 91},  # expire_after 120 s
        # An updated config: the unit and name change.
        publish(f"homeassistant/sensor/{THERMO}/humidity/config",
                j(z2m_sensor(THERMO, THERMO_DEVICE, "humidity", device_class="humidity",
                             enabled_by_default=True, state_class="measurement",
                             unit_of_measurement="%", name="Relative humidity")),
                retain=True),
        # The same config again: ignored.
        publish(f"homeassistant/sensor/{THERMO}/humidity/config",
                j(z2m_sensor(THERMO, THERMO_DEVICE, "humidity", device_class="humidity",
                             enabled_by_default=True, state_class="measurement",
                             unit_of_measurement="%", name="Relative humidity")),
                retain=True),
        # A component removed from the device's config.
        publish(f"homeassistant/device/{STATION}/config",
                j(STATION_CONFIG | {"cmps": STATION_CONFIG["cmps"] | {"rain": {"p": "binary_sensor"}}}),
                retain=True),
        # An empty config: the entity and its row are removed.
        publish(f"homeassistant/sensor/{DOOR}/battery/config", "", retain=True),
        {"do": "service", "service": "publish",
         "data": {"topic": "hars/test", "payload": "hello"}},
        {"do": "service", "service": "publish",
         "data": {"topic": "hars/test", "payload": "{\"on\": true}", "qos": "1",
                  "retain": True}},
        {"do": "service", "service": "publish",
         "data": {"topic": "hars/test", "payload": "b'\\x01\\x02'", "evaluate_payload": True,
                  "qos": 2}},
        {"do": "service", "service": "publish",
         "data": {"topic": "hars/test", "payload": 21.5}},
        {"do": "service", "service": "publish", "data": {"topic": "hars/empty"}},
        {"do": "service", "service": "publish",
         "data": {"topic": "hars/expiry", "payload": "x",
                  "message_expiry_interval": {"minutes": 1, "seconds": 5}}},
        {"do": "service", "service": "publish", "data": {"topic": "hars/+", "payload": "x"}},
        {"do": "service", "service": "publish",
         "data": {"topic": "hars/test", "payload": "x", "qos": 3}},
        # The broker goes away; Home Assistant comes back.
        # Home Assistant tries again 10 s after the connection is lost,
        # then every 10 s; the birth message follows 5 s of quiet.
        {"do": "drop"},
        {"do": "wait", "seconds": 17},
        publish(thermo, j({"temperature": 21.9})),
    ]
    entry = {"data": {"broker": "127.0.0.1", "port": "<port>", "username": "hars",
                      "password": "fake-password", "protocol": "5"},
             "options": {}, "version": 2, "minor_version": 1, "title": "127.0.0.1"}
    return entry, steps, start, after, None


def scenario_v311():
    entry = {"data": {"broker": "127.0.0.1", "port": "<port>", "client_id": "hars-test",
                      "keepalive": 15, "discovery": True, "discovery_prefix": "hass",
                      "birth_message": {"topic": "hass/status", "payload": "up", "qos": 1,
                                        "retain": True},
                      "will_message": {"topic": "hass/status", "payload": "down", "qos": 1,
                                       "retain": True}},
             "options": {}, "version": 1, "minor_version": 1, "title": "127.0.0.1"}
    steps = [publish(
        f"hass/sensor/{TASMOTA}_DS18B20_Temperature/config",
        j(DISCOVERY_TASMOTA[1][1]), retain=True)]
    after = [
        publish(f"tele/{TASMOTA_TOPIC}/LWT", "Online", retain=True),
        publish(f"tele/{TASMOTA_TOPIC}/SENSOR", j({"DS18B20": {"Temperature": 18.9}})),
        {"do": "wait", "seconds": 33},  # a keepalive of 15 s: PINGREQs
        {"do": "service", "service": "publish",
         "data": {"topic": "hars/expiry", "payload": "x",
                  "message_expiry_interval": {"seconds": 5}}},
    ]
    return entry, steps, {"do": "start"}, after, None


PLUG = "0x54ef441000a1b2c7"
BULB = "0x0017880100a1b2d8"
PLUG_DEVICE = z2m_device(PLUG, "Kitchen plug", "Smart plug (with power monitoring)", "ZNCZ02LM",
                         "Aqara", "0.0.0_0020")
BULB_DEVICE = z2m_device(BULB, "Kitchen bulb", "Hue White and Color Ambiance E26/E27",
                         "9290022166", "Philips", "1.104.2")
BULB_EFFECTS = ["blink", "breathe", "okay", "channel_change", "finish_effect", "stop_effect"]


def z2m_light(name_override=None):
    return {"availability": z2m_availability("Kitchen bulb"), "availability_mode": "all",
            "brightness": True, "brightness_scale": 254,
            "command_topic": f"{Z2M}/Kitchen bulb/set", "device": BULB_DEVICE,
            "effect": True, "effect_list": BULB_EFFECTS, "max_mireds": 454, "min_mireds": 158,
            "name": name_override, "origin": Z2M_ORIGIN, "schema": "json",
            "state_topic": f"{Z2M}/Kitchen bulb", "supported_color_modes": ["xy", "color_temp"],
            "unique_id": f"{BULB}_light_zigbee2mqtt",
            "default_entity_id": "light.kitchen_bulb"}


DISCOVERY_PLATFORMS = [
    (f"homeassistant/switch/{PLUG}/switch/config",
     {"availability": z2m_availability("Kitchen plug"), "availability_mode": "all",
      "command_topic": f"{Z2M}/Kitchen plug/set", "device": PLUG_DEVICE, "name": None,
      "origin": Z2M_ORIGIN, "payload_off": "OFF", "payload_on": "ON",
      "state_topic": f"{Z2M}/Kitchen plug", "unique_id": f"{PLUG}_switch_zigbee2mqtt",
      "value_template": "{{ value_json.state }}", "default_entity_id": "switch.kitchen_plug"}),
    (f"homeassistant/sensor/{PLUG}/power/config",
     z2m_sensor(PLUG, PLUG_DEVICE, "power", device_class="power", enabled_by_default=True,
                state_class="measurement", unit_of_measurement="W")),
    (f"homeassistant/light/{BULB}/light/config", z2m_light()),
    # No state topic: optimistic, restored from the last run, with a
    # command template.
    ("homeassistant/switch/acme_pump/config",
     {"name": None, "cmd_t": "acme/pump/set", "cmd_tpl": '{"pump": "{{ value }}"}',
      "dev_cla": "outlet", "uniq_id": "acme_pump01",
      "dev": {"ids": ["acme_pump01"], "name": "Garden pump", "mf": "Acme"}}),
    # A JSON light with no state topic, QoS 1 and retained commands.
    ("homeassistant/light/acme_lamp/config",
     {"schema": "json", "name": None, "cmd_t": "acme/lamp/set", "brightness": True,
      "supported_color_modes": ["color_temp"], "min_kelvin": 2700, "max_kelvin": 6500,
      "qos": 1, "ret": True, "flash": False, "uniq_id": "acme_lamp01",
      "dev": {"ids": ["acme_lamp01"], "name": "Desk lamp", "mf": "Acme"}}),
]

# What the last run left for the optimistic entities (`core.restore_state`).
RESTORE_PLATFORMS = [
    {"state": {"entity_id": "switch.garden_pump", "state": "on",
               "attributes": {"assumed_state": True, "device_class": "outlet",
                              "friendly_name": "Garden pump"},
               "last_changed": "2026-06-01T11:00:00+00:00",
               "last_reported": "2026-06-01T11:00:00+00:00",
               "last_updated": "2026-06-01T11:00:00+00:00",
               "context": {"id": "01JWJ8Q2X0000000000000000A", "parent_id": None,
                           "user_id": None}},
     "extra_data": None, "last_seen": "2026-06-01T11:00:00+00:00"},
    {"state": {"entity_id": "light.desk_lamp", "state": "on",
               "attributes": {"min_color_temp_kelvin": 2700, "max_color_temp_kelvin": 6500,
                              "supported_color_modes": ["color_temp"],
                              "color_mode": "color_temp", "brightness": 128,
                              "color_temp_kelvin": 3000, "hs_color": [27.835, 56.971],
                              "rgb_color": [255, 177, 110], "xy_color": [0.498, 0.383],
                              "assumed_state": True, "friendly_name": "Desk lamp",
                              "supported_features": 32},
               "last_changed": "2026-06-01T11:00:00+00:00",
               "last_reported": "2026-06-01T11:00:00+00:00",
               "last_updated": "2026-06-01T11:00:00+00:00",
               "context": {"id": "01JWJ8Q2X0000000000000000B", "parent_id": None,
                           "user_id": None}},
     "extra_data": None, "last_seen": "2026-06-01T11:00:00+00:00"},
]


def service(domain, name, data):
    return {"do": "service", "domain": domain, "service": name, "data": data}


def scenario_climate():
    """Run components/mqtt/climate.py on both reporting and optimistic units."""
    entry = {"data": {"broker": "127.0.0.1", "port": "<port>", "protocol": "5"},
             "options": {}, "version": 2, "minor_version": 1, "title": "127.0.0.1"}

    def config(name, **options):
        return publish(f"homeassistant/climate/{name}/config",
                       j({"name": name, "uniq_id": name, **options}))

    def call(name, action, **data):
        return service("climate", action, {"entity_id": f"climate.{name}", **data})

    after = [
        publish("homeassistant/climate/plain/config", j({"mode_command_topic": "plain/set"})),
        call("mqtt_hvac", "turn_on"), call("mqtt_hvac", "toggle"),
        config("hall", modes=["off", "heat", "cool"], mode_command_topic="hall/mode/set",
               mode_state_topic="hall/mode", mode_command_template="mode={{ value | upper }}",
               action_topic="hall/action", current_temperature_topic="hall/current",
               temperature_state_topic="hall/target", temperature_command_topic="hall/target/set",
               temperature_command_template="{{ value * 10 | int }}", precision=0.5,
               min_temp=10, max_temp=30, temp_step=0.5, fan_modes=["quiet", "boost"],
               fan_mode_state_topic="hall/fan", fan_mode_command_topic="hall/fan/set",
               fan_mode_command_template="fan={{ value }}", power_command_topic="hall/power",
               power_command_template="power={{ value }}", payload_on="yes", payload_off="no",
               retain=True, qos=1, availability_topic="hall/online"),
        publish("hall/online", "online"), publish("hall/mode", "heat"),
        publish("hall/current", "20.33"), publish("hall/target", "21.5"),
        publish("hall/fan", "quiet"), publish("hall/action", "heating"),
        call("hall", "set_temperature", temperature=22.5, hvac_mode="cool"),
        call("hall", "set_fan_mode", fan_mode="boost"),
        call("hall", "turn_off"), call("hall", "turn_on"),
        publish("hall/mode", "dry"), publish("hall/current", "bad"),
        publish("hall/action", "invalid"), publish("hall/fan", "high"),
        publish("hall/action", "None"), publish("hall/mode", "None"),
        publish("hall/current", "None"), publish("hall/target", "None"),
        publish("hall/fan", "None"), publish("hall/online", "offline"),
        config("office", modes=["off", "fan_only"], mode_command_topic="office/mode",
               temperature_command_topic="office/set", fan_mode_command_topic="office/fan",
               current_temperature_topic="office/current", initial=23.5),
        call("office", "turn_on"), call("office", "set_temperature", temperature=20),
        call("office", "set_fan_mode", fan_mode="high"), call("office", "turn_off"),
        config("pump", mode_state_topic="pump/state", mode_state_template="{{ value_json.mode }}",
               fan_mode_state_topic="pump/state", fan_mode_state_template="{{ value_json.fan }}",
               current_temperature_topic="pump/state", current_temperature_template="{{ value_json.t }}",
               temperature_state_topic="pump/state", temperature_command_topic="pump/set",
               temperature_state_template="{{ value_json.target }}",
               action_topic="pump/state", action_template="{{ value_json.action }}",
               temperature_unit="F", power_command_topic="pump/power", optimistic=True),
        publish("pump/state", j({"mode": "cool", "fan": "auto", "t": 75, "target": 70,
                                 "action": "cooling"})),
        call("pump", "set_temperature", temperature=20), call("pump", "turn_off"),
        config("mixed", min_temp=15, max_temp=25, precision=1,
               mode_state_topic="mixed/mode", mode_command_topic="mixed/set",
               temperature_command_topic="mixed/target", fan_mode_state_topic="mixed/fan",
               json_attributes_topic="mixed/attrs"),
        publish("mixed/mode", "heat"), publish("mixed/fan", "auto"),
        publish("mixed/attrs", j({"temperature": 99, "hvac_action": "off", "extra": 1})),
        call("mixed", "set_temperature", temperature=22.5, hvac_mode="cool"),
        call("mixed", "set_fan_mode", fan_mode="high"),
        config("mixed", mode_state_topic="mixed/mode", temperature_command_topic="mixed/target"),
        call("mixed", "set_temperature", temperature=22.5),
        # The native unit defaults at discovery. Display and service units stay live.
        {"do": "units", "system": "us_customary"},
        publish("office/current", "20"), call("office", "set_temperature", temperature=77),
        {"do": "units", "system": "metric"},
        publish("office/current", "21"),
        config("invalid", precision=0.25), config("badtopic", mode_command_topic="mixed/#"),
        config("office", mode_state_topic="office/new", value_template="{{ value | lower }}"),
        publish("office/new", "HEAT"), publish("homeassistant/climate/office/config", ""),
        config("odd", modes=["off", "heat", "turbo"], mode_state_topic="odd/mode"),
        publish("odd/mode", "heat"), publish("odd/mode", "turbo"),
    ]
    return entry, [], {"do": "start"}, after, None


def scenario_template_lights():
    """Run schema_template.py, including feedback and assumed state."""
    entry = {"data": {"broker": "127.0.0.1", "port": "<port>", "protocol": "5"},
             "options": {}, "version": 2, "minor_version": 1, "title": "127.0.0.1"}

    def config(name, **options):
        payload = {"schema": "template", "uniq_id": name, "name": name,
                   "cmd_t": f"{name}/set", "cmd_on_tpl": "power={{ state }}",
                   "cmd_off_tpl": "off={{ state }}:{{ transition | default('-') }}", **options}
        return publish(f"homeassistant/light/{name}/config", j(payload))

    def on(name, **data):
        return service("light", "turn_on", {"entity_id": f"light.{name}", **data})

    def off(name, **data):
        return service("light", "turn_off", {"entity_id": f"light.{name}", **data})

    def report(**fields):
        return publish("panel/state", j({"power": "on", "b": 80, "ct": 250,
                                        "r": None, "g": None, "b2": None, "fx": "wave", **fields}))

    rgb = {"r_tpl": "{{ value_json.r }}", "g_tpl": "{{ value_json.g }}",
           "b_tpl": "{{ value_json.b2 }}"}
    panel = {**rgb, "stat_t": "panel/state", "stat_tpl": "{{ value_json.power }}",
             "bri_tpl": "{{ value_json.b }}", "clr_temp_tpl": "{{ value_json.ct }}",
             "fx_tpl": "{{ value_json.fx }}", "fx_list": ["wave", "pulse"],
             "min_mirs": 160, "max_mirs": 400, "qos": 1, "retain": True,
             "cmd_on_tpl": "{{ state }}:{{ brightness }}:{{ color_temp | default('-') }}:"
                           "{{ red | default('-') }}:{{ green | default('-') }}:{{ blue | default('-') }}:"
                           "{{ effect | default('-') }}:{{ flash | default('-') }}:{{ transition | default('-') }}"}
    previous = RESTORE_PLATFORMS[1]
    restore = [previous | {"state": previous["state"] | {"entity_id": "light.desk",
               "attributes": previous["state"]["attributes"] | {"effect": "wave"}}}]
    after = [
        publish("homeassistant/light/plain/config", j({
            "schema": "template", "cmd_t": "plain/set", "cmd_on_tpl": "{{ entity_id }} {{ state }}",
            "cmd_off_tpl": "stop"})),
        on("mqtt_template_light"), off("mqtt_template_light"),
        config("panel", **panel), report(), report(b=0, ct=300, r=100, g=30, b2=80),
        report(b="bad", ct="bad", r="bad", g=1, b2=2, fx="bad", power="ON"),
        on("panel", brightness=64, hs_color=[120, 50], flash="short", effect="pulse", transition=1.5),
        on("panel", brightness=88, color_temp_kelvin=3000), off("panel", transition=2),
        report(power="off", ct=0), report(power="off"), report(power="None"), report(b=10, ct="None"),
        config("panel", stat_t="panel/new", stat_tpl="{{ value }}"),
        publish("panel/new", "on"), publish("panel/new", "off"),
        config("desk", bri_tpl="{{ value }}", clr_temp_tpl="{{ value }}", clr_temp_k=True,
               fx_list=["pulse", "wave"], min_kelvin=2700, max_kelvin=6500,
               cmd_on_tpl="{{ brightness }}:{{ color_temp }}:{{ effect }}"),
        on("desk", color_temp_kelvin=3500, brightness=100, effect="pulse"), off("desk"),
        config("strip", **rgb, cmd_on_tpl="{{ red }},{{ green }},{{ blue }}:{{ hue }},{{ sat }}"),
        on("strip", hs_color=[30, 100], brightness=128), on("strip", hs_color=[60, 50]),
        config("level", stat_t="level/state", bri_tpl="{{ value | int }}", cmd_on_tpl="{{ brightness }}"),
        on("level", brightness=127), publish("level/state", "42"), off("level"),
        # The raw power field is read before the int filter fails. HA skips
        # the write, then exposes the earlier field on the next valid change.
        publish("level/state", "on"), publish("level/state", "64"),
        config("dual", **rgb, clr_temp_tpl="{{ value }}", clr_temp_k=True),
        on("dual", color_temp_kelvin=4000), on("dual", hs_color=[180, 75]),
        on("dual", color_temp_kelvin=3600),
        config("warm", stat_t="warm/state", stat_tpl="on", clr_temp_tpl="{{ value }}", clr_temp_k=True),
        publish("warm/state", "3210"), publish("warm/state", "None"),
        publish("homeassistant/light/panel/config", ""),
        publish("homeassistant/light/incomplete/config", j({
            "schema": "template", "cmd_t": "missing/set", "cmd_on_tpl": "go"})),
        config("fault", cmd_on_tpl="{{ value + 1 }}"), on("fault"),
        config("relay", stat_t="relay/state", r_tpl="{{ value }}"),
        publish("relay/state", "on"), publish("relay/state", "off"),
        config("feedback", stat_t="feedback/state", optimistic=True, stat_tpl="{{ value }}"),
        on("feedback"), publish("feedback/state", "off"),
        config("feedback", stat_t="feedback/state", stat_tpl="{{ value }}", fx_tpl="{{ value }}"),
        publish("feedback/state", "on"),
    ]
    return entry, [], {"do": "start"}, after, restore


def scenario_basic_lights():
    """schema_basic.py on a loopback broker, including each feedback path."""
    entry = {"data": {"broker": "127.0.0.1", "port": "<port>", "protocol": "5"},
             "options": {}, "version": 2, "minor_version": 1, "title": "127.0.0.1"}

    def config(name, **options):
        payload = {"uniq_id": name, "name": name, "cmd_t": f"{name}/set", **options}
        return publish(f"homeassistant/light/{name}/config", j(payload))

    def on(name, **data):
        return service("light", "turn_on", {"entity_id": f"light.{name}", **data})

    def off(name):
        return service("light", "turn_off", {"entity_id": f"light.{name}"})

    dimmer = {"stat_t": "dim/power", "pl_on": "yes", "pl_off": "no", "qos": 1,
              "stat_val_tpl": "{{ value_json.p }}", "on_cmd_type": "first",
              "bri_cmd_t": "dim/set_level", "bri_stat_t": "dim/level", "bri_scl": 100,
              "bri_val_tpl": "{{ value_json.b }}", "bri_cmd_tpl": "level={{ value + 1 }}"}
    strip = {"schema": "basic", "rgb_cmd_t": "strip/color", "rgb_stat_t": "strip/rgb",
             "rgb_cmd_tpl": "{{ red }}:{{ green }}:{{ blue }}", "retain": True,
             "white_command_topic": "strip/white", "white_scale": 100,
             "fx_cmd_t": "strip/fx", "fx_list": ["fade", "steady"],
             "fx_cmd_tpl": "fx={{ value }}"}
    previous = RESTORE_PLATFORMS[1]
    restore = [previous | {"state": previous["state"] | {"entity_id": "light.desk"}}]
    after = [
        publish("homeassistant/light/plain/config", j({
            "uniq_id": "plain", "cmd_t": "plain/set", "hs_cmd_t": "plain/hs",
            "on_cmd_type": "brightness"})),
        on("mqtt_lightentity"),
        config("dim", **dimmer), publish("dim/power", j({"p": "yes"})),
        publish("dim/level", j({"b": 50})), publish("dim/level", j({"b": 0})),
        publish("dim/level", j({"b": 101})), on("dim", brightness=1),
        off("dim"), publish("dim/power", j({"p": "no"})),
        publish("dim/power", j({"p": "None"})),
        config("dim", **(dimmer | {"bri_stat_t": "dim/new", "bri_scl": 10})),
        publish("dim/level", j({"b": 3})), publish("dim/new", j({"b": 8})),
        publish("dim/power", j({"p": "yes"})),
        config("desk", on_cmd_type="brightness", bri_cmd_t="desk/dim",
               clr_temp_cmd_t="desk/kelvin", clr_temp_k=True, min_kelvin=2700, max_kelvin=6500),
        off("desk"), on("desk"), on("desk", brightness=99, color_temp_kelvin=3550),
        config("strip", **strip), on("strip", rgb_color=[255, 128, 1], brightness=100, effect="fade"),
        publish("strip/rgb", "128,64,0"), publish("strip/rgb", "0,0,0"),
        on("strip", brightness=64), on("strip", white=128),
        on("strip", effect="missing"), off("strip"),
        config("bulb", stat_t="bulb/power", clr_temp_stat_t="bulb/ct", clr_temp_cmd_t="bulb/set_ct",
               clr_temp_cmd_tpl="ct={{ value }}", fx_stat_t="bulb/fx", fx_cmd_t="bulb/set_fx",
               fx_val_tpl="{{ value_json.effect }}", fx_list=["rainbow", "pulse"],
               hs_cmd_t="bulb/set_hs", hs_stat_t="bulb/hs",
               hs_cmd_tpl="{{ hue }}:{{ sat }}", xy_cmd_t="bulb/set_xy", xy_stat_t="bulb/xy",
               color_mode_state_topic="bulb/mode", bri_cmd_t="bulb/dim"),
        publish("bulb/power", "ON"), publish("bulb/ct", "250"), publish("bulb/mode", "color_temp"),
        on("bulb", color_temp_kelvin=3000, brightness=70),
        publish("bulb/hs", "120,50"), publish("bulb/mode", "hs"),
        on("bulb", hs_color=[35, 65]), publish("bulb/xy", "0.25,0.4"),
        publish("bulb/mode", "xy"), on("bulb", xy_color=[0.25, 0.35]),
        publish("bulb/fx", j({"effect": "rainbow"})), publish("bulb/fx", "malformed"),
        on("bulb", effect="pulse"),
        config("rgbw", rgbw_cmd_t="rgbw/set_color", rgbw_stat_t="rgbw/color",
               rgbw_cmd_tpl="{{ red }},{{ green }},{{ blue }},{{ white }}"),
        on("rgbw", rgbw_color=[255, 100, 50, 25], brightness=128),
        publish("rgbw/color", "128,64,32,16"), on("rgbw", brightness=200),
        config("rgbww", rgbww_cmd_t="rgbww/set_color", rgbww_stat_t="rgbww/color",
               rgbww_cmd_tpl="{{ red }},{{ green }},{{ blue }},{{ cold_white }},{{ warm_white }}"),
        on("rgbww", rgbww_color=[255, 100, 50, 25, 0]),
        publish("rgbww/color", "100,50,0,10,20"), on("rgbww", brightness=130),
        config("shared", stat_t="shared/report", stat_val_tpl="{{ value_json.power }}",
               rgb_cmd_t="shared/set_rgb", rgb_stat_t="shared/report", rgb_val_tpl="{{ value_json.rgb }}",
               bri_cmd_t="shared/set_level", bri_stat_t="shared/report", bri_val_tpl="{{ value_json.level }}"),
        publish("shared/report", j({"power": "ON", "rgb": "10,20,30", "level": 127})),
        on("shared", rgb_color=[100, 10, 20], brightness=80),
        publish("homeassistant/light/shared/config", ""),
    ]
    return entry, [], {"do": "start"}, after, restore


def scenario_devices():
    entry = {"data": {"broker": "127.0.0.1", "port": "<port>", "protocol": "5"},
             "options": {}, "version": 2, "minor_version": 1, "title": "127.0.0.1"}
    topic = "homeassistant/vacuum/robot/config"
    robot = {"uniq_id": "robot", "name": "Robot", "stat_t": "robot/status",
             "cmd_t": "robot/control", "payload_start": "go", "qos": 1,
             "set_fan_speed_topic": "robot/fan", "send_command_topic": "robot/custom",
             "fan_speed_list": ["quiet", "fast"], "avty_t": "robot/online",
             "supported_features": ["start", "stop", "return_home", "clean_spot",
                                    "pause", "locate", "fan_speed", "send_command"]}
    def call(name, **data):
        return service("vacuum", name, {"entity_id": "vacuum.robot", **data})

    previous = RESTORE_PLATFORMS[0]
    restore = [previous | {
        "state": previous["state"] | {"entity_id": "notify.panel", "attributes": {},
                                      "state": "2026-06-01T11:00:00+00:00"}}]
    panel = {"uniq_id": "panel", "name": "Panel", "cmd_t": "panel/message",
             "cmd_tpl": "show={{ value }}", "retain": True, "qos": 1}
    after = [
        publish(topic, j(robot)),
        publish("robot/online", "online"),
        publish("robot/status", j({"state": "docked", "battery_level": 77})),
        publish("robot/status", j({"state": "cleaning", "fan_speed": "quiet"})),
        publish("robot/status", j({"state": "bad"})),
        publish("robot/status", j({"fan_speed": "fast"})),
        publish("robot/status", j({"state": None})),
        *[call(name) for name in ("start", "pause", "stop", "return_to_base", "clean_spot", "locate")],
        call("set_fan_speed", fan_speed="quiet"),
        call("set_fan_speed", fan_speed="bad"),
        call("send_command", command="zone", params={"area": [1, 2]}),
        call("send_command", command="beep", params=[3]),
        publish("robot/online", "offline"),
        publish("robot/online", "online"),
        publish(topic, j({"uniq_id": "robot", "name": "Robot", "stat_t": "robot/new"})),
        publish("robot/new", j({"state": "returning"})),
        call("start"),
        publish("homeassistant/notify/panel/config", j(panel)),
        service("notify", "send_message", {"entity_id": "notify.panel", "message": "Hello!",
                                           "title": "Test"}),
        publish("homeassistant/notify/panel/config", j({
            "uniq_id": "panel", "name": "Panel", "cmd_t": "panel/other"})),
        service("notify", "send_message", {"entity_id": "notify.panel", "message": "Again"}),
        publish("homeassistant/vacuum/other/config", j({"uniq_id": "other", "cmd_t": "other"})),
        publish("homeassistant/notify/other/config", j({"uniq_id": "other", "cmd_t": "other"})),
    ]
    return entry, [], {"do": "start"}, after, restore


def scenario_recovery():
    entry = {"data": {"broker": "127.0.0.1", "port": "<port>", "protocol": "5"},
             "options": {}, "version": 2, "minor_version": 1, "title": "127.0.0.1"}
    previous = RESTORE_PLATFORMS[0]
    restore = []
    after = []
    for domain, name, state, extra, expiry in (
        ("sensor", "meter", "12", {"native_value": "12.5", "native_unit_of_measurement": "W"}, 3610),
        ("binary_sensor", "door", "on", None, 3610),
        ("sensor", "old", "1", {"native_value": "1", "native_unit_of_measurement": None}, 60),
        ("binary_sensor", "stale", "on", None, 60),
        ("sensor", "missing", "5", None, 7200),
        ("binary_sensor", "lost", "unavailable", None, 7200),
        ("sensor", "stamp", "2026-01-01T00:00:00+00:00", {
            "native_value": {"__type": "<class 'datetime.datetime'>",
                             "isoformat": "2026-01-01T02:00:00.123000+02:00"},
            "native_unit_of_measurement": None}, 7200),
    ):
        restore.append(previous | {
            "state": previous["state"] | {"entity_id": f"{domain}.{name}", "attributes": {},
                                          "state": state}, "extra_data": extra})
        config = {"uniq_id": name, "name": name, "stat_t": name, "expire_after": expiry}
        if name == "meter":
            config["unit_of_measurement"] = "W"
        if name == "stamp":
            config["device_class"] = "timestamp"
        after.append(publish(f"homeassistant/{domain}/{name}/config", j(config)))
        if name == "door":
            after.append({"do": "wait", "seconds": 3})
    after.extend([
        publish("meter", "20.5"), publish("door", "OFF"),
        publish("stamp", "2026-01-02T03:04:05.123-04:00"),
        publish("homeassistant/sensor/energy/config", j({
            "uniq_id": "energy", "name": "Energy", "stat_t": "energy", "state_class": "total",
            "val_tpl": "{{ value_json.value }}",
            "last_reset_value_template": "{{ value_json.reset }}"})),
        *[publish("energy", j({"value": value, "reset": reset})) for value, reset in (
            (42, "2026-01-01T00:00:00Z"), (42, "2026-01-02T02:00:00.123+02:00"),
            (43, "bad"), (44, ""), (44, "2026-01-03T00:00:00"))],
    ])
    return entry, [], {"do": "start"}, after, restore


def scenario_events():
    entry = {"data": {"broker": "127.0.0.1", "port": "<port>", "protocol": "5"},
             "options": {}, "version": 2, "minor_version": 1, "title": "127.0.0.1"}
    topic = "homeassistant/event/remote/config"
    remote = {"uniq_id": "remote", "name": "Remote", "dev_cla": "button",
              "evt_typ": ["single", "double", 3], "stat_t": "remote/key",
              "json_attr_t": "remote/attrs"}
    previous = RESTORE_PLATFORMS[0]
    restore = [previous | {
        "state": previous["state"] | {"entity_id": "event.remote", "attributes": {},
                                      "state": "2026-06-01T11:00:00.012+00:00"},
        "extra_data": {"last_event_type": "double", "last_event_attributes": {"key": 2}},
    }]
    click = j({"event_type": "single", "key": 1, "extra": {"battery": 80}})
    before = [publish("remote/key", click, True)]
    after = [
        publish(topic, j(remote)),
        publish("remote/key", "bad"),
        publish("remote/key", j({"key": 1})),
        publish("remote/key", j({"event_type": "invalid"})),
        publish("remote/key", click),
        publish("remote/key", click),
        publish("remote/attrs", j({"event_type": "bad", "event_types": [], "signal": 10})),
        publish("remote/key", j({"event_type": 3})),
        publish(topic, j(remote | {"stat_t": "remote/new", "evt_typ": "hold",
                                   "val_tpl": """{"event_type":"{{ value }}"}"""})),
        publish("remote/new", "hold"),
        publish("homeassistant/event/bell/config", j({
            "uniq_id": "bell", "stat_t": "door/ring", "dev_cla": "doorbell",
            "event_types": ["ring"], "avty_t": "door/status"})),
        publish("door/status", "online"),
        publish("door/ring", j({"event_type": "ring"})),
        publish("door/status", "offline"),
        publish("door/status", "online"),
        publish(topic, ""),
    ]
    return entry, before, {"do": "start"}, after, restore


def scenario_fan_controls():
    """MQTT fans with speed percentage, preset modes, oscillation and direction."""
    def call(entity, action, **data):
        return service("fan", action, {"entity_id": entity, **data})

    ceiling_cfg_topic = "homeassistant/fan/ceiling/config"
    tower_cfg_topic = "homeassistant/fan/tower/config"
    breeze_cfg_topic = "homeassistant/fan/breeze/config"

    ceiling = {
        "uniq_id": "ceiling", "name": "Ceiling",
        "cmd_t": "ceiling/set", "stat_t": "ceiling/state",
        "state_value_template": "{{ value_json.power }}",
        "pct_cmd_t": "ceiling/speed_set", "pct_stat_t": "ceiling/speed",
        "spd_rng_min": 1, "spd_rng_max": 3,
        "pct_val_tpl": "{{ value_json.speed }}", "pct_cmd_tpl": "spd={{ value }}",
        "pl_rst_pct": "clear",
        "pr_mode_cmd_t": "ceiling/preset_set", "pr_mode_stat_t": "ceiling/preset",
        "pr_modes": ["auto", "sleep", "breeze"],
        "pr_mode_val_tpl": "{{ value_json.mode }}", "pr_mode_cmd_tpl": "mode={{ value }}",
        "pl_rst_pr_mode": "reset",
        "osc_cmd_t": "ceiling/osc_set", "osc_stat_t": "ceiling/osc",
        "osc_val_tpl": "{{ value_json.osc }}", "osc_cmd_tpl": "osc={{ value }}",
        "pl_osc_on": "SWEEP", "pl_osc_off": "STILL",
        "dir_cmd_t": "ceiling/dir_set", "dir_stat_t": "ceiling/dir",
        "dir_val_tpl": "{{ value_json.dir }}", "dir_cmd_tpl": "dir={{ value }}",
        "qos": 1,
    }
    tower = {
        "uniq_id": "tower", "name": "Tower",
        "cmd_t": "tower/set", "stat_t": "tower/state",
        "pct_cmd_t": "tower/speed", "spd_rng_min": 1, "spd_rng_max": 4,
        "pr_mode_cmd_t": "tower/preset", "pr_modes": ["eco", "max"],
        "osc_cmd_t": "tower/osc", "dir_cmd_t": "tower/dir",
    }
    breeze = {
        "uniq_id": "breeze", "name": "Breeze",
        "cmd_t": "breeze/set", "pct_cmd_t": "breeze/speed",
        "pr_mode_cmd_t": "breeze/preset", "pr_modes": ["natural"],
        "optimistic": True,
    }
    after = [
        publish(ceiling_cfg_topic, j(ceiling)),
        publish("ceiling/state", j({"power": "ON"})),
        publish("ceiling/speed", j({"speed": 1})),
        call("fan.ceiling", "increase_speed"),
        publish("ceiling/speed", j({"speed": 2})),
        call("fan.ceiling", "increase_speed"),
        publish("ceiling/speed", j({"speed": 3})),
        call("fan.ceiling", "decrease_speed", percentage_step=40),
        publish("ceiling/speed", j({"speed": 4})),
        publish("ceiling/speed", j({"speed": "bad"})),
        publish("ceiling/speed", j({"speed": "clear"})),
        publish("ceiling/preset", j({"mode": "breeze"})),
        publish("ceiling/preset", j({"mode": "turbo"})),
        publish("ceiling/preset", j({"mode": "reset"})),
        publish("ceiling/osc", j({"osc": "SWEEP"})),
        publish("ceiling/osc", j({"osc": "STILL"})),
        publish("ceiling/dir", j({"dir": "reverse"})),
        call("fan.ceiling", "turn_on", percentage=66, preset_mode="auto"),
        call("fan.ceiling", "set_percentage", percentage=0),
        call("fan.ceiling", "set_preset_mode", preset_mode="sleep"),
        call("fan.ceiling", "set_preset_mode", preset_mode="turbo"),
        call("fan.ceiling", "oscillate", oscillating=True),
        call("fan.ceiling", "oscillate", oscillating=False),
        call("fan.ceiling", "set_direction", direction="forward"),
        publish(tower_cfg_topic, j(tower)),
        call("fan.tower", "turn_on", percentage=50, preset_mode="eco"),
        call("fan.tower", "oscillate", oscillating=True),
        call("fan.tower", "set_direction", direction="reverse"),
        publish("tower/state", "ON"),
        publish(breeze_cfg_topic, j(breeze)),
        call("fan.breeze", "turn_on", percentage=75, preset_mode="natural"),
        call("fan.breeze", "turn_off"),
        publish(ceiling_cfg_topic, j({
            "uniq_id": "ceiling", "name": "Ceiling",
            "cmd_t": "ceiling/set", "stat_t": "ceiling/state",
            "pct_cmd_t": "ceiling/speed_set", "pct_stat_t": "ceiling/speed",
            "osc_cmd_t": "ceiling/osc_set", "osc_stat_t": "ceiling/osc2",
            "qos": 1,
        })),
        publish("ceiling/osc2", "oscillate_on"),
        publish(ceiling_cfg_topic, ""),
        publish(tower_cfg_topic, ""),
        publish(breeze_cfg_topic, ""),
    ]
    entry = {"data": {"broker": "127.0.0.1", "port": "<port>", "protocol": "5"},
             "options": {}, "version": 2, "minor_version": 1, "title": "127.0.0.1"}
    return entry, [], {"do": "start"}, after, []


def scenario_cover_position():
    """MQTT covers with position and tilt topics, ranges, templates and optimism."""
    def call(entity, action, **data):
        return service("cover", action, {"entity_id": entity, **data})

    blinds_cfg_topic = "homeassistant/cover/blinds/config"
    curtain_cfg_topic = "homeassistant/cover/curtain/config"
    combo_cfg_topic = "homeassistant/cover/combo/config"
    opt_cfg_topic = "homeassistant/cover/opt/config"
    pos_only_cfg_topic = "homeassistant/cover/pos_only/config"

    blinds = {
        "uniq_id": "blinds", "name": "Blinds", "dev_cla": "blind",
        "cmd_t": "blinds/set", "pos_t": "blinds/pos", "set_pos_t": "blinds/set_pos",
        "pos_open": 0, "pos_clsd": 100,
        "pos_tpl": "{{ value_json.pos }}",
        "set_pos_tpl": "{{ value }}:{{ position }}:{{ position_open }}:{{ position_closed }}",
        "tilt_status_t": "blinds/tilt", "tilt_cmd_t": "blinds/tilt_set",
        "tilt_min": 0, "tilt_max": 200, "tilt_opnd_val": 180, "tilt_clsd_val": 20,
        "tilt_status_tpl": "{{ value_json.tilt }}",
        "tilt_cmd_tpl": "{{ value }}:{{ tilt_position }}:{{ tilt_min }}:{{ tilt_max }}",
        "payload_stop_tilt": "HALT", "qos": 1,
    }
    curtain = {
        "uniq_id": "curtain", "name": "Curtain", "dev_cla": "curtain",
        "cmd_t": "curtain/set", "stat_t": "curtain/state",
        "pos_t": "curtain/pos", "set_pos_t": "curtain/set_pos",
    }
    combo = {
        "uniq_id": "combo", "name": "Combo",
        "pos_t": "combo/pos", "tilt_cmd_t": "combo/tilt_set",
    }
    opt = {
        "uniq_id": "opt", "name": "Opt",
        "cmd_t": "opt/set", "pos_t": "opt/pos", "set_pos_t": "opt/set_pos",
        "tilt_cmd_t": "opt/tilt_set", "optimistic": True,
    }
    pos_only = {
        "uniq_id": "pos_only", "name": "Pos Only",
        "pos_t": "pos_only/pos", "set_pos_t": "pos_only/set_pos",
    }
    after = [
        publish(blinds_cfg_topic, j(blinds)),
        publish("blinds/pos", j({"pos": 25})),
        publish("blinds/pos", j({"pos": 100})),
        publish("blinds/pos", j({"pos": "bad"})),
        call("cover.blinds", "set_cover_position", position=40),
        call("cover.blinds", "toggle"),
        publish("blinds/pos", j({"pos": 0})),
        call("cover.blinds", "toggle"),
        publish("blinds/tilt", j({"tilt": 20})),
        call("cover.blinds", "toggle_cover_tilt"),
        publish("blinds/tilt", j({"tilt": 180})),
        call("cover.blinds", "toggle_cover_tilt"),
        call("cover.blinds", "set_cover_tilt_position", tilt_position=50),
        call("cover.blinds", "stop_cover_tilt"),
        publish("blinds/tilt", j({"tilt": 250})),
        publish("blinds/tilt", j({"tilt": "oops"})),
        publish(curtain_cfg_topic, j(curtain)),
        publish("curtain/state", "opening"),
        publish("curtain/pos", "40"),
        publish("curtain/state", "stopped"),
        publish("curtain/pos", "0"),
        publish("curtain/state", "stopped"),
        publish(combo_cfg_topic, j(combo)),
        call("cover.combo", "set_cover_tilt_position", tilt_position=30),
        publish("combo/pos", j({"position": 60, "tilt_position": 45})),
        call("cover.combo", "set_cover_tilt_position", tilt_position=80),
        publish("combo/pos", j({"other": 1})),
        publish(opt_cfg_topic, j(opt)),
        call("cover.opt", "open_cover"),
        call("cover.opt", "close_cover"),
        call("cover.opt", "set_cover_position", position=55),
        call("cover.opt", "set_cover_position", position=0),
        call("cover.opt", "open_cover_tilt"),
        call("cover.opt", "close_cover_tilt"),
        publish(pos_only_cfg_topic, j(pos_only)),
        call("cover.pos_only", "open_cover"),
        call("cover.pos_only", "set_cover_position", position=70),
        publish(blinds_cfg_topic, j({
            "uniq_id": "blinds", "name": "Blinds", "dev_cla": "blind",
            "cmd_t": "blinds/set", "pos_t": "blinds/pos2", "set_pos_t": "blinds/set_pos",
            "tilt_cmd_t": "blinds/tilt_set", "qos": 1,
        })),
        publish("blinds/pos2", "80"),
        call("cover.blinds", "set_cover_tilt_position", tilt_position=25),
        publish(blinds_cfg_topic, ""),
        publish(curtain_cfg_topic, ""),
        publish(combo_cfg_topic, ""),
        publish(opt_cfg_topic, ""),
        publish(pos_only_cfg_topic, ""),
    ]
    entry = {"data": {"broker": "127.0.0.1", "port": "<port>", "protocol": "5"},
             "options": {}, "version": 2, "minor_version": 1, "title": "127.0.0.1"}
    return entry, [], {"do": "start"}, after, []


def scenario_actuators():
    """Single state and command topics, with and without feedback."""
    def call(entity, action, **data):
        return service(entity.split(".")[0], action, {"entity_id": entity, **data})

    latch = "homeassistant/lock/latch/config"
    shade = "homeassistant/cover/shade/config"
    desk = "homeassistant/fan/desk/config"
    lock = {"uniq_id": "latch", "name": "Latch", "cmd_t": "door/set",
            "stat_t": "door/state", "payload_open": "RELEASE", "qos": 1,
            "state_locked": "secure", "avty_t": "door/status",
            "cmd_tpl": "{{ value }}:{{ code }}", "code_format": "^[0-9]{4}$"}
    cover = {"uniq_id": "shade", "name": "Shade", "dev_cla": "blind",
             "cmd_t": "blind/set", "stat_t": "blind/state", "payload_open": "UP",
             "val_tpl": "{{ value_json.state }}", "retain": True}
    fan = {"uniq_id": "desk", "name": "Desk", "cmd_t": "desk/set",
           "stat_t": "desk/state", "state_value_template": "{{ value_json.power }}",
           "pl_on": "yes", "pl_off": "no", "cmd_tpl": "power={{ value }}"}
    after = [
        publish(latch, j(lock)),
        publish("door/status", "online"),
        publish("door/state", "secure"),
        call("lock.latch", "unlock", code="bad"),
        call("lock.latch", "unlock", code="1234"),
        *[publish("door/state", s) for s in (
            "UNLOCKING", "UNLOCKED", "OPENING", "OPEN", "LOCKING", "JAMMED", "bad", "None")],
        call("lock.latch", "open", code="1234"),
        publish(latch, j({"name": "Latch", "uniq_id": "latch", "cmd_t": "door/set",
                          "stat_t": "door/state", "qos": 1, "optimistic": True})),
        call("lock.latch", "open"),
        call("lock.latch", "lock"),
        call("lock.latch", "unlock"),
        publish(shade, j(cover)),
        publish("blind/state", j({"state": "closed"})),
        call("cover.shade", "toggle"),
        publish("blind/state", j({"state": "opening"})),
        call("cover.shade", "toggle"),
        *[publish("blind/state", j({"state": s})) for s in (
            "stopped", "closing", "stopped", "invalid", "None")],
        publish(shade, j(cover | {"payload_stop": None, "optimistic": True})),
        call("cover.shade", "stop_cover"),
        call("cover.shade", "open_cover"),
        call("cover.shade", "close_cover"),
        publish(desk, j(fan)),
        publish("desk/state", j({"power": "yes"})),
        call("fan.desk", "toggle"),
        *[publish("desk/state", j({"power": s})) for s in ("no", "unknown", "None")],
        publish(desk, j({"name": "Desk", "uniq_id": "desk", "cmd_t": "desk/set",
                         "stat_t": "desk/state", "optimistic": True})),
        call("fan.desk", "turn_on"),
        call("fan.desk", "turn_off"),
        publish("homeassistant/lock/gate/config", j({
            "name": "Gate", "uniq_id": "gate", "cmd_t": "gate/set", "payload_open": "GO"})),
        call("lock.gate", "open"),
        call("lock.gate", "lock"),
        publish("homeassistant/cover/view/config", j({"name": "View", "stat_t": "view/state"})),
        publish("view/state", "open"),
        publish("homeassistant/device/panel/config", j({
            "dev": {"ids": "test_panel", "name": "Panel"}, "o": {"name": "example"},
            "cmps": {"vent": {"p": "fan", "uniq_id": "vent", "name": "Vent",
                              "cmd_t": "vent/set"}}}), retain=True),
        call("fan.panel_vent", "toggle"),
        publish(latch, ""), publish(shade, ""), publish(desk, ""),
    ]
    entry = {"data": {"broker": "127.0.0.1", "port": "<port>", "protocol": "5"},
             "options": {}, "version": 2, "minor_version": 1, "title": "127.0.0.1"}
    return entry, [], {"do": "start"}, after, []


def scenario_controls():
    mode = "homeassistant/select/mode/config"
    level = "homeassistant/number/level/config"
    fan = {"uniq_id": "mode", "name": "Mode", "cmd_t": "fan/set",
           "stat_t": "fan/state", "options": ["quiet", "boost"], "qos": 1,
           "cmd_tpl": "mode={{ value }}", "val_tpl": "{{ value_json.mode }}"}
    power = {"uniq_id": "level", "name": "Level", "cmd_t": "level/set",
             "stat_t": "level/state", "min": "-5", "max": 10, "step": 0.5,
             "mode": "slider", "unit_of_meas": "%", "payload_reset": "reset",
             "cmd_tpl": "{{ value * 2 }}", "retain": True}
    speed = {"uniq_id": "speed", "name": "Speed", "cmd_t": "speed/set", "options": ["slow", "fast"]}
    target = {"uniq_id": "target", "name": "Target", "cmd_t": "target/set"}

    def set_value(name, value):
        return service("number", "set_value", {"entity_id": f"number.{name}", "value": value})

    after = [
        publish(mode, j(fan)),
        publish("fan/state", j({"mode": "quiet"})),
        service("select", "select_next", {"entity_id": "select.mode"}),
        publish("fan/state", j({"mode": "boost"})),
        publish("fan/state", j({"mode": "bad"})),
        publish("fan/state", j({"mode": "nOnE"})),
        publish(mode, j(fan | {"options": ["quiet", "turbo"]})),
        service("select", "select_last", {"entity_id": "select.mode"}),
        service("select", "select_option", {"entity_id": "select.mode", "option": "boost"}),
        publish(level, j(power)),
        publish("level/state", "4"),
        publish("level/state", "4.0"),
        set_value("level", 2.5),
        publish("level/state", "2.5"),
        publish("level/state", "2.50"),
        publish("level/state", "11"),
        publish("level/state", "oops"),
        publish("level/state", "-3"),
        publish("level/state", "reset"),
        set_value("level", -6),
        publish(level, j(power | {"max": 20, "optimistic": True})),
        set_value("level", 15),
        publish("homeassistant/select/speed/config", j(speed)),
        service("select", "select_previous", {"entity_id": "select.speed"}),
        publish("homeassistant/number/target/config", j(target)),
        set_value("target", 8),
        set_value("target", 8.5),
        publish("homeassistant/number/temp/config", j({
            "cmd_t": "temp/set", "dev_cla": "temperature", "unit_of_meas": "°F",
            "min": 32, "max": 100, "stat_t": "temp/state"})),
        publish("temp/state", "68"),
        publish("temp/state", "69.5"),
        set_value("temperature", 25),
        set_value("temperature", 37.8),
        publish("homeassistant/number/count/config", j({
            "name": "Count", "max": 1e20, "cmd_t": "count/set", "stat_t": "count/state"})),
        publish("count/state", "10000000000000000000"),
        set_value("count", 1e19),
        {"do": "wait", "seconds": 6},
        publish("level/state", "6"),
        publish("homeassistant/number/bad/config", j(target | {"min": 200})),
        publish("homeassistant/select/bad/config", j({"cmd_t": "bad/set"})),
        publish(mode, ""),
        publish(level, ""),
    ]
    restore = [
        {"state": RESTORE_PLATFORMS[i]["state"] | {
            "entity_id": entity, "state": state, "attributes": {"assumed_state": True}},
         "last_seen": RESTORE_PLATFORMS[i]["last_seen"], "extra_data": extra}
        for i, (entity, state, extra) in enumerate([
            ("select.speed", "fast", None),
            ("number.target", "3.5", {"native_min_value": 0.0, "native_max_value": 100.0,
                                      "native_step": 1.0, "native_unit_of_measurement": None,
                                      "native_value": 3.5}),
        ])
    ]
    entry = {"data": {"broker": "127.0.0.1", "port": "<port>", "protocol": "5"},
             "options": {}, "version": 2, "minor_version": 1, "title": "127.0.0.1"}
    return entry, [], {"do": "start"}, after, restore


def scenario_actions():
    button = "homeassistant/button/reset/config"
    scene = "homeassistant/scene/movie/config"
    reset = {"uniq_id": "reset", "name": "Reset", "dev_cla": "restart",
             "cmd_t": "panel/reset", "avty_t": "panel/status"}
    movie = {"uniq_id": "movie", "name": "Movie", "cmd_t": "panel/scene",
             "pl_on": "cinema", "qos": 1, "retain": True}
    press = service("button", "press", {"entity_id": "button.reset"})
    after = [
        publish(button, j(reset)),
        publish(scene, j(movie)),
        publish("panel/status", "online"),
        press,
        service("scene", "turn_on", {"entity_id": "scene.movie", "transition": 2}),
        publish("panel/status", "offline"),
        {"do": "wait", "seconds": 6},
        publish("panel/status", "online"),
        publish(button, j(reset | {"pl_prs": "reset", "cmd_tpl": "do:{{ value }}"})),
        press.copy(),
        publish(scene, ""),
        publish(scene, j(movie)),
        # The discovery schema allows a missing payload, activation needs it.
        publish(scene, j({"uniq_id": "movie", "name": "Movie", "cmd_t": "panel/scene"})),
        service("scene", "turn_on", {"entity_id": "scene.movie"}),
        publish("homeassistant/button/unnamed/config", j({
            "uniq_id": "unnamed", "dev_cla": "restart", "cmd_t": "panel/latin",
            "pl_prs": "café", "encoding": "latin-1"})),
        service("button", "press", {"entity_id": "button.restart"}),
        publish(scene, j(movie | {"encoding": "latin", "pl_on": "café"})),
        service("scene", "turn_on", {"entity_id": "scene.movie"}),
        publish(scene, j(movie | {"encoding": "iso8859.1", "pl_on": "café"})),
        service("scene", "turn_on", {"entity_id": "scene.movie"}),
        publish(scene, j(movie | {"encoding": "latéin", "pl_on": "café"})),
        service("scene", "turn_on", {"entity_id": "scene.movie"}),
        publish(scene, j(movie | {"encoding": "lat-in1", "pl_on": "café"})),
        service("scene", "turn_on", {"entity_id": "scene.movie"}),
        publish(button, j(reset | {"encoding": "", "cmd_tpl": "b'one'junk'"})),
        press.copy(),
        publish(button, j(reset | {"encoding": "", "cmd_tpl": "b'one" + chr(92) + chr(0) + "'"})),
        press.copy(),
        publish(button, j(reset | {"encoding": "", "cmd_tpl": "b'raw'"})),
        press.copy(),
        publish(scene, j(movie | {"encoding": ""})),
        service("scene", "turn_on", {"entity_id": "scene.movie"}),
    ]
    entry = {"data": {"broker": "127.0.0.1", "port": "<port>", "protocol": "5"},
             "options": {}, "version": 2, "minor_version": 1, "title": "127.0.0.1"}
    return entry, [], {"do": "start"}, after, None


def scenario_platforms():
    plug = f"{Z2M}/Kitchen plug"
    bulb = f"{Z2M}/Kitchen bulb"
    steps = [publish(t, j(c), retain=True) for t, c in DISCOVERY_PLATFORMS]
    steps += [
        publish(f"{Z2M}/bridge/state", j({"state": "online"}), retain=True),
        publish(f"{plug}/availability", j({"state": "online"}), retain=True),
        publish(f"{bulb}/availability", j({"state": "online"}), retain=True),
    ]
    switch, light = "switch.kitchen_plug", "light.kitchen_bulb"
    after = [
        publish(plug, j({"state": "ON", "power": 12.5, "linkquality": 102})),
        publish(bulb, j({"brightness": 254, "color": {"x": 0.4599, "y": 0.4106},
                         "color_mode": "color_temp", "color_temp": 370, "linkquality": 120,
                         "state": "ON"})),
        publish(bulb, j({"brightness": 127, "color": {"x": 0.1355, "y": 0.0399},
                         "color_mode": "xy", "color_temp": 370, "state": "ON"})),
        publish(bulb, j({"brightness": 127, "color": {"x": 0.1355, "y": 0.0399},
                         "color_mode": "xy", "state": "OFF"})),
        # A colour mode the light doesn't have, an incomplete colour, a
        # brightness that isn't a number, a zero brightness, an effect.
        publish(bulb, j({"state": "ON", "color_mode": "hs", "color": {"h": 10, "s": 20}})),
        publish(bulb, j({"state": "ON", "color_mode": "xy", "color": {"x": 0.2}})),
        publish(bulb, j({"state": "ON", "brightness": "bright"})),
        publish(bulb, j({"state": "ON", "brightness": 0, "effect": "breathe"})),
        publish(bulb, j({"state": "ON", "brightness": 200.4, "color_mode": "color_temp",
                         "color_temp": "250"})),
        # No `state`, and not JSON: the callback raises.
        publish(bulb, j({"brightness": 10})),
        publish(bulb, "not json"),
        publish(bulb, j({"state": None})),
        publish(bulb, j({"state": "ON", "brightness": 254, "color_mode": "color_temp",
                         "color_temp": 370})),
        service("switch", "turn_off", {"entity_id": switch}),
        service("switch", "turn_on", {"entity_id": switch}),
        publish(plug, j({"state": "OFF", "power": 0, "linkquality": 102})),
        service("switch", "toggle", {"entity_id": switch}),
        publish(plug, j({"state": "None"})),
        service("light", "turn_on", {"entity_id": light, "brightness": 128}),
        service("light", "turn_on", {"entity_id": light, "color_temp_kelvin": 2700}),
        service("light", "turn_on", {"entity_id": light, "xy_color": [0.4, 0.35],
                                     "transition": 2}),
        service("light", "turn_on", {"entity_id": light, "hs_color": [240, 100]}),
        service("light", "turn_on", {"entity_id": light, "rgb_color": [255, 0, 0],
                                     "brightness": 200}),
        service("light", "turn_on", {"entity_id": light, "effect": "breathe"}),
        service("light", "turn_on", {"entity_id": light, "flash": "long",
                                     "brightness_pct": 50}),
        service("light", "turn_off", {"entity_id": light, "transition": 1.5}),
        service("light", "turn_on", {"entity_id": light, "brightness_pct": 0}),
        service("light", "toggle", {"entity_id": light}),
        # The optimistic ones: the state follows the command.
        service("switch", "turn_off", {"entity_id": "switch.garden_pump"}),
        service("switch", "toggle", {"entity_id": "switch.garden_pump"}),
        service("light", "turn_on", {"entity_id": "light.desk_lamp", "brightness": 51,
                                     "color_temp_kelvin": 4000, "transition": 0.5}),
        service("light", "turn_off", {"entity_id": "light.desk_lamp"}),
        service("light", "turn_on", {"entity_id": "light.desk_lamp", "flash": "short"}),
        # An updated config: the colour mode starts again as unknown.
        publish(f"homeassistant/light/{BULB}/light/config", j(z2m_light("Bulb")),
                retain=True),
        # The plug goes away; then its switch is removed.
        publish(f"{plug}/availability", j({"state": "offline"}), retain=True),
        publish(f"homeassistant/switch/{PLUG}/switch/config", "", retain=True),
    ]
    entry = {"data": {"broker": "127.0.0.1", "port": "<port>", "protocol": "5"},
             "options": {}, "version": 2, "minor_version": 1, "title": "127.0.0.1"}
    return entry, steps, {"do": "start"}, after, RESTORE_PLATFORMS


# ---------------------------------------------------------------- Home Assistant


class Logs(logging.Handler):
    def __init__(self):
        super().__init__(logging.WARNING)
        self.lines = []

    def emit(self, record):
        if record.name.startswith("homeassistant.components.mqtt") or \
                record.name.startswith("homeassistant.components.sensor") or \
                record.name.startswith("homeassistant.components.light") or \
                record.name.startswith("homeassistant.components.switch") or \
                record.name.startswith("homeassistant.helpers.template"):
            message = record.getMessage()
            if isinstance(record.msg, str) and "when processing MQTT discovery message topic" in record.msg:
                # HA expands abbreviations in set order. Keep its diagnostic
                # and format the discovery dict with stable key order.
                error, topic, payload = record.args
                message = record.msg % (error, topic, dict(sorted(payload.items())))
            # MQTT appends Python tracebacks containing local paths for
            # callbacks that raise (e.g. a light reporting zero mireds).
            message = message.partition("\nTraceback (most recent call last):")[0]
            self.lines.append([record.levelname, record.name, message])

    def take(self):
        lines, self.lines = self.lines, []
        return lines


async def settle(hass):
    for _ in range(3):
        await hass.async_block_till_done()
        await asyncio.sleep(0.05)


async def boot(tmp):
    from homeassistant import bootstrap, core, loader
    from homeassistant.auth import auth_manager_from_config
    from homeassistant.config_entries import ConfigEntries
    from homeassistant.setup import async_setup_component

    (tmp / "configuration.yaml").write_text("")
    hass = core.HomeAssistant(str(tmp))
    hass.config.skip_pip = True
    await hass.config.async_load()
    loader.async_setup(hass)
    hass.config_entries = ConfigEntries(hass, {})
    await hass.config_entries.async_initialize()
    await bootstrap.async_load_base_functionality(hass)
    hass.auth = await auth_manager_from_config(hass, [{"type": "homeassistant"}], [])
    conf = {"http": {"server_port": free_port(), "server_host": "127.0.0.1"}}
    for domain in ("homeassistant", "http"):
        assert await async_setup_component(hass, domain, conf), domain
    return hass


def mqtt_states(hass, previous, timestamps):
    from homeassistant.helpers import entity_registry as er
    from homeassistant.helpers.json import json_dumps

    entities = er.async_get(hass)
    out = {}
    now = {}
    for s in hass.states.async_all():
        row = entities.async_get(s.entity_id)
        if s.domain not in ("sensor", "binary_sensor", "switch", "light", "button", "scene", "number", "select",
                            "lock", "cover", "fan", "event", "vacuum", "notify", "climate"):
            continue
        if row is not None and row.platform != "mqtt":
            continue
        value = json.loads(json_dumps({"state": s.state, "attributes": dict(s.attributes),
                                       "last_changed": s.last_changed.isoformat(),
                                       "last_updated": s.last_updated.isoformat()}))
        now[s.entity_id] = value
    for entity_id in sorted(set(now) | set(previous)):
        if entity_id not in now:
            out[entity_id] = None
        elif previous.get(entity_id) != now[entity_id]:
            old = previous.get(entity_id)
            value = {"state": now[entity_id]["state"],
                     "attributes": now[entity_id]["attributes"]}
            # Whether the write moved last_changed / last_updated.
            if old is not None:
                value["changed"] = old["last_changed"] != now[entity_id]["last_changed"]
                value["updated"] = old["last_updated"] != now[entity_id]["last_updated"]
            if entity_id.startswith(("button.", "scene.", "event.", "notify.")) and value["state"] not in (
                    "unknown", "unavailable"):
                from datetime import datetime
                assert datetime.fromisoformat(value["state"]).utcoffset().total_seconds() == 0
                if entity_id.startswith("event."):
                    assert datetime.fromisoformat(value["state"]).isoformat(timespec="milliseconds") == value["state"]
                value["state"] = timestamps.setdefault(value["state"], f"<utc-{len(timestamps)}>")
            out[entity_id] = value
    return out, now


def rows(hass, entry_id, port):
    from homeassistant.helpers import device_registry as dr
    from homeassistant.helpers import entity_registry as er

    devices = dr.async_get(hass)
    entities = er.async_get(hass)
    names = {}
    out_devices = []
    # Named in the order of their identifiers: HA makes them in the order
    # its tasks run.
    ours = sorted((d for d in devices.devices.values() if entry_id in d.config_entries),
                  key=lambda d: sorted(list(i) for i in d.identifiers))
    for d in ours:
        names[d.id] = f"<device {len(names) + 1}>"
    for d in ours:
        out_devices.append({
            "id": names[d.id],
            "identifiers": sorted(list(i) for i in d.identifiers),
            "connections": sorted(list(c) for c in d.connections),
            "manufacturer": d.manufacturer, "model": d.model, "model_id": d.model_id,
            "name": d.name, "name_by_user": d.name_by_user, "sw_version": d.sw_version,
            "hw_version": d.hw_version, "serial_number": d.serial_number,
            "configuration_url": d.configuration_url,
            "via_device_id": names.get(d.via_device_id, d.via_device_id),
            "entry_type": d.entry_type, "area_id": d.area_id,
            "primary_config_entry": "<entry>" if d.primary_config_entry == entry_id else
            d.primary_config_entry,
        })
    out_entities = []
    for e in entities.entities.values():
        if e.platform != "mqtt":
            continue
        out_entities.append({
            "entity_id": e.entity_id, "unique_id": e.unique_id, "platform": e.platform,
            "config_entry_id": "<entry>" if e.config_entry_id == entry_id else
            e.config_entry_id,
            "device_id": names.get(e.device_id, e.device_id),
            "disabled_by": e.disabled_by, "hidden_by": e.hidden_by,
            "entity_category": e.entity_category, "has_entity_name": e.has_entity_name,
            "original_name": e.original_name, "original_device_class": e.original_device_class,
            "original_icon": e.original_icon, "object_id_base": e.object_id_base,
            "suggested_object_id": e.suggested_object_id,
            "capabilities": e.capabilities, "supported_features": e.supported_features,
            "unit_of_measurement": e.unit_of_measurement, "options": dict(e.options),
            "translation_key": e.translation_key,
        })
    out_entities.sort(key=lambda e: e["entity_id"])
    return {"devices": out_devices, "entities": out_entities,
            "deleted_entities": sorted(
                [d.domain, d.platform, d.unique_id] for d in entities.deleted_entities.values()
                if d.platform == "mqtt")}


def clean_packets(sent, port, entry):
    out = []
    for conn, at, p in sent:
        if p["type"] == "CONNECT" and "client_id" not in entry["data"]:
            assert len(p["client_id"]) == 22, p
            p["client_id"] = "<random>"
        # The plain topics of one SUBSCRIBE are in the order HA's tasks
        # subscribed them, which changes from run to run: sorted.
        if p["type"] == "SUBSCRIBE" and not any("+" in t or "#" in t for t, _ in p["topics"]):
            p["topics"].sort()
        if p["type"] == "UNSUBSCRIBE":
            p["topics"].sort()
        out.append({"conn": conn, "at": at, "packet": p})
    return out


def steady(record):
    """What the broker sent HA, and HA's log lines, in an order of their own:
    HA's comes from its tasks and from Python's set order (a message's
    subscriptions), which change from run to run."""
    record["received"].sort(key=lambda r: json.dumps(r, sort_keys=True))
    record["log"].sort()
    return record


async def run(name, make):
    from homeassistant.config_entries import ConfigEntry

    entry_in, before, start, after, restore = make()
    broker = Broker(v5=name != "v311")
    await broker.run()
    logs = Logs()
    logging.getLogger().addHandler(logs)
    logging.getLogger().setLevel(logging.INFO)
    tmp = pathlib.Path(tempfile.mkdtemp())
    press_context = None
    service_contexts = {}
    timestamps = {}
    out_steps = []
    try:
        # Retained messages the broker has before Home Assistant connects.
        for step in before:
            broker.route(step["topic"], step["payload"].encode(), step["qos"], step["retain"])
        if restore is not None:
            (tmp / ".storage").mkdir()
            (tmp / ".storage" / "core.restore_state").write_text(json.dumps(
                {"version": 1, "minor_version": 1, "key": "core.restore_state",
                 "data": restore}))
        hass = await boot(tmp)
        data = {k: (broker.port if v == "<port>" else v) for k, v in entry_in["data"].items()}
        entry = ConfigEntry(data=data, discovery_keys=MappingProxyType({}), domain="mqtt",
                            minor_version=entry_in["minor_version"],
                            options=entry_in["options"], source="user",
                            subentries_data=None, title=entry_in["title"],
                            unique_id=None, version=entry_in["version"])
        await hass.config_entries.async_add(entry)
        await settle(hass)
        states = {}
        changed, states = mqtt_states(hass, states, timestamps)
        out_steps.append(steady({"do": "setup", "received": broker.received(),
                                 "sent": clean_packets(broker.take(), broker.port, entry_in),
                                 "states": changed, "log": logs.take(),
                                 "entry_state": entry.state.value}))
        await hass.async_start()
        # The birth message waits for start, then for discovery to be
        # quiet for 5 s.
        await asyncio.sleep(7)
        await settle(hass)
        changed, states = mqtt_states(hass, states, timestamps)
        out_steps.append(steady({"do": "start", "waited": 7, "received": broker.received(),
                                 "sent": clean_packets(broker.take(), broker.port, entry_in),
                                 "states": changed, "log": logs.take()}))
        for step in after:
            record = dict(step)
            if step["do"] == "publish":
                payload = step["payload"].encode()
                broker.route(step["topic"], payload, step["qos"], step["retain"])
                await asyncio.sleep(0.3)
            elif step["do"] == "units":
                await hass.config.async_update(unit_system=step["system"])
            elif step["do"] == "wait":
                await asyncio.sleep(step["seconds"])
            elif step["do"] == "drop":
                broker.drop()
                await asyncio.sleep(0.3)
            elif step["do"] == "service":
                from homeassistant.core import Context
                context = Context()
                if name in ("controls", "actuators", "cover_position", "fan_controls"):
                    service_contexts[step["data"]["entity_id"]] = context.id
                try:
                    await hass.services.async_call(step.get("domain", "mqtt"),
                                                   step["service"], step["data"], blocking=True,
                                                   context=context)
                    record["result"] = "ok"
                except Exception as err:  # noqa: BLE001
                    record["result"] = {"error": type(err).__name__, "message": str(err)}
                await asyncio.sleep(0.3)
            await settle(hass)
            changed, states = mqtt_states(hass, states, timestamps)
            if name in ("controls", "actuators", "cover_position", "fan_controls"):
                from homeassistant.helpers.restore_state import async_get
                for entity_id, state in changed.items():
                    if state and entity_id in service_contexts:
                        record["service_context"] = (
                            hass.states.get(entity_id).context.id == service_contexts[entity_id])
                    if state and entity_id.startswith("number."):
                        entity = async_get(hass).entities[entity_id]
                        record["extra"] = entity.extra_restore_state_data.as_dict()
            if name == "recovery":
                from homeassistant.helpers.restore_state import async_get
                for entity_id in changed:
                    if entity_id in ("sensor.meter", "sensor.stamp"):
                        entity = async_get(hass).entities[entity_id]
                        record.setdefault("native", {})[entity_id] = entity.extra_restore_state_data.as_dict()
            if name == "events":
                from homeassistant.helpers.restore_state import async_get
                for entity_id, state in changed.items():
                    if state:
                        entity = async_get(hass).entities[entity_id]
                        record["extra"] = entity.extra_restore_state_data.as_dict()
                        record["unrecorded"] = sorted(entity._entity_component_unrecorded_attributes)
            if name == "actions" and "button.reset" in changed:
                context = hass.states.get("button.reset").context.id
                if step["do"] == "service":
                    press_context = context
                elif press_context is not None:
                    record["same_press_context"] = context == press_context
            record |= {"received": broker.received(),
                       "sent": clean_packets(broker.take(), broker.port, entry_in),
                       "states": changed, "log": logs.take()}
            out_steps.append(steady(record))
        stored = hass.config_entries.async_get_entry(entry.entry_id)
        stored_entry = {"data": {k: ("<port>" if k == "port" else v)
                                 for k, v in stored.data.items()},
                        "options": dict(stored.options), "version": stored.version,
                        "minor_version": stored.minor_version}
        registry = rows(hass, entry.entry_id, broker.port)
        await hass.async_stop(force=True)
        await broker.close()
    finally:
        logging.getLogger().removeHandler(logs)
        shutil.rmtree(tmp, ignore_errors=True)
    for step in out_steps:
        if name in ("climate", "events", "devices", "recovery", "basic_lights", "template_lights", "actuators", "cover_position", "fan_controls"):
            # Packet order matters here, host-dependent elapsed time doesn't.
            for packet in step.get("sent", []):
                del packet["at"]
        for line in step.get("log", []):
            line[2] = line[2].replace(str(broker.port), "<port>")
    extra = {} if restore is None else {"restore_state": restore}
    return {"entry": entry_in, "retained_before": before, **extra, "steps": out_steps,
            "stored_entry": stored_entry, **registry}


# ---------------------------------------------------------------- tables


def tables():
    from encodings.aliases import aliases
    from homeassistant.components.binary_sensor import BinarySensorDeviceClass
    from homeassistant.components.mqtt import abbreviations, const
    from homeassistant.components.sensor import SensorDeviceClass
    import homeassistant.components.button as button
    import homeassistant.components.event as event
    import homeassistant.components.number as number
    import homeassistant.components.binary_sensor as bs
    import homeassistant.components.sensor as se

    def strings(module):
        path = pathlib.Path(module.__file__).parent / "translations" / "en.json"
        return json.loads(path.read_text())["entity_component"]

    def table(name, pairs, doc):
        lines = [f"/// {doc}", f"pub const {name}: &[(&str, &str)] = &["]
        lines += [f"    ({json.dumps(k, ensure_ascii=False)}, {json.dumps(v, ensure_ascii=False)}),"
                  for k, v in pairs]
        return lines + ["];", ""]

    def names(module, classes):
        found = strings(module)
        return [(c.value, found[c.value]["name"]) for c in classes
                if c.value in found and "name" in found[c.value]]

    out = ["//! Generated by `scripts/vectors/mqtt.py` from Home Assistant 2026.6.1:",
           "//! `components/mqtt/abbreviations.py` and `const.py`, and the English names",
           "//! of the `sensor`, `number`, `event`, `button` and `binary_sensor` device classes. Don't edit by hand.",
           ""]
    out += table("ABBREVIATIONS", sorted(abbreviations.ABBREVIATIONS.items()),
                 "`ABBREVIATIONS`, sorted by abbreviation.")
    out += table("DEVICE_ABBREVIATIONS", sorted(abbreviations.DEVICE_ABBREVIATIONS.items()),
                 "`DEVICE_ABBREVIATIONS`, sorted by abbreviation.")
    out += table("ORIGIN_ABBREVIATIONS", sorted(abbreviations.ORIGIN_ABBREVIATIONS.items()),
                 "`ORIGIN_ABBREVIATIONS`, sorted by abbreviation.")
    out += ["/// `SUPPORTED_COMPONENTS`, in its order (the discovery subscriptions'",
            "/// order).", "pub const SUPPORTED_COMPONENTS: &[&str] = &["]
    out += [f"    {json.dumps(c)}," for c in const.SUPPORTED_COMPONENTS]
    out += ["];", ""]
    out += table("SENSOR_NAMES", sorted(names(se, SensorDeviceClass)),
                 "A `sensor` device class and its English name, sorted by class.")
    codecs = ("ascii", "latin_1", "utf_8")
    out += table("COMMAND_CODECS", sorted([(k, v) for k, v in aliases.items() if v in codecs]
                                           + [(v, v) for v in codecs]),
                 "Python aliases for the supported command encodings, sorted by alias.")
    out += table("NUMBER_NAMES", sorted(names(number, number.NumberDeviceClass)),
                 "A `number` device class and its English name, sorted by class.")
    out += ["/// `NumberDeviceClass` values, sorted.", "pub const NUMBER_CLASSES: &[&str] = &["]
    out += [f"    {json.dumps(c.value)}," for c in sorted(number.NumberDeviceClass)]
    out += ["];", ""]
    out += table("EVENT_NAMES", sorted(names(event, event.EventDeviceClass)),
                 "An `event` device class and its English name, sorted by class.")
    out += table("BUTTON_NAMES", sorted(names(button, button.ButtonDeviceClass)),
                 "A `button` device class and its English name, sorted by class.")
    out += table("BINARY_SENSOR_NAMES", sorted(names(bs, BinarySensorDeviceClass)),
                 "A `binary_sensor` device class and its English name, sorted by class.")
    out += ["/// `SensorDeviceClass`'s values, sorted.", "pub const SENSOR_CLASSES: &[&str] = &["]
    out += [f"    {json.dumps(c.value)}," for c in sorted(SensorDeviceClass, key=lambda c: c.value)]
    out += ["];", "", "/// `BinarySensorDeviceClass`'s values, sorted.",
            "pub const BINARY_SENSOR_CLASSES: &[&str] = &["]
    out += [f"    {json.dumps(c.value)}," for c in
            sorted(BinarySensorDeviceClass, key=lambda c: c.value)]
    out += ["];", "", "/// `SensorStateClass`'s values, sorted.",
            "pub const STATE_CLASSES: &[&str] = &["]
    out += [f"    {json.dumps(c.value)}," for c in
            sorted(se.SensorStateClass, key=lambda c: c.value)]
    out += ["];", "", "/// `DEVICE_CLASS_UNITS`: a class and the units it allows (`\"\"` for",
            "/// none), sorted.", "pub const DEVICE_CLASS_UNITS: &[(&str, &[&str])] = &["]
    for dc, units in sorted(se.DEVICE_CLASS_UNITS.items(), key=lambda kv: kv[0].value):
        listed = sorted("" if u is None else str(u) for u in units)
        inner = ", ".join(json.dumps(u, ensure_ascii=False) for u in listed)
        out.append(f"    ({json.dumps(dc.value)}, &[{inner}]),")
    out += ["];", "", "/// `STATE_CLASS_UNITS`, as [`DEVICE_CLASS_UNITS`].",
            "pub const STATE_CLASS_UNITS: &[(&str, &[&str])] = &["]
    for sc, units in sorted(se.STATE_CLASS_UNITS.items(), key=lambda kv: kv[0].value):
        listed = sorted("" if u is None else str(u) for u in units)
        inner = ", ".join(json.dumps(u, ensure_ascii=False) for u in listed)
        out.append(f"    ({json.dumps(sc.value)}, &[{inner}]),")
    out += ["];", ""]
    out += table("AMBIGUOUS_UNITS", sorted((k, str(v)) for k, v in se.AMBIGUOUS_UNITS.items()),
                 "`AMBIGUOUS_UNITS`: a unit and the one it is written as, sorted.")
    # `_get_adjusted_display_precision` with no suggested precision: the
    # precision HA works out for a device class and unit.
    from homeassistant.components.sensor import _calculate_precision_from_ratio
    from homeassistant.components.sensor.const import (DEFAULT_PRECISION_LIMIT,
                                                       UNIT_CONVERTERS, UNITS_PRECISION)

    rows = []
    for dc, (base_unit, base) in UNITS_PRECISION.items():
        converter = UNIT_CONVERTERS.get(dc)
        units = sorted(str(u) for u in (converter.VALID_UNITS if converter else ()) if u)
        for unit in sorted(set(units) | {str(base_unit)}):
            precision = (base if str(base_unit) == unit else
                         _calculate_precision_from_ratio(dc, base_unit, unit, base))
            if precision is None:
                continue
            rows.append((dc.value, unit, min(precision, base + DEFAULT_PRECISION_LIMIT)))
    out += ["/// `_get_adjusted_display_precision` with no suggested precision and no",
            "/// unit conversion: a device class, a unit and the precision, sorted.",
            "pub const UNIT_PRECISION: &[(&str, &str, u8)] = &["]
    out += [f"    ({json.dumps(dc)}, {json.dumps(u, ensure_ascii=False)}, {p}),"
            for dc, u, p in sorted(rows)]
    out += ["];", ""]
    out += ["/// `NON_NUMERIC_DEVICE_CLASSES`, sorted.",
            "pub const NON_NUMERIC_SENSOR_CLASSES: &[&str] = &["]
    out += [f"    {json.dumps(c.value)}," for c in
            sorted(se.NON_NUMERIC_DEVICE_CLASSES, key=lambda c: c.value)]
    out += ["];", ""]
    TABLES.write_text("\n".join(out))
    # As `cargo fmt` leaves it (the toolchain's rustfmt, from
    # `rust-toolchain.toml`).
    subprocess.run(["rustfmt", "--edition", "2024", str(TABLES)], check=True, cwd=ROOT)


async def transport_vectors():
    """Capture the first byte on the wire before a broker sends any reply."""
    from homeassistant.components.mqtt.client import MqttClientSetup

    async def capture(config):
        first = asyncio.get_running_loop().create_future()

        async def accept(reader, writer):
            first.set_result((await reader.readexactly(1))[0])
            writer.close()

        def connect(port):
            # HA writes an uploaded CA to a temp file before setup.
            settings = config.copy()
            if settings.get("certificate") == "<test CA>":
                settings["certificate"] = str(ROOT / "crates/ha-http/src/testdata/cert.pem")
            setup = MqttClientSetup(settings)
            setup.setup()
            try:
                setup.client.connect("127.0.0.1", port)
                setup.client.loop_write()
            except OSError:
                # The peer closes after the first byte of the ClientHello.
                pass
            finally:
                setup.client.disconnect()

        async with await asyncio.start_server(accept, "127.0.0.1", 0) as server:
            await asyncio.to_thread(connect, server.sockets[0].getsockname()[1])
            return await asyncio.wait_for(first, 5)

    from homeassistant.components.mqtt.config_flow import FlowHandler, async_get_broker_settings
    from homeassistant.core import HomeAssistant

    flow = FlowHandler()
    flow.hass = HomeAssistant(tempfile.gettempdir())
    rows = []
    for mode in ("off", "auto"):
        form = {"broker": "broker.example", "port": 1883, "set_ca_cert": mode}
        data = {}
        if not await async_get_broker_settings(flow, {}, None, form, data, {}):
            raise RuntimeError("broker settings rejected")
        rows.append({"form": form, "data": data, "first_byte": await capture(data)})

    cases = [
        {"protocol": "3.1.1", "certificate": "auto", "tls_insecure": False},
        {"protocol": "5", "certificate": "<test CA>"},
    ]
    return rows + [{"data": data, "first_byte": await capture(data)} for data in cases]


async def main():
    check_versions()
    OUT.mkdir(parents=True, exist_ok=True)
    only = sys.argv[1:]
    if not only or "transport" in only:
        # Isolate HA's lookup of uploaded certificate files in the temp dir.
        with tempfile.TemporaryDirectory() as folder:
            previous = tempfile.tempdir
            try:
                tempfile.tempdir = folder
                write("transport.json", await transport_vectors())
            finally:
                tempfile.tempdir = previous
    if only == ["transport"]:
        return
    tables()
    if only == ["tables"]:
        return
    for name, make in (("v5", scenario_v5), ("v311", scenario_v311),
                       ("platforms", scenario_platforms), ("actions", scenario_actions),
                       ("controls", scenario_controls), ("actuators", scenario_actuators),
                       ("cover_position", scenario_cover_position),
                       ("fan_controls", scenario_fan_controls), ("events", scenario_events),
                       ("basic_lights", scenario_basic_lights),
                       ("climate", scenario_climate), ("template_lights", scenario_template_lights),
                       ("devices", scenario_devices), ("recovery", scenario_recovery)):
        if only and name not in only:
            continue
        print(f"scenario {name}", flush=True)
        if name == "recovery":
            # Only the two restore callbacks need a fixed wall clock. Leave
            # HA's actual call_later timers and state timestamps running.
            from datetime import datetime
            from unittest.mock import patch
            from homeassistant.components.mqtt import binary_sensor, sensor
            with (patch.object(sensor, "dt_util", wraps=sensor.dt_util) as a,
                  patch.object(binary_sensor, "dt_util", wraps=binary_sensor.dt_util) as b):
                a.utcnow.return_value = b.utcnow.return_value = datetime.fromisoformat(
                    "2026-06-01T12:00:08+00:00")
                write(f"{name}.json", await run(name, make))
        else:
            write(f"{name}.json", await run(name, make))


if __name__ == "__main__":
    asyncio.run(main())
    # paho's and HA's threads can crash the interpreter's shutdown once
    # everything is written: leave at once.
    sys.stdout.flush()
    os._exit(0)
