"""Offline Apple TV flow, lifecycle and service checks. No pyatv install needed."""

import asyncio
import json
import sys
import unittest
from enum import Enum
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import AsyncMock, Mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "plugins/apple_tv"))
import apple_tv_plugin as plugin

sys.path.pop(0)
HA = json.loads((ROOT / "scripts/vectors/apple_tv.json").read_text())
Protocol = Enum("Protocol", "DMAP MRP AirPlay Companion RAOP")
Feature = Enum(
    "FeatureName",
    [
        *plugin.FLAGS,
        "TurnOn",
        "TurnOff",
        "PowerState",
        "App",
        "Volume",
        "PushUpdates",
        "Artist",
        "Album",
        "SeriesName",
        "SeasonNumber",
        "EpisodeNumber",
        "Repeat",
        "Shuffle",
    ],
)
const = NS(
    Protocol=Protocol,
    FeatureName=Feature,
    FeatureState=NS(Available=True),
    InputAction=NS(Hold="hold"),
)
exceptions = NS(
    AuthenticationError=PermissionError,
    InvalidCredentialsError=KeyError,
    PairingError=ValueError,
)
DATA = {
    "name": "Den",
    "address": "192.0.2.1",
    "credentials": {"3": "example", "4": "example"},
    "identifiers": ["current", "stable"],
}


def playing(state="Playing"):
    return NS(
        device_state=NS(name=state),
        media_type=NS(name="Music"),
        title="Track",
        album="Album",
        artist="Artist",
        position=8,
        total_time=80,
        repeat=NS(name="Track"),
        shuffle=NS(name="Off"),
        content_identifier=None,
        series_name=None,
        season_number=None,
        episode_number=None,
    )


def library():
    services = [
        NS(
            enabled=True,
            protocol=proto,
            requires_password=False,
            pairing=NS(name="Mandatory"),
        )
        for proto in (Protocol.AirPlay, Protocol.Companion)
    ]
    cfg = NS(
        address=DATA["address"],
        name="Den",
        identifier="current",
        all_identifiers=["current", "stable"],
        services=services,
        get_service=lambda protocol: next(
            (s for s in services if s.protocol == protocol), None
        ),
        set_credentials=Mock(),
    )
    tv = Mock()
    tv.audio = AsyncMock(volume=32)
    tv.power = AsyncMock(power_state=NS(name="On"))
    tv.remote_control = AsyncMock()
    tv.metadata.app = NS(name="Example", identifier="org.example")
    tv.apps = AsyncMock()
    tv.apps.app_list.return_value = [tv.metadata.app]
    tv.stream = AsyncMock()
    tv.features.in_state.side_effect = lambda state, f: f != Feature.AppList
    tv.features.all_features.return_value = {
        f: NS(state=NS(name="Available")) for f in Feature
    }

    def pair(*args, **kwargs):
        return NS(
            begin=AsyncMock(),
            pin=Mock(),
            finish=AsyncMock(),
            close=AsyncMock(),
            has_paired=True,
            service=NS(credentials="example"),
        )

    return NS(
        const=const,
        exceptions=exceptions,
        scan=AsyncMock(return_value=[cfg]),
        pair=AsyncMock(side_effect=pair),
        connect=AsyncMock(return_value=tv),
    )


class TestAppleTV(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.lib = library()
        self.tv = self.lib.connect.return_value
        self.cfg = self.lib.scan.return_value[0]
        self.out = []
        self.host = plugin.Plugin(self.lib, lambda **msg: self.out.append(msg))
        self.addAsyncCleanup(self.host.close)
        self.params = {
            "entry_id": "e",
            "unique_id": "stable",
            "data": DATA,
            "options": {},
        }

    async def setup(self):
        await self.host.handle("entry.setup", self.params)

    async def call(self, service, domain="media_player", **data):
        await self.host.handle(
            "entity.call",
            {
                "entry_id": "e",
                "domain": domain,
                "unique_id": domain + ":stable",
                "service": service,
                "data": data,
            },
        )

    async def flow(self, step="user", **data):
        return await self.host.handle(
            "flow.step", {"flow_id": "f", "step_id": step, "input": data or None}
        )

    async def test_pin_per_protocol_and_retry(self):
        self.assertEqual((await self.flow())["step_id"], "user")
        self.assertEqual(
            (await self.flow(address=DATA["address"]))["description_placeholders"][
                "protocol"
            ],
            "AirPlay",
        )
        handler = self.host.flows["f"][0].handler
        handler.finish.side_effect = ValueError
        self.assertEqual(
            (await self.flow("pair_with_pin", pin="0012"))["errors"]["base"],
            "invalid_auth",
        )
        handler.pin.assert_called_with(12)
        handler.close.assert_awaited_once()
        self.assertEqual(
            (await self.flow("pair_with_pin", pin="1234"))["description_placeholders"][
                "protocol"
            ],
            "Companion",
        )
        result = await self.flow("pair_with_pin", pin="5678")
        self.assertEqual(result["data"], DATA)
        self.assertEqual(result["unique_id"], "current")
        self.assertFalse(self.host.flows)

    async def test_cancel(self):
        await self.flow(address=DATA["address"])
        handler = self.host.flows["f"][0].handler
        await self.host.handle("flow.cancel", {"flow_id": "f"})
        handler.close.assert_awaited_once()
        self.assertEqual(
            (await self.flow("pair_with_pin", pin="1234"))["type"], "abort"
        )

    async def test_import_and_vectors(self):
        await self.setup()
        self.assertEqual(self.cfg.set_credentials.call_count, 2)
        reg = self.out[2]["params"]
        self.assertEqual(reg["unique_id"], "media_player:stable")
        self.assertEqual(reg["supported_features"], HA["features"])
        for state in ("Playing", "Stopped", "Loading"):
            self.tv.push_updater.listener.playstatus_update(None, playing(state))
            self.assertEqual(self.out[-2]["params"]["state"], HA["remote"])
            mp = self.out[-1]["params"]
            attrs = mp["attributes"].copy()
            self.assertEqual(attrs.pop("source_list"), [])
            self.assertEqual("media_position_updated_at" in attrs, state != "Loading")
            attrs.pop("media_position_updated_at", None)
            self.assertEqual([mp["state"], attrs], HA[state])
        await self.call("send_command", "remote", command=["up", "menu"], delay_secs=0)
        await self.call("media_play_pause")
        await self.call("media_seek", seek_position=3.7)
        await self.call("volume_set", volume_level=0.42)
        self.assertEqual(
            [
                [c[0], *c.args]
                for c in self.tv.remote_control.method_calls
                + self.tv.audio.method_calls
            ],
            HA["calls"],
        )

    async def test_wrong_identity_never_receives_credentials(self):
        self.cfg.all_identifiers = ["somebody-else"]
        with self.assertRaises((RuntimeError, ValueError)):
            await self.setup()
        self.cfg.set_credentials.assert_not_called()
        self.lib.connect.assert_not_awaited()

    async def test_lost_pairing(self):
        self.lib.connect.side_effect = PermissionError
        await self.setup()
        self.assertEqual(self.out[-1]["params"]["state"], "setup_error")

    async def test_app_stream_and_power(self):
        self.tv.features.in_state.side_effect = None
        self.tv.features.in_state.return_value = True
        await self.setup()
        await asyncio.gather(*self.host.entries["e"].tasks)
        await self.call("select_source", source="Example")
        self.tv.apps.launch_app.assert_awaited_with("org.example")
        for link in ("https://example.invalid/show", "example://show/abc"):
            await self.call(
                "play_media", media_content_type="url", media_content_id=link
            )
            self.tv.apps.launch_app.assert_awaited_with(link)
        self.tv.stream.play_url.assert_not_awaited()
        await self.call("turn_off")
        self.tv.power.turn_off.assert_awaited_once()
        await self.call(
            "play_media",
            media_content_type="video",
            media_content_id="https://example.invalid/video",
        )
        await asyncio.gather(*self.host.entries["e"].tasks)
        self.tv.stream.play_url.assert_awaited_once()
        with self.assertRaises(ValueError):
            await self.call(
                "play_media", media_content_type="video", media_content_id="/etc/hosts"
            )
        self.tv.power.power_state = NS(name="Off")
        self.tv.power.listener.powerstate_update(None, None)
        self.assertEqual(self.out[-1]["params"]["state"], "off")
        self.assertEqual(self.out[-2]["params"]["state"], "on")

    async def test_start_off_and_disconnect(self):
        self.params["options"]["start_off"] = True
        await self.setup()
        self.lib.scan.assert_not_called()
        self.assertEqual(
            self.out[2]["params"]["supported_features"], HA["disconnected_features"]
        )
        await self.call("turn_off")
        await self.call("send_command", "remote", command=["up"])
        self.tv.remote_control.up.assert_not_awaited()
        await self.call("turn_on", "remote")
        listener = self.tv.listener
        await self.call("turn_off", "remote")
        self.tv.close.assert_called_once()
        self.tv.power.turn_off.assert_not_awaited()
        count = len(self.out)
        listener.connection_closed()
        self.assertEqual(len(self.out), count)
        await self.call("turn_on", "remote")
        self.tv.listener.connection_lost(OSError())
        self.assertEqual(self.out[-1]["params"]["state"], "setup_retry")

    async def test_duplicate_and_unload(self):
        await self.setup()
        self.assertEqual(
            (await self.flow(address=DATA["address"]))["reason"], "already_configured"
        )
        await self.host.handle("entry.unload", self.params)
        count = len(self.out)
        self.tv.listener.playstatus_update(None, playing())
        self.assertEqual(len(self.out), count)

    async def test_retry_preserves_remote_intent_and_serializes_connects(self):
        self.params["options"]["start_off"] = True
        await self.setup()
        await self.call("turn_on", "remote")
        self.tv.listener.connection_lost(OSError())
        await self.setup()
        self.assertEqual(self.lib.connect.await_count, 2)
        self.tv.listener.connection_lost(OSError())
        started = asyncio.Event()
        resume = asyncio.Event()

        async def slow_connect(*args):
            started.set()
            await resume.wait()
            return self.tv

        self.lib.connect.side_effect = slow_connect
        for command in ("turn_on", "turn_off"):
            started.clear()
            resume.clear()
            before = self.lib.connect.await_count
            retry = asyncio.create_task(self.setup())
            await asyncio.wait_for(started.wait(), 1)
            control = asyncio.create_task(self.call(command, "remote"))
            await asyncio.sleep(0)
            resume.set()
            await asyncio.gather(retry, control)
            self.assertEqual(self.lib.connect.await_count, before + 1)
            if command == "turn_on":
                self.tv.listener.connection_lost(OSError())
        self.assertIsNone(self.host.entries["e"].conn)
        self.assertEqual(self.tv.close.call_count, 4)

    async def test_turn_off_before_retry_stays_off(self):
        await self.setup()
        self.tv.listener.connection_lost(OSError())
        await self.call("turn_off", "remote")
        await self.setup()
        self.lib.connect.assert_awaited_once()
        self.assertIsNone(self.host.entries["e"].conn)
