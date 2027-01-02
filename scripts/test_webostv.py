"""Offline tests for the LG webOS plugin."""

import asyncio
import json
import socket
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import AsyncMock, Mock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "plugins/webostv"))
import webostv_plugin as plugin

sys.path.pop(0)
HA = json.loads((ROOT / "scripts/vectors/webostv.json").read_text())
DATA = {"host": "192.0.2.1", "client_secret": "mock"}


class Client:
    def __init__(self, host, key=None):
        self.host = host
        self.client_key = key
        self.tv_info = NS(hello={"deviceUUID": "stable"}, system={"modelName": "Den"})
        self.tv_state = NS(
            is_on=True,
            current_app_id=plugin.LIVE,
            current_channel={"channelName": "News"},
            apps={"app": {"id": "app", "title": "Stream"}},
            inputs={"input": {"id": "HDMI_1", "appId": "hdmi", "label": "Console"}},
            volume=32,
            muted=False,
            sound_output="tv_speaker",
            media_state=[{"playState": "playing"}],
            channels=[
                {"channelNumber": "7", "channelName": "News", "channelId": "one"},
                {"channelNumber": "8", "channelName": "News Extra", "channelId": "two"},
            ],
        )
        self.connect_task = asyncio.get_running_loop().create_future()
        for name in (
            "set_input",
            "launch_app",
            "set_channel",
            "set_volume",
            "set_mute",
            "channel_up",
            "fast_forward",
            "play",
            "pause",
            "power_off",
        ):
            setattr(self, name, AsyncMock())

    def registration_msg(self):
        return self.client_key

    async def connect(self):
        self.registration_msg()
        if self.host == "offline":
            raise OSError
        self.client_key = "mock"
        return True

    async def disconnect(self):
        self.connect_task.cancel()

    def is_connected(self):
        return not self.connect_task.done()

    async def register_state_update_callback(self, callback):
        self.callback = callback
        await callback(self.tv_state)

    def clear_state_update_callbacks(self):
        self.callback = None


class TestWebOS(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.out = []
        self.wake = Mock()
        self.host = plugin.Plugin(
            NS(WebOsClient=Client, WebOsTvPairError=PermissionError),
            self.wake,
            lambda **msg: self.out.append(msg),
        )
        self.addAsyncCleanup(self.host.close)
        self.params = {
            "entry_id": "e",
            "unique_id": "stable",
            "title": "Den",
            "data": DATA.copy(),
            "options": {},
        }

    async def setup(self):
        await self.host.handle("entry.setup", self.params)
        return self.host.entries["e"].client

    async def flow(self, step, **data):
        return await self.host.handle(
            "flow.step", {"flow_id": "f", "step_id": step, "input": data}
        )

    async def call(self, service, **data):
        await self.host.handle(
            "entity.call",
            {"entry_id": "e", "unique_id": "stable", "service": service, "data": data},
        )

    async def test_pair(self):
        self.assertIn("invalid_mac", str(await self.flow("user", host="tv", mac="bad")))
        self.assertEqual(
            (await self.flow("user", host=DATA["host"]))["step_id"], "pairing"
        )
        entry = await self.flow("pairing")
        self.assertEqual(entry["data"], DATA)
        self.assertEqual(entry["unique_id"], "stable")
        self.assertEqual(entry["title"], "LG webOS TV Den")
        await self.setup()
        self.assertEqual(
            (await self.flow("user", host=DATA["host"]))["reason"], "already_configured"
        )

    async def test_vectors(self):
        client = await self.setup()
        s = client.tv_state
        for output, app, play in [
            ("tv_speaker", plugin.LIVE, "playing"),
            ("external_speaker", "app", "paused"),
            ("lineout", "hdmi", "unloaded"),
        ]:
            s.current_app_id = app
            s.sound_output = output
            s.media_state = [{"playState": play}]
            await client.callback(s)
            msg = self.out[-1]["params"]
            self.assertEqual(
                [msg["state"], self.host.entries["e"].features, msg["attributes"]],
                HA[output],
            )

    async def test_sources_channels_and_controls(self):
        c = await self.setup()
        await self.call("select_source", source="Console")
        c.set_input.assert_awaited_with("HDMI_1")
        await self.call("select_source", source="Stream")
        c.launch_app.assert_awaited_with("app")
        await self.call(
            "play_media", media_content_type="channel", media_content_id="NEWS"
        )
        c.set_channel.assert_awaited_with("one")
        await self.call("media_next_track")
        c.channel_up.assert_awaited_once()
        c.tv_state.current_app_id = "app"
        await self.call("media_next_track")
        c.fast_forward.assert_awaited_once()
        await self.call("volume_set", volume_level=0.347)
        c.set_volume.assert_awaited_with(35)
        await self.call("volume_mute", is_volume_muted=True)
        c.set_mute.assert_awaited_with(True)
        await self.call("media_play_pause")
        c.pause.assert_awaited_once()
        await self.call("media_play_pause")
        c.play.assert_awaited_once()

    async def test_source_filter_preserves_current(self):
        self.params["options"] = {"sources": ["Con"]}
        c = await self.setup()
        self.assertEqual(
            self.out[-1]["params"]["attributes"]["source_list"], ["Console", "Live TV"]
        )
        c.tv_state.current_app_id = "app"
        await c.callback(c.tv_state)
        self.assertEqual(
            self.out[-1]["params"]["attributes"]["source_list"], ["Console", "Stream"]
        )

    async def test_offline_and_wake(self):
        self.params["data"].update(host="offline", mac="020000000001")
        await self.setup()
        self.assertEqual(self.out[-1]["params"]["state"], "off")
        self.assertIsNotNone(self.host.entries["e"].retry)
        await self.call("turn_on")
        self.wake.assert_called_once_with("020000000001")
        with self.assertRaises(ValueError):
            await self.call("volume_up")
        timer = self.host.entries["e"].retry
        await self.host.handle("entry.unload", self.params)
        self.assertTrue(timer.cancelled())

    async def test_drop_and_unload(self):
        c = await self.setup()
        c.connect_task.set_result(None)
        await asyncio.sleep(0)
        self.assertEqual(self.out[-1]["params"]["state"], "unavailable")
        self.assertIsNotNone(self.host.entries["e"].retry)
        tv = self.host.entries["e"]
        tv.retry.cancel()
        tv.reconnect()
        await tv.connecting
        self.assertEqual(self.out[-1]["params"]["state"], "playing")
        count = len(self.out)
        await self.host.handle("entry.unload", self.params)
        await asyncio.sleep(0)
        self.assertEqual(len(self.out), count)

    async def test_wrong_device(self):
        self.params["unique_id"] = "other"
        await self.setup()
        self.assertEqual(self.out[-1]["params"]["state"], "setup_error")


class TestSidecar(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        # Short: a Unix socket path is limited to about 100 bytes.
        folder = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / "run/webostv.sock"
        self.lib = NS(WebOsClient=Client, WebOsTvPairError=PermissionError)

    async def listen(self):
        server = asyncio.create_task(
            plugin.serve_socket(self.lib, Mock(), self.path)
        )
        self.addAsyncCleanup(asyncio.gather, server, return_exceptions=True)
        self.addCleanup(server.cancel)
        async with asyncio.timeout(5):
            while not self.path.is_socket():
                await asyncio.sleep(0.01)

    async def request(self, stream, number, method, **params):
        reader, writer = stream
        frame = {"jsonrpc": "2.0", "id": number, "method": method, "params": params}
        writer.write(json.dumps(frame).encode() + b"\n")
        notes = []
        async with asyncio.timeout(5):
            while True:
                message = json.loads(await reader.readline())
                if message.get("id") == number:
                    return message, notes
                notes.append(message)

    async def test_socket_serves_hars_again_after_a_restart(self):
        await self.listen()
        self.assertEqual(self.path.stat().st_mode & 0o777, 0o600)
        entry = {"entry_id": "e", "unique_id": "stable", "title": "Den", "data": DATA}
        for _ in range(2):
            stream = await asyncio.open_unix_connection(self.path)
            reply, _ = await self.request(stream, 1, "initialize")
            self.assertEqual(reply["result"]["protocol_version"], 1)
            reply, notes = await self.request(
                stream, 2, "entry.setup", **entry, options={}
            )
            self.assertEqual(reply["result"], {})
            states = [n for n in notes if n["method"] == "state.set"]
            self.assertEqual(states[-1]["params"]["state"], "playing")
            reply, _ = await self.request(stream, 3, "shutdown")
            self.assertEqual(reply["result"], {})
            self.assertEqual(await stream[0].read(), b"")
            stream[1].close()

    async def test_replaces_only_an_old_socket(self):
        self.path.parent.mkdir()
        self.path.write_text("keep")
        with self.assertRaises(OSError):
            await plugin.serve_socket(self.lib, Mock(), self.path)
        self.assertEqual(self.path.read_text(), "keep")

    async def test_removes_a_stale_socket(self):
        self.path.parent.mkdir()
        with socket.socket(socket.AF_UNIX) as old:
            old.bind(str(self.path))
        server = asyncio.create_task(plugin.serve_socket(self.lib, Mock(), self.path))
        self.addAsyncCleanup(asyncio.gather, server, return_exceptions=True)
        self.addCleanup(server.cancel)
        async with asyncio.timeout(5):
            # The filesystem can reuse the stale socket's inode immediately.
            while True:
                try:
                    stream = await asyncio.open_unix_connection(self.path)
                    break
                except (FileNotFoundError, ConnectionRefusedError):
                    if server.done():
                        await server
                    await asyncio.sleep(0.01)
        reply, _ = await self.request(stream, 1, "initialize")
        self.assertEqual(reply["result"]["protocol_version"], 1)
        stream[1].close()

    async def test_leaves_a_live_listener_alone(self):
        await self.listen()
        with self.assertRaises(SystemExit) as refused:
            await plugin.serve_socket(self.lib, Mock(), self.path)
        self.assertIn("in use", str(refused.exception))
        stream = await asyncio.open_unix_connection(self.path)
        reply, _ = await self.request(stream, 1, "initialize")
        self.assertEqual(reply["result"]["protocol_version"], 1)
        stream[1].close()

    async def test_disconnects_a_hars_that_stopped_reading(self):
        plugins = []

        class Plugin(plugin.Plugin):
            def __init__(self, *args):
                super().__init__(*args)
                plugins.append(self)

        with patch.object(plugin, "Plugin", Plugin), patch("sys.stderr"):
            await self.listen()
            entry = {"entry_id": "e", "unique_id": "stable", "title": "Den"}
            entry |= {"data": DATA, "options": {}}
            stream = await asyncio.open_unix_connection(self.path)
            await self.request(stream, 1, "entry.setup", **entry)
            stream[0]._transport.pause_reading()
            served = plugins[0]
            # Far more than the limit: what is over it isn't kept.
            for _ in range(4000):
                served.emit(method="state.set", params={"filler": "x" * 1000})
            async with asyncio.timeout(5):
                while not served.entries["e"].closed:
                    await asyncio.sleep(0.01)
            stream[1].close()

            again = await asyncio.open_unix_connection(self.path)
            reply, notes = await self.request(again, 1, "entry.setup", **entry)
            self.assertEqual(reply["result"], {})
            states = [n for n in notes if n["method"] == "state.set"]
            self.assertEqual(states[-1]["params"]["state"], "playing")
            again[1].close()

    def test_manifests_differ_only_in_transport(self):
        folder = ROOT / "plugins/webostv"
        local = json.loads((folder / "plugin.json").read_text())
        sidecar = json.loads((folder / "plugin.sidecar.json").read_text())
        self.assertEqual(local.pop("transport")["type"], "stdio")
        self.assertEqual(sidecar.pop("transport"), {"type": "unix_socket"})
        self.assertEqual(local, sidecar)
