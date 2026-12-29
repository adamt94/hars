#!/usr/bin/env python3
"""Vectors for the `homekit_controller` integration and its protocol (`hap`).

    .venv-homekit/bin/python -I scripts/vectors/homekit.py [FIXTURES]
    cargo test -p ha-integrations --features homekit h

Runs aiohomekit 3.2.20 and Home Assistant 2026.6.1's `homekit_controller`,
with HAP-python 5.0.0 as the accessory where one is needed. Nothing reaches
the network. It writes, to crates/ha-integrations/src/hap/:

- characteristics.txt: aiohomekit's table of the known characteristics:
  type, format, smallest and largest value, step;
- vectors/verify.json: a pair-verify handshake between aiohomekit's
  controller and HAP-python's accessory (its keys are made up), and what
  each then says to the other in the session;
- vectors/model.json: what aiohomekit makes of the made-up characteristics,
  types and replies below;
- vectors/setup.json: two whole pairings with a setup code between the same
  two, on fixed keys;

and, to crates/ha-integrations/src/homekit_controller/vectors/, flow.json:
what the mDNS announcements in `SERVICES` say, the choice the config flow
offers of them, and what it shows and asks for with an accessory that answers
as each of the `cases` says; and changes.json: the states and rows of a made-up
bridge as what is behind it changes, and the replies to the removal of its
devices.

With FIXTURES (the `fixtures` directory of Home Assistant's own tests of the
integration, tests/components/homekit_controller/fixtures at tag 2026.6.1,
Apache-2.0) also, to crates/ha-integrations/src/homekit_controller/vectors/:

- NAME.json for each of `COMMITTED`: the accessories (the fixture), and
  what Home Assistant, booted in a temporary config directory with
  aiohomekit's fake controller, makes of them: its states, device rows and
  entity rows; the states that change with each value in turn that the
  accessory pushes; what it sends for service calls; and the entities' names
  once the user names the first device, and takes that back. Only what is on the
  platforms in `PLATFORMS`.

`--all DIR` writes that for every fixture to DIR instead, for
`HARS_HOMEKIT_VECTORS=DIR cargo test ...`.
"""

import asyncio
import concurrent.futures
import copy
import importlib.metadata
import json
import pathlib
import sys
import tempfile
from unittest import mock

PINNED = {"homeassistant": "2026.6.1", "aiohomekit": "3.2.20", "HAP-python": "5.0.0"}
SRC = pathlib.Path(__file__).resolve().parents[2] / "crates/ha-integrations/src"
HAP, OUT = SRC / "hap", SRC / "homekit_controller/vectors"
PLATFORMS = (
    "binary_sensor", "button", "climate", "cover", "event", "fan", "humidifier", "light", "lock", "media_player",
    "number", "select", "sensor", "switch",
)
PAIRING = "00:00:00:00:00:00"
COMMITTED = (
    "aqara_gateway", "connectsense", "ecobee3", "eve_energy", "haa_fan1",
    "home_assistant_bridge_basic_cover", "hue_bridge", "koogeek_ls1", "lg_tv", "mss565",
    "nanoleaf_strip_nl55", "netatmo_home_coach", "schlage_sense", "somfy_venetian_blinds",
    "vocolinc_flowerbud",
)


def check_versions():
    for name, version in PINNED.items():
        got = importlib.metadata.version(name)
        assert got == version, f"{name} is {got}, not {version}"


def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, indent=1, sort_keys=True, ensure_ascii=False) + "\n")
    print(f"wrote {path}")


# ---- the protocol ----


def characteristics():
    from aiohomekit.model.characteristics.data import characteristics as known

    lines = []
    for kind, data in sorted(known.items()):
        limits = [data.get("format"), data.get("min_value"), data.get("max_value"), data.get("min_step")]
        if any(v is not None for v in limits):
            short = kind.removesuffix("-0000-1000-8000-0026BB765291").lstrip("0")
            lines.append("|".join([short, *("" if v is None else str(v) for v in limits)]))
    (HAP / "characteristics.txt").write_text("\n".join(lines) + "\n")
    print(f"wrote {HAP / 'characteristics.txt'}")


def verify():
    """The two ends, on fixed keys."""
    from aiohomekit.crypto import ChaCha20Poly1305Decryptor, ChaCha20Poly1305Encryptor
    from aiohomekit.protocol import get_session_keys
    from aiohomekit.protocol.tlv import TLV
    from cryptography.hazmat.primitives import serialization as ser
    from cryptography.hazmat.primitives.asymmetric import ed25519, x25519
    from pyhap import hap_crypto, tlv
    from pyhap.hap_handler import HAP_TLV_TAGS

    raw = {"encoding": ser.Encoding.Raw, "format": ser.PublicFormat.Raw}
    accessory_key = ed25519.Ed25519PrivateKey.from_private_bytes(bytes(range(32)))
    controller_key = ed25519.Ed25519PrivateKey.from_private_bytes(bytes(range(32, 64)))
    pairing = {
        "AccessoryPairingID": "02:00:5E:10:00:01",
        "AccessoryLTPK": accessory_key.public_key().public_bytes(**raw).hex(),
        "iOSPairingId": "00000000-0000-4000-8000-000000000001",
        "iOSDeviceLTSK": bytes(range(32, 64)).hex(),
        "iOSDeviceLTPK": controller_key.public_key().public_bytes(**raw).hex(),
    }
    ours = x25519.X25519PrivateKey.from_private_bytes(bytes([7] * 32))
    theirs = x25519.X25519PrivateKey.from_private_bytes(bytes([9] * 32))
    with mock.patch("aiohomekit.protocol.x25519.X25519PrivateKey.generate", return_value=ours):
        machine = get_session_keys(pairing)
        m1, _ = machine.send(None)
    m1 = TLV.encode_list(m1)

    # HAP-python's `_pairing_verify_one`.
    public = ours.public_key().public_bytes(**raw)
    their_public = theirs.public_key().public_bytes(**raw)
    shared = theirs.exchange(ours.public_key())
    mac = pairing["AccessoryPairingID"].encode()
    proof = tlv.encode(HAP_TLV_TAGS.USERNAME, mac, HAP_TLV_TAGS.PROOF,
                       accessory_key.sign(their_public + mac + public))
    key = hap_crypto.hap_hkdf(shared, b"Pair-Verify-Encrypt-Salt", b"Pair-Verify-Encrypt-Info")
    from chacha20poly1305_reuseable import ChaCha20Poly1305Reusable as Cipher

    sealed = Cipher(key).encrypt(bytes(4) + b"PV-Msg02", proof, b"")
    m2 = tlv.encode(HAP_TLV_TAGS.SEQUENCE_NUM, b"\x02", HAP_TLV_TAGS.PUBLIC_KEY, their_public,
                    HAP_TLV_TAGS.ENCRYPTED_DATA, sealed)
    m3, _ = machine.send(dict(TLV.decode_bytes(m2)))
    m3 = TLV.encode_list(m3)
    # And its `_pairing_verify_two`: it must take the controller's proof.
    sealed = tlv.decode(bytes(m3))[HAP_TLV_TAGS.ENCRYPTED_DATA]
    opened = tlv.decode(bytes(Cipher(key).decrypt(bytes(4) + b"PV-Msg03", bytes(sealed), b"")))
    controller_key.public_key().verify(
        opened[HAP_TLV_TAGS.PROOF], public + opened[HAP_TLV_TAGS.USERNAME] + their_public)
    m4 = tlv.encode(HAP_TLV_TAGS.SEQUENCE_NUM, b"\x04")
    try:
        machine.send(dict(TLV.decode_bytes(m4)))
        raise AssertionError("the handshake goes on")
    except StopIteration as done:
        _, derive = done.value

    out = ChaCha20Poly1305Encryptor(derive(b"Control-Salt", b"Control-Write-Encryption-Key"))
    back = hap_crypto.HAPCrypto(shared)
    counter, sent = 0, []
    for text in (b"GET /accessories HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n", bytes(range(256)) * 9):
        wire = b""
        for at in range(0, len(text), 1024):
            block = text[at:at + 1024]
            head = len(block).to_bytes(2, "little")
            wire += head + b"".join([out.encrypt(head, bytes(4) + counter.to_bytes(8, "little"), block)])
            counter += 1
        back.receive_data(wire)
        assert back.decrypt() == text
        sent.append([text.hex(), wire.hex()])
    text = b"HTTP/1.1 200 OK\r\n\r\n" + bytes(range(256)) * 9
    wire = b"".join(back.encrypt(text))
    write(HAP / "vectors/verify.json", {
        "pairing": pairing, "shared": shared.hex(), "m1": m1.hex(), "m2": m2.hex(), "m3": m3.hex(),
        "m4": m4.hex(), "sent": sent, "received": [text.hex(), wire.hex()],
    })


def model():
    from aiohomekit.controller.ip.pairing import format_characteristic_list
    from aiohomekit.model import Accessories
    from aiohomekit.model.characteristics.characteristic import check_convert_value
    from aiohomekit.uuid import normalize_uuid

    def made(**data):
        data = {"iid": 9, "perms": ["pr", "pw", "ev"], **data}
        listed = [{"aid": 1, "services": [{"iid": 1, "type": "3E", "characteristics": [data]}]}]
        return data, Accessories.from_list(copy.deepcopy(listed)).aid(1).characteristics.iid(9)

    asks = (-300, -1, 0, 0.4, 0.5, 1, 1.5, 2.5, 3.14159265, 20.25, 21.37, 49.99, 77, 99.6, 153.2, 250, 361, 12345.678)
    cases = []
    for data, c in (
        made(type="25", format="bool", value=1),
        made(type="25", format="bool"),
        made(type="8", format="int", value=50, minValue=0, maxValue=100, minStep=1),
        made(type="8"),
        made(type="8", perms=["pw"]),
        made(type="CE", format="uint32", minValue=153, maxValue=500, minStep=1),
        made(type="CE", format="uint32", minValue=50),
        made(type="13", format="float", value=12.5),
        made(type="35", format="float", minValue=10, maxValue=38, minStep=0.1),
        made(type="35", format="float", minValue=7.2, maxValue=33.3, minStep=0.5, value=20),
        made(type="11", format="float", minValue=-40, maxValue=100, minStep=0.1, value=-3.5),
        made(type="F1", format="uint8", value=2, **{"valid-values": [1, 2]}),
        made(type="B2", format="uint8", **{"valid-values": [1, 2]}),
        made(type="23", format="string"),
        made(type="23", format="string", value="Lamp"),
        made(type="E863F10D-079E-48FF-8F27-9C2605A29F52", format="float", value=3.25),
        made(type="E863F10D-079E-48FF-8F27-9C2605A29F52"),
        made(type="29", format="float", minStep=25, minValue=0, maxValue=100, value=50),
    ):
        number = str(c.format) not in ("string", "None")
        cases.append({
            "data": data, "value": c.value,
            "convert": [[v, check_convert_value(v, c)] for v in ((0, 1) if c.format == "bool" else asks)] if number else [],
        })
    kinds = ("25", "0000025", "3E", "E863F10D-079E-48FF-8F27-9C2605A29F52", "00000025-0000-1000-8000-0026bb765291")
    asked = [[1, 9], [1, 10]]
    replies = (
        {"characteristics": [{"aid": 1, "iid": 9, "value": 1}, {"aid": 1, "iid": 10, "value": "a"}]},
        {"characteristics": [{"aid": 1, "iid": 9, "status": -70402}, {"aid": 1, "iid": 10, "status": 0, "value": 2}]},
        {"status": -70402},
        {"status": -70402, "characteristics": [{"aid": 1, "iid": 9, "status": 0, "value": 3}]},
        {"characteristics": []},
    )
    changes = []
    for reply in replies:
        said = format_characteristic_list(copy.deepcopy(reply), {tuple(a) for a in asked})
        changes.append({"asked": asked, "reply": reply, "said": sorted(
            [a, i, v.get("value"), v.get("status") or None] for (a, i), v in said.items())})
    write(HAP / "vectors/model.json", {
        "characteristics": cases, "uuids": [[k, normalize_uuid(k)] for k in kinds], "changes": changes,
    })


class Setup:
    """The accessory's side of pair-setup, on fixed keys: HAP-python's SRP,
    and what its `hap_handler` makes of it."""

    MAC = "02:00:5E:10:00:01"
    PIN = "031-45-154"

    def __init__(self, salt=bytes(range(16)), b=int.from_bytes(bytes(range(1, 33)), "big")):
        import hashlib

        from cryptography.hazmat.primitives.asymmetric import ed25519
        from pyhap import hsrp
        from pyhap.params import get_srp_context

        context = get_srp_context(3072, hashlib.sha512, 16)
        self.key = ed25519.Ed25519PrivateKey.from_private_bytes(bytes(range(32)))
        self.srp = hsrp.Server(context, b"Pair-Setup", self.PIN.encode(), s=salt, b=b)

    def answer(self, body):
        from chacha20poly1305_reuseable import ChaCha20Poly1305Reusable as Cipher
        from cryptography.hazmat.primitives.asymmetric import ed25519
        from pyhap import hap_crypto, tlv
        from pyhap.hap_handler import HAP_TLV_TAGS as T

        sent = tlv.decode(bytes(body))
        state = sent[T.SEQUENCE_NUM]
        if state == b"\x01":
            self.method = sent[T.REQUEST_TYPE]
            return tlv.encode(T.SEQUENCE_NUM, b"\x02", T.SALT, self.srp.s, T.PUBLIC_KEY, self.srp.Bb)
        if state == b"\x03":
            self.srp.set_A(sent[T.PUBLIC_KEY])
            proof = self.srp.verify(sent[T.PASSWORD_PROOF])
            if proof is None:
                return tlv.encode(T.SEQUENCE_NUM, b"\x04", T.ERROR_CODE, b"\x02")
            return tlv.encode(T.SEQUENCE_NUM, b"\x04", T.PASSWORD_PROOF, proof)
        shared = self.srp.get_session_key().to_bytes(64, "big")
        key = hap_crypto.hap_hkdf(shared, b"Pair-Setup-Encrypt-Salt", b"Pair-Setup-Encrypt-Info")
        opened = tlv.decode(bytes(Cipher(key).decrypt(bytes(4) + b"PS-Msg05", bytes(sent[T.ENCRYPTED_DATA]), b"")))
        said = hap_crypto.hap_hkdf(shared, b"Pair-Setup-Controller-Sign-Salt", b"Pair-Setup-Controller-Sign-Info")
        ed25519.Ed25519PublicKey.from_public_bytes(opened[T.PUBLIC_KEY]).verify(
            opened[T.PROOF], said + opened[T.USERNAME] + opened[T.PUBLIC_KEY])
        says = hap_crypto.hap_hkdf(shared, b"Pair-Setup-Accessory-Sign-Salt", b"Pair-Setup-Accessory-Sign-Info")
        public, mac = self.key.public_key().public_bytes_raw(), self.MAC.encode()
        proof = tlv.encode(T.USERNAME, mac, T.PUBLIC_KEY, public, T.PROOF, self.key.sign(says + mac + public))
        return tlv.encode(T.SEQUENCE_NUM, b"\x06", T.ENCRYPTED_DATA,
                          Cipher(key).encrypt(bytes(4) + b"PS-Msg06", proof, b""))


def setup():
    """Whole pairings: aiohomekit's controller and HAP-python's accessory."""
    from aiohomekit.protocol import perform_pair_setup_part1, perform_pair_setup_part2
    from aiohomekit.protocol.tlv import TLV
    from cryptography.hazmat.primitives.asymmetric import ed25519

    ours = ed25519.Ed25519PrivateKey.from_private_bytes(bytes(range(32, 64)))
    cases = []
    for with_auth, salt, secret in ((True, bytes(range(16)), bytes(range(100, 116))),
                                    (False, bytes(range(200, 216)), bytes([0, 0, *range(14)]))):
        accessory = Setup(salt)
        messages, result = [], None
        with (
            mock.patch("aiohomekit.crypto.srp.Srp.generate_private_key",
                       staticmethod(lambda secret=secret: int.from_bytes(secret, "big"))),
            mock.patch("aiohomekit.protocol.ed25519.Ed25519PrivateKey.generate", return_value=ours),
        ):
            def through(machine):
                body, expected = machine.send(None)
                while True:
                    sent = bytes(TLV.encode_list(body))
                    reply = accessory.answer(sent)
                    messages.append([sent.hex(), reply.hex()])
                    try:
                        body, expected = machine.send(TLV.decode_bytes(reply, expected=expected))
                    except StopIteration as done:
                        return done.value

            got_salt, public = through(perform_pair_setup_part1(with_auth))
            result = through(perform_pair_setup_part2(
                Setup.PIN, "00000000-0000-4000-8000-000000000001", got_salt, public))
        cases.append({"with_auth": with_auth, "secret": secret.hex(), "seed": bytes(range(32, 64)).hex(),
                      "pin": Setup.PIN, "messages": messages, "result": result})
    write(HAP / "vectors/setup.json", cases)


# ---- the integration ----


async def started():
    """Home Assistant, running, in a temporary config directory."""
    from homeassistant import bootstrap, core, loader
    from homeassistant.auth import auth_manager_from_config
    from homeassistant.config_entries import ConfigEntries
    from homeassistant.setup import async_setup_component

    hass = core.HomeAssistant(tempfile.mkdtemp())
    hass.config.skip_pip = True
    await hass.config.async_load()
    loader.async_setup(hass)
    hass.config_entries = ConfigEntries(hass, {})
    await hass.config_entries.async_initialize()
    await bootstrap.async_load_base_functionality(hass)
    hass.auth = await auth_manager_from_config(hass, [{"type": "homeassistant"}], [])
    assert await async_setup_component(hass, "homeassistant", {})
    # Stand-ins: neither looks at the network, nor at a radio.
    for name in ("bluetooth", "bluetooth_adapters", "zeroconf", "thread", "http", "ffmpeg", "usb", "stream"):
        hass.config.components.add(name)
    hass.http = mock.MagicMock()
    await hass.async_start()
    return hass


def plain(v):
    return v.value if hasattr(v, "value") else v


def ours(entity_id):
    return entity_id.split(".")[0] in PLATFORMS


def timeless(states):
    """When a button or an event was last is when this ran."""
    for entity_id, state in states.items():
        if entity_id.startswith(("button.", "event.")) and state["state"][:2] == "20":
            state["state"] = "<time>"
    return states


def asks_of(domain, a):
    """The service calls for an entity with these attributes."""
    has = a.get("supported_features", 0)
    if domain == "climate":
        return [
            *(("set_hvac_mode", {"hvac_mode": m}) for m in a["hvac_modes"]),
            ("set_temperature", {"temperature": 21.5}),
            *([("set_temperature", {"target_temp_low": 18, "target_temp_high": 24.5})] if has & 2 else []),
            *(("set_temperature", {"hvac_mode": m, "temperature": 19}) for m in a["hvac_modes"]),
            ("set_temperature", {"temperature": 99}),
            *(("set_fan_mode", {"fan_mode": m}) for m in a.get("fan_modes") or []),
            *(("set_swing_mode", {"swing_mode": m}) for m in a.get("swing_modes") or []),
            ("set_humidity", {"humidity": 45}),
            ("turn_off", {}), ("turn_on", {}), ("toggle", {}),
        ]
    if domain == "fan":
        return [
            ("turn_on", {}), ("turn_off", {}), ("turn_on", {"percentage": 40}), ("set_percentage", {"percentage": 66}),
            ("increase_speed", {}), ("decrease_speed", {}), ("oscillate", {"oscillating": True}),
            ("oscillate", {"oscillating": False}), ("set_direction", {"direction": "reverse"}),
            ("set_direction", {"direction": "forward"}), ("set_preset_mode", {"preset_mode": "auto"}),
            ("turn_on", {"preset_mode": "auto"}), ("set_percentage", {"percentage": 0}),
            ("turn_on", {"percentage": 100}), ("toggle", {}),
        ]
    if domain == "number":
        return [("set_value", {"value": v}) for v in (a["min"], a["max"], a["min"] + a["step"], a["max"] + 1)]
    return {
        "light": [("turn_on", {}), ("turn_on", {"brightness": 77}), ("turn_on", {"brightness_step": 3}),
                      ("turn_on", {"brightness_step_pct": -7}), ("turn_on", {"hs_color": [211.3, 47.25]}),
                  ("turn_on", {"color_temp_kelvin": 3111, "brightness_pct": 40}),
                  ("turn_on", {"rgb_color": [255, 120, 7]}), ("turn_off", {}), ("toggle", {})],
        "switch": [("turn_on", {}), ("turn_off", {}), ("toggle", {})],
        "button": [("press", {})],
        "cover": [("open_cover", {}), ("close_cover", {}), ("stop_cover", {}), ("set_cover_position", {"position": 37}),
                  ("toggle", {}), ("open_cover_tilt", {}), ("close_cover_tilt", {}), ("stop_cover_tilt", {}),
                  ("set_cover_tilt_position", {"tilt_position": 30}), ("toggle_cover_tilt", {})],
        "lock": [("lock", {}), ("unlock", {}), ("open", {})],
        "humidifier": [("turn_on", {}), ("turn_off", {}), ("toggle", {}), ("set_humidity", {"humidity": 45}),
                       ("set_humidity", {"humidity": 101}),
                       *(("set_mode", {"mode": m}) for m in a.get("available_modes") or [])],
        "select": [("select_option", {"option": o}) for o in [*(a.get("options") or []), "none of them"]],
        "media_player": [("turn_off", {}), ("turn_on", {}), ("media_play", {}), ("media_pause", {}),
                         ("media_play_pause", {}), ("media_stop", {}), ("toggle", {}),
                         *(("select_source", {"source": o}) for o in [*(a.get("source_list") or []), "none of them"])],
    }.get(domain, [])


def push_of(c):
    """Another value for a characteristic."""
    kind = str(plain(c.format))
    if kind == "bool":
        return not c.value
    if kind not in ("int", "uint8", "uint16", "uint32", "uint64", "float") or c.value is None:
        return None
    if c.valid_values:
        return next((v for v in c.valid_values if v != c.value), None)
    low, high = c.minValue, c.maxValue
    step = 3 if kind != "float" else 3.217
    if high is not None and high - (low or 0) <= 5:
        step = 1
    elif kind == "uint8" and high is None:
        # Most are of a few states: one there is no state for is an error.
        step, high = 1, 1
    up = c.value + step
    return up if high is None or up <= high else (low or 0)


SERVICES = (
    # The name, what the TXT record says, the addresses, the port.
    ("Lamp", {"id": "02:00:5E:10:00:01", "md": "Lamp1,1", "c#": "3", "s#": "1", "sf": "1", "ci": "5", "ff": "0"},
     ["192.0.2.7"], 5001),
    ("Desk. Lamp (2)", {"ID": "02:00:5e:10:00:02", "MD": "Lamp1,1", "SF": "1", "CI": "5", "FF": "1"},
     ["192.0.2.8", "169.254.1.2", "2001:db8::8", "fe80::1"], 5002),
    ("Ours", {"id": "02:00:5E:10:00:03", "sf": "0", "ci": "2"}, ["192.0.2.9"], 5003),
    ("Says little", {"id": "02:00:5E:10:00:04"}, ["192.0.2.10"], 5004),
    ("No id", {"md": "Lamp1,1", "sf": "1"}, ["192.0.2.11"], 5005),
    ("No number", {"id": "02:00:5E:10:00:05", "sf": "one"}, ["192.0.2.12"], 5006),
    ("No address", {"id": "02:00:5E:10:00:06", "sf": "1"}, ["169.254.1.3"], 5007),
    ("Lamp", {"id": "02:00:5E:10:00:07", "sf": "3", "ci": "2"}, ["192.0.2.13"], 5008),
    ("Six", {"id": "02:00:5E:10:00:08", "sf": "1", "ff": "3", "ci": "17"}, ["2001:db8::9"], 5009),
    *((f"Of kind {n}", {"id": f"02:00:5E:10:01:{n:02X}", "sf": "1", "ci": str(n)}, ["192.0.2.14"], 6000 + n)
      for n in (*range(0, 41), 63, 64, 65)),
)


async def flows():
    """The config flow, with accessories that say this and that."""
    import socket

    from aiohomekit.characteristic_cache import CharacteristicCacheMemory
    from aiohomekit.controller.ip.discovery import IpDiscovery
    from aiohomekit.controller.ip.pairing import IpPairing
    from aiohomekit.exceptions import AccessoryDisconnectedError, AccessoryNotFoundError
    from aiohomekit.model import Accessories, AccessoriesState
    from aiohomekit.protocol.tlv import TLV
    from aiohomekit.zeroconf import HomeKitService
    from homeassistant.helpers import config_validation as cv
    import voluptuous_serialize
    from zeroconf.asyncio import AsyncServiceInfo

    hass = await started()
    base = "homeassistant.components.homekit_controller"
    kind = "_hap._tcp.local."

    def described(name, text, addresses, port):
        packed = [socket.inet_pton(socket.AF_INET6 if ":" in a else socket.AF_INET, a) for a in addresses]
        info = AsyncServiceInfo(kind, f"{name}.{kind}", addresses=packed, port=port, properties=text, server="a.local.")
        try:
            return HomeKitService.from_service_info(info)
        except ValueError:
            return None

    class Wire:
        """Answers as asked to, and else as an accessory that can be paired."""

        def __init__(self, replies):
            self.replies, self.accessory, self.asked = list(replies), Setup(), []

        async def ensure_connection(self):
            pass

        async def close(self):
            pass

        async def post_tlv(self, target, body, expected=None):
            assert target == "/pair-setup"
            sent = bytes(TLV.encode_list(body))
            state = dict(TLV.decode_bytes(sent))[TLV.kTLVType_State][0]
            self.asked.append(state)
            reply = self.replies.pop(0) if self.replies else None
            if reply == "gone":
                raise AccessoryDisconnectedError("Connection closed")
            real = self.accessory.answer(sent) if state != 1 else None
            if state == 1:
                self.accessory = Setup()
                real = self.accessory.answer(sent)
            return TLV.decode_bytes(real if reply is None else bytes.fromhex(reply), expected=expected)

    class Controller:
        def __init__(self, services, wire):
            self.pairings, self._char_cache = {}, CharacteristicCacheMemory()
            self.found = {}
            for service in filter(None, services):
                self.found[service.id] = IpDiscovery(self, service)
                self.found[service.id].connection = wire

        async def async_discover(self):
            for discovery in self.found.values():
                yield discovery

        async def async_find(self, device_id):
            if device_id not in self.found:
                raise AccessoryNotFoundError(f"Accessory with device id {device_id} not found")
            return self.found[device_id]

    async def listed(self):
        kinds = [{"iid": 2, "type": "23", "format": "string", "perms": ["pr"], "value": "The Lamp"}]
        accessories = [{"aid": 1, "services": [{"iid": 1, "type": "3E", "characteristics": kinds}]}]
        self._accessories_state = AccessoriesState(Accessories.from_list(accessories), 0)
        return accessories

    def told(result):
        out = {k: result[k] for k in ("step_id", "reason", "errors", "description_placeholders", "title") if k in result}
        out["type"] = plain(result["type"])
        if out["type"] == "form":
            schema = result["data_schema"]
            out["data_schema"] = [] if schema is None else voluptuous_serialize.convert(
                schema, custom_serializer=cv.custom_serializer)
        if out["type"] == "create_entry":
            entry = result["result"]
            data = dict(entry.data)
            for made_up in ("iOSPairingId", "iOSDeviceLTSK", "iOSDeviceLTPK"):
                data[made_up] = len(data[made_up])
            out |= {"data": data, "unique_id": entry.unique_id}
        return json.loads(json.dumps(out))

    async def play(services, replies, inputs):
        wire = Wire(replies)
        controller = Controller(services, wire)
        with (
            # HAP-python hashes a number without its leading zeros, and one
            # of 256 has some.
            mock.patch("aiohomekit.crypto.srp.Srp.generate_private_key",
                       staticmethod(lambda: int.from_bytes(bytes(range(100, 116)), "big"))),
            mock.patch(f"{base}.config_flow.async_get_controller", mock.AsyncMock(return_value=controller)),
            mock.patch(f"{base}.async_setup", return_value=True),
            mock.patch(f"{base}.async_setup_entry", return_value=True),
            mock.patch(f"{base}.async_unload_entry", return_value=True),
            mock.patch(f"{base}.async_remove_entry", return_value=None),
            mock.patch.object(IpPairing, "list_accessories_and_characteristics", listed),
        ):
            result = await hass.config_entries.flow.async_init("homekit_controller", context={"source": "user"})
            results = [told(result)]
            for given in inputs:
                if results[-1]["type"] != "form":
                    break
                result = await hass.config_entries.flow.async_configure(result["flow_id"], given)
                results.append(told(result))
            if results[-1]["type"] == "form":
                hass.config_entries.flow.async_abort(result["flow_id"])
            for entry in hass.config_entries.async_entries("homekit_controller"):
                await hass.config_entries.async_remove(entry.entry_id)
            await hass.async_block_till_done()
        return {"replies": list(replies), "inputs": inputs, "results": results, "asked": wire.asked}

    parsed = []
    for service in SERVICES:
        made = described(*service)
        parsed.append(made and {
            "id": made.id, "name": made.name, "addresses": made.addresses, "port": made.port,
            "config_num": made.config_num, "category": int(made.category), "status": int(made.status_flags),
            "features": int(made.feature_flags),
        })
    choice = await play([described(*s) for s in SERVICES], [], [])
    nothing = await play([described(*s) for s in SERVICES if s[0] == "Ours"], [], [])

    pick, code = {"device": "Lamp"}, {"pairing_code": Setup.PIN}
    errors = [bytes([6, 1, 2, 7, 1, n]).hex() for n in range(1, 9)]
    cases = [
        ([], [pick, code]),
        ([], [pick, {"pairing_code": " 03145154 "}]),
        ([], [pick, {"pairing_code": "0314-5154"}, {"pairing_code": "031-45-15"}, code]),
        ([], [pick, {"pairing_code": "123-45-678"}, code]),
        ([], [pick, {"pairing_code": "111-11-111"}, {"pairing_code": "111-11-111", "allow_insecure_setup_codes": True}]),
        ([], [pick, {"pairing_code": "031-45-155"}, code]),
        # What it says to the first message.
        *(([reply], [pick, code]) for reply in errors),
        *(([reply], [pick, {}, code]) for reply in (errors[5], errors[4], "06")),
        *(([reply], [pick]) for reply in (
            "", "06", "0601", "060502", "060103", "060102", "0601020201aa", "0601020301aa", "070102", "ff00", "gone")),
        # And to the others.
        *(([None, bytes([6, 1, 4, 7, 1, n]).hex()], [pick, code, code]) for n in range(1, 9)),
        *(([None, reply], [pick, code]) for reply in (
            "", "06", "0601", "060104", "060102", "0601040402aabb", "070102", "gone")),
        *(([None, None, bytes([6, 1, 6, 7, 1, n]).hex()], [pick, code]) for n in (2, 4, 7)),
        *(([None, None, reply], [pick, code]) for reply in ("", "060106", "0601060502aabb", "gone")),
        # Trying again fails as well.
        ([None, errors[1], errors[0]], [pick, code, code]),
        ([None, bytes([6, 1, 4, 7, 1, 2]).hex(), errors[6]], [pick, code, {}, code]),
        ([None, bytes([6, 1, 4, 7, 1, 2]).hex(), errors[2]], [pick, code, code]),
        ([errors[2], errors[2]], [pick, code, code]),
    ]
    lamp = [described(*SERVICES[0])]
    played = [await play(lamp, *case) for case in cases]
    write(OUT / "flow.json", {
        "services": [list(s) for s in SERVICES], "parsed": parsed, "choice": choice["results"][0],
        "nothing": nothing["results"][0], "cases": played,
    })


def made_up():
    """A bridge and what is behind it as that changes, step by step."""
    def c(iid, kind, form, perms, value=None, **more):
        return {"iid": iid, "type": kind, "format": form, "perms": perms,
                **({} if value is None else {"value": value}), **more}

    def info(name, version="1.0"):
        return {"iid": 1, "type": "3E", "characteristics": [
            c(2, "14", "bool", ["pw"]), c(3, "23", "string", ["pr"], name), c(4, "20", "string", ["pr"], "Maker"),
            c(5, "21", "string", ["pr"], "Model"), c(6, "30", "string", ["pr"], f"{name}-1"),
            c(7, "52", "string", ["pr"], version)]}

    def outlet(on):
        return {"iid": 10, "type": "47", "characteristics": [
            c(11, "25", "bool", ["pr", "pw", "ev"], on), c(12, "26", "bool", ["pr", "ev"], True)]}

    def lamp(*more):
        return {"iid": 10, "type": "43", "characteristics": [c(11, "25", "bool", ["pr", "pw", "ev"], True), *more]}

    motion = {"iid": 20, "type": "85", "characteristics": [c(21, "22", "bool", ["pr", "ev"], True)]}
    button = {"iid": 30, "type": "89", "characteristics": [
        c(31, "73", "uint8", ["pr", "ev"], **{"valid-values": [0, 1]})]}
    bright = c(12, "8", "int", ["pr", "pw", "ev"], 40, minValue=0, maxValue=100, minStep=1)
    bridge = {"aid": 1, "services": [info("Bridge")]}

    def plug(on, *more, version="1.0"):
        return {"aid": 7, "services": [info("Plug", version), outlet(on), *more]}

    def light(*more):
        return {"aid": 8, "services": [info("Lamp"), lamp(*more)]}

    return [
        ("a plug behind a bridge", [bridge, plug(False)]),
        ("the plug gets a motion sensor, a button and other firmware, and a lamp comes",
         [bridge, plug(True, motion, button, version="1.1"), light()]),
        ("the lamp can be dimmed", [bridge, plug(True, motion, button, version="1.1"), light(bright)]),
        ("the motion sensor goes", [bridge, plug(True, button, version="1.1"), light(bright)]),
        ("the lamp goes", [bridge, plug(True, button, version="1.1")]),
        ("the lamp is back", [bridge, plug(True, button, version="1.1"), light(bright)]),
    ]


async def changes():
    """An accessory that says that what it has changed, and the removal of
    devices that are no longer there."""
    import logging

    from aiohomekit.model import Accessories, AccessoriesState
    from aiohomekit.testing import FakeController, FakeDescription
    from homeassistant.auth.models import User
    from homeassistant.components import websocket_api
    from homeassistant.components.config import device_registry as commands
    from homeassistant.config_entries import ConfigEntry
    from homeassistant.helpers import device_registry as dr, entity_registry as er

    hass = await started()
    controller = FakeController()
    base = "homeassistant.components.homekit_controller"
    ereg, dreg = er.async_get(hass), dr.async_get(hass)
    websocket_api.async_register_command(hass, commands.websocket_remove_config_entry_from_device)
    replies = []
    user = mock.MagicMock(spec=User, is_admin=True)
    user.name = "Test"
    connection = websocket_api.ActiveConnection(logging.getLogger("ws"), hass, replies.append, user, mock.MagicMock(), None)

    def names():
        return {d.id: sorted(d.identifiers)[0][1] for d in dreg.devices.values()}

    async def removes(device, entry):
        """Removes a device, by its name, from an entry."""
        ids = {v: k for k, v in names().items()}
        connection.async_handle({
            "id": len(replies) + 1, "type": "config/device_registry/remove_config_entry",
            "config_entry_id": entry, "device_id": ids.get(device, device)})
        await hass.async_block_till_done()
        reply = replies[-1]
        reply = json.loads(reply) if isinstance(reply, (bytes, str)) else json.loads(json.dumps(reply))
        return {"device": device, "entry": "entry" if entry == ours_.entry_id else entry,
                "success": reply["success"], "error": reply.get("error"),
                "result": reply.get("result"), "devices": sorted(names().values())}

    def entry_of(domain):
        return ConfigEntry(
            domain=domain, title=domain, version=1, minor_version=1, source="user",
            data={"AccessoryPairingID": PAIRING}, options={}, unique_id=PAIRING, discovery_keys={},
            subentries_data=None)

    steps, removals = [], []
    with (
        mock.patch(f"{base}.utils.Controller", return_value=controller),
        mock.patch(f"{base}.utils.zeroconf.async_get_async_instance", mock.AsyncMock()),
        mock.patch(f"{base}.utils.bluetooth.async_get_scanner"),
        mock.patch(f"{base}.connection.SUBSCRIBE_COOLDOWN", 0),
    ):
        said = made_up()
        pairing = await controller.add_paired_device(Accessories.from_list(copy.deepcopy(said[0][1])), PAIRING)
        ours_ = entry_of("homekit_controller")
        await hass.config_entries.async_add(ours_)
        await hass.async_block_till_done()
        assert plain(ours_.state) == "loaded"
        for number, (what, accessories) in enumerate(said):
            if number:
                listed = Accessories.from_list(copy.deepcopy(accessories))
                pairing._accessories_state = AccessoriesState(listed, number)
                pairing._async_description_update(FakeDescription(config_num=number + 1))
                await hass.async_block_till_done()
                await asyncio.sleep(0.05)
                await hass.async_block_till_done()
            steps.append({
                "what": what, "accessories": accessories,
                "states": timeless({s.entity_id: {"state": s.state, "attributes": json.loads(json.dumps(dict(s.attributes)))}
                                    for s in hass.states.async_all() if ours(s.entity_id)}),
                "entities": {e.entity_id: e.unique_id for e in ereg.entities.values() if ours(e.entity_id)},
                "devices": {sorted(d.identifiers)[0][1]: d.sw_version for d in dreg.devices.values()},
            })
            if what == "the lamp goes":
                entry = ours_.entry_id
                other = entry_of("sun")
                hass.config_entries._entries[other.entry_id] = other
                can = [ours_.supports_remove_device, other.supports_remove_device]
                assert can == [True, None], can
                plug, lamp = f"{PAIRING}:aid:7", f"{PAIRING}:aid:8"
                for device, of in ((plug, entry), (f"{PAIRING}:aid:1", entry), ("nothing", entry), (lamp, "nobody"),
                                   (lamp, other.entry_id), (lamp, entry), (lamp, entry)):
                    done = await removes(device, of)
                    if done["entry"] == other.entry_id:
                        done["entry"] = "other"
                    removals.append(done)
                del hass.config_entries._entries[other.entry_id]
        assert await hass.config_entries.async_unload(ours_.entry_id)
    await hass.async_stop(force=True)
    write(OUT / "changes.json", {"steps": steps, "removals": removals})


async def run(name, accessories):
    from aiohomekit.model import Accessories
    from aiohomekit.model.characteristics import CharacteristicsTypes
    from aiohomekit.model.characteristics.const import InputEventValues
    from aiohomekit.testing import FakeController
    from aiohomekit.utils import clamp_enum_to_char
    import homeassistant.components.homekit_controller.connection  # noqa: F401 (patched below)
    from homeassistant.config_entries import ConfigEntry
    from homeassistant.helpers import device_registry as dr, entity_registry as er

    hass = await started()
    controller = FakeController()
    base = "homeassistant.components.homekit_controller"
    with (
        mock.patch(f"{base}.utils.Controller", return_value=controller),
        mock.patch(f"{base}.utils.zeroconf.async_get_async_instance", mock.AsyncMock()),
        mock.patch(f"{base}.utils.bluetooth.async_get_scanner"),
        mock.patch(f"{base}.connection.SUBSCRIBE_COOLDOWN", 0),
    ):
        listed = Accessories.from_list(copy.deepcopy(accessories))
        pairing = await controller.add_paired_device(listed, PAIRING)
        puts = []
        put = pairing.put_characteristics

        async def recorded(values):
            values = [list(v) for v in values]
            puts.append(values)
            return await put(values)

        pairing.put_characteristics = recorded
        entry = ConfigEntry(
            domain="homekit_controller", title=name, version=1, minor_version=1, source="user",
            data={"AccessoryPairingID": PAIRING}, options={}, unique_id=PAIRING, discovery_keys={},
            subentries_data=None,
        )
        await hass.config_entries.async_add(entry)
        await hass.async_block_till_done()
        await asyncio.sleep(0.05)
        await hass.async_block_till_done()
        assert plain(entry.state) == "loaded", (name, entry.state)

        def states():
            return {s.entity_id: {"state": s.state, "attributes": json.loads(json.dumps(dict(s.attributes)))}
                    for s in hass.states.async_all() if ours(s.entity_id)}

        def since(was):
            return timeless({k: v for k, v in states().items() if was.get(k) != v})

        ereg, dreg = er.async_get(hass), dr.async_get(hass)
        keep = ("entity_id", "unique_id", "platform", "original_name", "object_id_base", "translation_key",
                "original_device_class", "original_icon", "entity_category", "capabilities", "options",
                "supported_features", "unit_of_measurement", "has_entity_name", "disabled_by")
        ids = {d.id: sorted(d.identifiers)[0][1] for d in dreg.devices.values()}
        entities = [
            {k: plain(getattr(e, k)) for k in keep} | {"device": ids.get(e.device_id)}
            for e in sorted(ereg.entities.values(), key=lambda e: (e.entity_id, e.unique_id))
            if ours(e.entity_id)
        ]
        devices = sorted(
            ({"identifiers": sorted(list(i) for i in d.identifiers), "manufacturer": d.manufacturer,
              "model": d.model, "name": d.name, "sw_version": d.sw_version, "hw_version": d.hw_version,
              "serial_number": d.serial_number, "via": ids.get(d.via_device_id)}
             for d in dreg.devices.values()),
            key=lambda d: d["identifiers"],
        )
        first = states()

        pushes = []
        for accessory in listed:
            for service in accessory.services:
                for c in service.characteristics:
                    if "ev" not in c.perms or c.type == CharacteristicsTypes.BUTTON_EVENT:
                        continue
                    if c.type == CharacteristicsTypes.INPUT_EVENT:
                        values = [plain(v) for v in sorted(clamp_enum_to_char(InputEventValues, c))]
                    else:
                        values = [push_of(c)]
                    for value in values:
                        if value is None:
                            continue
                        was = states()
                        pairing.testing.update_aid_iid([(accessory.aid, c.iid, value)])
                        await hass.async_block_till_done()
                        pushes.append({"push": [accessory.aid, c.iid, value], "states": since(was)})
        if shown := [p for p in pushes if p["states"]]:
            aid, iid, _ = shown[0]["push"]
            for code in (-70402, 0):
                was = states()
                pairing.testing.set_aid_iid_status([(aid, iid, code)])
                await hass.async_block_till_done()
                pushes.append({"push": [aid, iid, None, code], "states": since(was)})

        # What the rows can do as it is now, where that isn't as at first.
        def capabilities():
            was = {e["entity_id"]: e["capabilities"] for e in entities}
            now = {e.entity_id: plain(json.loads(json.dumps(e.capabilities))) for e in ereg.entities.values()}
            return {k: now[k] for k in was if now[k] != json.loads(json.dumps(was[k]))}

        changed = [capabilities()]
        calls = []
        for entity_id in sorted(first):
            domain = entity_id.split(".")[0]
            for service, data in asks_of(domain, first[entity_id]["attributes"]):
                puts.clear()
                was, error, said = states(), None, None
                try:
                    await hass.services.async_call(domain, service, {"entity_id": entity_id, **data}, blocking=True)
                except Exception as e:  # noqa: BLE001 (a ValueError of an integration is an answer too)
                    error = type(e).__name__
                    said = getattr(e, "translation_placeholders", None)
                await hass.async_block_till_done()
                new = {} if domain == "button" else since(was)
                calls.append({"call": [domain, service, {"entity_id": entity_id, **data}],
                              "puts": copy.deepcopy(puts), "error": error, "states": new}
                             | ({"placeholders": said} if said else {}))
        changed.append(capabilities())

        # The user names the first device, and takes the name back.
        renames = []
        device = dreg.async_get_device(identifiers={tuple(devices[0]["identifiers"][0])})
        for new in ("Den Thing", None):
            was = states()
            dreg.async_update_device(device.id, name_by_user=new)
            await hass.async_block_till_done()
            renames.append({"name": new, "states": since(was), "names": {
                e.entity_id: e.name for e in ereg.entities.values() if ours(e.entity_id)}})
        assert await hass.config_entries.async_unload(entry.entry_id)
    await hass.async_stop(force=True)
    return {"accessories": accessories, "states": first, "entities": entities, "devices": devices,
            "pushes": pushes, "calls": calls, "changed": changed, "renames": renames}


def compact(data):
    """One line per entry of a list or object, so that a change can be read."""
    def one(v):
        return json.dumps(v, sort_keys=True, ensure_ascii=False, separators=(",", ":"))

    out = []
    for key, value in sorted(data.items()):
        if isinstance(value, dict):
            lines = ",\n".join(f"{one(k)}:{one(v)}" for k, v in sorted(value.items()))
            out.append(f"{one(key)}:{{\n{lines}\n}}")
        else:
            lines = ",\n".join(one(v) for v in value)
            out.append(f"{one(key)}:[\n{lines}\n]")
    return "{" + ",\n".join(out) + "}\n"


def main():
    check_versions()
    args = sys.argv[1:]
    everything = pathlib.Path(args.pop(args.index("--all") + 1)) if "--all" in args else None
    args = [a for a in args if a != "--all"]
    if not everything:
        characteristics()
        verify()
        model()
        setup()
        asyncio.run(flows())
        asyncio.run(changes())
    if not args:
        return
    out = everything or OUT
    out.mkdir(parents=True, exist_ok=True)
    paths = [p for p in sorted(pathlib.Path(args[0]).glob("*.json")) if everything or p.stem in COMMITTED]
    with concurrent.futures.ProcessPoolExecutor(4) as pool:
        list(pool.map(one_fixture, paths, [out] * len(paths)))


def one_fixture(path, out):
    data = asyncio.run(run(path.stem, json.loads(path.read_text())))
    (out / path.name).write_text(compact(data))
    print(f"wrote {out / path.name}", flush=True)


if __name__ == "__main__":
    main()
