"""Run with HA 2026.6.1 and androidtvremote2 0.3.1, redirect stdout to scripts/vectors/androidtv_remote.json."""

import asyncio
import json
from types import SimpleNamespace
from unittest.mock import Mock

from homeassistant.components.androidtv_remote.media_player import (
    AndroidTVRemoteMediaPlayerEntity,
)
from homeassistant.components.androidtv_remote.remote import AndroidTVRemoteEntity
from homeassistant.components.media_player import MediaPlayerEntityFeature
from homeassistant.helpers.device_registry import format_mac


async def main():
    data = {"name": "Den", "mac": "02:00:00:00:AB:CD", "host": "192.0.2.1"}
    entry = SimpleNamespace(
        data=data,
        unique_id=format_mac(data["mac"]),
        options={"apps": {"org.example": {"app_name": "Example"}}},
    )
    api = Mock(
        is_on=True,
        current_app="org.example",
        volume_info={"max": 20, "level": 9, "muted": False},
        device_info={"model": "Test", "manufacturer": "Example"},
    )
    media = AndroidTVRemoteMediaPlayerEntity(api, entry)
    remote = AndroidTVRemoteEntity(api, entry)
    await media.async_added_to_hass()
    await remote.async_added_to_hass()
    result = {}
    for domain, entity in (("media_player", media), ("remote", remote)):
        features = entity.supported_features
        if domain == "media_player":
            features &= ~MediaPlayerEntityFeature.BROWSE_MEDIA
        result[domain] = {
            "state": entity.state,
            "unique_id": entity.unique_id,
            "supported_features": int(features),
            "attributes": entity.state_attributes,
        }
    await remote.async_turn_on(activity="Example")
    await remote.async_send_command(["DPAD_UP"], delay_secs=0)
    await media.async_media_next_track()
    await media.async_media_play_pause()
    await media.async_mute_volume(True)
    result["calls"] = [
        [c[0], *c.args] for c in api.method_calls if c[0].startswith("send_")
    ]
    print(json.dumps(result, indent=2, sort_keys=True))


asyncio.run(main())
