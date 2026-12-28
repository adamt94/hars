#!/usr/bin/env python3
"""Vectors for the `tuya` integration's entities, from Home Assistant's own
test devices.

    .venv-tuya/bin/python -I scripts/vectors/tuya_devices.py FIXTURES [--all OUT]
    cargo test -p ha-integrations tuya

With HARS_TUYA_DEVICES=OUT the tests read that file instead.

FIXTURES is tests/components/tuya/fixtures of Home Assistant 2026.6.1's
source. The devices in `DEVICES` (with `--all`, every one, written to OUT)
go into one account on tuya.py's fake cloud, on which this runs Home
Assistant 2026.6.1's `tuya` integration, as tuya.py does. Nothing reaches
the network. All devices are taken as online, and their names are spelt in
ASCII: `slugify` in hars has no other scripts yet. It writes, to
crates/ha-integrations/src/tuya/vectors/devices.json:

- cloud: what the fake cloud answers, for the Rust tests to serve;
- metric, us_customary: the states, the device and entity registry rows
  after setup, in a home with these units (the latter's that are not the
  former's);
- pushes: a message for each device that changes every code it reports,
  then one of values it can't have;
- pushed: the states after them all that are not as before;
- services: calls that use what each entity supports, and the commands the
  SDK sent (decrypted) or the error raised. Its filter for repeated
  commands is off.

Also conversions.json: the SDK's conversions of single values.

Entities of components hars has no Tuya platform for are left out. Times
are written as `<time>`. Run it twice: the output must not change.
"""

import asyncio
import importlib.util
import json
import pathlib
import sys
from unittest import mock

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("tuya_vectors", HERE / "tuya.py")
tuya = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tuya)

LEFT_OUT = ("alarm_control_panel", "camera", "scene", "siren", "valve", "sun", "person", "zone")

# Codes to take as reported in parts (`sum`): no fixture has one.
SUMMED = {"zndb_z95s7p3z54xbsjnl": "forward_energy_total"}

# The data points of a device that lists none, from its quirk.
QUIRK_POINTS = {"p6sqiuesvhmhvv4f": {101: (True, False), 102: ("low", "none of these")}}

# Its lamp says it is saturated past 100 %, and HA then gives negative
# amounts of red and green: hars keeps to a colour.
NOT_A_COLOUR = "bzyd_45idzfufidgee7ir"

# Every platform, and what differs between devices of one.
DEVICES = """
bh_dft4ebatvon3ha5s bzyd_tkqgkrutewrmbn9c ckmkzq_1yyqfw4djv9eii3q cl_ebt12ypvexnixvtf
cl_n3xgr5pdmpinictg cl_qtemqjy7axczkkls clkg_y7j64p60glp8qpx7 co2bj_yrr3eiyiacm31ski
cobj_hcdy5zrq3ikzthws cs_b9oyi2yofflroq1g cs_eguoms25tkxtf5u8 cwwsq_wfkzyy0evslzsmoi
cwysj_akln8rb04cav403q cwysj_z3rpyvznfcch99aa dc_l3bpgg8ibsagon4x dgnbj_layxxij0sdbrfmrf
dj_8ugheslg dj_bSXSSFArVKtc4DyC dj_oj4fqh3fo3obgu6a dlq_cnpkf4xdmd9v49iq dlq_jdj6ccklup7btq3a
dr_pjvxl1wsyqxivsaf fs_g0ewlb1vmwqljzji fsd_9ecs16c53uqskxw6 gyd_lgekqfxdabipm3tn
hjjcy_9f8pjxsmaqnk2tzr jsq_r492ifwk6f2ssptb kj_yrzylxax1qspdgpp ks_j9fa8ahzac8uvlfl
kt_ibmmirhhq62mmf1g kt_vdadlnmsorlhw4td kt_wxqdp6ecfkd78zzz ldcg_9kbbfeho msp_5t7esmqqh92ssbe5
msp_mzuro9jgjs7uiryn qn_5ls2jw49hpczwqng qxj_fsea1lat3vuktbt6 rqbj_4iqe2hsfyd86kwwc
rs_d7woucobqi8ncacf sd_i6hyjg3af7doaswm sd_lr33znaodtyarrrz sfkzq_nxquc5lb sp_csr2fqitalj5o0tq
szjcy_u5xgcpcngk3pfxb4 tdq_gdknjvdpiwoq6smx tdq_p6sqiuesvhmhvv4f tdq_x3o8epevyeo3z3oa
tyndj_pyakuuoc wk_B0eP8qYAdpUo4yR9 wk_aqoouq7x wk_ccpwojhalfxryigz wk_gc1bxoq2hafxpa35
wkf_9xfjixap wxkg_ja5osu5g xdd_shx9mmadyyeaq88t xnyjcn_pb0tc75khaik8qbg ykq_bngwdjsr
ywcgq_wtzwyhkev3b4ubns zndb_z95s7p3z54xbsjnl zndb_ze8faryrxr0glqnn znrb_db81ge24jctwx8lo
""".split()


def as_text(value):
    """JSON in a string, as the cloud nests it (some fixtures have it read)."""
    return value if isinstance(value, str) else json.dumps(value)


def cloud_of(fixtures, names):
    """The fixtures as the cloud gives them (`create_device` in HA's tests)."""
    from text_unidecode import unidecode

    cloud = {
        "homes": [{"ownerId": "home1", "name": "Home"}],
        "devices": [], "specifications": {}, "status": {}, "report_types": {},
        "mqtt": tuya.CLOUD["mqtt"],
    }
    for name in names:
        f = json.loads((fixtures / f"{name}.json").read_text())
        dev = name.replace("_", "")[::-1]

        def specs(table):
            return [
                {"code": code, "type": v["type"],
                 "values": as_text(v["value"])}
                for code, v in table.items()
            ]

        status = []
        for code, value in f["status"].items():
            of = [t.get(code, {}).get("type") for t in (f["status_range"], f["function"])]
            if "Json" in of:
                value = as_text(value)
            if value == "**REDACTED**":
                value = ""
            status.append({"code": code, "value": value})
        relations = [
            {"dpId": int(dp), "supportLocal": True, "valueConvert": s["value_convert"],
             "statusCode": s["status_code"],
             "valueType": s["config_item"]["valueType"],
             "enumMappingMap": s["config_item"]["enumMappingMap"],
             **{k: as_text(s["config_item"][k]) for k in ("statusFormat", "valueDesc")}}
            for dp, s in (f.get("local_strategy") or {}).items()
        ]
        # Some fixtures lack the data points. One with no codes either has
        # them from its quirk; the others are taken to push codes.
        if not relations and (f["status_range"] or not f.get("support_local")):
            relations = [{"supportLocal": False}]
        cloud["devices"].append({
            "id": dev, "name": unidecode(f["name"]), "category": f["category"], "product_id": f["product_id"],
            "product_name": f["product_name"], "online": True, "sub": f.get("sub"),
            "uuid": "", "ip": "", "local_key": "", "icon": "", "time_zone": f.get("time_zone"),
            "asset_id": "", "active_time": 0, "create_time": 0, "update_time": 0, "status": status,
        })
        cloud["specifications"][dev] = {
            "category": f["category"], "functions": specs(f["function"]), "status": specs(f["status_range"]),
        }
        cloud["status"][dev] = {"productKey": f["product_id"], "dpStatusRelationDTOS": relations}
        cloud["report_types"][dev] = [
            {"dp_code": code, "report_type": v["report_type"]}
            for code, v in f["status_range"].items() if v.get("report_type")
        ]
        if code := SUMMED.get(name):
            assert code in f["status_range"]
            cloud["report_types"][dev] = [{"dp_code": code, "report_type": "sum"}]
    return cloud


def pushes(cloud):
    """Messages that change every code, and that give values out of range."""
    out = []
    for d in cloud["devices"]:
        kinds = {s["code"]: s for s in cloud["specifications"][d["id"]]["status"]}
        now = {s["code"]: s["value"] for s in d["status"]}
        relations = cloud["status"][d["id"]]["dpStatusRelationDTOS"]
        local = {r["statusCode"]: r for r in relations if r["supportLocal"]}
        if not relations:
            # What QUIRK_POINTS has: two values of each, the last one out of its range if it has one.
            points = QUIRK_POINTS.get(d["product_id"], {})
            for values in zip(*points.values()):
                status = [{"dpId": dp, "value": v} for dp, v in zip(points, values)]
                out.append({"protocol": 4, "data": {"devId": d["id"], "status": status}})
            continue
        for right in (True, False):
            status = []
            for code, s in kinds.items():
                kind, values = s["type"], json.loads(s["values"] or "{}")
                if kind == "Boolean":
                    value = (not now.get(code)) if right else "neither"
                elif kind == "Enum" and values.get("range"):
                    names = values["range"]
                    at = names.index(now[code]) + 1 if now.get(code) in names else 0
                    value = names[at % len(names)] if right else "none of these"
                elif kind == "Integer" and "min" in values:
                    low, high = int(values["min"]), int(values["max"])
                    value = low + (high - low) * 2 // 3 if right else high + 1
                elif kind == "Bitmap":
                    value = 5
                elif kind in ("Raw", "String"):
                    # Base64 of eight letters, with a line end that Python
                    # passes over: a message, or a meter's phase.
                    value = "aGkgdGhl\ncmU=\n" if right else "no base64"
                elif kind == "Json" and right:
                    value = json.dumps({"h": 100, "s": 500, "v": 400, "electricCurrent": 1.5,
                                        "power": 0.25, "voltage": 231.2})
                else:
                    continue
                if local:
                    if code not in local:
                        continue
                    how = local[code]["valueConvert"]
                    if how == "dj_v2_color_alg" and right:
                        value = "003c03e80190"
                    elif how not in ("default", "enum"):
                        continue
                    status.append({"dpId": local[code]["dpId"], "t": 1700000000000 + len(status), "value": value})
                else:
                    status.append({"code": code, "value": value})
            out.append({"protocol": 4, "data": {"devId": d["id"], "status": status}})
        if cloud["report_types"][d["id"]] and local:
            # What a total adds up: not a report it has had.
            code = cloud["report_types"][d["id"]][0]["dp_code"]
            for t, value in ((5, 120), (5, 130), (6, 30)):
                item = {"dpId": local[code]["dpId"], "t": t, "value": value}
                out.append({"protocol": 4, "data": {"devId": d["id"], "status": [item]}})
            # Twice in one message: the last value, at the last time given.
            for reports in (((7, 10), (8, 20)), ((8, 40),), ((9, 50), (0, 60)), ((9, 70),)):
                status = [{"dpId": local[code]["dpId"], "t": t, "value": value} for t, value in reports]
                out.append({"protocol": 4, "data": {"devId": d["id"], "status": status}})
    return out


def calls(state):
    """Service calls that use what the entity supports."""
    a, domain = state.attributes, state.domain
    can = lambda bit: a.get("supported_features", 0) & bit
    some = lambda key: (a.get(key) or [])
    ends = lambda v: [v[0], v[-1]] if len(v) > 1 else v
    if domain == "switch":
        yield "turn_on", {}
        yield "turn_off", {}
    elif domain == "button":
        yield "press", {}
    elif domain == "select":
        for option in ends(some("options")):
            yield "select_option", {"option": option}
    elif domain == "number":
        low, high, step = a["min"], a["max"], a["step"]
        for value in (low, high, low + step * ((high - low) // step // 3)):
            yield "set_value", {"value": value}
    elif domain == "light":
        modes = a["supported_color_modes"]
        yield "turn_on", {}
        yield "turn_off", {}
        if modes != ["onoff"]:
            yield "turn_on", {"brightness": 100}
        if "color_temp" in modes:
            yield "turn_on", {"color_temp_kelvin": 3000}
            yield "turn_on", {"color_temp_kelvin": 5000, "brightness": 200}
        if "hs" in modes:
            yield "turn_on", {"hs_color": [120, 50]}
            yield "turn_on", {"hs_color": [300.5, 100], "brightness": 30}
        if "white" in modes:
            yield "turn_on", {"white": 128}
    elif domain == "cover":
        for bit, service, data in (
            (1, "open_cover", {}), (2, "close_cover", {}), (8, "stop_cover", {}),
            (4, "set_cover_position", {"position": 30}),
            (128, "set_cover_tilt_position", {"tilt_position": 40}),
        ):
            if can(bit):
                yield service, data
    elif domain == "fan":
        yield "turn_on", {}
        if can(1):
            yield "turn_on", {"percentage": 40}
            for percentage in (0, 1, 34, 70, 100):
                yield "set_percentage", {"percentage": percentage}
        for mode in ends(some("preset_modes")):
            yield "set_preset_mode", {"preset_mode": mode}
            yield "turn_on", {"preset_mode": mode}
        if can(2):
            yield "oscillate", {"oscillating": True}
        if can(4):
            yield "set_direction", {"direction": "reverse"}
        yield "turn_off", {}
    elif domain == "humidifier":
        yield "turn_on", {}
        yield "turn_off", {}
        yield "set_humidity", {"humidity": (a["min_humidity"] + a["max_humidity"]) // 2}
        for mode in ends(some("available_modes")):
            yield "set_mode", {"mode": mode}
    elif domain == "climate":
        for mode in some("hvac_modes"):
            yield "set_hvac_mode", {"hvac_mode": mode}
        if can(1):
            low, high = a["min_temp"], a["max_temp"]
            for value in (low, high, low + (high - low) // 2 + 0.5):
                yield "set_temperature", {"temperature": value}
        if can(4):
            yield "set_humidity", {"humidity": a["min_humidity"] + 1}
        for mode in ends(some("fan_modes")):
            yield "set_fan_mode", {"fan_mode": mode}
        for mode in ends(some("preset_modes")):
            yield "set_preset_mode", {"preset_mode": mode}
        for mode in some("swing_modes"):
            yield "set_swing_mode", {"swing_mode": mode}
        if can(256):
            yield "turn_on", {}
            yield "turn_off", {}
    elif domain == "vacuum":
        for bit, service in ((8192, "start"), (8, "stop"), (4, "pause"), (16, "return_to_base"), (512, "locate")):
            if can(bit):
                yield service, {}
        for speed in ends(some("fan_speed_list")):
            yield "set_fan_speed", {"fan_speed": speed}
        yield "send_command", {"command": "seek", "params": [True]}
        yield "send_command", {"command": "seek"}
        yield "send_command", {"command": "seek", "params": {"a": 1}}


async def run(cloud, units):
    from homeassistant.helpers import device_registry as dr, entity_registry as er

    tuya.CLOUD = cloud
    tuya.FakeMQ.made.clear()
    fake = tuya.Cloud()
    base, server = tuya.serve(fake)
    hass = await tuya.started(units)
    out = {}

    def plain(v):
        return v.value if hasattr(v, "value") else v

    def states():
        def of(s):
            timed = s.domain in ("button", "event") and s.state[:2] == "20"
            return {"state": "<time>" if timed else s.state, "attributes": dict(s.attributes)}

        all_ = sorted(hass.states.async_all(), key=lambda s: s.entity_id)
        return {s.entity_id: of(s) for s in all_ if s.domain not in LEFT_OUT}

    with (
        mock.patch("tuya_sharing.manager.SharingMQ", tuya.FakeMQ),
        mock.patch("tuya_sharing.device.Filter.call", return_value=True),
    ):
        await hass.config_entries.async_add(tuya.tuya_entry(base))
        await hass.async_block_till_done()
        ereg, dreg = er.async_get(hass), dr.async_get(hass)
        keep = ("entity_id", "unique_id", "platform", "original_name", "object_id_base", "translation_key",
                "original_device_class", "original_icon", "entity_category", "capabilities", "options",
                "supported_features", "unit_of_measurement", "has_entity_name", "disabled_by")
        rows = [e for e in ereg.entities.values() if e.domain not in LEFT_OUT and e.platform == "tuya"]
        out["entities"] = {
            f"{e.domain} {e.unique_id}": {k: plain(getattr(e, k)) for k in keep} for e in rows
        }
        # A device whose only entities are left out is unsupported here.
        out["devices"] = {
            next(iter(d.identifiers))[1]: {
                k: getattr(d, k) for k in ("manufacturer", "model", "model_id", "name")
            }
            for d in dreg.devices.values()
            if any(e.device_id == d.id for e in rows) or (d.model or "").endswith("(unsupported)")
        }
        out["states"] = states()
        if units == "metric":
            out["pushes"] = pushes(cloud)
            for msg in out["pushes"]:
                for listener in tuya.FakeMQ.made[-1].listeners:
                    await hass.async_add_executor_job(listener, msg)
                await hass.async_block_till_done()
            out["pushed"] = states()
            out["services"] = services = []
            for state in sorted(hass.states.async_all(), key=lambda s: s.entity_id):
                if state.domain in LEFT_OUT:
                    continue
                for service, data in calls(state):
                    fake.seen.clear()
                    error = None
                    data = {"entity_id": state.entity_id, **data}
                    try:
                        await hass.services.async_call(state.domain, service, data, blocking=True)
                    except Exception as e:  # noqa: BLE001
                        error = {"class": type(e).__name__, "message": str(e)}
                    sent = [s["body"]["commands"] for s in fake.seen if s["method"] == "POST"]
                    services.append({"call": [state.domain, service, data], "sent": sent, "error": error})
    await hass.async_stop()
    server.shutdown()
    return out


def changed(before, after):
    """What of a dict's entries is not as it was before. None went away."""
    assert before.keys() == after.keys()
    return {k: v for k, v in after.items() if before[k] != v or repr(before[k]) != repr(v)}


def conversions():
    """The SDK's conversions of the values in a local-format push whose
    results an entity reads. No result: it raises."""
    from tuya_sharing.strategy import strategy

    colours = (None, "00ff000078ffff", "ff00000168ffff", "1e90ff0168ffff", "8080800168ffff", "0000000168ffff",
               "0a141e00f07b2d", "0000000078ff", "00000001680364", "00ff00", "", "no colour at all", 5)
    cases = {
        "default": (("Boolean", "{}", {}, (None, "", True, "on")),
                    ("Integer", '{"min": 3, "max": 9}', {}, (None, "", 0, 7)),
                    ("Enum", '{"range": ["a", "b"]}', {}, (None, "", "b")),
                    ("String", "{}", {}, (None, "", "x"))),
        "enum": (("Enum", '{"range": ["a", "b"]}', {"0": {"value": "a"}, "1": {"value": "b"}, "True": {"value": "b"}},
                  (None, "", "0", 1, "2", True)),),
        "dj_v1_hsv_alg": (("String", "{}", {}, colours),),
        "voice_atm_color": (("String", "{}", {}, colours),),
        "dj_v2_color_alg": (("Json", "{}", {}, (None, "", "003c03e80190", "003c", "zz")),),
        "db_v1_params": (("Raw", "{}", {}, (None, "CPwAA+gAAGQ=", "CPwAA+gA\nAGQ=\n", "CPw=", "no base64")),),
        "hb_range_v1": (("Integer", "{}", {}, (None, 0, 25, 26, 140, 255, 300)),),
        "hb_range_v2": (("Integer", "{}", {}, (None, 0, 1, 140, 255, 300)),),
    }
    out = []
    for name, kinds in cases.items():
        for kind, desc, names, values in kinds:
            config = {"statusFormat": '{"code": "$"}', "valueDesc": desc, "valueType": kind,
                      "enumMappingMap": names, "pid": "p"}
            relation = {"dpId": 1, "supportLocal": True, "valueConvert": name, "statusCode": "code", **config}
            for value in values:
                case = {"relation": relation, "value": value}
                try:
                    case["result"] = strategy.convert(name, ("code", value), config)[1]
                except Exception:  # noqa: BLE001
                    pass
                out.append(case)
    return out


async def main():
    tuya.check_versions()
    fixtures = pathlib.Path(sys.argv[1])
    if sys.argv[2:3] != ["--all"]:
        text = json.dumps(conversions(), sort_keys=True, ensure_ascii=False, indent=1)
        (tuya.OUT / "conversions.json").write_text(text + "\n")
    names, path = DEVICES, tuya.OUT / "devices.json"
    if sys.argv[2:3] == ["--all"]:
        names, path = sorted({p.stem for p in fixtures.glob("*_*.json")} - {NOT_A_COLOUR}), pathlib.Path(sys.argv[3])
    cloud = cloud_of(fixtures, names)
    metric, us = await run(cloud, "metric"), await run(cloud, "us_customary")
    later = {k: metric.pop(k) for k in ("pushes", "pushed", "services")}
    later["pushed"] = changed(metric["states"], later["pushed"])
    us = {k: changed(metric[k], us[k]) for k in us}
    out = {"cloud": cloud, "metric": metric, "us_customary": us, **later}
    path.write_text(json.dumps(out, sort_keys=True, ensure_ascii=False, separators=(",", ":")) + "\n")
    print(f"wrote {path}: {len(names)} devices, {len(metric['entities'])} entities")


if __name__ == "__main__":
    asyncio.run(main())
