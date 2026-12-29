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
        self.household_id = "Sonos_Home"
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
        self.zoneGroupTopology.GetZoneGroupState.return_value = {
            "ZoneGroupState": "current"
        }

    def topology(self, *args):
        self.zone_group_state.processed_count += 1

    def get_speaker_info(self, **kwargs):
        return {"model_name": self.model}

    def get_current_transport_info(self):
        return {"current_transport_state": self.status}

    def get_current_track_info(self):
        return {
            "uri": "https://audio.invalid/track",
            "position": "0:00:01",
            "title": self.title,
            "playlist_position": "2",
            "duration": "0:03:12",
        }

    def music_source_from_uri(self, uri):
        return "LIBRARY"


class SonosTest(unittest.TestCase):
    def setUp(self):
        self.room = Room()
        self.second = Room("RINCON_OTHER", "Kitchen")
        self.second.is_soundbar = False
        self.second.get_battery_info.return_value = {}
        self.rooms = {self.room, self.second}
        for player in self.rooms:
            player.visible_zones = self.rooms
        self.host = plugin.Host(lambda **kw: self.rooms)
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

    def delayed_group(self, leader):
        # Deliver the NOTIFY only once the worker has started to wait.
        def notify(predicate, timeout):
            self.assertFalse(predicate())
            for player in self.rooms:
                player.zoneGroupTopology.GetZoneGroupState.return_value = {
                    "ZoneGroupState": "notify"
                }
            self.house.events.schedule(self.room, "ZoneGroupTopology", "notify")
            return predicate()

        def apply(payload, *args):
            if payload == "current":
                return
            self.assertEqual(payload, "notify")
            if leader is None:
                for player in self.rooms:
                    player.group = NS(coordinator=player, members={player})
            else:
                self.room.group = self.second.group = NS(
                    coordinator=leader, members=self.rooms
                )

        for player in self.rooms:
            player.zoneGroupTopology.GetZoneGroupState.return_value = {
                "ZoneGroupState": "current"
            }
            player.zone_group_state.process_payload.side_effect = apply
        return patch.object(self.house.events.lock, "wait_for", side_effect=notify)

    def test_groups_use_registry_ids_and_coordinator(self):
        with self.delayed_group(self.room):
            self.call("join", group_members=["media_player.renamed_rincon_other"])
        self.room.zone_group_state.process_payload.reset_mock()
        self.room.zone_group_state.process_payload.side_effect = self.room.topology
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
        with self.delayed_group(None):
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
        room.add_uri_to_queue.assert_called_with(uri, position=3, timeout=15)
        room.play_from_queue.assert_called_once_with(2)
        room.play_uri.assert_called_once_with(uri)
        ref = Mock(item_class="object.item.audioItem.musicTrack")
        room.music_library = Mock()
        room.music_library.get_music_library_information.return_value = []
        room.music_library.get_sonos_favorites.return_value = [
            NS(reference=ref, title="Mix", item_id="FV:2/1")
        ]
        self.call("select_source", source="Mix")
        self.call(
            "play_media",
            media_content_type="favorite_item_id",
            media_content_id="FV:2/1",
        )
        room.add_to_queue.assert_called_with(ref, timeout=15)
        room.play_from_queue.assert_called_with(0)
        self.call("clear_playlist")
        self.assertEqual(room.clear_queue.call_count, 3)

    def test_track_sources_from_ha_media(self):
        for src, state, title, label, position, index in HA["tracks"]:
            self.room.music_source_from_uri = Mock(return_value=src)
            self.room.status = "STOPPED"
            self.room.title = " Example "
            actual, attrs = speaker.playback(self.room)
            self.assertEqual(
                (
                    actual,
                    attrs["media_title"],
                    attrs.get("source"),
                    attrs.get("media_position"),
                    attrs.get("queue_position"),
                ),
                (state, title, label, position, index),
            )
            self.assertEqual("media_position_updated_at" in attrs, position is not None)
        _, attrs = speaker.playback(
            self.room,
            {
                "current_track_uri": "https://audio.invalid/track",
                "number_of_tracks": "14",
                "enqueued_transport_uri_meta_data": NS(
                    title="Mix", item_class="object.container.playlistContainer"
                ),
            },
        )
        self.assertEqual((attrs["queue_size"], attrs["media_playlist"]), (14, "Mix"))

    def test_recovery_rejects_other_household(self):
        other = Room("RINCON_FOREIGN")
        other.household_id = "Sonos_Other"
        self.house.discover = Mock(return_value={other})
        self.house.events.schedule(None, "discover")
        self.tick()
        self.house.discover.assert_called_once_with(household_id="Sonos_Home")
        self.assertNotIn(other.uid, self.house.rooms)
        self.assertIsNotNone(self.house.retry)

    def test_slow_playlist_and_ambiguous_favorite(self):
        room = self.room
        room.music_library = Mock()
        playlist = Mock(
            title="Mix", item_id="SQ:1", item_class="object.container.playlistContainer"
        )
        room.music_library.get_music_library_information.return_value = [playlist]
        room.music_library.get_sonos_favorites.return_value = []
        room.clear_queue, room.play_from_queue = Mock(), Mock()

        def slow_add(ref, timeout=3):
            if timeout < 8:
                raise TimeoutError

        room.add_to_queue = Mock(side_effect=slow_add)
        self.call("select_source", source="Mix")
        room.play_from_queue.assert_called_once_with(0)
        room.music_library.get_sonos_favorites.return_value = [Mock(title="Mix")]
        with self.assertRaises(ValueError):
            self.call("select_source", source="Mix")
        room.clear_queue.assert_called_once()

    def test_upnp_transition_errors(self):
        exc = ValueError()
        self.room.play.side_effect = exc
        for code in ("701", "711", "712"):
            exc.error_code = code
            self.call("media_play")
        exc.error_code = "501"
        with self.assertRaises(ValueError):
            self.call("media_play")

    def test_coordinator_last(self):
        self.room.group = self.second.group = NS(
            coordinator=self.room, members=self.rooms
        )

        def request(room):
            return (
                0,
                {
                    "method": "entity.call",
                    "params": {"unique_id": room.uid, "service": "unjoin"},
                },
            )

        first, second = request(self.room), request(self.second)
        self.host.inbox.put(second)
        self.host.inbox.put(None)
        self.assertEqual(self.host.unjoin_order(first, []), [second, first])

    def test_volume_burst_uses_push_only(self):
        self.room.get_current_track_info = Mock(side_effect=AssertionError)
        for volume in range(100):
            self.house.events.schedule(
                self.room, "RenderingControl", {"volume": {"Master": str(volume)}}
            )
        self.house.events.schedule(
            self.room, "RenderingControl", {"mute": {"Master": "1"}}
        )
        self.tick()
        attrs = self.house.last[self.room.uid][1]
        self.assertEqual(attrs["volume_level"], 0.99)
        self.assertTrue(attrs["is_volume_muted"])

    def test_group_commands_wait_for_delayed_topology(self):
        # Do not run the ordinary event loop between service calls.
        def command(room, service, **data):
            self.house.call({"unique_id": room.uid, "service": service, "data": data})

        def join():
            with self.delayed_group(self.second):
                command(
                    self.second, "join", group_members=[self.house.ids[self.room.uid]]
                )

        def leave():
            with self.delayed_group(None):
                command(self.room, "unjoin")

        join()
        leave()
        join()
        leave()
        self.room.join.assert_called_with(self.second)
        self.assertEqual(self.room.join.call_count, 2)
        self.assertEqual(self.room.unjoin.call_count, 2)
        self.room.play_uri = Mock()
        self.second.play_uri = Mock()
        uri = "https://audio.invalid/track"
        command(
            self.room, "play_media", media_content_id=uri, media_content_type="music"
        )
        self.room.play_uri.assert_called_once_with(uri)
        self.second.play_uri.assert_not_called()

    def test_missing_topology_fails_closed(self):
        self.room.group = self.second.group = NS(
            coordinator=self.second, members=self.rooms
        )
        with (
            patch.object(self.house.events.lock, "wait_for", return_value=False),
            self.assertRaises(TimeoutError),
        ):
            self.call("unjoin")
        self.room.zoneGroupTopology.GetZoneGroupState.side_effect = TimeoutError
        with self.assertRaises(TimeoutError):
            self.call("media_play")
        self.second.play.assert_not_called()

    def test_paused_duplicate(self):
        self.room.status = "PAUSED_PLAYBACK"
        self.house.refresh(self.room, {})
        self.calls.clear()
        self.house.refresh(self.room, {})
        self.assertFalse(self.calls)

    def test_large_household_fallback_and_local_volume(self):
        error = ValueError()
        error.error_code = "501"
        self.room.zoneGroupTopology.GetZoneGroupState.side_effect = error
        self.call("volume_set", volume_level=0.42)
        self.assertEqual(self.room.volume, 42)
        self.room.zoneGroupTopology.GetZoneGroupState.assert_not_called()
        lease = Mock()

        def subscribe(service, event_queue, **kwargs):
            event_queue.put(NS(variables={"zone_group_state": "fresh"}))
            return lease

        self.host.subscribe = subscribe
        self.call("media_play")
        self.room.zone_group_state.process_payload.assert_called_once_with(
            "fresh", "poll", self.room.ip_address
        )
        lease.unsubscribe.assert_called_once()
        self.room.play.assert_called_once()

    def test_platform_queue_actions(self):
        class Page(list):
            total_matches = 2
            update_id = 4

        self.room.group = self.second.group = NS(
            coordinator=self.second, members=self.rooms
        )
        page = Page(
            [
                NS(
                    title="Example",
                    album="Album",
                    creator="Artist",
                    get_uri=lambda: "https://audio.invalid/1",
                ),
                NS(get_uri=lambda: "https://audio.invalid/2"),
            ]
        )
        self.second.get_queue = Mock(return_value=page)
        result = self.host.handle(
            "entity.call",
            {
                "entry_id": "imported",
                "unique_id": self.room.uid,
                "service": "get_queue",
                "data": {"start": 0},
            },
        )
        self.assertEqual(result["tracks"], HA["queue"])
        self.assertEqual(result["revision"], self.second.uid + "/4")
        self.second.get_queue.assert_called_once_with(start=0, max_items=64)
        self.assertTrue(self.host.inbox.empty())
        actions = []
        self.room.play_from_queue = lambda index: actions.append(["play_queue", index])
        self.second.remove_from_queue = lambda index: actions.append(
            ["remove_from_queue", index]
        )
        self.call("play_queue")
        self.call("remove_from_queue", queue_position=2)
        self.assertEqual(actions, HA["actions"])

    def test_queue_page_limits_encoded_bytes(self):
        class Page(list):
            total_matches = 2
            update_id = 4

        track = NS(title="x" * 140000, get_uri=lambda: "https://audio.invalid/1")
        self.room.get_queue = Mock(return_value=Page([track, track]))
        self.assertEqual(len(plugin.queue_page(self.room, 0)["tracks"]), 1)
        track.title = "x" * 270000
        with self.assertRaises(ValueError):
            plugin.queue_page(self.room, 0)
