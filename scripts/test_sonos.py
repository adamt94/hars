"""Offline Sonos plugin tests. No SoCo dependency or LAN traffic."""

import json
import sys
import unittest
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "plugins/sonos"))
import sonos_plugin as plugin
import speaker

sys.path.pop(0)

HA = json.loads((ROOT / "scripts/vectors/sonos.json").read_text())


class Room:
    def __init__(self, uid="RINCON_TEST", name="Den"):
        self.uid = uid
        self.player_name = name
        self.ip_address = "192.0.2.1"
        self.group = NS(coordinator=self, members={self})
        self.visible_zones = {self}
        self.zone_group_state = Mock(processed_count=0)
        self.zone_group_state.process_payload.side_effect = self.topology
        self.model = "Sonos Beam"
        self.is_soundbar = True
        self.is_arc_ultra_soundbar = False
        self.volume, self.mute = 37, False
        self.bass, self.treble = -1, 3
        self.night_mode = self.loudness = self.dialog_level = self.cross_fade = False
        self.shuffle = self.repeat = False
        self.status, self.title = "PLAYING", "Example"
        self.play = Mock()
        self.join, self.unjoin = Mock(), Mock()
        self.get_battery_info = Mock(return_value={"Level": 72})
        for service in plugin.SERVICES:
            setattr(self, service, Mock())

    def topology(self, *args):
        self.zone_group_state.processed_count += 1

    def get_speaker_info(self, **kwargs):
        return {"model_name": self.model}

    def get_current_transport_info(self):
        return {"current_transport_state": self.status}

    def get_current_track_info(self):
        return {"title": self.title, "playlist_position": "2", "duration": "0:03:12"}

    def music_source_from_uri(self, uri):
        return "LIBRARY"


class SonosTest(unittest.TestCase):
    def setUp(self):
        self.room = Room()
        self.second = Room("RINCON_OTHER", "Kitchen")
        self.second.is_soundbar = False
        self.second.get_battery_info.return_value = {}
        self.rooms = {self.room, self.second}
        self.host = plugin.Host(lambda: self.rooms)
        self.calls = []
        self.host.send = self.record
        self.host.handle("entry.setup", {"entry_id": "imported", "data": {}})
        self.house = self.host.house
        self.tick()

    def record(self, method, params):
        self.calls.append((method, params))
        if method == "entity.upsert":
            return {"entity_id": "media_player.renamed_" + params["unique_id"].lower()}

    def tick(self):
        self.assertIs(self.host.inbox.get_nowait(), self.house.events)
        self.house.update()

    def call(self, service, suffix="", **data):
        self.host.handle(
            "entity.call",
            {
                "entry_id": "imported",
                "unique_id": self.room.uid + suffix,
                "service": service,
                "data": data,
            },
        )
        self.tick()

    def test_ha_parity(self):
        self.assertEqual(
            sorted(uid for uid in self.house.entities if uid.startswith(self.room.uid)),
            HA["ids"],
        )
        self.assertEqual(
            self.house.last[self.room.uid][1]["volume_level"], HA["volume"]
        )
        for status, title, expected in HA["states"]:
            self.room.status, self.room.title = status, title
            self.assertEqual(speaker.playback(self.room)[0], expected)
        for model, expected in HA["sources"].items():
            self.assertEqual(speaker.sources(model), expected)
        self.assertNotIn(self.second.uid + "-night_mode", self.house.entities)
        self.assertNotIn(self.second.uid + "-battery", self.house.entities)

    def test_flow(self):
        step = self.host.handle
        self.assertEqual(step("flow.step", {})["reason"], "single_instance_allowed")
        step("entry.unload", {"entry_id": "imported"})
        self.assertEqual(step("flow.step", {})["step_id"], "confirm")
        self.assertEqual(
            step("flow.step", {"input": {}}),
            {
                "type": "create_entry",
                "title": "Sonos",
                "data": {},
                "unique_id": "sonos",
            },
        )
        self.rooms.clear()
        self.assertEqual(step("flow.step", {"input": {}})["reason"], "no_devices_found")

    def test_groups_use_registry_ids_and_coordinator(self):
        self.call("join", group_members=["media_player.renamed_rincon_other"])
        self.second.join.assert_called_once_with(self.room)
        self.room.group = self.second.group = NS(
            coordinator=self.second, members=self.rooms
        )
        self.room.visible_zones = self.rooms
        self.house.events.schedule(self.room, "ZoneGroupTopology", "changed")
        self.tick()
        self.room.zone_group_state.process_payload.assert_called_once_with(
            "changed", "event", self.room.ip_address
        )
        self.assertEqual(
            self.house.last[self.room.uid][1]["group_members"],
            ["media_player.renamed_rincon_other", "media_player.renamed_rincon_test"],
        )
        self.call("media_play")
        self.second.play.assert_called_once()
        self.call("volume_set", volume_level=0.51)
        self.assertEqual((self.room.volume, self.second.volume), (51, 37))
        self.call("volume_mute", is_volume_muted=True)
        self.assertTrue(self.room.mute)
        self.call("turn_on", "-cross_fade")
        self.assertTrue(self.second.cross_fade)
        self.call("unjoin")
        self.room.unjoin.assert_called_once()

    def test_events_and_controls(self):
        self.call("set_value", "-bass", value=4)
        self.assertEqual(self.room.bass, 4)
        self.room.is_arc_ultra_soundbar = True
        self.call("turn_on", "-dialog_level")
        self.assertTrue(self.room.speech_enhance_enabled)
        self.room.volume = 65
        self.calls.clear()
        for _ in range(100):
            self.house.events.put(
                NS(
                    service=NS(soco=self.room, service_type="RenderingControl"),
                    variables={},
                )
            )
        self.tick()
        self.assertTrue(self.host.inbox.empty())
        self.assertEqual(len(self.calls), 1)
        self.assertEqual(self.calls[0][1]["attributes"]["volume_level"], 0.65)
        self.room.get_battery_info.return_value = {"Level": 0}
        self.house.events.schedule(self.room, "DeviceProperties")
        self.tick()
        self.assertEqual(self.house.last[self.room.uid + "-battery"][0], "0")

    def test_recovery(self):
        sub = self.room.avTransport.subscribe.return_value
        self.assertTrue(self.room.avTransport.subscribe.call_args.kwargs["auto_renew"])
        sub.auto_renew_fail(OSError())
        self.tick()
        sub.unsubscribe.assert_called_once()
        self.assertEqual(self.house.last[self.room.uid][0], "unavailable")
        with patch("sonos_plugin.time.monotonic", return_value=self.house.retry):
            self.house.update()
        self.assertEqual(self.house.last[self.room.uid][0], "playing")
        self.assertIsNone(self.house.retry)

    def test_unload_ignores_queued_callbacks_and_partial_subscriptions_unwind(self):
        self.house.events.schedule(self.room, "command")
        self.host.handle("entry.unload", {"entry_id": "imported"})
        self.assertIsNone(self.host.house)
        self.assertFalse(self.house.subscriptions)
        self.assertIs(self.host.inbox.get_nowait(), self.house.events)
        self.room.renderingControl.subscribe.side_effect = TimeoutError()
        self.host.handle("entry.setup", {"entry_id": "new"})
        self.house = self.host.house
        self.tick()
        self.assertNotIn(self.room, self.house.subscriptions)
        self.assertIn(self.second, self.house.subscriptions)
        self.assertEqual(
            self.room.avTransport.subscribe.return_value.unsubscribe.call_count, 2
        )

    def test_optional_control_can_disappear(self):
        self.room.bass = None
        self.house.events.schedule(self.room, "RenderingControl")
        self.tick()
        self.assertEqual(self.house.last[self.room.uid + "-bass"][0], "unavailable")
        self.assertEqual(self.house.last[self.room.uid][0], "playing")

    def test_queue_and_favorites(self):
        room = self.room
        room.add_uri_to_queue = Mock(return_value=3)
        room.play_from_queue = Mock()
        room.clear_queue, room.add_to_queue, room.play_uri = Mock(), Mock(), Mock()
        uri = "https://audio.invalid/track"
        for mode in ("add", "next", "play", "replace"):
            self.call(
                "play_media",
                media_content_type="music",
                media_content_id=uri,
                enqueue=mode,
            )
        room.add_uri_to_queue.assert_called_with(uri, position=3)
        room.play_from_queue.assert_called_once_with(2)
        room.play_uri.assert_called_once_with(uri)
        ref = Mock(item_class="object.item.audioItem.musicTrack")
        room.music_library = Mock()
        room.music_library.get_sonos_favorites.return_value = [
            NS(reference=ref, title="Mix", item_id="FV:2/1")
        ]
        self.call("select_source", source="Mix")
        self.call(
            "play_media",
            media_content_type="favorite_item_id",
            media_content_id="FV:2/1",
        )
        room.add_to_queue.assert_called_with(ref)
        room.play_from_queue.assert_called_with(0)
        self.call("clear_playlist")
        self.assertEqual(room.clear_queue.call_count, 3)
