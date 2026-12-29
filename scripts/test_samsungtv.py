"""Samsung Smart TV offline WebSocket tests."""

import asyncio
import json
import sys
import unittest
from contextlib import asynccontextmanager
from pathlib import Path
from unittest.mock import AsyncMock, Mock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "plugins/samsungtv"))
import samsungtv_plugin as tv

sys.path.pop(0)
HA = json.loads((ROOT / "scripts/vectors/samsungtv.json").read_text())
DATA = {
    "host": "192.0.2.1",
    "port": 8002,
    "token": "mock",
    "method": "websocket",
    "mac": "02:00:00:00:00:01",
    "model": "Demo",
    "manufacturer": "Samsung",
}


class MockTransport:
    def __init__(self):
        self.uid = "stable"
        self.sent = []
        self.events = asyncio.Queue()
        self.connected = []
        self.token = "mock"

    async def info(self, host, port):
        return self.uid, {
            "name": "[TV] Den",
            "modelName": "Demo",
            "wifiMac": DATA["mac"],
        }

    @asynccontextmanager
    async def connect(self, data):
        self.connected.append(data.copy())
        yield self, self.token

    async def send_json(self, msg):
        self.sent.append(msg)

    async def receive_json(self):
        msg = await self.events.get()
        if isinstance(msg, Exception):
            raise msg
        return msg


class TestSamsung(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.t = MockTransport()
        self.out = []
        self.wake = Mock()
        self.plugin = tv.Plugin(self.t, self.wake, lambda **msg: self.out.append(msg))
        self.addAsyncCleanup(self.plugin.close)
        self.p = {
            "entry_id": "e",
            "unique_id": "stable",
            "title": "Den",
            "data": DATA.copy(),
        }

    async def start(self):
        await self.plugin.handle("entry.setup", self.p)
        await asyncio.sleep(0)
        return self.plugin.entries["e"]

    async def call(self, service, domain="media_player", **data):
        await self.plugin.handle(
            "entity.call",
            {
                "entry_id": "e",
                "unique_id": domain + ":stable",
                "domain": domain,
                "service": service,
                "data": data,
            },
        )

    async def flow(self, step, **data):
        return await self.plugin.handle(
            "flow.step", {"flow_id": "f", "step_id": step, "input": data}
        )

    async def test_setup(self):
        for bad in ("127.0.0.1", "a/b", "169.254.169.254"):
            self.assertTrue((await self.flow("user", host=bad))["errors"])
        await self.flow("user", host=DATA["host"])
        result = await self.flow("pairing")
        self.assertEqual(result["data"], DATA)
        self.assertEqual(result["title"], "Den (Demo)")
        self.assertEqual(result["unique_id"], "stable")
        await self.start()
        self.assertEqual(
            (await self.flow("user", host=DATA["host"]))["reason"], "already_configured"
        )

    async def test_import_and_controls(self):
        await self.start()
        self.assertEqual(
            self.out[1]["params"]["supported_features"], HA["features"] & ~4 | 128
        )
        self.assertEqual(
            {m["params"]["unique_id"] for m in self.out[-2:]},
            {"remote:stable", "media_player:stable"},
        )
        self.assertEqual(tv.SOURCES, HA["sources"])
        self.t.events.put_nowait(
            {
                "event": tv.APP_LIST,
                "data": {"data": [{"name": "Movies", "appId": "42"}]},
            }
        )
        await asyncio.sleep(0)
        self.assertEqual(
            self.out[-2]["params"]["attributes"]["source_list"],
            ["TV", "HDMI", "Movies"],
        )
        await self.call("select_source", source="Movies")
        await self.call("select_source", source="HDMI")
        with patch.object(tv.asyncio, "sleep", AsyncMock()):
            await self.call(
                "play_media", media_content_type="channel", media_content_id="7"
            )
            await self.call(
                "send_command", "remote", command=["KEY_HOME"], num_repeats=2
            )
        await self.call("media_play_pause")
        await self.call("media_play_pause")
        self.assertEqual(
            self.t.sent,
            [
                HA["apps"],
                HA["launch"],
                *[
                    HA["keys"][k]
                    for k in (
                        "KEY_HDMI",
                        "KEY_7",
                        "KEY_ENTER",
                        "KEY_HOME",
                        "KEY_HOME",
                        "KEY_PAUSE",
                        "KEY_PLAY",
                    )
                ],
            ],
        )

    async def test_reused_address(self):
        self.t.uid = "other"
        await self.start()
        self.assertFalse(self.t.connected)
        self.assertEqual(self.out[-1]["params"]["state"], "setup_error")
        self.assertNotIn("mock", str(self.out))

    async def test_lost_pairing(self):
        self.t.token = "new"
        await self.start()
        self.assertEqual(self.out[-1]["params"]["state"], "setup_error")
        self.assertFalse(self.t.sent)

    async def test_legacy(self):
        self.p["data"]["method"] = "encrypted"
        await self.start()
        self.assertFalse(self.t.connected)
        self.assertEqual(self.out[-1]["params"]["state"], "setup_error")

    async def test_disconnect_and_wake(self):
        player = await self.start()
        self.t.events.put_nowait(ConnectionError())
        await asyncio.sleep(0)
        self.assertEqual(self.out[-1]["params"]["state"], "off")
        await self.call("turn_on", "remote")
        self.wake.assert_any_call(DATA["mac"], ip_address=DATA["host"])
        self.wake.assert_called_with(DATA["mac"])
        await self.plugin.handle("entry.unload", self.p)
        self.assertTrue(player.task.done())

    async def test_bad_command(self):
        await self.start()
        with self.assertRaises(ValueError):
            await self.call(
                "send_command", "remote", command=["KEY_HOME"], num_repeats=10000
            )
        with self.assertRaises(ValueError):
            await self.call(
                "play_media",
                media_content_type="channel",
                media_content_id="not numeric",
            )
        self.assertEqual(self.t.sent, [HA["apps"]])

    async def test_plain_websocket_and_missing_app_list(self):
        self.p["data"]["port"] = 8001
        self.p["data"].pop("token")
        self.t.events.put_nowait({"event": tv.APP_LIST, "data": None})
        player = await self.start()
        self.assertIs(player.ws, self.t)
        await self.call("volume_up")
        self.assertEqual(self.t.sent[-1]["params"]["DataOfCmd"], "KEY_VOLUP")
