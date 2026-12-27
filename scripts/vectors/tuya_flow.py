"""Run HA 2026.6.1's Tuya flow and SDK with synthetic login replies.

Use the environment from tuya.py. Run .venv-tuya/bin/python -I scripts/vectors/tuya_flow.py.
"""
import asyncio
import json
from importlib.metadata import version
from pathlib import Path
from unittest.mock import Mock, patch

import voluptuous_serialize as vs
from homeassistant.components.tuya.config_flow import TuyaConfigFlow
from homeassistant.helpers.config_validation import custom_serializer

OUT = Path(__file__).resolve().parents[2] / "crates/ha-integrations/src/tuya/vectors/config_flow.json"


async def main():
    assert version("homeassistant") == "2026.6.1"
    assert version("tuya-device-sharing-sdk") == "0.2.8"
    rows = []
    requests = []

    def request(method, url, **kwargs):
        reply = next(replies)
        requests.append([method, url, reply])
        return Mock(json=lambda: reply)

    error = {"success": False, "msg": "Expired", "code": 1001}
    login = {"success": True, "t": 4102444800000, "result": {
        "uid": "uid", "access_token": "access1", "refresh_token": "refresh1",
        "expire_time": 3600, "endpoint": "https://example.invalid",
        "terminal_id": "term", "username": "Example"}}
    def qr(token):
        return {"success": True, "result": {"qrcode": token}}

    source = "user"
    answers = [None, {"user_code": "bad"}, {"user_code": "code"}, {"QR": None}, {"QR": "untrusted"}]
    responses = [error, qr("first"), error, qr("second"), login]
    flow = TuyaConfigFlow()
    flow.hass = Mock(async_add_executor_job=asyncio.to_thread)
    flow.context = {"source": source}
    flow.flow_id = "test"
    flow.handler = "tuya"
    replies = iter(responses)
    step = source
    with patch("requests.Session.request", side_effect=request):
        for answer in answers:
            requests = []
            values = schema(answer) if answer is not None else None
            result = await getattr(flow, f"async_step_{step}")(values)
            row = {"source": source, "input": answer, "requests": requests,
                   "type": result["type"]}
            if result["type"] == "form":
                step = row["step"] = result["step_id"]
                schema = result["data_schema"]
                row["schema"] = vs.convert(schema, custom_serializer=custom_serializer)
                row["errors"] = result.get("errors")
                row["placeholders"] = result.get("description_placeholders")
            elif result["type"] == "create_entry":
                row.update(title=result["title"], data=result["data"])
            else:
                row["reason"] = result["reason"]
            rows.append(row)
    OUT.write_text(json.dumps(rows, indent=2, sort_keys=True) + "\n")


asyncio.run(main())
