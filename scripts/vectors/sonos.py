"""Run with HA 2026.6.1 and the requirements for sonos, ssdp, plex and spotify."""

import json
from types import SimpleNamespace as NS

from homeassistant.components.sonos.media import SonosMedia
from homeassistant.components.sonos.media_player import SonosMediaPlayerEntity
from homeassistant.components.sonos.number import SonosLevelEntity
from homeassistant.components.sonos.sensor import SonosBatteryEntity
from homeassistant.components.sonos.switch import SonosSwitchEntity
from homeassistant.const import __version__

assert __version__ == "2026.6.1"
speaker = NS(soco=NS(uid="RINCON_TEST"), coordinator=None, media=NS(), volume=37)
player = SonosMediaPlayerEntity(speaker, None)
entities = [player, SonosBatteryEntity(speaker, None)]
for field in ("bass", "treble"):
    entities.append(SonosLevelEntity(speaker, None, field, (-10, 10)))
for field in ("night_mode", "dialog_level", "cross_fade", "loudness"):
    entities.append(SonosSwitchEntity(field, field, speaker, None))

results = {
    "ids": sorted(e.unique_id for e in entities),
    "volume": player.volume_level,
    "states": [],
    "sources": {},
}
for status in (
    "STOPPED",
    "PAUSED_PLAYBACK",
    "PLAYING",
    "TRANSITIONING",
    "NO_MEDIA_PRESENT",
):
    for title in (None, "Example"):
        speaker.media.playback_status, speaker.media.title = status, title
        results["states"].append([status, title, player.state])
for model in (
    "Sonos Amp",
    "Sonos Beam",
    "Sonos Arc Ultra",
    "Sonos Move",
    "Play:5",
    "Port",
):
    speaker.model_name = model
    results["sources"][model] = player.source_list
results["tracks"] = []
for source in ("TV", "LINE_IN", "AIRPLAY", "SPOTIFY_CONNECT", "LIBRARY"):
    speaker.soco.get_current_track_info = lambda: {
        "uri": "https://audio.invalid/track",
        "playlist_position": "2",
        "title": " Example ",
        "position": "0:00:01",
        "duration": "0:03:12",
    }
    speaker.soco.music_source_from_uri = lambda uri, source=source: source
    speaker.media = SonosMedia(
        NS(loop=NS(call_soon_threadsafe=lambda *args: None)), speaker.soco
    )
    speaker.media.playback_status = "STOPPED"
    speaker.media.set_basic_track_info()
    results["tracks"].append(
        [
            source,
            player.state,
            player.media_title,
            player.source,
            player.media_position,
            speaker.media.queue_position,
        ]
    )
player.hass = NS(loop=NS(call_soon_threadsafe=lambda *args: None))
speaker.soco.get_queue = lambda **kw: [
    NS(
        title="Example",
        album="Album",
        creator="Artist",
        get_uri=lambda: "https://audio.invalid/1",
    ),
    NS(get_uri=lambda: "https://audio.invalid/2"),
]
results["queue"] = player.get_queue()
results["actions"] = []
speaker.soco.play_from_queue = lambda index: results["actions"].append(
    ["play_queue", index]
)
speaker.soco.remove_from_queue = lambda index: results["actions"].append(
    ["remove_from_queue", index]
)
player.play_queue()
player.remove_from_queue(2)
print(json.dumps(results, indent=2))
