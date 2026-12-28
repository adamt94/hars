"""Run in the plugin venv. Exercise real SoCo and requests without sockets."""

import unittest
from unittest.mock import Mock, patch

from requests import Response
from soco import SoCo
from subscriptions import Subscription


def response(status):
    result = Response()
    result.status_code = status
    result.headers.update({"sid": "uuid:test", "timeout": "Second-600"})
    return result


class SubscriptionTest(unittest.TestCase):
    def setUp(self):
        self.sub = Subscription(SoCo("192.0.2.11").renderingControl)
        self.sub.event_listener = Mock(is_running=True, address=("127.0.0.1", 1400))
        self.sub.service.soco._household_id = "Sonos_test"

    @patch("requests.request", return_value=response(503))
    def test_rejected_subscribe(self, request):
        with self.assertRaises(ConnectionError):
            self.sub.subscribe()
        self.assertFalse(self.sub.is_subscribed)

    @patch("requests.request", side_effect=[response(200), response(412)])
    def test_rejected_renewal_signals_loss_immediately(self, request):
        self.sub.subscribe()
        self.sub.auto_renew_fail = Mock()
        self.sub.renew(is_autorenew=True, strict=False)
        self.sub.auto_renew_fail.assert_called_once()
        self.assertFalse(self.sub.is_subscribed)

    def test_bad_metadata_preserves_playback(self):
        from soco.exceptions import EventParseException, SoCoFault
        from speaker import playback

        fault = SoCoFault(EventParseException("metadata", "bad", ValueError()))
        player = Mock(shuffle=False, repeat=False)
        player.get_current_transport_info.return_value = {
            "current_transport_state": "PLAYING"
        }
        player.get_current_track_info.return_value = {"uri": "stream", "title": "Track"}
        player.get_speaker_info.return_value = {"model_name": "Move"}
        for source in ("RADIO", "LIBRARY"):
            player.music_source_from_uri.return_value = source
            state, attrs = playback(
                player,
                {
                    "current_track_uri": "stream",
                    "current_track_meta_data": fault,
                    "enqueued_transport_uri_meta_data": fault,
                },
            )
            self.assertEqual((state, attrs["media_title"]), ("playing", "Track"))


class TopologyTest(unittest.TestCase):
    """Real SoCo group cache and XML parser, with no network access."""

    def setUp(self):
        from sonos_plugin import Host, Household

        self.a, self.b = SoCo("192.0.2.21"), SoCo("192.0.2.22")
        for room in (self.a, self.b):
            room._household_id = "Sonos_test_group"
        a = '<ZoneGroupMember UUID="RINCON_A" Location="http://192.0.2.21:1400/xml/device_description.xml" ZoneName="A"/>'
        b = '<ZoneGroupMember UUID="RINCON_B" Location="http://192.0.2.22:1400/xml/device_description.xml" ZoneName="B"/>'
        self.joined = f'<ZoneGroups><ZoneGroup Coordinator="RINCON_B" ID="b">{a}{b}</ZoneGroup></ZoneGroups>'
        self.separate = f'<ZoneGroups><ZoneGroup Coordinator="RINCON_A" ID="a">{a}</ZoneGroup><ZoneGroup Coordinator="RINCON_B" ID="b">{b}</ZoneGroup></ZoneGroups>'
        topology = self.a.zone_group_state
        self.enterContext(patch.object(topology, "poll", return_value=None))
        self.read = self.enterContext(
            patch.object(self.a.zoneGroupTopology, "GetZoneGroupState")
        )
        self.other = self.enterContext(
            patch.object(self.b.zoneGroupTopology, "GetZoneGroupState")
        )
        self.house = Household(Host(lambda: None), None, "entry")
        self.house.events.drain()
        topology.process_payload(self.joined, "event", self.a.ip_address)
        self.house.rooms = {r.uid: r for r in (self.a, self.b)}
        self.house.subscriptions = {self.a: [], self.b: []}
        self.house.ids = {self.a.uid: "media_player.a", self.b.uid: "media_player.b"}
        self.house.entities = {uid: (uid, "") for uid in self.house.rooms}
        self.house.refresh = Mock()

    def test_other_speakers_late_event_cannot_redirect_playback(self):
        self.read.return_value = {"ZoneGroupState": self.joined}

        def leave():
            self.read.return_value = {"ZoneGroupState": self.separate}
            self.house.events.schedule(self.a, "ZoneGroupTopology", self.separate)

        with patch.object(self.a, "unjoin", side_effect=leave):
            self.house.call({"unique_id": self.a.uid, "service": "unjoin", "data": {}})
        self.assertEqual(self.a.group.coordinator, self.a)
        self.house.events.schedule(self.b, "ZoneGroupTopology", self.joined)
        self.house.update()
        self.assertEqual(self.a.group.coordinator, self.b)
        uri = "https://audio.invalid/item"
        with (
            patch.object(self.a, "play_uri") as local,
            patch.object(self.b, "play_uri") as other,
        ):
            self.house.call(
                {
                    "unique_id": self.a.uid,
                    "service": "play_media",
                    "data": {"media_content_type": "music", "media_content_id": uri},
                }
            )
            local.assert_called_once_with(uri)
            other.assert_not_called()

    def test_old_matching_snapshot_cannot_confirm_new_join(self):
        self.read.return_value = self.other.return_value = {
            "ZoneGroupState": self.separate
        }
        self.house.events.schedule(self.b, "ZoneGroupTopology", self.joined)

        def timeout(predicate, timeout):
            self.assertFalse(predicate())
            return False

        with (
            patch.object(self.a, "join") as join,
            patch.object(self.house.events.lock, "wait_for", side_effect=timeout),
            self.assertRaises(TimeoutError),
        ):
            self.house.call(
                {
                    "unique_id": self.b.uid,
                    "service": "join",
                    "data": {"group_members": ["media_player.a"]},
                }
            )
        join.assert_called_once_with(self.b)
