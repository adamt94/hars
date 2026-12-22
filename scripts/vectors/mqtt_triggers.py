#!/usr/bin/env python3
"""MQTT automation triggers from HA 2026.6.1. Use mqtt.py's venv.

    .venv-mqtt/bin/python -I scripts/vectors/mqtt_triggers.py

Run the schema, template rendering, subscription and message callback.
Replace only the broker subscription, delivering decoded packets directly.
"""

import asyncio
import json
from pathlib import Path
import tempfile
from unittest.mock import patch

from homeassistant import core, loader
from homeassistant.components.mqtt import trigger
from homeassistant.components.mqtt.models import ReceiveMessage
from homeassistant.helpers import template
from homeassistant.helpers.trigger import async_initialize_triggers, async_setup
import voluptuous as vol

OUT = Path(__file__).resolve().parents[2] / "crates/ha-server/tests/vectors/mqtt_triggers.json"


async def main():
    with tempfile.TemporaryDirectory() as directory:
        hass = core.HomeAssistant(directory)
        hass.config.skip_pip = True
        loader.async_setup(hass)
        await async_setup(hass)
        cases = []
        for config, messages in [
            ({"topic": "{{ room }}/+/state", "id": "door", "alias": "Entry", "qos": "2",
              "value_template": "{{ value_json.door | upper }}", "payload": "{{ wanted }}"},
             [('hall/a/state', '{"door":"shut"}', 0), ('hall/a/state', 'bad', 1),
              ('hall/b/state', '{"door":"open"}', 1), ('hall/c/state', '{"door":"OPEN"}', 2)]),
            ({"topic": "plain/#", "value_template": "{{ 1 / 0 }}"},
             [('plain/a', '', 0), ('plain/b', 'hello', 0), ('plain/c', 'null', 0),
              ('plain/d', '[1,2]', 0)]),
            ({"topic": "test/power", "payload": "ON"},
             [('test/power', 'off', 0), ('test/power', 'ON', 0)]),
            ({"topic": "test/power", "payload": ""}, [('test/power', '', 0)]),
            ({"topic": "test/temp", "encoding": "latin-1"}, [('test/temp', '20°', 0)]),
            ({"topic": "test/raw", "encoding": "", "payload": r"b'\xff'"},
             [('test/raw', 'A', 0), ('test/raw', 'ÿ', 0)]),
        ]:
            variables = {"room": "hall", "wanted": "OPEN"}
            case = {"config": config, "variables": variables, "messages": []}
            received = []

            @core.callback
            def record(values, context=None):
                data = dict(values["trigger"])
                if isinstance(data["payload"], bytes):
                    data["payload"] = list(data["payload"])
                received.append(data)

            def subscribe(hass, topic, callback, *, encoding, qos, job_type):
                nonlocal deliver
                deliver = callback
                case.update(topic=topic, qos=qos)
                return lambda: None

            deliver = None
            conf = trigger.TRIGGER_SCHEMA({"platform": "mqtt", **config})
            for value in conf.values():
                if isinstance(value, template.Template):
                    value.hass = hass
            with patch.object(trigger, "async_subscribe_internal", subscribe):
                remove = await async_initialize_triggers(
                    hass, [conf], record, "automation", "test", print, variables=variables
                )
            assert remove and deliver
            for topic, payload, qos in messages:
                raw = payload.encode(conf["encoding"] or "latin-1")
                deliver(ReceiveMessage(topic, payload if conf["encoding"] else raw, qos,
                                       False, case["topic"], 0.0))
                await hass.async_block_till_done()
                case["messages"].append({"topic": topic, "raw": list(raw), "qos": qos,
                                         "fired": received.copy()})
                received.clear()
            remove()
            cases.append(case)
        errors = []
        for cfg in [{}, {"topic": "x+"}, {"topic": "#/a"}, {"topic": "a", "qos": 3},
                    {"topic": "a", "qos": "oops"}]:
            try:
                trigger.TRIGGER_SCHEMA({"platform": "mqtt", **cfg})
            except vol.Invalid as exc:
                errors.append({"config": cfg, "error": str(exc)})
        assert len(errors) == 5
        OUT.write_text(json.dumps({"cases": cases, "errors": errors}, indent=2) + "\n")
        await hass.async_stop(force=True)


if __name__ == "__main__":
    asyncio.run(main())
