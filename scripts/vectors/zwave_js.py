"""Run with HA 2026.6.1, its USB, ESPHome and Z-Wave JS requirements."""
import asyncio
import json
import sys
from importlib.metadata import version
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock, patch

from homeassistant.components.zwave_js import config_flow, discovery, helpers
from homeassistant.components.zwave_js.const import USER_AGENT
from homeassistant.components.zwave_js.switch import ZWaveSwitch
from zwave_js_server.client import Client
from zwave_js_server.model.node import Node
from zwave_js_server.model.value import Value, get_value_id_str


async def handshake(version):
    greeting = dict(type="version", homeId=42, minSchemaVersion=1,
                    maxSchemaVersion=version, driverVersion="15.0.0", serverVersion="3.0.0")
    session = AsyncMock()
    session.ws_connect.return_value.closed = False
    client = Client("ws://localhost:3000", session, additional_user_agent_components=USER_AGENT)
    messages = []
    replies = [greeting, {"success": True}, {"success": True, "result": {"config": {}}},
               {"success": True, "result": {"state": {}}}]
    with patch.object(client, "_send_json_message", side_effect=messages.append), \
         patch.object(client, "_receive_json_or_raise", side_effect=replies), \
         patch.object(client, "receive_until_closed"), patch("zwave_js_server.client.Driver"):
        await client.connect()
        await client.listen(asyncio.Event())
    return {"greeting": greeting, "requests": messages}


def discover(classes):
    node = SimpleNamespace(node_id=7, values={}, endpoints={}, device_class=None,
                           manufacturer_id=None, product_id=None, product_type=None,
                           firmware_version=None)
    device = SimpleNamespace(id="fixture", name="Test plug", name_by_user=None)
    for cc in classes:
        value = Value(node, {
            "commandClass": cc, "endpoint": 0,
            "property": "currentColor" if cc == 51 else "currentValue",
            "metadata": {"type": {37: "boolean", 38: "number", 51: "any"}[cc]},
        })
        node.values[value.value_id] = value
    primary = next(iter(node.values.values()))
    info = next(discovery.async_discover_single_value(primary, device, {device.id: set()}))
    return {"values": [v.data for v in node.values.values()], "platform": info.platform}


def names(endpoints):
    node = SimpleNamespace(node_id=7, values={})
    switch = object.__new__(ZWaveSwitch)
    result = []
    for ep in endpoints:
        value = Value(node, {"commandClass": 37, "endpoint": ep, "property": "currentValue"})
        node.values[value.value_id] = value
        switch.info = SimpleNamespace(node=node, primary_value=value)
        result.append(switch.generate_name())
    return {"endpoints": endpoints, "names": result}


async def controls(driver):
    from homeassistant.components.zwave_js.button import ZwaveBooleanNodeButton
    from homeassistant.components.zwave_js.number import ZwaveNumberEntity
    from homeassistant.components.zwave_js.select import ZwaveSelectEntity

    cases = []
    for cc, prop, label, raw, metadata, cls in [
        (38, "currentValue", "Dimmer", 42, dict(min=0, max=99, unit="%", writeable=False), ZwaveNumberEntity),
        (117, "local", "Local protection", 2, dict(states={"0": "Off", "2": "Locked"}), ZwaveSelectEntity),
        (117, "rf", "RF protection", 0, dict(states={"0": "Off", "1": "Protected"}), ZwaveSelectEntity),
        (50, "reset", "Reset meter", False, {}, ZwaveBooleanNodeButton),
        (135, 80, "Identify", False, dict(readable=False), ZwaveBooleanNodeButton),
    ]:
        node = SimpleNamespace(node_id=7, values={}, endpoints={}, device_class=SimpleNamespace(
            generic=SimpleNamespace(label="Thermostat"), specific=SimpleNamespace(label="Test")),
            manufacturer_id=None, product_id=None, product_type=None, firmware_version=None,
            client=AsyncMock(), status=4, status_event=asyncio.Event())
        node.client.async_send_command.return_value = {"result": {"status": 255}}
        node.async_send_command = Node.async_send_command.__get__(node)
        node.async_set_value = Node.async_set_value.__get__(node)
        data = dict(commandClass=cc, endpoint=1, property=prop, value=raw,
                    metadata={"type": "boolean" if isinstance(raw, bool) else "number",
                              "label": label, "writeable": True, "readable": True, **metadata})
        if cc == 135:
            data["propertyKey"] = 1
        value = Value(node, data)
        node.values[value.value_id] = value
        device = SimpleNamespace(id="fixture", name="Test device", name_by_user=None)
        info = next(discovery.async_discover_single_value(value, device, {device.id: set()}))
        values = [data]
        if cc == 38:
            target = Value(node, dict(commandClass=cc, endpoint=1, property="targetValue",
                                      metadata={"writeable": True}))
            node.values[target.value_id] = target
            values.append(target.data)
        entity = cls(Mock(), driver, info)
        case = dict(domain=info.platform, uid=entity.unique_id, name=entity.name,
                    category=entity.entity_category, values=values)
        if cc == 38:
            case.update(mode=entity.mode, step=entity.step)
            case.update(state=str(entity.native_value), service="set_value", data={"value": 65.0},
                        min=entity.native_min_value, max=entity.native_max_value, unit=entity.native_unit_of_measurement)
            await entity.async_set_native_value(65.0)
        elif cc == 117:
            case.update(options=entity.options, state=entity.current_option, service="select_option", data={"option": "Off"})
            await entity.async_select_option("Off")
        else:
            case.update(state="unknown", service="press", data={})
            await entity.async_press()
        case["command"] = node.client.async_send_command.call_args.args[0]
        cases.append(case)
    return cases


async def locks(driver):
    from homeassistant.components.zwave_js.lock import ZWaveLock
    from homeassistant.components.zwave_js.select import ZWaveDoorLockSelectEntity

    cases = []
    for classes in ([118], [98], [118, 98]):
        node = SimpleNamespace(node_id=7, values={}, endpoints={}, device_class=None,
            manufacturer_id=None, product_id=None, product_type=None, firmware_version=None,
            client=AsyncMock(), status=4, status_event=asyncio.Event())
        node.client.async_send_command.return_value = {"result": {"status": 255}}
        node.async_send_command = Node.async_send_command.__get__(node)
        node.async_set_value = Node.async_set_value.__get__(node)
        for cc in classes:
            for prop, raw, metadata in ([
                ("currentMode", 255, dict(type="number", label="Lock mode", writeable=False,
                    states={"0": "Unsecured", "1": "Timed", "255": "Secured"})),
                ("targetMode", 255, dict(type="number", writeable=True)),
            ] if cc == 98 else [("locked", True, dict(type="boolean", writeable=True))]):
                value = Value(node, dict(commandClass=cc, endpoint=0, property=prop,
                                         value=raw, metadata=metadata))
                node.values[value.value_id] = value
        device = SimpleNamespace(id="fixture", name="Test lock", name_by_user=None)
        discovered = {device.id: set()}
        case = dict(values=[v.data.copy() for v in node.values.values()], entities=[])
        for value in node.values.values():
            for info in discovery.async_discover_single_value(value, device, discovered):
                cls = ZWaveLock if info.platform == "lock" else ZWaveDoorLockSelectEntity
                entity = cls(Mock(), driver, info)
                row = dict(domain=info.platform, uid=entity.unique_id, name=entity.name,
                           category=entity.entity_category, commands=[], reports=[])
                case["entities"].append(row)
                if info.platform == "lock":
                    for action in (entity.async_lock, entity.async_unlock):
                        await action()
                        row["commands"].append(node.client.async_send_command.call_args.args[0])
                else:
                    row["options"] = entity.options
                    await entity.async_select_option("Timed")
                    row["commands"].append(node.client.async_send_command.call_args.args[0])
                for raw in ([255, 0, 1, 254, None] if value.command_class == 98 else [True, False, None]):
                    value.update({"value": raw})
                    row["reports"].append([raw, entity.state])
        cases.append(case)
    return cases


async def colors(driver):
    from homeassistant.components.zwave_js.light import MULTI_COLOR_MAP, ZwaveLight, ZwaveColorOnOffLight

    cases = []
    for cc, keys in [(38, [2, 3, 4]), (38, [0, 2, 3, 4]), (38, [1, 2, 3, 4]),
                     (38, [0, 1, 2, 3, 4]), (38, [0, 1]), (37, [2, 3, 4]), (51, [2, 3, 4])]:
        node = SimpleNamespace(node_id=7, values={}, endpoints={}, device_class=None,
                               manufacturer_id=None, product_id=None, product_type=None,
                               firmware_version=None, client=AsyncMock(), status=4, status_event=asyncio.Event())
        node.client.async_send_command.return_value = {"result": {"status": 255}}
        node.async_send_command = Node.async_send_command.__get__(node)
        node.async_set_value = Node.async_set_value.__get__(node)

        def add(command, prop, kind, raw, **kwargs):
            meta = dict(type=kind, writeable=prop.startswith("target"))
            if prop == "targetColor":
                meta["valueChangeOptions"] = ["transitionDuration"]
            value = Value(node, dict(commandClass=command, endpoint=1, property=prop,
                                     value=raw, metadata=meta, **kwargs))
            node.values[value.value_id] = value
            return value

        if cc != 51:
            for prop in ("currentValue", "targetValue"):
                add(cc, prop, "boolean" if cc == 37 else "number", True if cc == 37 else 49)
        channels = {MULTI_COLOR_MAP[k]: [128, 127, 40, 100, 20][k] for k in keys}
        combined = add(51, "currentColor", "any", channels)
        add(51, "targetColor", "any", channels)
        for k in keys:
            for prop in ("currentColor", "targetColor"):
                add(51, prop, "number", channels[MULTI_COLOR_MAP[k]], propertyKey=k)
        device = SimpleNamespace(id="fixture", name="Test color", name_by_user=None)
        info = next(discovery.async_discover_single_value(next(iter(node.values.values())), device, {device.id: set()}))
        assert info.platform == "light"
        entity = (ZwaveColorOnOffLight if info.platform_hint == "color_onoff" else ZwaveLight)(Mock(), driver, info)
        entity.async_write_ha_state = Mock()
        case = dict(uid=entity.unique_id, values=[v.data.copy() for v in node.values.values()],
                    modes=sorted(entity.supported_color_modes), features=entity.supported_features,
                    reports=[], commands=[])
        for raw in [channels, dict.fromkeys(channels, 0), channels]:
            combined.update({"value": raw})
            entity.on_value_update()
            mode = entity.color_mode
            case["reports"].append([raw, entity.state, entity.state_attributes["brightness"], mode,
                                    {"hs": entity.hs_color, "color_temp": entity.color_temp_kelvin,
                                     "rgbw": entity.rgbw_color}.get(mode)])
        actions = [("turn_on", {"brightness": 123}), ("turn_off", {}), ("turn_on", {})]
        if "hs" in case["modes"]:
            actions += [("turn_on", {"hs_color": [210, 75], "transition": 2.7, "brightness": 80})]
        if "color_temp" in case["modes"]:
            actions += [("turn_on", {"color_temp_kelvin": k}) for k in (2000, 4170, 6500)]
        if "rgbw" in case["modes"]:
            actions += [("turn_on", {"rgbw_color": [10, 30, 60, 90]})]
        for service, data in actions:
            node.client.async_send_command.reset_mock()
            await getattr(entity, "async_" + service)(**data)
            case["commands"].append([service, data, [c.args[0] for c in node.client.async_send_command.call_args_list]])
        cases.append(case)
    return cases


async def levels(driver):
    from homeassistant.components.zwave_js.light import ZwaveLight
    from homeassistant.components.zwave_js.fan import ZwaveFan

    cases = []
    for specific, transition in [("Power Switch Multilevel", True),
                                 ("Power Switch Multilevel", False), ("Fan Switch", False)]:
        node = SimpleNamespace(node_id=7, values={}, endpoints={}, device_class=SimpleNamespace(
            generic=SimpleNamespace(label="Multilevel Switch"), specific=SimpleNamespace(label=specific)),
            manufacturer_id=None, product_id=None, product_type=None, firmware_version=None,
            client=AsyncMock(), status=4, status_event=asyncio.Event())
        node.client.async_send_command.return_value = {"result": {"status": 255}}
        node.async_send_command = Node.async_send_command.__get__(node)
        node.async_set_value = Node.async_set_value.__get__(node)
        for prop in ("currentValue", "targetValue"):
            meta = dict(type="number", writeable=prop == "targetValue")
            if transition and meta["writeable"]:
                meta["valueChangeOptions"] = ["transitionDuration"]
            value = Value(node, dict(commandClass=38, endpoint=1, property=prop, value=0, metadata=meta))
            node.values[value.value_id] = value
        primary = next(iter(node.values.values()))
        device = SimpleNamespace(id="fixture", name="Test level", name_by_user=None)
        info = next(discovery.async_discover_single_value(primary, device, {device.id: set()}))
        light = info.platform == "light"
        entity = (ZwaveLight if light else ZwaveFan)(Mock(), driver, info)
        entity.async_write_ha_state = Mock()
        case = dict(domain=info.platform, uid=entity.unique_id, specific=specific,
                    values=[v.data.copy() for v in node.values.values()],
                    features=entity.supported_features, reports=[], commands=[])
        for raw in [None, 0, 1, 33, 49, 50, 98, 99]:
            primary.update({"value": raw})
            case["reports"].append([raw, entity.state, entity.brightness if light else entity.percentage])
        actions = [("turn_on", {}), ("turn_off", {})]
        if light:
            actions += [("turn_on", {"brightness": b}) for b in (1, 128, 255)]
            actions += [("turn_on", {"brightness": 50, "transition": 3.7}), ("turn_off", {"transition": 0})]
        else:
            actions += [("set_percentage", {"percentage": p}) for p in (0, 1, 50, 99, 100)]
            actions += [("turn_on", {"percentage": 67})]
        for service, data in actions:
            await getattr(entity, "async_" + service)(**data)
            case["commands"].append([service, data, node.client.async_send_command.call_args.args[0]])
        cases.append(case)
    return cases


async def covers(driver):
    from homeassistant.components.zwave_js.cover import ZWaveMultilevelSwitchCover, ZwaveMotorizedBarrier

    cases = []
    for cc, version, stop, bounds in [(102, 1, None, {}), (38, 4, "Open", {}),
                                      (38, 3, None, {"min": 10, "max": 90})]:
        node = SimpleNamespace(node_id=7, values={}, endpoints={}, device_class=SimpleNamespace(
            generic=SimpleNamespace(label="Multilevel Switch"), specific=SimpleNamespace(label="Motor Control Class A")),
            manufacturer_id=None, product_id=None, product_type=None, firmware_version=None,
            client=AsyncMock(), status=4, status_event=asyncio.Event())
        node.async_send_command = Node.async_send_command.__get__(node)
        node.async_set_value = Node.async_set_value.__get__(node)
        barrier = cc == 102
        props = ["currentState", "targetState"] if barrier else ["currentValue", "targetValue"]
        if stop:
            props.append(stop)
        for prop in props:
            meta = dict(type="boolean" if prop == stop else "number", writeable=prop != props[0], **bounds)
            value = Value(node, dict(commandClass=cc, endpoint=1, ccVersion=version,
                                    property=prop, value=50, metadata=meta))
            node.values[value.value_id] = value
        primary = next(iter(node.values.values()))
        device = SimpleNamespace(id="fixture", name="Test cover", name_by_user=None)
        info = next(discovery.async_discover_single_value(primary, device, {device.id: set()}))
        assert info.platform == "cover"
        entity = (ZwaveMotorizedBarrier if barrier else ZWaveMultilevelSwitchCover)(Mock(), driver, info)
        entity.async_write_ha_state = Mock()
        case = dict(uid=entity.unique_id, device_class=entity.device_class,
                    values=[v.data.copy() for v in node.values.values()],
                    features=entity.supported_features, reports=[], commands=[])
        for raw in ([None, 0, 252, 253, 254, 255] if barrier else
                    [None, bounds.get("min", 0), 33, 50, bounds.get("max", 99)]):
            primary.update({"value": raw})
            entity.on_value_update()
            case["reports"].append([raw, entity.state, entity.current_cover_position])
        primary.update({"value": 50})
        actions = [("open_cover", {}, 1), ("close_cover", {}, 254)]
        if not barrier:
            actions += [("set_cover_position", {"position": 50}, 255),
                        ("set_cover_position", {"position": 75}, 1)]
        if stop:
            actions.append(("stop_cover", {}, 255))
        for service, data, status in actions:
            node.client.async_send_command.return_value = {"result": {"status": status}}
            await getattr(entity, "async_" + service)(**data)
            case["commands"].append([service, data, node.client.async_send_command.call_args.args[0],
                                     status, entity.state])
        cases.append(case)
    return cases


async def windows(driver):
    from homeassistant.components.zwave_js.cover import ZWaveWindowCovering
    from homeassistant.components.cover import CoverEntityFeature as F

    cases = []
    for keys in ([13, 23], [12], [10], [11]):
        node = SimpleNamespace(node_id=7, values={}, endpoints={}, device_class=None,
            manufacturer_id=None, product_id=None, product_type=None, firmware_version=None,
            client=AsyncMock(), status=4, status_event=asyncio.Event())
        node.async_send_command = Node.async_send_command.__get__(node)
        node.async_set_value = Node.async_set_value.__get__(node)
        for key in keys:
            label = "Bottom" if key in (12, 13) else "Slats"
            if key % 2 == 0:
                label += " (no position)"
            for prop in ("currentValue", "targetValue", "levelChangeUp", "levelChangeDown"):
                data = dict(commandClass=106, endpoint=1, property=prop, propertyKey=key,
                            propertyKeyName=label, value=25,
                            metadata=dict(type="boolean" if prop.startswith("level") else "number",
                                          writeable=prop != "currentValue"))
                value = Value(node, data)
                node.values[value.value_id] = value
        primary = next(iter(node.values.values()))
        device = SimpleNamespace(id="fixture", name="Test window", name_by_user=None)
        info = next(discovery.async_discover_single_value(primary, device, {device.id: set()}))
        assert info.platform_hint == "window_covering"
        entity = ZWaveWindowCovering(Mock(), driver, info)
        entity.async_write_ha_state = Mock()
        case = dict(uid=entity.unique_id, name=entity.name, features=entity.supported_features,
                    values=[v.data.copy() for v in node.values.values()], commands=[], reports=[])
        for raw in [0, 50, 99, None, 25]:
            for v in node.values.values():
                if v.property_ == "currentValue":
                    v.update({"value": raw})
            entity.on_value_update()
            case["reports"].append([raw, entity.state, entity.current_cover_position,
                                    entity.current_cover_tilt_position])
        for flag, service, data in [
            (F.OPEN, "open_cover", {}), (F.CLOSE, "close_cover", {}),
            (F.STOP, "stop_cover", {}), (F.SET_POSITION, "set_cover_position", {"position": 75}),
            (F.OPEN_TILT, "open_cover_tilt", {}), (F.CLOSE_TILT, "close_cover_tilt", {}),
            (F.STOP_TILT, "stop_cover_tilt", {}),
            (F.SET_TILT_POSITION, "set_cover_tilt_position", {"tilt_position": 75}),
        ]:
            if entity.supported_features & flag:
                node.client.async_send_command.return_value = {"result": {"status": 255}}
                await getattr(entity, "async_" + service)(**data)
                case["commands"].append([service, data, node.client.async_send_command.call_args.args[0], entity.state])
        cases.append(case)
    return cases


async def notifications(driver):
    """Use HA's platform callbacks, including multiple entities for one value."""
    from homeassistant.components.zwave_js import binary_sensor, sensor

    callbacks = {}
    entities = []
    entry = Mock(entry_id="test")
    entry.runtime_data.client.driver = driver

    def connect(hass, signal, callback):
        callbacks[signal] = callback

    for module in (binary_sensor, sensor):
        with patch.object(module, "async_dispatcher_connect", connect), patch.object(
            sensor.entity_platform, "async_get_current_platform", return_value=Mock()
        ):
            await module.async_setup_entry(Mock(), entry, entities.extend)

    cases = []
    for kind, key, states, legacy in [
        (1, "Smoke", [0, 1, 2, 4, 7, 9], False),
        (2, "CO", [0, 2, 4, 6], False), (3, "CO2", [0, 1, 5, 9], False),
        (4, "Heat", [0, 2, 8, 9], False), (5, "Water", [0, 2, 11, 12], False),
        (6, "Lock state", [0, 1, 2, 11], False),
        (6, "Opening state", [0, 1, 2], False),
        (6, "Door state (simple)", [22, 23], False),
        (6, "Door state", [22, 23, 5632, 5633], False),
        (6, "Door tilt state", [0, 1], False),
        (6, "Door state", [22, 23, 5632, 5633], True),
        (6, "Door tilt state", [0, 1], True),
        (6, "Door state (simple)", [22, 23], True),
        (6, "Door state (simple)", [0, 22, 23], False),
        (6, "Barrier", [0, 70], False),
        (7, "Home Security", [0, 1, 3, 5, 8], False),
        (8, "Power", [0, 2, 3, 6, 10], False),
        (9, "System", [0, 1, 8], False), (10, "Emergency", [0, 1], False),
        (14, "Siren", [0, 1], False), (18, "Gas", [0, 2, 6, 7], False),
        (12, "Appliance", [0, 4], False), (7, "Motion", [8], False),
        (7, "No states", [], False), (0, "alarmType", [0, 1, 2], False),
        (0, "alarmLevel", [], False),
        (98, "doorStatus", ["open", "closed"], False),
        (118, "doorStatus", ["open", "closed"], False),
    ]:
        node = SimpleNamespace(node_id=7, values={}, endpoints={}, device_class=None,
            manufacturer_id=None, product_id=None, product_type=None, firmware_version=None)

        def make(label, codes):
            prop = "Access Control" if kind == 6 else key
            data = dict(commandClass=113, endpoint=1, property=prop, propertyName=prop,
                        metadata=dict(type="number", label="Test label", readable=True, writeable=False,
                        ccSpecific={"notificationType": kind},
                        states={str(i): f"Event {i}" for i in codes}))
            if label == "doorStatus":
                data.update(commandClass=kind, metadata=dict(type="any", label="Door status"))
            elif kind:
                data.update(propertyKey=label, propertyKeyName=label)
            value = Value(node, data)
            node.values[value.value_id] = value
            return value

        primary = make(key, states)
        source = make("Opening state", [0, 1, 2]) if legacy else primary
        device = SimpleNamespace(id="fixture", name="Test", name_by_user=None)
        entities.clear()
        with patch.object(binary_sensor, "_async_check_legacy_entity_repair"):
            for info in discovery.async_discover_single_value(primary, device, {device.id: set()}):
                callbacks[f"zwave_js_test_add_{info.platform}"](info)
        reports = [None, 0, 1, 2, 99] if legacy else [None, *states, 99]
        case = dict(values=[v.data.copy() for v in node.values.values()], reports=reports, entities=[])
        for e in entities:
            results = []
            for raw in reports:
                source.update({"value": raw})
                state = e.state if isinstance(e, binary_sensor.BinarySensorEntity) else e.native_value
                results.append(None if state is None else str(state))
            case["entities"].append([e.unique_id, e.name, e.device_class, e.entity_category,
                                     e.entity_registry_enabled_default, results])
        cases.append(case)
    return cases


async def sirens(driver):
    from homeassistant.components.siren import TURN_ON_SCHEMA, process_turn_on_params
    from homeassistant.components.zwave_js.siren import ZwaveSirenEntity
    from homeassistant.components.zwave_js.number import ZwaveVolumeNumberEntity
    from homeassistant.components.zwave_js.select import ZwaveDefaultToneSelectEntity
    import voluptuous as vol

    cases = []
    for tones in [{"0": "Off", "1": "Chime", "10": "Bell", "255": "Default"}, {}]:
        node = SimpleNamespace(node_id=7, values={}, endpoints={}, device_class=None,
            manufacturer_id=None, product_id=None, product_type=None, firmware_version=None,
            client=AsyncMock(), status=4, status_event=asyncio.Event())
        node.client.async_send_command.return_value = {"result": {"status": 255}}
        node.async_send_command = Node.async_send_command.__get__(node)
        node.async_set_value = Node.async_set_value.__get__(node)
        device = SimpleNamespace(id="fixture", name="Test", name_by_user=None)
        for prop, label, raw, meta, cls in [
            ("toneId", "Sound", 0, dict(states=tones, valueChangeOptions=["volume"]), ZwaveSirenEntity),
            ("defaultToneId", "Tone", 1, {}, ZwaveDefaultToneSelectEntity),
            ("defaultVolume", "Volume", 33, dict(min=1, max=100), ZwaveVolumeNumberEntity),
        ]:
            if not tones and prop != "toneId":
                continue
            v = Value(node, dict(commandClass=121, endpoint=1, property=prop, value=raw,
                      metadata=dict(type="number", label=label, readable=True, writeable=True, **meta)))
            node.values[v.value_id] = v
            info = next(discovery.async_discover_single_value(v, device, {device.id: set()}))
            entity = cls(Mock(), driver, info)
            case = dict(value=v.data.copy(), domain=info.platform, uid=entity.unique_id,
                        name=entity.name, category=entity.entity_category, calls=[])
            if prop == "toneId":
                case.update(features=entity.supported_features, caps=entity.capability_attributes)
                case["reports"] = []
                for value in [1, 255, None, 0]:
                    v.update({"value": value})
                    case["reports"].append([value, entity.state])
                calls = [("turn_on", args) for args in [
                    {}, {"tone": "Bell", "volume_level": 0.125, "duration": 5},
                    {"tone": "1", "volume_level": 0}, {"tone": "Invalid"},
                    {"volume_level": 1.1}, {"duration": -1}]] + [("turn_off", {})]
            elif prop == "defaultToneId":
                case.update(options=entity.options, state=entity.current_option)
                calls = [("select_option", {"option": "Bell"})]
            else:
                case.update(state=str(entity.native_value), step=entity.native_step,
                            min=entity.native_min_value, max=entity.native_max_value)
                calls = [("set_value", {"value": 0.5})]
            for service, data in calls:
                node.client.async_send_command.reset_mock()
                try:
                    if service == "turn_on":
                        await entity.async_turn_on(**process_turn_on_params(entity, vol.Schema(TURN_ON_SCHEMA)(data)))
                    elif service == "turn_off":
                        await entity.async_turn_off()
                    elif service == "select_option":
                        await entity.async_select_option(data["option"])
                    else:
                        await entity.async_set_native_value(data["value"])
                    command = node.client.async_send_command.call_args.args[0]
                except (ValueError, vol.Invalid):
                    command = None
                case["calls"].append([service, data, command])
            cases.append(case)
    return cases


async def thermostats(driver):
    from homeassistant.components.zwave_js.climate import ZWaveClimate
    cases = []
    for modes in [None, {"0": "Off", "1": "Heat", "2": "Cool", "3": "Auto",
                         "6": "Fan", "8": "Dry", "11": "Eco heat", "13": "Away"}]:
        node = SimpleNamespace(node_id=7, values={}, endpoints={}, device_class=None,
            manufacturer_id=None, product_id=None, product_type=None, firmware_version=None,
            client=AsyncMock(), status=4, status_event=asyncio.Event())
        node.client.async_send_command.return_value = {"result": {"status": 255}}
        node.async_send_command = Node.async_send_command.__get__(node)
        node.async_set_value = Node.async_set_value.__get__(node)

        def add(cc, prop, raw, key=None, **meta):
            data = dict(commandClass=cc, endpoint=1, property=prop, value=raw,
                        metadata=dict(type="number", readable=True, writeable=True, **meta))
            if key is not None:
                data["propertyKey"] = key
            value = Value(node, data)
            node.values[value.value_id] = value
            return value

        primary = add(67, "setpoint", 20, 1, min=5, max=32, unit="°C")
        add(49, "Air temperature", 19.5, unit="°C", ccSpecific={"sensorType": 1, "scale": 0})
        if modes:
            primary = add(64, "mode", 1, states=modes)
            for key in [2, 8, 11, 13, 14]:
                add(67, "setpoint", 24, key, min=8, max=35, unit="°C")
            add(49, "Humidity", 54, unit="%", ccSpecific={"sensorType": 5, "scale": 0})
            add(66, "state", 1)
            add(68, "mode", 0, states={"0": "Auto", "1": "Low"})
            add(69, "state", 1, states={"1": "Running"})
        device = SimpleNamespace(id="fixture", name="Test thermostat", name_by_user=None)
        info = next(discovery.async_discover_single_value(primary, device, {device.id: set()}))
        entity = ZWaveClimate(Mock(), driver, info)
        case = dict(uid=entity.unique_id, name=entity.name, features=entity.supported_features,
                    hvac_modes=entity.hvac_modes, presets=entity.preset_modes, fans=entity.fan_modes,
                    values=[v.data.copy() for v in node.values.values()], reports=[], commands=[])
        for raw in ([0, 2, 3, 6, 8, 11, 13, None, 1] if modes else [20]):
            primary.update({"value": raw})
            case["reports"].append(dict(raw=raw, state=entity.hvac_mode, min_temp=entity.min_temp,
                max_temp=entity.max_temp, temperature=entity.target_temperature,
                target_temp_low=entity.target_temperature_low, target_temp_high=entity.target_temperature_high,
                hvac_action=entity.hvac_action, current_temperature=entity.current_temperature,
                current_humidity=entity.current_humidity, fan_mode=entity.fan_mode,
                preset_mode=entity.preset_mode, **(entity.extra_state_attributes or {})))
        calls = [("set_temperature", {"temperature": 21.5})]
        if modes:
            calls.extend([("set_fan_mode", {"fan_mode": "Low"}), ("set_preset_mode", {"preset_mode": "Away"}),
                          ("set_hvac_mode", {"hvac_mode": "cool"}), ("turn_off", {}), ("turn_on", {}),
                          ("set_temperature", {"target_temp_low": 19.0, "target_temp_high": 26.0})])
        for service, data in calls:
            if service == "turn_on":
                primary.update({"value": 0})
            if "target_temp_low" in data:
                primary.update({"value": 3})
            node.client.async_send_command.reset_mock()
            await getattr(entity, "async_" + service)(**data)
            case["commands"].append([service, data, [c.args[0] for c in node.client.async_send_command.call_args_list]])
        cases.append(case)
    return cases


def scales(driver):
    from homeassistant.components.zwave_js import sensor
    from zwave_js_server.const.command_class.multilevel_sensor import MULTILEVEL_SENSOR_TYPE_TO_SCALE_MAP
    from zwave_js_server.const.command_class.meter import METER_TYPE_TO_SCALE_ENUM_MAP
    from zwave_js_server.const.command_class.energy_production import ENERGY_PRODUCTION_PARAMETER_TO_SCALE_ENUM_MAP
    rows = []
    for cc, mapping, key in [(49, MULTILEVEL_SENSOR_TYPE_TO_SCALE_MAP, "sensorType"),
                             (50, METER_TYPE_TO_SCALE_ENUM_MAP, "meterType"),
                             (144, ENERGY_PRODUCTION_PARAMETER_TO_SCALE_ENUM_MAP, "parameter")]:
        for kind, units in sorted(mapping.items()):
            for unit in units:
                node = SimpleNamespace(node_id=7, values={}, endpoints={}, device_class=None,
                    manufacturer_id=None, product_id=None, product_type=None, firmware_version=None)
                meta = dict(type="number", label="Reading", unit="raw", readable=True, writeable=False,
                            ccSpecific={key: int(kind), "scale": int(unit)})
                value = Value(node, dict(commandClass=cc, endpoint=0, property="value", metadata=meta))
                node.values[value.value_id] = value
                device = SimpleNamespace(id="fixture", name="Test sensor", name_by_user=None)
                info = next(discovery.async_discover_single_value(value, device, {device.id: set()}))
                if hasattr(info, "entity_class"):
                    entity = info.entity_class(Mock(), driver, info)
                else:
                    data = info.platform_data or sensor.NumericSensorDataTemplateData()
                    cls = sensor.ZWaveMeterSensor if cc == 50 else sensor.ZWaveNumericSensor
                    entity = cls(Mock(), driver, info, sensor.get_entity_description(data),
                                 data.unit_of_measurement if cc != 50 else None)
                rows.append([cc, int(kind), int(unit), entity.device_class, entity.native_unit_of_measurement,
                            entity.state_class, entity.name, entity.entity_category, entity.entity_registry_enabled_default,
                            entity.extra_state_attributes])
    return rows


def sensors(driver):
    from homeassistant.components.zwave_js import binary_sensor, sensor

    cases = []
    for cc, prop, label, kind, generic in [
        (128, "level", "Battery level", "number", ""),
        (128, "maximumCapacity", "Capacity", "number", ""),
        (128, "temperature", "Battery temperature", "number", ""),
        (128, "chargingStatus", "Charging status", "number", ""),
        (128, "rechargeOrReplace", "Recharge", "number", ""),
        (128, "isLow", "Low battery", "boolean", ""),
        (128, "disconnected", "Disconnected", "boolean", ""),
        (128, "lowFluid", "Low fluid", "boolean", ""),
        (128, "rechargeable", "Rechargeable", "boolean", ""),
        (128, "backup", "Backup battery", "boolean", ""),
        (128, "overheating", "Overheating", "boolean", ""),
        (48, "Motion", "Motion detected", "boolean", "Binary Sensor"),
        (48, "Motion", "Motion detected", "boolean", "Notification Sensor"),
        (156, "state", "Alarm", "boolean", ""),
        (156, "severity", "Severity", "number", ""),
        (156, "type", "Alarm type", "string", ""),
        (135, 80, "Indicator", "boolean", ""),
        (135, 81, "Indicator level", "number", ""),
    ]:
        node = SimpleNamespace(node_id=7, values={}, endpoints={}, device_class=SimpleNamespace(
            generic=SimpleNamespace(label=generic), specific=SimpleNamespace(label="Test")),
            manufacturer_id=None, product_id=None, product_type=None, firmware_version=None)
        meta = dict(type=kind, label=label, readable=True, writeable=False)
        if prop == "chargingStatus":
            meta["states"] = {"0": "Idle", "1": "Active"}
        if prop == "type":
            meta["states"] = {"alarm": "Triggered"}
        value = Value(node, dict(commandClass=cc, endpoint=0, property=prop, propertyName=label, metadata=meta))
        node.values[value.value_id] = value
        device = SimpleNamespace(id="fixture", name="Test sensor", name_by_user=None)
        info = next(discovery.async_discover_single_value(value, device, {device.id: set()}))
        if info.platform == "binary_sensor":
            entity = binary_sensor.ZWaveBooleanBinarySensor(Mock(), driver, info)
        elif hasattr(info, "entity_class"):
            entity = info.entity_class(Mock(), driver, info)
        else:
            data = info.platform_data or sensor.NumericSensorDataTemplateData()
            cls = {"numeric_sensor": sensor.ZWaveNumericSensor, "list": sensor.ZWaveListSensor,
                   "string_sensor": sensor.ZwaveSensor}[info.platform_hint]
            entity = cls(Mock(), driver, info, sensor.get_entity_description(data), data.unit_of_measurement)
        case = dict(value=value.data.copy(), generic=generic, domain=info.platform,
                    name=entity.name, uid=entity.unique_id, category=entity.entity_category,
                    enabled=entity.entity_registry_enabled_default, device_class=entity.device_class,
                    unit=getattr(entity, "native_unit_of_measurement", None),
                    state_class=getattr(entity, "state_class", None), reports=[],
                    force_update=entity.force_update, capabilities=entity.capability_attributes)
        for raw in {"boolean": [True, False, None], "number": [0, 1, 42, None],
                    "string": ["alarm", "clear", None]}[kind]:
            value.update({"value": raw})
            state = entity.state if kind == "boolean" else entity.native_value
            case["reports"].append([raw, None if state is None else str(state)])
        cases.append(case)
    return cases


async def main():
    assert version("homeassistant") == "2026.6.1"
    assert version("zwave-js-server-python") == "0.71.0"
    flow = config_flow.ZWaveJSConfigFlow()
    form = await flow.async_step_manual()
    url = form["data_schema"]({})["url"]
    flow.ws_address = url
    with patch.object(flow, "_async_in_progress", return_value=[]):
        entry = flow._async_create_entry_from_vars()
    driver = SimpleNamespace(controller=SimpleNamespace(home_id=42))
    node = SimpleNamespace(node_id=7)
    switch = object.__new__(ZWaveSwitch)
    switch.info = SimpleNamespace(primary_value=SimpleNamespace(value=None))
    states = []
    for value in (None, False, True):
        switch.info.primary_value.value = value
        states.append(switch.state)
    client = AsyncMock()
    client.async_send_command.return_value = {"result": {"status": 255}}
    node.client = client
    node.status = 4
    node.status_event = asyncio.Event()
    node.async_send_command = Node.async_send_command.__get__(node)
    node.async_set_value = Node.async_set_value.__get__(node)
    switch.info.node = node
    switch._target_value = Mock(spec=Value,
        metadata=SimpleNamespace(writeable=True),
        data={"commandClass": 37, "endpoint": 0, "property": "targetValue"},
    )
    await switch.async_turn_on()
    if sys.argv[1:] == ["--colors"]:
        print("[\n" + ",\n".join(json.dumps(row) for row in await colors(driver)) + "\n]")
        return
    if sys.argv[1:] == ["--notifications"]:
        print("[\n" + ",\n".join(json.dumps(row) for row in await notifications(driver)) + "\n]")
        return
    if sys.argv[1:] == ["--scales"]:
        print("[\n" + ",\n".join(json.dumps(row, ensure_ascii=False) for row in scales(driver)) + "\n]")
        return
    print(json.dumps({
        "sirens": await sirens(driver),
        "thermostats": await thermostats(driver),
        "sensors": sensors(driver),
        "windows": await windows(driver),
        "covers": await covers(driver),
        "levels": await levels(driver),
        "locks": await locks(driver),
        "controls": await controls(driver),
        "strips": [names([1, 2]), names([0, 1, 2])],
        "discovery": [discover(ccs) for ccs in ([37], [37, 38], [37, 51], [37, 38, 51])],
        "command": client.async_send_command.call_args.args[0],
        "form": form["description_placeholders"], "title": entry["title"],
        "data": entry["data"], "device": helpers.get_device_id(driver, node)[1],
        "switch": helpers.get_unique_id(driver, get_value_id_str(node, 37, "currentValue")),
        "states": states, "sessions": [await handshake(v) for v in (47, 48, 49)]
    }, indent=2))


asyncio.run(main())
