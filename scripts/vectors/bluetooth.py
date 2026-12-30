#!/usr/bin/env python3
"""What Home Assistant 2026.6.1 makes of Bluetooth advertisements.

    python -I scripts/vectors/bluetooth.py
    cargo test -p ha-integrations bluetooth bthome

Needs Home Assistant 2026.6.1 with the packages its `bluetooth` and `bthome`
components ask for (habluetooth 6.8.1, bluetooth-data-tools 1.29.18,
bthome-ble 3.23.2). The computer's own Bluetooth is never used: the list of
adapters is patched to be empty, and every advertisement is made up here and
given to a stand-in for a remote scanner. Nothing reaches the network.

It writes, to crates/ha-integrations/src/:

- bluetooth/vectors.json: raw advertisements and what they parse to; and
  advertisements from three scanners, with what a callback then gets.
- bthome/objects.txt and bthome/descriptions.txt, which hars reads: BTHome's
  object ids, and the entity each kind of measurement makes. Their columns
  are at `objects` and `descriptions` below.
- bthome/vectors.json: advertisements (every object id, BTHome 1 and 2,
  encrypted, damaged, repeated) with what bthome-ble reads in them; whole
  entries in Home Assistant with the rows, states, events, entry data and
  restore store they give; and the config flow.

Run it twice: the output must not change.
"""

import asyncio
import importlib
import importlib.metadata
import json
import pathlib
import random
import struct
import sys
import tempfile

import bluetooth_data_tools

ROOT = pathlib.Path(__file__).resolve().parents[2]
OUT = ROOT / "crates/ha-integrations/src"
T0 = 10000.0

# The clock habluetooth reads: its modules take the function when they are
# imported.
CLOCK = [T0]
bluetooth_data_tools.monotonic_time_coarse = lambda: CLOCK[0]
KEY = "231d39c1d7cc1ab1aee224cd096db932"


def ad(kind, data):
    return bytes([len(data) + 1, kind]) + data


def v2(payload, info=0x40):
    return ad(0x16, b"\xd2\xfc" + bytes([info]) + payload)


def name(text):
    return ad(0x09, text.encode())


def encrypted(payload, counter, mac, key=KEY, info=0x41):
    """BTHome 2's encryption."""
    from cryptography.hazmat.primitives.ciphers.aead import AESCCM

    count = counter.to_bytes(4, "little")
    nonce = bytes.fromhex(mac.replace(":", "")) + b"\xd2\xfc" + bytes([info]) + count
    sealed = AESCCM(bytes.fromhex(key), tag_length=4).encrypt(nonce, payload, None)
    return ad(0x16, b"\xd2\xfc" + bytes([info]) + sealed[:-4] + count + sealed[-4:])


def encrypted_v1(payload, counter, mac, key=KEY):
    from cryptography.hazmat.primitives.ciphers.aead import AESCCM

    count = counter.to_bytes(4, "little")
    nonce = bytes.fromhex(mac.replace(":", "")) + b"\x1e\x18" + count
    sealed = AESCCM(bytes.fromhex(key), tag_length=4).encrypt(nonce, payload, b"\x11")
    return ad(0x16, b"\x1e\x18" + sealed[:-4] + count + sealed[-4:])


# --------------------------------------------------------------- the tables


def objects():
    """By object id: `class|unit|kind|bytes|factor`, where the kind is `u`,
    `i`, `t`ime, `s`tring, `r`aw or `c`ommand; a binary sensor's class is
    preceded by `?` and an event's by `!`. Ids nobody uses are empty."""
    from bthome_ble.const import MEAS_TYPES
    from bthome_ble.event import EventDeviceKeys
    from sensor_state_data.description import BaseBinarySensorDescription

    kinds = {"unsigned_integer": "u", "signed_integer": "i", "timestamp": "t",
             "string": "s", "raw": "r", "command": "c"}
    lines = []
    for i in range(max(MEAS_TYPES) + 1):
        if not (m := MEAS_TYPES.get(i)):
            lines.append("")
            continue
        f = m.meas_format
        if isinstance(f, EventDeviceKeys):
            cls, unit = "!" + str(f), None
        elif isinstance(f, BaseBinarySensorDescription):
            cls, unit = "?" + str(f.device_class), None
        else:
            cls, unit = str(f.device_class), f.native_unit_of_measurement
        lines.append("|".join([cls, str(unit or ""), kinds[m.data_format],
                               str(m.data_length), repr(m.factor)]))
    return lines


def descriptions(domain, sensors, binaries):
    """`platform|class|unit|key|device class|unit|state class|category|
    disabled|translation key|name`: the parser's class and unit, then the
    entity description with its English name."""
    src = pathlib.Path(importlib.import_module(f"homeassistant.components.{domain}").__file__)
    strings = json.loads((src.parent / "translations/en.json").read_text())["entity"]
    out = []
    parts = src.parents[1]
    for platform, table in (("sensor", sensors), ("binary_sensor", binaries)):
        classes = json.loads((parts / platform / "translations/en.json").read_text())["entity_component"]
        for given, d in table.items():
            cls, unit = given if isinstance(given, tuple) else (given, None)
            own = strings.get(platform, {}).get(d.translation_key or "", {}).get("name")
            own = own or classes[d.device_class]["name"]
            row = [platform, cls, unit, d.key, d.device_class,
                   getattr(d, "native_unit_of_measurement", None),
                   getattr(d, "state_class", None), d.entity_category,
                   "" if d.entity_registry_enabled_default else "x",
                   d.translation_key, own]
            out.append("|".join(str(x or "") for x in row).rstrip("|"))
            extra = [f for f in ("suggested_display_precision", "suggested_unit_of_measurement",
                                 "icon", "last_reset", "options") if getattr(d, f, None)]
            assert not extra, (given, extra)
    return out


# ------------------------------------------------------------------- parsing


def gap():
    from bluetooth_data_tools import parse_advertisement_data_bytes

    raws = [
        b"", b"\x00\x00", b"\x02", b"\x02\x01\x06",
        ad(8, b"Shor") + ad(9, b"Longer name"), ad(9, b"Longer") + ad(8, b"Shor"),
        ad(8, b"A") + ad(8, b"B"), ad(9, b"A") + ad(9, b"B"), ad(9, b"bad \xff\xc3( utf"),
        ad(9, b""), b"\x01\x09" + ad(9, b"after"), b"\x05\x00abcd" + ad(9, b"after"),
        b"\x00\x00" + ad(9, b"padded"), ad(9, b"cut")[:-1], b"\x1f\x09abc",
        ad(2, b"\x0a\x18\x0f\x18") + ad(3, b"\xd2\xfc"), ad(3, b"\xd2\xfc\x01"),
        ad(4, bytes(range(1, 9))) + ad(5, b"\xff\xff\xff\xff\x01"),
        ad(6, bytes(range(16))) + ad(7, bytes(range(16, 32)) + b"\x01"),
        ad(0x16, b"\xd2\xfc\x40\x01\x64"), ad(0x16, b"\xd2\xfc"), ad(0x16, b"\xd2"),
        ad(0x16, b"\xd2\xfc\x01") + ad(0x16, b"\xd2\xfc\x02"),
        ad(0x20, b"\xd2\xfc\x00\x00\x07"), ad(0x20, b"\xd2\xfc\x01"), ad(0x20, b"\xd2\xfc\x01\x80"),
        ad(0x21, bytes(range(16)) + b"\x09"), ad(0x21, bytes(range(16))), ad(0x21, bytes(15)),
        ad(0xFF, b"\x4c\x00\x02\x15"), ad(0xFF, b"\x4c\x00"), ad(0xFF, b"\x4c"),
        ad(0xFF, b"\x01\x00a") + ad(0xFF, b"\x02\x00b") + ad(0xFF, b"\x01\x00c"),
        ad(0x0A, b"\x04") + ad(0x0A, b"\xfc"), ad(0x0A, b"\x04\x00"), ad(0x19, b"\x00\x00"),
    ]
    rnd = random.Random(1)
    kinds = [2, 3, 4, 5, 6, 7, 8, 9, 0x16, 0x20, 0x21, 0xFF, 1, 0x0A]
    for _ in range(60):
        raw = b"".join(ad(rnd.choice(kinds), rnd.randbytes(rnd.randrange(0, 20)))
                       for _ in range(rnd.randrange(1, 4)))
        raws.append(raw[: rnd.randrange(len(raw) - 3, len(raw) + 1)] if rnd.random() < 0.3 else raw)
    out = []
    for raw in raws:
        n, uuids, service, made_by, _tx = parse_advertisement_data_bytes(raw)
        out.append([raw.hex(), n, uuids, {k: v.hex() for k, v in service.items()},
                    {str(k): v.hex() for k, v in made_by.items()}])
    return out


async def boot(tmpdir):
    from homeassistant import bootstrap, core, loader
    from homeassistant.config_entries import ConfigEntries
    from homeassistant.setup import async_setup_component

    hass = core.HomeAssistant(tmpdir)
    hass.config.skip_pip = True
    await hass.config.async_load()
    loader.async_setup(hass)
    hass.config_entries = ConfigEntries(hass, {})
    await hass.config_entries.async_initialize()
    await bootstrap.async_load_base_functionality(hass)
    # `usb` would list the computer's ports.
    hass.config.components.add("usb")

    from homeassistant.components import bluetooth

    class NoAdapters:
        default_adapter = "hci0"
        adapters = {}
        history = {}

        async def refresh(self):
            pass

    async def nothing(*_a):
        pass

    bluetooth.get_adapters = NoAdapters
    bluetooth._async_start_adapter_discovery = nothing

    class Slots:
        async def async_setup(self):
            pass

        def register_allocation_callback(self, *_a):
            return lambda: None

        def __getattr__(self, _name):
            return lambda *_a, **_k: None

    bluetooth.BleakSlotManager = Slots
    assert await async_setup_component(hass, "bluetooth", {})
    return hass


def scanner(hass, source, connectable, title="Proxy"):
    from habluetooth import BaseHaRemoteScanner, HaBluetoothConnector
    from homeassistant.components import bluetooth

    connector = HaBluetoothConnector(object, source, lambda: False) if connectable else None
    s = BaseHaRemoteScanner(source, title, connector, connectable)
    s.async_setup()
    return s, bluetooth.async_register_scanner(hass, s)


def read(info):
    return {"name": info.name, "source": info.source, "rssi": info.rssi,
            "uuids": sorted(info.service_uuids),
            "service_data": {k: v.hex() for k, v in info.service_data.items()},
            "manufacturer_data": {str(k): v.hex() for k, v in info.manufacturer_data.items()}}


async def manager():
    """Rounds of `[seconds, scanner, address, rssi, raw]`, or `[seconds,
    scanner, null]` when a scanner goes away and `[seconds, scanner]` when it
    comes back; with what the callback of each address gets."""
    from homeassistant.components import bluetooth

    A, B = "A4:C1:38:00:00:01", "A4:C1:38:00:00:02"
    uuid = ad(3, b"\xd2\xfc")
    rounds = {"names": [
        [0, 0, A, -60, v2(b"\x01\x10")],
        [1, 0, A, -60, name("Kit") + v2(b"\x01\x10")],
        [2, 0, A, -60, name("Kitchen") + v2(b"\x01\x10")],
        [3, 0, A, -60, name("Kit") + v2(b"\x01\x10")],
        [4, 0, A, -60, name("Kit") + v2(b"\x01\x11")],
        [5, 0, A, -60, name("Bathroom") + v2(b"\x01\x11")],
        [6, 0, A, -60, name("KITCHEN9") + v2(b"\x01\x11")],
        [7, 1, A, -20, v2(b"\x01\x12")],
        [8, 1, A, -20, name("kitch") + v2(b"\x01\x13")],
        [9, 1, A, -20, name("Attic") + v2(b"\x01\x14")],
        [10, 1, B, -20, name(B) + v2(b"\x01\x14")],
        [11, 0, B, -20, name("Bee") + v2(b"\x01\x15")],
        [12, 1, B, -20, name(B) + v2(b"\x01\x16")],
    ], "same data": [
        [0, 0, A, -60, v2(b"\x01\x10")],
        [1, 0, A, -50, v2(b"\x01\x10")],
        [2, 0, A, -50, v2(b"\x01\x10") + uuid],
        [3, 0, A, -50, v2(b"\x01\x10")],
        [4, 0, A, -50, ad(0xFF, b"\x01\x00a") + v2(b"\x01\x10")],
        [5, 0, A, -50, ad(0xFF, b"\x02\x00b")],
        [6, 0, A, -50, ad(0xFF, b"\x01\x00a")],
        [7, 0, A, -50, ad(0x16, b"\x1c\x18\x02\x01\x05")],
        [8, 0, A, -50, ad(0xFF, b"\x4c\x00\x10aaa")],
        [9, 0, B, -50, ad(0xFF, b"\x4c\x00\x10aaa")],
        [10, 0, B, -50, ad(0xFF, b"\x4c\x00\x02aaa")],
        [11, 0, B, -50, ad(0xFF, b"\x4c\x00\x10aab")],
    ], "nearest": [
        [0, 0, A, -80, v2(b"\x01\x10")],
        [1, 1, A, -70, v2(b"\x01\x11")],
        [2, 1, A, -64, v2(b"\x01\x12")],
        [3, 1, A, -63, v2(b"\x01\x13")],
        [4, 0, A, -80, v2(b"\x01\x14")],
        [900, 0, A, -80, v2(b"\x01\x15")],
        [903, 0, A, -80, v2(b"\x01\x16")],
        [904, 1, A, -80, v2(b"\x01\x17")],
        [905, 0, None],
        [906, 1, A, -80, v2(b"\x01\x18")],
        [907, 0], [908, 0, A, -80, v2(b"\x01\x19")], [909, 0, A, 0, v2(b"\x01\x1a")],
        [910, 2, A, -30, v2(b"\x01\x1b")], [911, 0, A, -40, v2(b"\x01\x1c")],
    ], "learned interval": [
        *[[i * 10, 0, A, -60, v2(bytes([1, i]))] for i in range(16)],
        [160, 1, A, -65, v2(b"\x01\x20")], [165, 1, A, -65, v2(b"\x01\x21")],
        [165.5, 1, A, -65, v2(b"\x01\x22")], [170, 0, A, -60, v2(b"\x01\x23")],
        [1065, 0, A, -60, v2(b"\x01\x24")], [1066, 0, A, -60, v2(b"\x01\x25")],
    ]}
    rnd = random.Random(7)
    pool = [v2(b"\x01\x10"), v2(b"\x01\x11"), name("Kitchen"), name("Kit"), uuid, name("Hall"),
            ad(0xFF, b"\x01\x00a"), ad(0xFF, b"\x02\x00b"), ad(8, b"Ki"), ad(0x16, b"\x0f\x18d"),
            ad(0xFF, b"\x4c\x00\x07x")]
    for i in range(6):
        at, steps, here = 0.0, [], [True] * 3
        for _ in range(120):
            at += rnd.choice([0.25, 0.5, 1, 1, 2, 5, 30] + ([400] if i > 3 else []))
            s = rnd.randrange(3)
            if not here[s] or rnd.random() < 0.02:
                steps.append([at, s, None] if here[s] else [at, s])
                here[s] = not here[s]
                continue
            raw = b"".join(rnd.sample(pool, rnd.randrange(1, 4)))
            steps.append([at, s, rnd.choice([A, B]), rnd.randrange(-95, -30), raw])
        rounds[f"random {i}"] = steps

    out = {}
    for title, steps in rounds.items():
        with tempfile.TemporaryDirectory() as tmp:
            hass = await boot(tmp)
            sources = [("AA:00:00:00:00:01", True), ("AA:00:00:00:00:02", False),
                       ("AA:00:00:00:00:03", True)]
            on = [scanner(hass, *s) for s in sources]
            got = []
            for address in (A, B):
                bluetooth.async_register_callback(
                    hass, lambda info, _c: got.append([info.address, read(info)]),
                    bluetooth.BluetoothCallbackMatcher(address=address, connectable=False),
                    bluetooth.BluetoothScanningMode.PASSIVE)
            made = []
            for step in steps:
                got.clear()
                at, s, *rest = step
                CLOCK[0] = T0 + at
                for proxy, _ in on:  # Every 30 s in Home Assistant.
                    proxy._async_expire_devices()
                if not rest:
                    on[s] = scanner(hass, *sources[s])
                elif rest[0] is None:
                    on[s][1]()
                else:
                    on[s][0]._async_on_raw_advertisement(*rest, {}, T0 + at)
                    rest = [*rest[:2], rest[2].hex()]
                assert len(got) <= 1
                made.append([[at, s, *rest], *[g[1] for g in got]])
            out[title] = made
            await hass.async_stop(force=True)
    return {"scanners": sources, "rounds": out}


# -------------------------------------------------------------------- BTHome


def samples():
    """`name: (key, [[seconds, address, name, uuid, data]])`"""
    from bthome_ble.const import MEAS_TYPES

    mac = "A4:C1:38:8D:18:B2"
    V1, V1E, V2 = ("0000%s-0000-1000-8000-00805f9b34fb" % u for u in ("181c", "181e", "fcd2"))

    def sent(raw):  # An AD structure's service data.
        return raw[4:]

    def plain(payload, info=0x40):
        return sent(v2(payload, info))

    rnd = random.Random(3)
    out = {}
    every = []
    for i, m in MEAS_TYPES.items():
        size = m.data_length
        fixed = m.data_format not in ("raw", "string", "command")
        values = [bytes(size), b"\xff" * size, *(rnd.randbytes(size) for _ in range(3))]
        if size == 1 and fixed:
            values += [b"\x01", b"\x02", b"\x03", b"\x04", b"\x06", b"\x07", b"\x80"]
        if m.data_format == "string":
            values = [b"Hello World!", "å€".encode(), b"\xff\xfe"]
        elif m.data_format == "command":
            values = [b"\x00", b"\x01\x02", b"\x04\xab\xcd", b"\x07"]
        for v in values:
            if not fixed:
                size = len(v) - (m.data_format == "command")
                v = bytes([size | (0x20 if m.data_format == "command" else 0)]) + v
            every.append(plain(bytes([i]) + v))
    out["every object"] = (None, [[10 * n, mac, "SBHT-003C", V2, d] for n, d in enumerate(every)])
    several = [
        b"\x02\xca\x09\x03\xbf\x13", b"\x02\xca\x09\x02\xcf\x09\x45\x01\x00", b"\x3a\x00\x3a\x01",
        b"\x3a\x01\x3a\x02\x3a\x04", b"\x3c\x01\x03\x3c\x00\x00", b"\x0f\x01\x0f\x00\x21\x01",
        b"\x02\xca\x09\x36\xbf\x13", b"\x36\x01", b"\x02\xca", b"\x03\xbf\x13\x02\xca\x09", b"",
        b"\x53\x00\x01\x20", b"\x53", b"\x53\x05ab", b"\x3b", b"\x3b\x00", b"\x00\x01", b"\x01\x64\x00",
        b"\x40\x0c\x00\x41\x4e\x00", b"\x3d\x01\x00\x3e\x01\x00\x00\x00\x59\xff",
    ]
    out["several objects"] = (None, [[10 * n, mac, mac, V2, plain(p)] for n, p in enumerate(several)])
    out["headers"] = (None, [
        [0, mac, "x", V2, plain(b"\x01\x10", 0x00)], [10, mac, "x", V2, plain(b"\x01\x10", 0x20)],
        [20, mac, "x", V2, plain(b"\x01\x10", 0x44)], [30, mac, "x", V2, plain(b"\x01\x11")],
        [40, mac, "x", V2, plain(b"\x06\x05\x04\x03\x02\x01\x01\x12", 0x42)],
        [50, mac, "x", V2, plain(b"\x01\x13", 0x60)], [60, mac, "x", V2, plain(b"\x01\x14", 0x58)]])
    ids = [(0, 1), (0.1, 1), (0.2, 2), (0.3, 1), (0.4, 65), (0.5, 66), (0.6, 130), (4.5, 129),
           (4.7, 129), (4.9, 200), (5, 255), (5.1, 0), (5.2, 254), (5.3, 63), (5.4, 200), (9.5, 200)]
    out["packet ids"] = (None, [[t, mac, "x", V2, plain(bytes([0, i, 0x3A, 1, 1, n]))]
                                for n, (t, i) in enumerate(ids)])
    names = ["ATC 8D18B2", "ATC_8D18B2", "LYWSD03MMC", "prst 1", "SBBT-002C", "SBBT-102C", "SBDW-002C",
             "SBMO-003Z", "SBHT-003C", "SBHT-203C", "SBHT-103C", "SBBT-004CEU", "SBBT-004CUS",
             "SBTR-001AEU", mac, "My sensor", "8D18B2", "TEST DEVICE_8D18B2"]
    for n in names:
        out[f"named {n}"] = (None, [[0, mac, n, V2, plain(b"\x01\x10")]])

    def sealed(payload, counter, key=KEY, info=0x41):
        return sent(encrypted(payload, counter, mac, key, info))

    payload, other = b"\x02\xca\x09\x03\xbf\x13", b"\x02\xcb\x09\x03\xbf\x13"
    out["encrypted"] = (KEY, [
        [0, mac, "x", V2, sealed(payload, 200)], [1, mac, "x", V2, sealed(payload, 200)],
        [6, mac, "x", V2, sealed(payload, 200)], [7, mac, "x", V2, sealed(other, 199)],
        [8, mac, "x", V2, sealed(other, 201)], [9, mac, "x", V2, sealed(payload, 99)],
        [10, mac, "x", V2, sealed(payload, 100, "00" * 16)],
        [11, mac, "x", V2, sealed(other, 101)], [12, mac, "x", V2, sealed(other, 102, "00" * 16)],
        [13, mac, "x", V2, sealed(other, 103, "00" * 16)], [14, mac, "x", V2, sealed(payload, 90)],
        [15, mac, "x", V2, plain(payload)], [16, mac, "x", V2, sealed(payload, 91, info=0x45)],
        [17, mac, "x", V2, sealed(b"\x01\x10", 92)], [18, mac, "x", V2, sealed(b"\x01", 93)],
        [19, mac, "x", V2, bytes([0x41, 1, 2, 3])], [20, mac, "x", V2, b"\x41"]])
    out["encrypted, no key"] = (None, [[0, mac, "x", V2, sealed(payload, 1)],
                                       [1, mac, "x", V2, plain(payload)]])
    out["encrypted, wrong key"] = ("11" * 16, [[n, mac, "x", V2, sealed(payload, n)] for n in range(3)])
    own = "01:02:03:04:05:06"
    inside = bytes.fromhex(own.replace(":", ""))
    d = sent(encrypted(payload, 5, own, KEY, 0x43))
    out["encrypted, own mac"] = (KEY, [[0, mac, "x", V2, d[:1] + inside[::-1] + d[1:]]])
    v1 = [
        b"\x23\x02\xca\x09\x03\x03\xbf\x13", b"\x02\x00\x0c\x04\x04\x13\x8a\x01", b"\x02\x01\x5d",
        b"\x43\x02\x00\x4d", b"\x45\x02\x66\x66\xb6\x41", b"\x49\x02" + struct.pack("<d", 21.456),
        b"\x44\x02\x01\x02\x03", b"\x6c\x0c" + b"Hello World", b"\x82\x0c\xab", b"\xa5\x50\x5d\x39\x61\x64",
        b"\xc2\x01\x05", b"\x02\x10\x01", b"\x02\x3a\x01", b"\x03\x3c\x01\x04", b"\x02\x70\x01",
        b"\x00\x01", b"\x01\x01\x05", b"\x02", b"\x05\x0a\x01\x02\x03\x04", b"\x02\x3a\x00\x02\x3a\x02",
    ]
    out["version 1"] = (None, [[10 * n, mac, "x", V1, p] for n, p in enumerate(v1)])
    out["version 1, encrypted"] = (KEY, [
        [0, mac, "x", V1E, sent(encrypted_v1(b"\x23\x02\xca\x09\x03\x03\xbf\x13", 1, mac))],
        [1, mac, "x", V1E, sent(encrypted_v1(b"\x02\x01", 2, mac))]])
    for i in range(40):
        rows = []
        for n in range(12):
            size = rnd.randrange(0, 24)
            u = rnd.choice([V2, V2, V2, V1])
            data = rnd.randbytes(size)
            if u == V2:
                data = bytes([0x40]) + b"".join(
                    bytes([o]) + rnd.randbytes(MEAS_TYPES[o].data_length)
                    for o in sorted(rnd.choices([k for k in MEAS_TYPES if k != 0x50], k=rnd.randrange(1, 6))))
                data = data[:28]
            rows.append([rnd.choice([0.5, 1, 6]) + (rows[-1][0] if rows else 0), mac, "x", u, data])
        out[f"random {i}"] = (None, rows)
    return out


def parsing():
    import logging
    from datetime import datetime
    from bthome_ble import BTHomeBluetoothDeviceData
    from habluetooth import BluetoothServiceInfoBleak
    from bleak.backends.device import BLEDevice

    logging.disable(logging.CRITICAL)

    def plain(v):
        return v.isoformat() if isinstance(v, datetime) else v

    out = {}
    for title, (key, rows) in samples().items():
        data = BTHomeBluetoothDeviceData(bytes.fromhex(key) if key else None)
        steps = []
        for at, mac, n, uuid, sent in rows:
            info = BluetoothServiceInfoBleak(
                name=n, address=mac, rssi=-60, manufacturer_data={}, service_data={uuid: sent},
                        service_uuids=[], source="s", device=BLEDevice(mac, n, {}),
                        advertisement=None, connectable=False, time=T0 + at, tx_power=None)
            data._sensor_values_updates.clear()
            data._binary_sensor_values_updates.clear()
            try:
                u = data.update(info)
            except Exception as e:  # HA logs it and goes on.
                steps.append([[at, mac, n, uuid, sent.hex()], type(e).__name__])
                continue
            info = u.devices.get(None)
            units = {k.key: [str(d.device_class), d.native_unit_of_measurement and str(d.native_unit_of_measurement)]
                     for k, d in u.entity_descriptions.items()}
            steps.append([[at, mac, n, uuid, sent.hex()], {
                "title": u.title,
                "device": info and [info.name, info.model, info.manufacturer, info.sw_version],
                "sensors": {k.key: [*units[k.key], plain(v.native_value)] for k, v in u.entity_values.items()
                            if k.key != "signal_strength"},
                "binary": {k.key: v.native_value for k, v in u.binary_entity_values.items()},
                "events": {k.key: [e.event_type, e.event_properties] for k, e in u.events.items()},
                "encrypted": data.encryption_scheme.value != "none",
                "verified": data.bindkey_verified, "downgrade": data.downgrade_detected,
                "sleepy": data.sleepy_device}])
        out[title] = {"key": key, "steps": steps}
    logging.disable(logging.NOTSET)
    return out


ROW = ["entity_id", "unique_id", "original_name", "original_device_class", "unit_of_measurement",
       "capabilities", "entity_category", "translation_key", "supported_features", "has_entity_name"]


async def look(hass, entry, events):
    from homeassistant.helpers import device_registry as dr, entity_registry as er

    await hass.async_block_till_done()
    devices = [{"identifiers": sorted(map(list, d.identifiers)), "connections": sorted(map(list, d.connections)),
                "name": d.name, "manufacturer": d.manufacturer, "model": d.model, "sw_version": d.sw_version}
               for d in dr.async_entries_for_config_entry(dr.async_get(hass), entry.entry_id)]
    rows = []
    for e in er.async_entries_for_config_entry(er.async_get(hass), entry.entry_id):
        row = {k: getattr(e, k) for k in ROW}
        row["disabled_by"] = e.disabled_by
        row["options"] = {k: dict(v) for k, v in e.options.items()}
        rows.append(row)
    states = {}
    for s in hass.states.async_all():
        if s.domain not in ("sensor", "binary_sensor", "event"):
            continue
        state = s.state
        if s.domain == "event" and state not in ("unknown", "unavailable"):
            state = "a time"
        states[s.entity_id] = [state, dict(s.attributes)]
    ids = {d.id for d in dr.async_entries_for_config_entry(dr.async_get(hass), entry.entry_id)}
    fired = []
    for e in events:
        assert e["device_id"] in ids
        fired.append({k: v for k, v in e.items() if k != "device_id"})
    events.clear()
    data = dict(entry.data)
    if "known_events" in data:  # Made of a set.
        data["known_events"] = sorted(data["known_events"])
    flows = [f["context"]["source"] for f in hass.config_entries.flow.async_progress()]
    return {"devices": devices, "rows": sorted(rows, key=lambda r: r["entity_id"]), "states": states,
            "events": fired, "entry": data, "flows": flows}


async def entries():
    """Entries in Home Assistant: each step is an advertisement, `gone` (the
    device becomes unavailable), or `restart`."""
    from homeassistant.config_entries import ConfigEntry
    from homeassistant.util.unit_system import US_CUSTOMARY_SYSTEM

    mac = "A4:C1:38:8D:18:B2"
    shelly = name("SBHT-003C")
    kinds = [v2(b"\x01\x5d\x02\xca\x09\x03\xbf\x13"), v2(b"\x04\x13\x8a\x01\x05\x13\x8a\x14"),
             v2(b"\x06\x5e\x1f\x08\xca\x06\x09\x60"), v2(b"\x0a\x13\x8a\x14\x0b\x02\x1b\x00\x0c\x02\x0c"),
             v2(b"\x0d\x12\x0c\x0e\x02\x1c\x12\xe2\x04\x13\x33\x01"), v2(b"\x14\x02\x0c\x3f\x02\x0c\x40\x0c\x00"),
             v2(b"\x42\x4e\x34\x00\x43\x4e\x34\x44\x4e\x34"), v2(b"\x46\x32\x47\x87\x56\x49\xdc\x87"),
             v2(b"\x4c\x41\x01\x8a\x01\x4f\x87\x56\x2a\x01"), v2(b"\x50\x5d\x39\x61\x64"),
             v2(b"\x51\x87\x56\x52\x87\x56\x56\xe8\x03"), v2(b"\x53\x05hello\x54\x03abc"),
             v2(b"\x55\x87\x56\x2a\x01\x5e\x9e\x29\x5f\x28\x00"), v2(b"\x60\x01\x61\xac\x0d\x64\x03\x65\x07"),
             *[v2(bytes(x for o in some for x in (o, 1))) for some in (
                 (0x0F, 0x10, 0x11, 0x15), range(0x16, 0x1E), range(0x1E, 0x26), range(0x26, 0x2E))],
             v2(b"\x10\x00\x15\x00")]
    plans = {
        "sensor": ({}, False, ["none", shelly + v2(b"\x00\x01\x01\x5d\x02\xca\x09\x2e\x30"),
                               shelly + v2(b"\x00\x02\x01\x5d\x02\xcb\x09\x2e\x30"), "gone",
                               shelly + v2(b"\x00\x03\x01\x5d\x02\xcb\x09\x2e\x30"), "restart",
                               shelly + v2(b"\x00\x04\x01\x5d\x02\xcc\x09\x2e\x30\x21\x01")]),
        "every kind": ({}, False, kinds),
        "every kind, US": ({}, True, kinds),
        "button": ({}, False, [name("SBBT-002C") + v2(b"\x00\x01\x01\x64\x3a\x01", 0x44),
                               name("SBBT-002C") + v2(b"\x00\x02\x01\x64\x3a\x04", 0x44), "gone", "restart",
                               name("SBBT-002C") + v2(b"\x00\x03\x01\x63\x3a\x02", 0x44)]),
        "events": ({}, False, [v2(b"\x3a\x01\x3a\x00\x3a\x04"), v2(b"\x3a\x00\x3a\x02\x3a\x00"),
                               v2(b"\x3c\x01\x03"), v2(b"\x3b\x01\x02\xab"), v2(b"\x3c\x02\x05")]),
        "encrypted": ({"bindkey": KEY}, False, [
            encrypted(b"\x02\xca\x09", 200, mac), v2(b"\x02\xcb\x09"), encrypted(b"\x02\xcc\x09", 201, mac),
            encrypted(b"\x02\xcd\x09", 202, mac, "00" * 16), encrypted(b"\x02\xcd\x09", 203, mac, "00" * 16)]),
        "encrypted, no key": ({}, False, [encrypted(b"\x02\xca\x09", 200, mac)]),
    }
    out = {}
    for title, (data, us, steps) in plans.items():
        with tempfile.TemporaryDirectory() as tmp:
            made, at, stored = [], 0.0, None
            hass = None

            async def start():
                hass = await boot(tmp)
                if us:
                    hass.config.units = US_CUSTOMARY_SYSTEM
                entry = hass.config_entries.async_get_entry("bthome1")
                if entry is None:
                    entry = ConfigEntry(
                        version=1, minor_version=1, domain="bthome", title="Test", data=data, options={},
                        source="user", unique_id=mac, entry_id="bthome1", discovery_keys={}, subentries_data=())
                    await hass.config_entries.async_add(entry)
                else:
                    await hass.config_entries.async_setup("bthome1")
                events = []
                hass.bus.async_listen("bthome_ble_event", lambda e: events.append(dict(e.data)))
                return hass, entry, events, scanner(hass, "AA:00:00:00:00:01", False)[0]

            hass, entry, events, proxy = await start()
            for step in steps:
                at += 10
                if step == "gone":
                    coordinator = entry.runtime_data
                    from homeassistant.components.bluetooth import async_last_service_info

                    coordinator._async_handle_unavailable(async_last_service_info(hass, mac, False))
                elif step == "restart":
                    from homeassistant.core import CoreState

                    hass.set_state(CoreState.running)
                    await hass.async_stop()
                    store = pathlib.Path(tmp) / ".storage/bluetooth.passive_update_processor"
                    stored = json.loads(store.read_text())["data"]
                    hass, entry, events, proxy = await start()
                elif step != "none":
                    CLOCK[0] = T0 + at
                    proxy._async_on_raw_advertisement(mac, -60, step, {}, T0 + at)
                shown = step if isinstance(step, str) else step.hex()
                seen = await look(hass, entry, events)
                # The states of every kind add up: the last look has them all.
                last = step is steps[-1] or not title.startswith("every")
                made.append([shown, seen if last else None])
            out[title] = {"data": data, "us": us, "address": mac, "steps": made}
            if stored:
                out[title]["stored"] = stored
            await hass.async_stop(force=True)
    return out


async def flow():
    from homeassistant.helpers import config_validation as cv
    import voluptuous_serialize

    mac, other = "A4:C1:38:8D:18:B2", "A4:C1:38:8D:18:B3"
    plain_, sealed = name("SBHT-003C") + v2(b"\x01\x10"), encrypted(b"\x02\xca\x09", 5, other)
    runs = {
        "nothing found": ([], []),
        "not BTHome": ([[mac, name("x") + ad(0xFF, b"\x01\x00a")]], []),
        "plain": ([[mac, plain_], [other, sealed]], [{"address": mac}]),
        "encrypted": ([[mac, plain_], [other, sealed]], [
            {"address": other}, {"bindkey": "short"}, {"bindkey": "00" * 16}, {"bindkey": f" {KEY} "}]),
    }

    def shown(r):
        schema = r.get("data_schema")
        return {"type": r["type"], **{k: r.get(k) for k in (
            "step_id", "errors", "description_placeholders", "reason", "title", "data") if r.get(k) is not None},
            **({"data_schema": voluptuous_serialize.convert(schema, custom_serializer=cv.custom_serializer)}
               if schema else {})}

    out = {}
    for title, (adverts, answers) in runs.items():
        with tempfile.TemporaryDirectory() as tmp:
            hass = await boot(tmp)
            proxy = scanner(hass, "AA:00:00:00:00:01", False)[0]
            for address, raw in adverts:
                proxy._async_on_raw_advertisement(address, -60, raw, {}, T0)
            r = await hass.config_entries.flow.async_init("bthome", context={"source": "user"})
            replies = [shown(r)]
            for answer in answers:
                r = await hass.config_entries.flow.async_configure(r["flow_id"], answer)
                replies.append(shown(r))
            out[title] = {"adverts": [[a, r.hex()] for a, r in adverts], "answers": answers, "replies": replies}
            await hass.async_block_till_done()
            await hass.async_stop(force=True)
    return out


def write(path, value):
    text = json.dumps(value, ensure_ascii=False, separators=(",", ":"))
    (OUT / path).write_text(text + "\n")
    print(f"wrote {path} ({len(text) >> 10} KiB)")


async def main():
    if (have := importlib.metadata.version("homeassistant")) != "2026.6.1":
        sys.exit(f"homeassistant is {have}; these vectors are made from 2026.6.1")
    from homeassistant.components.bthome.binary_sensor import BINARY_SENSOR_DESCRIPTIONS
    from homeassistant.components.bthome.sensor import SENSOR_DESCRIPTIONS

    for d in ("bluetooth", "bthome"):
        (OUT / d).mkdir(exist_ok=True)
    (OUT / "bthome/objects.txt").write_text("\n".join(objects()) + "\n")
    lines = descriptions("bthome", SENSOR_DESCRIPTIONS, BINARY_SENSOR_DESCRIPTIONS)
    (OUT / "bthome/descriptions.txt").write_text("\n".join(lines) + "\n")
    write("bluetooth/vectors.json", {"gap": gap(), **await manager()})
    write("bthome/vectors.json", {"parsing": parsing(), "entries": await entries(), "flow": await flow()})


if __name__ == "__main__":
    asyncio.run(main())
