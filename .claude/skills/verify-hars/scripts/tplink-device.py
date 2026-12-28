#!/usr/bin/env python3
"""Stand-ins for TP-Link Kasa and Tapo devices, for `features/tplink.md`,
`scripts/perf.sh` and `scripts/vectors/tplink.py`. Standard library only.

    tplink-device.py CONTROL [FIRST]

listens on 127.0.0.1: every device in DEVICES on a port of its own from FIRST
(CONTROL + 1 unless given) up, and CONTROL for discovery over UDP and over HTTP for
`GET /devices`, `GET /log` (commands received), and `POST /set` with
`{"device": "plug", "key": "system.get_sysinfo", "value": {"relay_state": 1}}`
(merged into that reply), `POST /away` and `POST /back` with `{"device": "plug"}`.

A device is a map from a query to its reply. A key is `module.method` for the
IOT family and `method` for the SMART family, after `CHILD/` for a socket.
The replies were written for this file; every name, id and address is made up.
"""

import base64
import copy
import hashlib
import http.server
import json
import os
import socket
import socketserver
import struct
import sys
import threading

USER, PASSWORD = "user@example.com", "correct horse"


# ---- the devices ----


def b64(text):
    return base64.b64encode(text.encode()).decode()


def cloud(connected):
    return {"username": "", "server": "devs.example.com", "binded": 1, "cld_connection": connected,
            "illegalType": 0, "stopConnect": 0, "tcspStatus": 1, "fwDlPage": "", "tcspInfo": "", "fwNotifyType": 0}


def iot(alias, model, mac, dev_name, modules=(), children=(), **info):
    sysinfo = {
        "alias": alias, "model": model, "mac": mac, "dev_name": dev_name,
        "deviceId": "80060000" + mac.replace(":", ""), "hwId": "00", "oemId": "00",
        "hw_ver": "1.0", "sw_ver": "1.0.5 Build 230801 Rel.095702",
        "mic_type": "IOT.SMARTPLUGSWITCH", "feature": "TIM", "relay_state": 1, "on_time": 3600,
        "led_off": 0, "rssi": -52, "err_code": 0, "updating": 0, "active_mode": "none", **info,
    }
    device = {
        "system.get_sysinfo": sysinfo,
        "time.get_time": {"year": 2026, "month": 6, "mday": 14, "hour": 9, "min": 26, "sec": 53, "err_code": 0},
        "time.get_timezone": {"index": 39, "err_code": 0},
        "cnCloud.get_info": cloud(1),
    }
    device.update(modules)
    for n, child in enumerate(children):
        sysinfo.setdefault("children", []).append(
            {"id": f"{sysinfo['deviceId']}{n:02}", "alias": child["alias"], "state": child["state"], "on_time": child["on_time"],
             "next_action": {"type": -1}})
        for key, reply in child.get("modules", {}).items():
            device[f"{sysinfo['deviceId']}{n:02}/{key}"] = reply
    if children:
        sysinfo["child_num"] = len(children)
        for key in ("relay_state", "on_time"):
            del sysinfo[key]
    return {k: {"err_code": 0, **v} for k, v in device.items()}


def emeter(mw, mv, ma, wh, today, month, module="emeter"):
    return {
        f"{module}.get_realtime": {"power_mw": mw, "voltage_mv": mv, "current_ma": ma, "total_wh": wh},
        f"{module}.get_daystat": {"day_list": [
            {"year": 2026, "month": 6, "day": 13, "energy_wh": 999},
            {"year": 2026, "month": 6, "day": 14, "energy_wh": today}]},
        f"{module}.get_monthstat": {"month_list": [{"year": 2026, "month": 6, "energy_wh": month}]},
    }


def bulb(alias, model, mac, dev_name, presets, light, service="smartlife.iot.smartbulb.lightingservice", **info):
    out = iot(alias, model, mac, dev_name, {
        "smartlife.iot.common.cloud.get_info": cloud(0),
        f"{service}.get_light_state": light, **emeter(8300, 0, 0, 0, 40, 510, "smartlife.iot.common.emeter"),
    }, mic_type="IOT.SMARTBULB", mic_mac=mac.replace(":", ""), light_state=light, preferred_state=presets,
        is_dimmable=1, ctrl_protocols={"name": "Linkie", "version": "1.0"}, **info)
    for key in ("mac", "relay_state", "on_time", "led_off", "feature"):
        out["system.get_sysinfo"].pop(key)
    for key in ("voltage_mv", "current_ma", "total_wh"):
        del out["smartlife.iot.common.emeter.get_realtime"][key]
    del out["cnCloud.get_info"]
    return out


def smart(alias, model, mac, kind, components, info, queries, children=()):
    device_id = "8022" + mac.replace(":", "") + "0000"
    base = {
        "device_id": device_id, "fw_ver": "1.3.0 Build 230905 Rel.152200", "hw_ver": "1.0", "type": kind,
        "model": model, "mac": mac.replace(":", "-"), "hw_id": "00", "fw_id": "00", "oem_id": "00",
        "ip": "127.0.0.1", "time_diff": 60, "region": "Europe/London", "lang": "en_US", "specs": "",
        "ssid": b64("Example WiFi"), "rssi": -47, "signal_level": 2, "nickname": b64(alias),
        "avatar": "plug", "has_set_location_info": False, "device_on": True, "on_time": 1200,
        "overheated": False, **info,
    }
    common = {"device": 2, "firmware": 2, "time": 1, "cloud_connect": 1, "wireless": 1, "iot_cloud": 1}
    device = {
        "component_nego": {"component_list": [
            {"id": k, "ver_code": v} for k, v in {**common, **components}.items()]},
        "get_device_info": base,
        "get_connect_cloud_state": {"status": 0},
        "get_device_time": {"region": "Europe/London", "time_diff": 60, "timestamp": 1781425613},
        "get_auto_update_info": {"enable": True, "random_range": 120, "time": 180},
        "get_latest_fw": {"fw_size": 0, "fw_ver": "1.3.0 Build 230905 Rel.152200", "hw_id": "", "need_to_upgrade": False,
                          "oem_id": "", "release_date": "", "release_note": "", "type": 0},
        "get_device_usage": {"time_usage": {"past30": 9, "past7": 5, "today": 1}},
        **queries,
    }
    if children:
        listed = []
        for n, child in enumerate(children):
            child_id = device_id + f"{n:02}"
            info = {
                "device_id": child_id, "original_device_id": device_id, "category": "plug.powerstrip.sub-plug",
                "position": n + 1, "slot_number": len(children), "type": "SMART.TAPOPLUG", "model": model,
                "mac": mac.replace(":", ""), "fw_ver": base["fw_ver"], "hw_ver": "1.0", "hw_id": "00", "fw_id": "00",
                "oem_id": "00", "nickname": b64(child["alias"]), "device_on": child["on"], "on_time": child["on_time"],
                "overheat_status": "normal", "auto_off_status": "off", "auto_off_remain_time": 0,
                "bind_count": 1, "avatar": "", "region": "Europe/London", "lang": "", "status_follow_edge": True,
            }
            device[f"{child_id}/get_device_info"] = info
            device[f"{child_id}/get_auto_off_config"] = {"enable": False, "delay_min": 120}
            for key, reply in child.get("queries", {}).items():
                device[f"{child_id}/{key}"] = reply
            listed.append(info)
        parts = {"device": 1, "auto_off": 2, "overheat_protection": 1, "energy_monitoring": 2}
        if not any("queries" in c for c in children):
            del parts["energy_monitoring"]
        device["get_child_device_list"] = {"child_device_list": listed, "start_index": 0, "sum": len(listed)}
        device["get_child_device_component_list"] = {"start_index": 0, "sum": len(listed), "child_component_list": [
            {"device_id": c["device_id"], "component_list": [{"id": k, "ver_code": v} for k, v in parts.items()]}
            for c in listed]}
        for key in ("device_on", "on_time", "overheated"):
            del base[key]
    return device


LED = {"led_rule": "always", "led_status": True, "night_mode": {
    "end_time": 420, "night_mode_type": "sunrise_sunset", "start_time": 1140, "sunrise_offset": 0, "sunset_offset": 0}}
GRADUAL = {"on_state": {"duration": 1, "enable": True, "max_duration": 60},
           "off_state": {"duration": 5, "enable": False, "max_duration": 60}}


def energy(watts_mw, today, month, mv, ma):
    return {
        "get_energy_usage": {"current_power": watts_mw, "electricity_charge": [0, 0, 0],
                             "local_time": "2026-06-14 09:26:53", "month_energy": month, "month_runtime": 900,
                             "today_energy": today, "today_runtime": 60},
        "get_current_power": {"current_power": watts_mw // 1000},
        "get_emeter_data": {"current_ma": ma, "energy_wh": 3140, "power_mw": watts_mw, "voltage_mv": mv},
        "get_emeter_vgain_igain": {"igain": 11000, "vgain": 125000},
    }


def effect(rule_id, name, change, brightness=60):
    return {"id": rule_id, "scene_name": b64(name) if name else "", "change_mode": change, "change_time": 4000,
            "color_status_list": [[brightness, 120, 40, 0], [brightness, 240, 60, 0]]}


COLOURS = [{"brightness": 50, "color_temp": 2700, "hue": 0, "saturation": 0},
           {"brightness": 80, "color_temp": 0, "hue": 200, "saturation": 70}]


def devices():
    """name: (protocol, model map). Protocols: xor, klap1, klap2."""
    p = "00:00:5E:00:53:"
    colour = {"on_off": 1, "mode": "normal", "hue": 0, "saturation": 0, "color_temp": 3000, "brightness": 65}
    return {
        "plug": ("xor", iot(
            "Desk Plug", "HS110(EU)", p + "01", "Smart Wi-Fi Plug With Energy Monitoring",
            emeter(12345, 230456, 81, 98765, 321, 4567), feature="TIM:ENE")),
        "strip": ("xor", iot(
            "Bench Strip", "HS300(US)", p + "02", "Wi-Fi Smart Power Strip", children=[
                {"alias": "Kettle", "state": 1, "on_time": 600, "modules": emeter(1500, 120100, 17, 1100, 12, 340)},
                {"alias": "Radio", "state": 0, "on_time": 0, "modules": emeter(0, 121900, 0, 220, 0, 21)},
            ], feature="TIM:ENE")),
        "wall": ("xor", iot(
            "Porch Switch", "KS200M(US)", p + "03", "Smart Light Switch with PIR", {
                "smartlife.iot.PIR.get_config": {"enable": 1, "version": "1.0", "trigger_index": 2, "cold_time": 60000,
                                                 "min_adc": 0, "max_adc": 4095, "array": [80, 50, 20, 0]},
                "smartlife.iot.PIR.get_adc_value": {"value": 2107},
            })),
        "dimmer": ("xor", iot(
            "Stair Dimmer", "HS220(US)", p + "04", "Smart Wi-Fi Dimmer", {
                "smartlife.iot.dimmer.get_dimmer_parameters": {
                    "minThreshold": 0, "fadeOnTime": 1000, "fadeOffTime": 1000, "gentleOnTime": 3000,
                    "gentleOffTime": 10000, "rampRate": 30, "bulb_type": 1},
                "smartlife.iot.dimmer.get_default_behavior": {
                    "hard_on": {"mode": "last_status"}, "soft_on": {"mode": "last_status"},
                    "long_press": {"mode": "instant_on_off"}, "double_click": {"mode": "gentle_on_off"}},
            }, brightness=42, preferred_state=[{"index": 0, "brightness": 100}, {"index": 1, "brightness": 25}])),
        "bulb": ("xor", bulb(
            "Reading Lamp", "KL130(EU)", p + "05", "Smart Wi-Fi LED Bulb with Color Changing", [
                {"index": 0, "hue": 0, "saturation": 0, "color_temp": 2700, "brightness": 50},
                {"index": 1, "hue": 240, "saturation": 75, "color_temp": 0, "brightness": 100},
            ], colour, is_color=1, is_variable_color_temp=1)),
        "off_bulb": ("xor", bulb(
            "Hall Lamp", "KL110(US)", p + "06", "Smart Wi-Fi LED Bulb with Dimmable Light", [
                {"index": 0, "hue": 0, "saturation": 0, "color_temp": 2700, "brightness": 25},
            ], {"on_off": 0, "dft_on_state": {
                "mode": "normal", "hue": 0, "saturation": 0, "color_temp": 2700, "brightness": 70}},
            is_color=0, is_variable_color_temp=0)),
        "light_strip": ("xor", bulb(
            "Shelf Strip", "KL430(US)", p + "07", "Kasa Smart Light Strip, Multicolor", [
                {"index": 0, "hue": 120, "saturation": 100, "color_temp": 0, "brightness": 40, "custom": 0,
                 "id": "", "mode": 1},
                {"index": 1, "hue": 0, "saturation": 0, "color_temp": 5000, "brightness": 90},
            ], {**colour, "hue": 30, "saturation": 90, "color_temp": 0, "length": 16},
            "smartlife.iot.lightStrip", length=16, is_color=1, is_variable_color_temp=1,
            lighting_effect_state={"brightness": 100, "custom": 0, "enable": 0, "id": "", "name": ""})),
        "klap_plug": ("klap1", iot(
            "Fan Plug", "EP10(US)", p + "08", "Smart Wi-Fi Plug Mini", relay_state=0, on_time=0, led_off=1)),
        "tapo_plug": ("klap2", smart(
            "Washer", "P115", p + "10", "SMART.TAPOPLUG",
            {"led": 1, "auto_off": 2, "energy_monitoring": 2, "power_protection": 1, "overheat_protection": 1,
             "child_protection": 1, "current_protection": 1},
            {"auto_off_status": "on", "auto_off_remain_time": 5400, "power_protection_status": "normal",
             "overcurrent_status": "normal", "overheat_status": "normal", "child_protection": False}, {
                "get_led_info": LED, "get_auto_off_config": {"enable": True, "delay_min": 120},
                "get_protection_power": {"enabled": True, "protection_power": 1500},
                "get_max_power": {"max_power": 3904}, **energy(4215, 812, 20345, 231200, 63)})),
        "tapo_strip": ("klap2", smart(
            "Media Strip", "P304M", p + "11", "SMART.TAPOPLUG", {"led": 1, "child_device": 2, "control_child": 2},
            {"overheated": False}, {"get_led_info": LED}, [
                {"alias": "TV", "on": True, "on_time": 300, "queries": energy(65250, 110, 1500, 229900, 290)},
                {"alias": "Console", "on": False, "on_time": 0, "queries": energy(0, 0, 40, 229800, 0)},
            ])),
        "tapo_bulb": ("klap2", smart(
            "Table Lamp", "L530", p + "12", "SMART.TAPOBULB",
            {"brightness": 1, "color": 1, "color_temperature": 1, "on_off_gradually": 1, "preset": 1,
             "light_effect": 1, "auto_light": 1, "bulb_quick_control": 1},
            {"brightness": 50, "color_temp": 2700, "color_temp_range": [2500, 6500], "hue": 0, "saturation": 100,
             "dynamic_light_effect_enable": False, "default_states": {"type": "last_states"}}, {
                "get_on_off_gradually_info": {"enable": True},
                "get_preset_rules": {"start_index": 0, "sum": 2, "states": COLOURS},
                "get_dynamic_light_effect_rules": {
                    "enable": False, "max_count": 8, "start_index": 0, "sum": 2,
                    "rule_list": [effect("L1", "", "direct"), effect("L2", "", "bln"),
                                  ]}})),
        "tapo_dimmer": ("klap2", smart(
            "Den Dimmer", "KS225", p + "13", "SMART.KASASWITCH",
            {"led": 1, "brightness": 1, "on_off_gradually": 2, "preset": 3, "dimmer_calibration": 1,
             "overheat_protection": 1},
            {"brightness": 5, "device_on": False, "on_time": 0, "overheat_status": "normal"}, {
                "get_led_info": LED, "get_on_off_gradually_info": GRADUAL,
                "get_preset_rules": {"brightness": [100, 75, 50]}})),
        "tapo_light_strip": ("klap2", smart(
            "Desk Strip", "L900", p + "14", "SMART.TAPOBULB",
            {"brightness": 1, "color": 1, "color_temperature": 1, "on_off_gradually": 1, "preset": 1,
             "light_strip": 1, "light_strip_lighting_effect": 2},
            {"brightness": 35, "color_temp": 0, "color_temp_range": [9000, 9000], "hue": 9, "saturation": 67,
             "lighting_effect": {"brightness": 50, "custom": 0, "display_colors": [], "enable": 0, "id": "",
                                 "name": "station"},
             "default_states": {"type": "last_states"}}, {
                "get_on_off_gradually_info": {"enable": False},
                "get_preset_rules": {"start_index": 0, "sum": 2, "states": COLOURS},
                "get_lighting_effect": {"brightness": 50, "custom": 0, "display_colors": [], "enable": 0, "id": "",
                                        "name": "station"}})),
    }


# ---- one device's behaviour ----


class Device:
    def __init__(self, name, protocol, replies):
        self.name, self.protocol, self.replies = name, protocol, copy.deepcopy(replies)
        self.log, self.away, self.reject, self.port = [], False, None, None
        self.lock = threading.RLock()
        self.sockets = set()

    @property
    def smart(self):
        return "get_device_info" in self.replies

    # IOT

    def iot(self, request):
        ids = request.get("context", {}).get("child_ids") or [None]
        out = {}
        with self.lock:
            for module, methods in request.items():
                if module != "context":
                    out[module] = {m: self.iot_call(ids, module, m, a) for m, a in methods.items()}
                    if all(r is None for r in out[module].values()):
                        out[module] = {"err_code": -1, "err_msg": "module not support"}
        return out

    def iot_call(self, ids, module, method, args):
        info = self.replies["system.get_sysinfo"]
        if not method.startswith("get_"):
            self.log.append([[i for i in ids if i], f"{module}.{method}", args])
            if self.reject is not None:
                return {"err_code": self.reject, "err_msg": "rejected"}
        if method == "set_relay_state":
            for child in info.get("children", ()):
                if child["id"] in ids or ids == [None]:
                    child["state"], child["on_time"] = args["state"], 1 if args["state"] else 0
            if ids == [None]:
                info["relay_state"], info["on_time"] = args["state"], 1 if args["state"] else 0
        elif method == "set_led_off":
            info["led_off"] = args["off"]
        elif method == "set_dimmer_transition":
            info["relay_state"] = int(args["brightness"] > 0)
            info["brightness"] = args["brightness"] or info["brightness"]
        elif method == "set_enable":
            self.replies["smartlife.iot.PIR.get_config"]["enable"] = args["enable"]
        elif method in ("transition_light_state", "set_light_state"):
            old = info["light_state"]
            new = {**old.get("dft_on_state", old), **{k: v for k, v in args.items() if k in (
                "hue", "saturation", "color_temp", "brightness")}}
            new.pop("on_off", None)
            info["light_state"] = {"on_off": 1, **new} if args["on_off"] else {"on_off": 0, "dft_on_state": new}
            self.replies[f"{module}.get_light_state"] = info["light_state"]
            return {**info["light_state"], "err_code": 0}
        elif method != "reboot":
            return self.replies.get("/".join([i for i in ids if i] + [f"{module}.{method}"]))
        return {"err_code": 0}

    # SMART

    def smart_call(self, request, child=None):
        method, args = request["method"], request.get("params")
        if method == "multipleRequest":
            return {"error_code": 0, "result": {"responses": [
                {"method": r["method"], **self.smart_call(r, child)} for r in args["requests"]]}}
        if method == "control_child":
            return {"error_code": 0, "result": {"responseData": self.smart_call(
                args["requestData"], args["device_id"])}}
        with self.lock:
            at = f"{child}/" if child else ""
            if method.startswith(("get_", "component_nego")):
                reply = self.replies.get(at + method)
                return {"error_code": -1008} if reply is None else {"error_code": 0, "result": copy.deepcopy(reply)}
            self.log.append([[child] if child else [], method, args])
            if self.reject is not None:
                return {"error_code": self.reject}
            get = lambda key: self.replies[at + key]
            if method == "set_device_info":
                info = get("get_device_info")
                if "brightness" in info:  # a light that is set also comes on
                    args = {"device_on": True, **args}
                if args.get("device_on", info["device_on"]) != info["device_on"]:
                    info["on_time"] = int(args["device_on"])
                info.update({k: v for k, v in args.items() if k in info})
            elif method == "set_led_info":
                get("get_led_info")["led_rule"] = args["led_rule"]
            elif method == "set_auto_off_config":
                get("get_auto_off_config").update(args)
            elif method == "set_auto_update_info":
                get("get_auto_update_info").update(args)
            elif method == "set_on_off_gradually_info":
                state = get("get_on_off_gradually_info")
                for key, value in args.items():
                    state[key].update(value) if isinstance(value, dict) else state.update({key: value})
            elif method == "set_protection_power":
                get("get_protection_power").update(args)
            elif method == "set_child_protection":
                get("get_device_info")["child_protection"] = args["enable"]
            elif method == "set_dynamic_light_effect_rule_enable":
                info, rules = get("get_device_info"), get("get_dynamic_light_effect_rules")
                info["dynamic_light_effect_enable"] = rules["enable"] = args["enable"]
                for reply, key in ((info, "dynamic_light_effect_id"), (rules, "current_rule_id")):
                    reply.pop(key, None)
                    if args["enable"]:
                        reply[key] = args["id"]
            elif method == "edit_dynamic_light_effect_rule":
                rules = get("get_dynamic_light_effect_rules")["rule_list"]
                rules[:] = [{**r, **args} if r["id"] == args["id"] else r for r in rules]
            elif method != "device_reboot":
                return {"error_code": -1008}
            return {"error_code": 0}

    def answer(self, text):
        request = json.loads(text)
        return json.dumps(self.smart_call(request) if self.smart else self.iot(request), separators=(",", ":"))

    # Discovery

    def found(self):
        if self.protocol == "xor":
            return xor(json.dumps({"system": {"get_sysinfo": self.replies["system.get_sysinfo"]}}).encode())
        info = self.replies.get("get_device_info") or self.replies["system.get_sysinfo"]
        return b"\x02\x00\x00\x01" + bytes(12) + json.dumps({"error_code": 0, "result": {
            "device_id": hashlib.md5(self.name.encode()).hexdigest(), "owner": "", "ip": "127.0.0.1",
            "device_type": info.get("type") or info["mic_type"], "device_model": info["model"],
            "mac": info["mac"].replace(":", "-"), "is_support_iot_cloud": True, "obd_src": "tplink",
            "factory_default": False, "mgt_encrypt_schm": {
                "is_support_https": False, "encrypt_type": "KLAP", "http_port": self.port,
                "lv": 1 if self.protocol == "klap1" else 2}}}).encode()

    def leave(self):
        self.away = True
        for s in list(self.sockets):
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass


# ---- the protocols ----


def xor(plain):
    key, out = 171, bytearray()
    for b in plain:
        key ^= b
        out.append(key)
    return bytes(out)


def unxor(cipher):
    key, out = 171, bytearray()
    for b in cipher:
        out.append(key ^ b)
        key = b
    return bytes(out)


def aes_tables():
    exp, value = [], 1
    for _ in range(255):
        exp.append(value)
        value ^= (value << 1) ^ (0x11B if value & 0x80 else 0)
        value &= 0xFF
    sbox = [0x63] * 256
    for n in range(255):
        x = exp[-n % 255]
        sbox[exp[n]] = 0x63 ^ x ^ (x << 1 | x >> 7) & 255 ^ (x << 2 | x >> 6) & 255 ^ (
            x << 3 | x >> 5) & 255 ^ (x << 4 | x >> 4) & 255
    return exp, sbox


EXP, SBOX = aes_tables()
LOG = {v: n for n, v in enumerate(EXP)}
UNSBOX = [SBOX.index(n) for n in range(256)]


def mul(a, b):
    return EXP[(LOG[a] + LOG[b]) % 255] if a and b else 0


MUL = {n: [mul(n, x) for x in range(256)] for n in (1, 2, 3, 9, 11, 13, 14)}


class Aes:
    """AES-128-CBC with PKCS#7, slow but dependency-free."""

    def __init__(self, key):
        words, rcon = [list(key[i:i + 4]) for i in range(0, 16, 4)], 1
        for i in range(4, 44):
            w = list(words[i - 1])
            if i % 4 == 0:
                w = [SBOX[b] for b in w[1:] + w[:1]]
                w[0] ^= rcon
                rcon = mul(rcon, 2)
            words.append([a ^ b for a, b in zip(words[i - 4], w)])
        self.keys = [sum(words[i:i + 4], []) for i in range(0, 44, 4)]

    @staticmethod
    def mix(s, row):
        tables = [MUL[r] for r in row]
        return [tables[(j - i) % 4][s[c]] ^ tables[(j + 1 - i) % 4][s[c + 1]] ^ tables[(j + 2 - i) % 4][s[c + 2]]
                ^ tables[(j + 3 - i) % 4][s[c + 3]] for c in range(0, 16, 4) for i in range(4) for j in (0,)]

    def block(self, s):
        s = [a ^ b for a, b in zip(s, self.keys[0])]
        for n in range(1, 11):
            s = [SBOX[s[(i + 4 * (i % 4)) % 16]] for i in range(16)]
            if n < 10:
                s = self.mix(s, (2, 3, 1, 1))
            s = [a ^ b for a, b in zip(s, self.keys[n])]
        return bytes(s)

    def unblock(self, s):
        s = list(s)
        for n in range(10, 0, -1):
            s = [a ^ b for a, b in zip(s, self.keys[n])]
            if n < 10:
                s = self.mix(s, (14, 11, 13, 9))
            s = [UNSBOX[s[(i - 4 * (i % 4)) % 16]] for i in range(16)]
        return bytes(a ^ b for a, b in zip(s, self.keys[0]))

    def encrypt(self, iv, data):
        pad = 16 - len(data) % 16
        data, out = data + bytes([pad]) * pad, b""
        for i in range(0, len(data), 16):
            iv = self.block(bytes(a ^ b for a, b in zip(data[i:i + 16], iv)))
            out += iv
        return out

    def decrypt(self, iv, data):
        out = b""
        for i in range(0, len(data), 16):
            out += bytes(a ^ b for a, b in zip(self.unblock(data[i:i + 16]), iv))
            iv = data[i:i + 16]
        return out[:-out[-1]]


def sha256(*parts):
    return hashlib.sha256(b"".join(parts)).digest()


class XorHandler(socketserver.BaseRequestHandler):
    def handle(self):
        device = self.server.device
        device.sockets.add(self.request)
        try:
            while not device.away:
                size = self.read(4)
                if not size:
                    return
                text = unxor(self.read(struct.unpack(">I", size)[0]))
                if device.away:
                    return
                reply = xor(device.answer(text).encode())
                self.request.sendall(struct.pack(">I", len(reply)) + reply)
        except OSError:
            pass
        finally:
            device.sockets.discard(self.request)

    def read(self, n):
        out = b""
        while len(out) < n:
            more = self.request.recv(n - len(out))
            if not more:
                return b""
            out += more
        return out


class KlapHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    disable_nagle_algorithm = True

    def setup(self):
        super().setup()
        self.server.device.sockets.add(self.connection)

    def finish(self):
        self.server.device.sockets.discard(self.connection)
        try:
            super().finish()
        except OSError:
            pass

    def do_POST(self):
        server, device = self.server, self.server.device
        body = self.rfile.read(int(self.headers["Content-Length"]))
        if device.away:
            self.close_connection = True
            return
        path, _, query = self.path.partition("?")
        old = device.protocol == "klap1"
        if path == "/app/handshake1":
            server.local, server.remote, server.ready = body, os.urandom(16), False
            server.sid = os.urandom(8).hex().upper()
            seeds = body if old else body + server.remote
            return self.reply(200, server.remote + sha256(seeds, server.auth),
                              f"TP_SESSIONID={server.sid};TIMEOUT=1440")
        if f"TP_SESSIONID={server.sid}" not in self.headers.get("Cookie", ""):
            return self.reply(403)
        seeds = server.local + server.remote + server.auth
        if path == "/app/handshake2":
            want = sha256(server.remote, server.auth) if old else sha256(server.remote, server.local, server.auth)
            server.ready = body == want
            return self.reply(200 if server.ready else 403)
        if path != "/app/request" or not server.ready:
            return self.reply(403)
        seq = struct.pack(">i", int(query.removeprefix("seq=")))
        aes, iv = Aes(sha256(b"lsk", seeds)[:16]), sha256(b"iv", seeds)[:12] + seq
        sig = sha256(b"ldk", seeds)[:28]
        if body[:32] != sha256(sig, seq, body[32:]):
            return self.reply(400)
        cipher = aes.encrypt(iv, device.answer(aes.decrypt(iv, body[32:])).encode())
        self.reply(200, sha256(sig, seq, cipher) + cipher)

    def reply(self, status, body=b"", cookie=None):
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        if cookie:
            self.send_header("Set-Cookie", cookie)
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


class Tcp(socketserver.ThreadingTCPServer):
    allow_reuse_address = daemon_threads = True

    def handle_error(self, request, client_address):
        pass


class Udp(socketserver.ThreadingUDPServer):
    allow_reuse_address = daemon_threads = True


class Discovery(socketserver.BaseRequestHandler):
    def handle(self):
        data, _ = self.request
        for device in self.server.devices:
            if not device.away and (data[:1] == b"\x02") == (device.protocol != "xor"):
                # From the device's own port, which a legacy reply doesn't name.
                device.udp.sendto(device.found(), self.client_address)


def serve(server):
    threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True).start()
    return server


def listen(device, port=0, credentials=(USER, PASSWORD)):
    """Serve one device on 127.0.0.1, with discovery on the same UDP port."""
    server = Tcp(("127.0.0.1", port), XorHandler if device.protocol == "xor" else KlapHandler)
    server.device, server.sid = device, "none"
    device.port = server.server_address[1]
    user, password = (x.encode() for x in credentials)
    if device.protocol == "klap1":
        server.auth = hashlib.md5(hashlib.md5(user).digest() + hashlib.md5(password).digest()).digest()
    else:
        server.auth = sha256(hashlib.sha1(user).digest(), hashlib.sha1(password).digest())
    udp = Udp(("127.0.0.1", device.port), Discovery)
    udp.devices, device.udp = [device], udp.socket
    return serve(server), serve(udp)


class Control(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        every = self.server.devices.values()
        if self.path == "/devices":
            self.reply([{"name": d.name, "protocol": d.protocol, "host": f"127.0.0.1:{d.port}"} for d in every])
        else:
            self.reply([[d.name, *entry] for d in every for entry in d.log])

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        device = self.server.devices[body["device"]]
        if self.path == "/set":
            with device.lock:
                device.replies.setdefault(body["key"], {}).update(body["value"])
        elif self.path == "/away":
            device.leave()
        elif self.path == "/back":
            device.away = False
        self.reply({"ok": True})

    def reply(self, value):
        body = json.dumps(value, indent=1).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def main():
    control = int(sys.argv[1])
    first = int(sys.argv[2]) if len(sys.argv) > 2 else control + 1
    every = [Device(name, *rest) for name, rest in devices().items()]
    for n, device in enumerate(every):
        listen(device, first + n)
        print(f"{device.name}: {device.protocol} 127.0.0.1:{device.port}", flush=True)
    udp = serve(Udp(("127.0.0.1", control), Discovery))
    udp.devices = every
    server = http.server.ThreadingHTTPServer(("127.0.0.1", control), Control)
    server.devices = {d.name: d for d in every}
    server.serve_forever()


if __name__ == "__main__":
    main()
