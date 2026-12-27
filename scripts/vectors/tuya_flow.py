"""Run HA 2026.6.1's Tuya flow and SDK with synthetic login replies.

Use the environment from tuya.py. Run .venv-tuya/bin/python -I scripts/vectors/tuya_flow.py.
"""
import asyncio
import json
from importlib.metadata import version
from pathlib import Path
from unittest.mock import AsyncMock, Mock, patch

from homeassistant.config_entries import ConfigEntry

import voluptuous_serialize as vs
from homeassistant.components.tuya.config_flow import TuyaConfigFlow
from homeassistant.helpers.config_validation import custom_serializer

OUT = Path(__file__).resolve().parents[2] / "crates/ha-integrations/src/tuya/vectors/config_flow.json"


async def main():
    assert version("homeassistant") == "2026.6.1"
    assert version("tuya-device-sharing-sdk") == "0.2.8"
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

    answers = [None, {"user_code": "bad"}, {"user_code": "code"}, {"QR": None}, {"QR": "untrusted"}]
    responses = [error, qr("first"), error, qr("second"), login]
    for source, answers, responses, path in [
        ("user", answers, responses, OUT),
        ("reauth", [{"user_code": "code"}, {}], [qr("first"), login], OUT.with_name("reauth.json")),
        ("reauth", [{"user_code": "bad"}, {"user_code": "code"}, {}],
         [error, qr("first"), login], OUT.with_name("reauth_fallback.json")),
    ]:
        rows = []
        flow = TuyaConfigFlow()
        flow.hass = Mock(async_add_executor_job=asyncio.to_thread)
        flow.context = {"source": source}
        if source == "reauth":
            entry = Mock(title="Tuya", entry_id="tuya1", domain="tuya", unique_id=None,
                         update_listeners=[], data=answers[0], _reauth_lock=asyncio.Lock())
            entry.async_get_active_flows.return_value = []
            entries = flow.hass.config_entries
            entries.async_get_known_entry.return_value = entry
            entries.flow.async_init = AsyncMock(return_value={"type": "abort"})
            await ConfigEntry._async_init_reauth(entry, flow.hass)
            flow.context = entries.flow.async_init.call_args.kwargs["context"]
        flow.flow_id = "test"
        flow.handler = "tuya"
        replies = iter(responses)
        step = source
        schema = None
        with patch("requests.Session.request", side_effect=request):
            for answer in answers:
                requests = []
                values = schema(answer) if schema is not None else answer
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
                    row["data"] = entries.async_update_entry.call_args.kwargs["data"]
                    entries.async_schedule_reload.assert_called_once_with("tuya1")
                if source == "reauth":
                    row["context"] = flow.context
                rows.append(row)
        path.write_text(json.dumps(rows, indent=2, sort_keys=True) + "\n")


asyncio.run(main())
