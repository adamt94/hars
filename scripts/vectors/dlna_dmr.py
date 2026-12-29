"""Run HA 2026.6.1 with async-upnp-client 0.46.2 using python -P."""

import json
from types import SimpleNamespace as NS

from async_upnp_client.profiles.dlna import TransportState
from homeassistant.components.dlna_dmr.media_player import DlnaDmrEntity
from homeassistant.components.media_player import MediaPlayerEntityFeature as F

d = NS(
    has_volume_level=True,
    has_volume_mute=True,
    can_play=True,
    can_stop=True,
    can_previous=True,
    can_next=True,
    can_seek_rel_time=True,
    has_play_media=True,
    valid_play_modes=set(),
    has_presets=False,
    media_title="Track",
    media_program_title=None,
    media_class="object.item.audioItem.musicTrack",
    volume_level=0.32,
    is_volume_muted=False,
)
e = object.__new__(DlnaDmrEntity)
e._device = d
result = {}
for state in TransportState:
    d.transport_state = state
    d.can_pause = state == TransportState.PLAYING
    result[state.value] = [
        int(e._supported_features() & ~F.BROWSE_MEDIA),
        e.state or "unknown",
        {
            k: getattr(e, k)
            for k in (
                "media_content_type",
                "media_title",
                "volume_level",
                "is_volume_muted",
            )
        },
    ]
print(json.dumps(result, sort_keys=True, indent=2))
