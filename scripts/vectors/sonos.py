"""Run with HA 2026.6.1 and the requirements for sonos, ssdp, plex and spotify."""

import json
from types import SimpleNamespace as NS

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
print(json.dumps(results, indent=2))
