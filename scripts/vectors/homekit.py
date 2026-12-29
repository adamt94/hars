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
  types and replies below.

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
