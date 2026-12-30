"""Run with HA 2026.6.1, its USB, ESPHome and Z-Wave JS requirements."""
import asyncio
import json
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
        entity = object.__new__(cls)
        entity.info = info
        case = dict(domain=info.platform, uid=helpers.get_unique_id(driver, value.value_id),
                    name=entity.generate_name(include_value_name=True, alternate_value_name=info.platform_hint if cc == 38 else None),
                    values=[data])
        if cc == 38:
            target = dict(commandClass=cc, endpoint=1, property="targetValue", metadata={"writeable": True})
            case["values"].append(target)
            entity._target_value = Value(node, target)
            case.update(state=str(entity.native_value), service="set_value", data={"value": 65.0},
                        min=entity.native_min_value, max=entity.native_max_value, unit=entity.native_unit_of_measurement)
            await entity.async_set_native_value(65.0)
        elif cc == 117:
            case.update(state=entity.current_option, service="select_option", data={"option": "Off"})
            await entity.async_select_option("Off")
        else:
            case.update(state="unknown", service="press", data={})
            await entity.async_press()
        case["command"] = node.client.async_send_command.call_args.args[0]
        cases.append(case)
    return cases


async def main():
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
    print(json.dumps({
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
