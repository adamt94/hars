"""Exercise the HA 2026.6.1 platforms with wled 0.23.0 and no network."""
import asyncio
from copy import deepcopy
import json
from types import SimpleNamespace
from unittest.mock import Mock

from wled import Device, WLED
from homeassistant.components.wled import button, light, number, select, sensor, switch
from homeassistant.components.wled.const import LIGHT_CAPABILITIES_COLOR_MODE_MAPPING
from homeassistant.components.wled.coordinator import WLEDDataUpdateCoordinator


async def scenario(count, keep):
    raw = dict(
        info=dict(name="Ribbon", ver="0.15.1", mac="020000000001", fs=dict(pmt=15),
                  uptime=29, ws=0, leds=dict(count=60, maxpwr=400, pwr=162,
                                             seglc=[1, 3, 6][:count]),
                  ip="192.0.2.12", udpport=21324),
        state=dict(on=True, bri=157, nl=dict(on=False, dur=20, tbri=32),
                   udpn=dict(send=False, recv=True), lor=0, ps=2, pl=-1,
                   seg=[dict(on=True, bri=118, col=[[34, 62, 146, 87]], cct=93,
                             fx=2, pal=1, sx=115, ix=61, rev=True, frz=False)
                        for _ in range(count)]),
        effects=["Solid", "RSVD", "Rainbow"], palettes=["Default", "Cloud"],
        presets={"0": {}, "2": {"n": "Morning"}, "5": {"n": "Evening"},
                 "7": {"n": "Loop", "playlist": {"ps": [2, 5], "dur": [8, 8],
                                                   "transition": [1, 1]}}},
    )
    data = Device.from_dict(deepcopy(raw))
    writes = []

    async def request(uri, method="GET", data=None):
        writes.append([uri, data])

    client = WLED("fixture", _device=data)
    client.request = request
    co = SimpleNamespace(data=data, keep_main_light=keep, wled=client,
                         async_update_listeners=Mock(), last_update_success=True)
    co.has_main_light = WLEDDataUpdateCoordinator.has_main_light.fget(co)
    co.segment_ids = WLEDDataUpdateCoordinator.segment_ids.fget(co)
    case = dict(raw=raw, keep=keep, lights=[], actions=[], sensors={})

    async def action(obj, service, **params):
        writes.clear()
        await getattr(obj, "async_" + service)(**params)
        case["actions"].append([obj.unique_id, service, params, writes.copy()])

    lamps = []
    if co.has_main_light:
        lamps.append(light.WLEDMainLight(co))
    for i in range(count):
        lamps.append(light.WLEDSegmentLight(co, i))
    for lamp in lamps:
        case["lights"].append([lamp.unique_id, lamp.state, lamp.state_attributes,
                               int(lamp.supported_features), lamp.effect_list])
        params = dict(brightness=164, transition=1.25)
        if lamp.color_mode == "rgb":
            params.update(rgb_color=[12, 34, 56], effect="Rainbow")
        if lamp.color_mode == "rgbw":
            params.update(rgbw_color=[5, 6, 7, 8])
        if lamp.color_mode == "color_temp":
            params.update(color_temp_kelvin=4160)
        await action(lamp, "turn_on", **params)
        await action(lamp, "turn_off", transition=0.5)
    for desc in sensor.SENSORS:
        if desc.entity_registry_enabled_default and desc.exists_fn(data):
            obj = sensor.WLEDSensorEntity(co, desc)
            case["sensors"][obj.unique_id] = obj.native_value
    for cls in (switch.WLEDNightlightSwitch, switch.WLEDSyncSendSwitch,
                switch.WLEDSyncReceiveSwitch):
        await action(cls(co), "turn_on")
    for desc in switch.SEGMENT_SWITCHES:
        await action(switch.WLEDSegmentSwitch(co, count - 1, desc), "turn_off")
    for desc in number.NUMBERS:
        await action(number.WLEDNumber(co, count - 1, desc), "set_native_value", value=113)
    await action(select.WLEDPaletteSelect(co, count - 1), "select_option", option="Cloud")
    await action(select.WLEDPresetSelect(co), "select_option", option="Evening")
    await action(select.WLEDPlaylistSelect(co), "select_option", option="Loop")
    await action(select.WLEDLiveOverrideSelect(co), "select_option", option="2")
    await action(button.WLEDRestartButton(co), "press")
    return case


async def main():
    cases = [await scenario(n, keep) for n, keep in [(1, False), (1, True), (3, False)]]
    print(json.dumps(dict(modes=LIGHT_CAPABILITIES_COLOR_MODE_MAPPING, cases=cases), indent=2))


asyncio.run(main())
