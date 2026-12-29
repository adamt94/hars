"""Offline Android TV Remote tests, including HA-generated entity vectors."""

import asyncio
import json
import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "plugins/androidtv_remote"))
import androidtv_remote_plugin as plugin

sys.path.pop(0)
HA = json.loads((ROOT / "scripts/vectors/androidtv_remote.json").read_text())
DATA = {"host": "192.0.2.1", "name": "Den", "mac": "02:00:00:00:AB:CD"}


def device(**kwargs):
    return Mock(
        is_on=True,
        device_info={"model": "Test", "manufacturer": "Example"},
        current_app="org.example",
        volume_info={"max": 20, "level": 9, "muted": False},
        async_generate_cert_if_missing=AsyncMock(),
        async_get_name_and_mac=AsyncMock(return_value=("Den", DATA["mac"])),
        async_start_pairing=AsyncMock(),
        async_finish_pairing=AsyncMock(),
        async_connect=AsyncMock(),
    )


class TestTV(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.api = device()
        self.out = []
        self.lib = SimpleNamespace(
            AndroidTVRemote=Mock(return_value=self.api),
            CannotConnect=ConnectionRefusedError,
            ConnectionClosed=EOFError,
            InvalidAuth=PermissionError,
        )
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.storage = Path(folder.name)
        self.host = plugin.Plugin(
            self.lib, self.storage, lambda **msg: self.out.append(msg)
        )
        self.addCleanup(self.host.close)
        self.params = {
            "entry_id": "one",
            "data": DATA,
            "options": {
                "apps": {"org.example": {"app_name": "Example"}},
                "enable_ime": False,
            },
        }

    async def flow(self, step_id="user", **data):
        return await self.host.handle(
            "flow.step", {"step_id": step_id, "flow_id": "flow", "input": data or None}
        )

    async def call(self, domain, service, **data):
        await self.host.handle(
            "entity.call",
            {
                "domain": domain,
                "entry_id": "one",
                "service": service,
                "data": data,
                "unique_id": domain + ":" + HA[domain]["unique_id"],
            },
        )

    async def test_pair_retry(self):
        self.assertEqual((await self.flow())["step_id"], "user")
        self.assertEqual((await self.flow(host=DATA["host"]))["step_id"], "pair")
        self.api.async_finish_pairing.side_effect = [PermissionError, EOFError, None]
        self.assertEqual(
            (await self.flow("pair", pin="wrong"))["errors"], {"base": "invalid_auth"}
        )
        self.assertEqual((await self.flow("pair", pin="lost"))["step_id"], "pair")
        self.assertEqual(self.api.async_start_pairing.await_count, 2)
        result = await self.flow("pair", pin="ABC123")
        self.assertEqual(result["data"], DATA)
        self.assertEqual(result["unique_id"], HA["remote"]["unique_id"])
        self.assertFalse(self.host.flows)
        self.api.disconnect.assert_called_once()

    async def test_cancel_and_refusal(self):
        self.api.async_start_pairing.side_effect = [ConnectionRefusedError, None]
        self.assertEqual(
            (await self.flow(host="tv"))["errors"]["base"], "cannot_connect"
        )
        await self.flow(host="tv")
        await self.host.handle("flow.cancel", {"flow_id": "flow"})
        self.assertEqual((await self.flow("pair", pin="123456"))["type"], "abort")
        self.assertEqual(self.api.disconnect.call_count, 2)

    async def test_vectors(self):
        await self.host.handle("entry.setup", self.params)
        args = self.lib.AndroidTVRemote.call_args.kwargs
        self.assertFalse(args["enable_ime"])
        self.assertEqual(
            args["keyfile"], str(self.storage / "androidtv_remote_key.pem")
        )
        for domain, expected in HA.items():
            if domain == "calls":
                continue
            uid = domain + ":" + expected["unique_id"]
            reg, state = [
                m["params"] for m in self.out if m["params"].get("unique_id") == uid
            ]
            self.assertEqual(reg["supported_features"], expected["supported_features"])
            self.assertEqual(state["state"], expected["state"])
            self.assertEqual(
                state["attributes"],
                expected["attributes"]
                | ({"assumed_state": True} if domain == "media_player" else {}),
            )
        await self.call("remote", "turn_on", activity="Example")
        await self.call("remote", "send_command", command=["DPAD_UP"], delay_secs=0)
        await self.call("media_player", "media_next_track")
        await self.call("media_player", "media_play_pause")
        await self.call("media_player", "volume_mute", is_volume_muted=True)
        self.assertEqual(
            [
                [c[0], *c.args]
                for c in self.api.method_calls
                if c[0].startswith("send_")
            ],
            HA["calls"],
        )

    async def test_disconnect_and_unload(self):
        await self.host.handle("entry.setup", self.params)
        update = self.api.add_is_available_updated_callback.call_args.args[0]
        update(False)
        self.assertEqual(
            [m["params"]["state"] for m in self.out[-2:]], ["unavailable"] * 2
        )
        with self.assertRaises(ValueError):
            await self.call("remote", "turn_off")
        self.api.is_on = False
        update(True)
        self.assertEqual(self.out[-1]["params"]["attributes"], {"assumed_state": True})
        self.api.is_on = True
        self.api.volume_info = {"max": 0}
        self.api.add_is_on_updated_callback.call_args.args[0](True)
        self.assertNotIn("volume_level", self.out[-1]["params"]["attributes"])
        await self.host.handle("entry.unload", self.params)
        count = len(self.out)
        update(False)
        self.assertEqual(len(self.out), count)
        self.api.disconnect.assert_called_once()

    async def test_controls(self):
        await self.host.handle("entry.setup", self.params)
        with patch.object(asyncio, "sleep", AsyncMock()):
            await self.call(
                "remote",
                "send_command",
                command=["DPAD_CENTER"],
                hold_secs=1,
                num_repeats=2,
            )
            await self.call(
                "media_player",
                "play_media",
                media_content_type="channel",
                media_content_id="10",
            )
        await self.call("media_player", "volume_mute", is_volume_muted=False)
        await self.call("remote", "turn_off")
        self.assertEqual(
            [c.args for c in self.api.send_key_command.call_args_list],
            [("DPAD_CENTER", "START_LONG"), ("DPAD_CENTER", "END_LONG")] * 2
            + [("1", "SHORT"), ("0", "SHORT"), ("POWER", "SHORT")],
        )
        await self.call(
            "media_player",
            "play_media",
            media_content_type="app",
            media_content_id="org.example",
        )
        self.api.send_launch_app_command.assert_called_once_with("org.example")
        with self.assertRaises(ValueError):
            await self.call("remote", "send_command", command=["POWER"], hold_secs=60)

    async def test_setup_failure(self):
        self.api.async_connect.side_effect = PermissionError
        await self.host.handle("entry.setup", self.params)
        self.api.disconnect.assert_called_once()
        self.assertEqual(self.out[-1]["method"], "entry.status")
        self.assertEqual(self.out[-1]["params"]["state"], "setup_error")
        self.assertFalse(self.host.entries)

    async def test_reconnect_auth_failure(self):
        await self.host.handle("entry.setup", self.params)
        self.api.keep_reconnecting.call_args.args[0]()
        self.assertEqual(self.out[-1]["params"]["state"], "setup_error")
        self.assertEqual(self.out[-2]["params"]["state"], "unavailable")
        self.assertEqual(self.out[-3]["params"]["state"], "unavailable")
        self.api.disconnect.assert_called_once()
        with self.assertRaises(ValueError):
            await self.call("remote", "turn_on")

    async def test_keys_do_not_queue_behind_previous_delay(self):
        await self.host.handle("entry.setup", self.params)
        waiting = asyncio.Event()
        release = asyncio.Event()

        async def delay(seconds):
            if seconds:
                waiting.set()
                await release.wait()

        with patch.object(asyncio, "sleep", delay):
            first = asyncio.create_task(
                self.call("remote", "send_command", command=["DPAD_UP"])
            )
            await waiting.wait()
            second = asyncio.create_task(
                self.call("remote", "send_command", command=["DPAD_LEFT"], delay_secs=0)
            )
            try:
                await asyncio.wait_for(second, 1)
                self.api.send_key_command.assert_called_with("DPAD_LEFT", "SHORT")
            finally:
                release.set()
                await first

    async def test_channel_replaces_pending_digits(self):
        await self.host.handle("entry.setup", self.params)
        waiting = asyncio.Event()

        async def delay(seconds):
            if not waiting.is_set():
                waiting.set()
                await asyncio.Future()

        async def channel(digits):
            await self.call(
                "media_player",
                "play_media",
                media_content_type="channel",
                media_content_id=digits,
            )

        with patch.object(asyncio, "sleep", delay):
            first = asyncio.create_task(channel("12"))
            await waiting.wait()
            await channel("34")
            await first
        self.assertEqual(
            [c.args[0] for c in self.api.send_key_command.call_args_list], list("134")
        )

    async def test_cancel_during_start(self):
        started = asyncio.Event()

        async def stall():
            started.set()
            await asyncio.Future()

        self.api.async_start_pairing.side_effect = stall
        step = asyncio.create_task(self.flow(host="tv"))
        await started.wait()
        await self.host.handle("flow.cancel", {"flow_id": "flow"})
        with self.assertRaises(asyncio.CancelledError):
            await step
        self.api.disconnect.assert_called_once()
        self.assertFalse(self.host.flows)
        self.assertFalse(self.host.pending)

    async def test_partial_identity_not_replaced(self):
        (self.storage / "androidtv_remote_key.pem").touch()
        self.assertEqual(
            (await self.flow(host="tv"))["errors"]["base"], "cannot_connect"
        )
        self.api.async_generate_cert_if_missing.assert_not_awaited()
