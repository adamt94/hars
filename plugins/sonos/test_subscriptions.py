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
