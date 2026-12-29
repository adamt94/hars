"""DLNA renderer tests without external dependencies."""

import asyncio
import json
import sys
import unittest
from contextlib import asynccontextmanager
from datetime import timedelta
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import AsyncMock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "plugins/dlna_dmr"))
import dlna_dmr_plugin as plugin

sys.path.pop(0)
HA = json.loads((ROOT / "scripts/vectors/dlna_dmr.json").read_text())
DATA = {
    "url": "http://192.168.1.42:1400/description.xml",
    "type": "urn:schemas-upnp-org:device:MediaRenderer:1",
    "device_id": "uuid:demo",
    "mac": None,
}


def device():
    d = NS(
        **dict.fromkeys(plugin.FEATURES, True),
        volume_level=0.32,
        is_volume_muted=False,
        transport_state="PLAYING",
        media_duration=None,
        media_position=None,
        media_position_updated_at=None,
        media_title="Track",
        media_program_title=None,
        media_track_number=None,
        media_artist=None,
        media_album_name=None,
        media_album_artist=None,
        current_track_uri=None,
        media_class="object.item.audioItem.musicTrack",
    )
    for method in (
        *plugin.COMMANDS.values(),
        "stop_before_replace",
        "async_update",
        "async_mute_volume",
        "async_set_volume_level",
        "async_seek_rel_time",
        "async_set_transport_uri",
        "async_wait_for_can_play",
        "construct_play_media_metadata",
    ):
        setattr(d, method, AsyncMock())
    return d


class Backend:
    def __init__(self):
        self.info = NS(
            name="Den",
            udn=DATA["device_id"],
            model_name="Demo",
            manufacturer="Example",
            device_type=DATA["type"],
        )
        self.d = device()
        self.active = False

    async def describe(self, url):
        return self.info

    @asynccontextmanager
    async def connect(self, *args):
        self.active = True
        try:
            yield self.d
        finally:
            self.active = False


class Tests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.b = Backend()
        self.d = self.b.d
        self.out = []
        self.plugin = plugin.Plugin(self.b, lambda **msg: self.out.append(msg))
        self.addAsyncCleanup(self.plugin.close)
        self.params = {"entry_id": "test", "title": "Den", "data": DATA, "options": {}}

    async def start(self):
        await self.plugin.handle("entry.setup", self.params)
        await asyncio.sleep(0)

    async def call(self, service, **data):
        await self.plugin.handle(
            "entity.call",
            {
                "entry_id": "test",
                "unique_id": DATA["device_id"],
                "service": service,
                "data": data,
            },
        )

    async def test_vectors(self):
        for state, expected in HA.items():
            self.d.transport_state = state
            self.d.can_pause = state == "PLAYING"
            self.assertEqual(list(plugin.snapshot(self.d)), expected)

    async def test_flow(self):
        p = {"input": {"url": DATA["url"]}, "flow_id": "demo"}
        result = await self.plugin.handle("flow.step", p)
        self.assertEqual(result["data"], DATA)
        self.assertEqual(result["unique_id"], DATA["device_id"])
        await self.start()
        self.assertEqual((await self.plugin.flow(p))["reason"], "already_configured")
        self.b.info = None
        self.assertEqual((await self.plugin.flow(p))["errors"]["base"], "not_dmr")

    async def test_import_events_and_unload(self):
        await self.start()
        self.assertTrue(self.b.active)
        self.assertEqual(self.out[-1]["params"]["state"], "playing")
        self.d.transport_state = "PAUSED_PLAYBACK"
        self.d.can_pause = False
        self.d.on_event(None, [NS(name="TransportState", value="PAUSED_PLAYBACK")])
        self.assertEqual(self.out[-1]["params"]["state"], "paused")
        self.assertEqual(
            self.out[-2]["params"]["supported_features"], HA["PAUSED_PLAYBACK"][0]
        )
        await self.plugin.handle("entry.unload", self.params)
        self.assertFalse(self.b.active)
        self.assertIsNone(self.d.on_event)

    async def test_wrong_renderer(self):
        self.b.info.udn = "uuid:other"
        await self.start()
        self.assertFalse(self.b.active)
        self.assertEqual(self.out[-1]["params"]["state"], "setup_error")

    async def test_commands(self):
        await self.start()
        await self.call("volume_set", volume_level=0.42)
        self.d.async_set_volume_level.assert_awaited_with(0.42)
        await self.call("volume_mute", is_volume_muted=True)
        self.d.async_mute_volume.assert_awaited_with(True)
        await self.call("media_seek", seek_position=4.5)
        self.d.async_seek_rel_time.assert_awaited_with(timedelta(seconds=4.5))
        for service, method in plugin.COMMANDS.items():
            await self.call(service)
            getattr(self.d, method).assert_awaited_once()

    async def test_url(self):
        await self.start()
        self.d.transport_state = "STOPPED"
        self.d.construct_play_media_metadata.return_value = "didl"
        url = "http://media.example.invalid/song.mp3"
        await self.call(
            "play_media",
            media_content_type="music",
            media_content_id=url,
            extra={"title": "Track"},
        )
        self.d.async_set_transport_uri.assert_awaited_once_with(url, "Track", "didl")
        self.d.async_play.assert_awaited_once()
        with self.assertRaises(ValueError):
            await self.call(
                "play_media",
                media_content_type="music",
                media_content_id="file:///tmp/example",
            )

    async def test_renewal_failure(self):
        await self.start()
        self.d.on_event(None, [])
        await asyncio.sleep(0)
        self.assertFalse(self.b.active)
        self.assertEqual(self.out[-1]["params"]["state"], "unavailable")

    async def test_no_duplicate_idle_writes(self):
        await self.start()
        before = len(self.out)
        self.plugin.entries["test"].publish()
        self.assertEqual(len(self.out), before)

    async def test_replace_playing_track(self):
        await self.start()
        self.d.async_update.side_effect = lambda **kwargs: setattr(
            self.d, "transport_state", "STOPPED"
        )
        await self.call(
            "play_media",
            media_content_type="music",
            media_content_id="http://media.example.invalid/new.mp3",
        )
        self.d.async_play.assert_awaited_once()

    async def test_repair_changed_url(self):
        await self.start()
        url = "http://192.168.1.42:1401/updated.xml"
        result = await self.plugin.flow({"input": {"url": url}, "flow_id": "repair"})
        self.assertEqual(result["unique_id"], DATA["device_id"])
        self.assertEqual(result["data"]["url"], url)

    async def test_invalid_import(self):
        self.b.describe = AsyncMock(side_effect=ValueError)
        await self.start()
        self.assertEqual(self.out[-1]["params"]["state"], "setup_error")
