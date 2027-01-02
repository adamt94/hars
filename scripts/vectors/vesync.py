"""Vectors for the `vesync` integration, from Home Assistant 2026.6.1.

    python -I scripts/vectors/vesync.py
    cargo test -p ha-integrations vesync

Needs homeassistant==2026.6.1 and pyvesync==3.4.2. Boots HA's core in a
temporary directory and adds VeSync through HA's own config flow. Only
VeSync's cloud is faked, by a server on 127.0.0.1 whose replies follow
pyvesync's sanitised test data, with made-up ids. Writes to
`crates/ha-integrations/src/vesync/vectors/`:

- setup.json: the flow's results, every request sent until the entry was
  loaded, and the registry rows and states HA then had;
- commands.json: for each starting state, each service call with the
  requests it sent, the error HA raised and the states it changed;
- codes.json: how pyvesync classifies each error code it knows, and its
  message without and with one from VeSync ("why").

and, beside that directory, errors.txt: pyvesync's text for each code, which
hars's messages are made of.

Kept to what hars runs: the fan, sensor and switch entities. Trace, terminal
and mobile ids are written as placeholders. Running it again changes nothing.
"""

import asyncio
import json
import re
import tempfile
from importlib.metadata import version
from pathlib import Path

from aiohttp import ThreadedResolver, web
from homeassistant import bootstrap, config_entries, core, loader
from homeassistant.const import __version__
from homeassistant.helpers import aiohttp_client, device_registry, entity_registry
from homeassistant.setup import async_setup_component
from pyvesync import const, vesync
from pyvesync.utils.errors import ErrorCodes

assert __version__ == "2026.6.1"
assert version("pyvesync") == "3.4.2"

OUT = Path(__file__).resolve().parents[2] / "crates/ha-integrations/src/vesync/vectors"
LOGIN = {"username": "user@example.com", "password": "fake-password"}
PLATFORMS = ("fan", "sensor", "switch")
OFFLINE = {"code": -11300030, "msg": "device offline", "traceId": "0"}


def core_details(**changes):
    return {
        "enabled": True,
        "filter_life": 80,
        "mode": "manual",
        "level": 1,
        "air_quality": 1,
        "air_quality_value": 3,
        "display": True,
        "child_lock": False,
        "configuration": {
            "display": True,
            "display_forever": True,
            "auto_preference": {"type": "default", "room_size": 0},
        },
        "extension": {"schedule_count": 0, "timer_remain": 0},
        "device_error_code": 0,
        **changes,
    }


NIGHT_LIGHT = core_details(night_light="dim", mode="sleep", level=0)
del NIGHT_LIGHT["air_quality"], NIGHT_LIGHT["air_quality_value"]
# cid: (model, name, status)
DEVICES = {
    "fake-600s": ("LAP-C601S-WEU", "Bedroom purifier", core_details()),
    "fake-200s": ("Core200S", "Nursery", NIGHT_LIGHT),
    "fake-300s": ("LAP-C302S-WUSB", "Garage", None),
}
STATES = {
    "manual": core_details(),
    "top_speed": core_details(level=4, child_lock=True, air_quality=3),
    "auto": core_details(mode="auto", level=2, air_quality=4, air_quality_value=90),
    "sleep": core_details(
        mode="sleep",
        level=0,
        display=False,
        configuration={"display": False, "display_forever": False},
    ),
    "off": core_details(enabled=False, level=0, filter_life=0, air_quality=0),
    "offline": None,
}
FAN = "fan.bedroom_purifier"
CALLS = [
    ("fan", "turn_on", {}),
    ("fan", "turn_on", {"percentage": 50}),
    ("fan", "turn_on", {"preset_mode": "auto"}),
    ("fan", "turn_off", {}),
    *(("fan", "set_percentage", {"percentage": p}) for p in (0, 1, 25, 26, 75, 100)),
    ("fan", "set_preset_mode", {"preset_mode": "auto"}),
    ("fan", "set_preset_mode", {"preset_mode": "sleep"}),
    ("fan", "set_preset_mode", {"preset_mode": "turbo"}),
    *(
        ("switch", service, {"entity_id": f"switch.bedroom_purifier_{key}"})
        for key in ("display", "child_lock")
        for service in ("turn_on", "turn_off")
    ),
]


class Cloud:
    """VeSync's two regions, each under its own path."""

    def __init__(self):
        self.details = {cid: device[2] for cid, device in DEVICES.items()}
        self.seen = []
        self.refuse = False

    async def handle(self, request):
        region, path = request.match_info["region"], request.match_info["path"]
        body = await request.json()
        self.seen.append(
            {
                "region": region,
                "path": f"/{path}",
                "content_type": request.headers["Content-Type"],
                "body": body,
            }
        )
        return web.json_response(self.reply(region, path, body))

    def reply(self, region, path, body):
        def ok(result):
            return {"code": 0, "msg": "ok", "traceId": "0", "result": result}

        if path.endswith("authByPWDOrOTM"):
            if self.refuse:
                return {"code": -11201022, "msg": "wrong", "traceId": "0", "result": None}
            return ok({"accountID": "fake-account", "authorizeCode": "fake-code"})
        if path.endswith("loginByAuthorizeCode4Vesync"):
            # A British account: the first region asked sends it to the other.
            result = {
                "accountID": "fake-account",
                "acceptLanguage": "en",
                "countryCode": "GB",
                "token": "fake-token",
                "bizToken": "fake-biz",
                "currentRegion": "EU",
            }
            if region == "us":
                return {**ok(result), "code": -11260022, "msg": "cross region"}
            return ok(result)
        if path.endswith("/devices"):
            return ok(
                {
                    "total": len(DEVICES),
                    "pageSize": 100,
                    "pageNo": 1,
                    "list": [
                        {
                            "deviceRegion": "EU",
                            "isOwner": True,
                            "deviceName": name,
                            "cid": cid,
                            "connectionType": "WiFi+BTOnboarding+BTNotify",
                            "deviceType": model,
                            "type": "wifi-air",
                            "configModule": f"module-{cid}",
                            "uuid": f"uuid-{cid}",
                            "macID": "02:00:00:00:00:01",
                            "deviceStatus": "on",
                            "connectionStatus": "online" if details else "offline",
                        }
                        for cid, (model, name, details) in DEVICES.items()
                    ],
                }
            )
        if path.endswith("getFirmwareUpdateInfoList"):
            return ok(
                {
                    "cidFwInfoList": [
                        {
                            "deviceCid": cid,
                            "deviceName": DEVICES[cid][1],
                            "code": 0,
                            "msg": None,
                            "firmUpdateInfos": [
                                {
                                    "currentVersion": "1.0.16",
                                    "latestVersion": "1.0.17",
                                    "releaseNotes": "",
                                    "pluginName": "mainFw",
                                    "isMainFw": True,
                                }
                            ],
                        }
                        for cid in body["cidList"]
                    ]
                }
            )
        if body["payload"]["method"] == "getPurifierStatus":
            details = self.details[body["cid"]]
            return ok({"code": 0, "traceId": "0", "result": details}) if details else OFFLINE
        return OFFLINE if self.refuse else ok({"code": 0, "traceId": "0", "result": {}})


def plain(value):
    return json.loads(json.dumps(value, default=str))


def requests(cloud):
    """What was sent, with what differs from run to run replaced. Devices are
    asked side by side, so those requests are sorted, and HA's second round of
    them (`update_before_add`) is left out."""
    out = []
    for request in cloud.seen:
        body = dict(request["body"])
        for key in ("traceId", "terminalId", "mobileId"):
            if key in body:
                assert re.fullmatch(r"(APP)?\w+(-\d{5})?", body[key]), body[key]
                body[key] = f"<{key}>"
        if "cidList" in body:
            body["cidList"] = sorted(body["cidList"])
        if (request := {**request, "body": body}) not in out:
            out.append(request)
    cloud.seen.clear()
    asked = [r for r in out if "payload" in r["body"]]
    at = out.index(asked[0]) if asked else 0
    rest = [r for r in out if r not in asked]
    return rest[:at] + sorted(asked, key=lambda r: r["body"]["cid"]) + rest[at:]


def states(hass):
    return {
        s.entity_id: {"state": s.state, "attributes": plain(dict(s.attributes))}
        for s in sorted(hass.states.async_all(PLATFORMS), key=lambda s: s.entity_id)
    }


def rows(hass):
    entities = entity_registry.async_get(hass).entities.values()
    devices = device_registry.async_get(hass)
    fields = (
        "entity_id unique_id capabilities entity_category has_entity_name options "
        "original_device_class original_icon original_name supported_features "
        "translation_key unit_of_measurement"
    ).split()
    return {
        "entities": [
            plain({f: getattr(e, f) for f in fields})
            | {"device": next(iter(devices.async_get(e.device_id).identifiers))[1]}
            for e in sorted(entities, key=lambda e: e.entity_id)
            if e.domain in PLATFORMS
        ],
        "devices": [
            plain(
                {
                    "identifiers": [list(i) for i in d.identifiers],
                    **{
                        f: getattr(d, f)
                        for f in ("manufacturer", "model", "name", "sw_version")
                    },
                }
            )
            for d in sorted(devices.devices.values(), key=lambda d: d.name)
        ],
    }


async def boot(folder):
    # HA's own looks names up with mDNS too, which would use the network.
    resolver = ThreadedResolver()
    resolver.real_close = resolver.close
    aiohttp_client._async_make_resolver = lambda _: resolver
    hass = core.HomeAssistant(folder)
    hass.config.skip_pip = True
    await hass.config.async_set_time_zone("Europe/London")
    loader.async_setup(hass)
    hass.config_entries = config_entries.ConfigEntries(hass, {})
    await bootstrap.async_load_base_functionality(hass)
    hass.set_state(core.CoreState.running)
    assert await async_setup_component(hass, "homeassistant", {})
    return hass


def flow_result(result):
    keys = ("type", "step_id", "errors", "title", "data", "version", "minor_version")
    return plain({key: result[key] for key in keys if key in result})


async def main():
    OUT.mkdir(exist_ok=True)
    cloud = Cloud()
    app = web.Application()
    app.router.add_post("/{region}/{path:.*}", cloud.handle)
    runner = web.AppRunner(app)
    await runner.setup()
    site = web.TCPSite(runner, "127.0.0.1", 0)
    await site.start()
    port = runner.addresses[0][1]
    for region in ("us", "eu"):
        vesync.REGION_API_MAP[region.upper()] = f"http://127.0.0.1:{port}/{region}"

    with tempfile.TemporaryDirectory() as folder:
        hass = await boot(folder)
        flows = hass.config_entries.flow
        shown = await flows.async_init("vesync", context={"source": "user"})
        cloud.refuse = True
        refused = await flows.async_configure(shown["flow_id"], LOGIN)
        refused_requests = requests(cloud)
        cloud.refuse = False
        created = await flows.async_configure(shown["flow_id"], LOGIN)
        await hass.async_block_till_done()
        (entry,) = hass.config_entries.async_entries("vesync")
        assert entry.state is config_entries.ConfigEntryState.LOADED, entry.state
        setup = {
            "shown": flow_result(shown),
            "refused": flow_result(refused),
            "refused_requests": refused_requests,
            "created": flow_result(created),
            "unique_id": entry.unique_id,
            "requests": requests(cloud),
            "details": dict(cloud.details),
            **rows(hass),
            "states": states(hass),
        }
        again = await flows.async_init("vesync", context={"source": "user"})
        again = await flows.async_configure(again["flow_id"], LOGIN)
        setup["again"] = plain({k: again[k] for k in ("type", "reason")})

        coordinator = entry.runtime_data
        commands = []

        async def start(name):
            cloud.details["fake-600s"] = STATES[name]
            await coordinator.async_refresh()
            await hass.async_block_till_done()
            cloud.seen.clear()

        polled = {}
        for name, details in STATES.items():
            await start(name)
            polled[name] = {"details": details, "states": states(hass)}
        for name in ("manual", "auto", "sleep", "off"):
            for refuse in (False, True):
                for domain, service, data in CALLS:
                    await start(name)
                    data = {"entity_id": FAN, **data}
                    cloud.refuse = refuse
                    error = None
                    try:
                        await hass.services.async_call(domain, service, data, blocking=True)
                    except Exception as e:  # noqa: BLE001
                        error = {"kind": type(e).__name__, "message": str(e)}
                    await hass.async_block_till_done()
                    cloud.refuse = False
                    before = polled[name]["states"]
                    after = {k: v for k, v in states(hass).items() if v != before[k]}
                    commands.append(
                        {
                            "start": name,
                            "refuse": refuse,
                            "call": f"{domain}.{service}",
                            "data": data,
                            "requests": [
                                [r["region"], r["path"], r["body"]["cid"], r["body"]["payload"]]
                                for r in cloud.seen
                            ],
                            "error": error,
                            "changed": after,
                        }
                    )
        await hass.async_stop(force=True)
    await runner.cleanup()

    codes = {}
    for known in ErrorCodes.errors:
        for code in {int(known), int(known) - 22}:
            info = ErrorCodes.get_error_info(code)
            said = ErrorCodes.get_error_info(code, "why").message
            codes[str(code)] = [
                str(info.error_type),
                info.device_online,
                info.message,
                said,
            ]
    # A code without its own text has that of its thousands.
    texts = {int(code): info.message for code, info in ErrorCodes.errors.items()}
    errors = [
        f"{code} {text}\n"
        for code, text in sorted(texts.items())
        if code == (base := int(code / 1000) * 1000) or texts.get(base) != text
    ]
    (OUT.parent / "errors.txt").write_text("".join(errors))
    files = {"setup": setup, "commands": {"polled": polled, "calls": commands}, "codes": codes}
    for name, value in files.items():
        value = plain(value)
        text = json.dumps(value, ensure_ascii=False, indent=1)
        if name == "commands":
            lines = ",\n".join(json.dumps(c, ensure_ascii=False) for c in value["calls"])
            states_ = json.dumps(value["polled"], ensure_ascii=False)
            text = f'{{"polled": {states_},\n"calls": [\n{lines}\n]}}'
        if name == "codes":
            text = json.dumps(value, ensure_ascii=False, sort_keys=True)
            text = text.replace("], ", "],\n")
        (OUT / f"{name}.json").write_text(text + "\n")
    assert const.DEFAULT_REGION == "US"


asyncio.run(main())
