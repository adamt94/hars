"""Run with Python 3.14 and homeassistant==2026.6.1. Only loopback is used."""

import asyncio
import importlib.metadata
import json
import pathlib
import shutil
import socket
import tempfile

OUT = pathlib.Path(__file__).resolve().parents[2] / "crates/ha-api/src/ws/vectors/profile_tokens.json"


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


async def main():
    assert importlib.metadata.version("homeassistant") == "2026.6.1"
    from homeassistant import bootstrap, core, loader
    from homeassistant.auth import auth_manager_from_config
    from homeassistant.config_entries import ConfigEntries
    from homeassistant.setup import async_setup_component
    import aiohttp

    tmp = pathlib.Path(tempfile.mkdtemp())
    try:
        hass = core.HomeAssistant(str(tmp))
        hass.config.skip_pip = True
        await hass.config.async_load()
        loader.async_setup(hass)
        hass.config_entries = ConfigEntries(hass, {})
        await hass.config_entries.async_initialize()
        await bootstrap.async_load_base_functionality(hass)
        hass.auth = await auth_manager_from_config(hass, [{"type": "homeassistant"}], [])
        port = free_port()
        conf = {"http": {"server_port": port, "server_host": "127.0.0.1"}}
        for domain in ("http", "auth", "websocket_api"):
            assert await async_setup_component(hass, domain, conf), domain
        await hass.async_start()
        await hass.async_block_till_done()
        user = await hass.auth.async_create_user("example")
        refresh = await hass.auth.async_create_refresh_token(user, "http://127.0.0.1:8123/")
        token = hass.auth.async_create_access_token(refresh)
        create = {"type": "auth/long_lived_access_token", "client_name": "Example",
                  "client_icon": "mdi:home", "lifespan": 3650}
        listing = {"type": "auth/refresh_tokens"}
        delete = {"type": "auth/delete_refresh_token", "refresh_token_id": "<id>"}
        steps = []
        async with aiohttp.ClientSession() as session:
            async with session.ws_connect(f"http://127.0.0.1:{port}/api/websocket") as ws:
                await ws.receive_json()
                await ws.send_json({"type": "auth", "access_token": token})
                assert (await ws.receive_json())["type"] == "auth_ok"
                for i, command in enumerate([create, create, listing, delete, delete,
                                             dict(create, lifespan="bad"),
                                             dict(create, client_name=1, lifespan="bad"),
                                             dict(create, lifespan=2**63),
                                             dict(create, foo=1, bar=2)], 1):
                    msg = dict(command, id=i)
                    sent = dict(msg, refresh_token_id=target) if command == delete else msg
                    await ws.send_json(sent)
                    reply = await asyncio.wait_for(ws.receive_json(), 10)
                    if i == 1:
                        assert reply["success"] and isinstance(reply["result"], str)
                        reply["result"] = "<access>"
                    elif command == listing:
                        current, row = reply["result"]
                        assert current["is_current"]
                        target = row["id"]
                        row.update(id="<id>", created_at="<time>", last_used_at="<time>")
                        reply["result"] = [row]
                    elif command["type"] == create["type"]:
                        assert not reply["success"]
                    steps.append({"input": msg, "reply": reply})
        await hass.async_stop(force=True)
    finally:
        shutil.rmtree(tmp)
    OUT.write_text(json.dumps(steps, indent=2) + "\n")


if __name__ == "__main__":
    asyncio.run(main())
