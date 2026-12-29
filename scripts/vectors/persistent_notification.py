#!/usr/bin/env python3
"""Vectors for persistent notifications: the panel in Home Assistant's
sidebar and the actions that fill it.

    .venv/bin/python -I scripts/vectors/persistent_notification.py
    cargo test -p ha-api persistent_notification

Runs on `config_flow.py`'s Home Assistant 2026.6.1 (its `run`), with
`persistent_notification` and `notify` set up, and writes
crates/ha-api/src/ws/vectors/persistent_notification.json: what each action
and `persistent_notification/get` answer, and what a
`persistent_notification/subscribe` is told after each. Random ids are
`<id>` and times `<time>`. Run it twice: the output must not change.
"""

import asyncio
import json
import pathlib
import sys

# After the standard library: this directory has an `http.py` of its own.
sys.path.append(str(pathlib.Path(__file__).resolve().parent))

import config_flow as cf  # noqa: E402

OUT = cf.WS_OUT / "persistent_notification.json"
DOMAIN = "persistent_notification"


def call(service, data=None, domain=DOMAIN, user="admin"):
    return cf.ws({"type": "call_service", "domain": domain, "service": service,
                  **({} if data is None else {"service_data": data})}, user)


GET = cf.ws({"type": f"{DOMAIN}/get"})
STEPS = [
    GET,
    call("create", {"message": "The bins", "title": "Tonight", "notification_id": "bins"}),
    call("create", {"message": "No title", "notification_id": 1234}),
    GET,
    # The same id again: in its place, and told as added.
    call("create", {"message": "The bins, again", "notification_id": "bins"}),
    GET,
    call("persistent_notification", {"message": "From notify", "title": "Hello",
                                     "target": "x", "data": {"notification_id": "n"}},
         "notify"),
    call("dismiss", {"notification_id": "nothing"}),
    call("dismiss", {"notification_id": 1234}),
    GET,
    call("dismiss_all"),
    # Told even with nothing to dismiss.
    call("dismiss_all"),
    GET,
    # An id of its own.
    call("create", {"message": "Anonymous"}),
    call("dismiss_all"),
    call("persistent_notification", {"message": "", "data": {}}, "notify"),
    call("dismiss_all"),
    call("create", {"message": 5, "title": 6}, user="user"),
    call("create", {}),
    call("create", {"message": "x", "extra": 1}),
    call("create", {"message": None}),
    call("create", {"message": "x", "title": None}),
    call("create", {"message": "x", "notification_id": None}),
    call("dismiss", {}),
    call("persistent_notification", {"title": "x"}, "notify"),
    call("persistent_notification", {"message": "x", "data": 5}, "notify"),
    cf.ws({"type": f"{DOMAIN}/get", "x": 1}),
    cf.ws({"type": f"{DOMAIN}/get"}, "user"),
]


async def main():
    cf.check_versions()
    from homeassistant.setup import async_setup_component

    # Set up with the rest, just before `run` starts Home Assistant.
    from homeassistant.core import HomeAssistant
    start = HomeAssistant.async_start

    async def with_notifications(hass):
        for domain in (DOMAIN, "notify"):
            assert await async_setup_component(hass, domain, {}), domain
        await start(hass)

    HomeAssistant.async_start = with_notifications
    result = await cf.run([("panel", {"type": f"{DOMAIN}/subscribe"})],
                          json.loads(json.dumps(STEPS)))
    for step in result["steps"]:
        # `call_service` answers with the call's context: ids.
        for reply in step["replies"]:
            if isinstance(reply.get("result"), dict):
                reply["result"].pop("context", None)
    cf.write(OUT, {"subscribe": result["subscriptions"][0], "steps": result["steps"]})


if __name__ == "__main__":
    asyncio.run(main())
