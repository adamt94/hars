"""Generate scripts/vectors/apple_tv.json with HA 2026.6.1 and pyatv 0.17.0."""

import asyncio
import json
from types import SimpleNamespace as NS
from unittest.mock import AsyncMock, Mock

from homeassistant.components.apple_tv.media_player import (
    SUPPORT_FEATURE_MAPPING,
    AppleTvMediaPlayer,
)
from homeassistant.components.apple_tv.remote import AppleTVRemote
from homeassistant.components.media_player import MediaPlayerEntityFeature
from pyatv.const import (
    DeviceState,
    FeatureName,
    FeatureState,
    MediaType,
    PowerState,
    RepeatState,
    ShuffleState,
)
from pyatv.interface import Playing


async def main():
    manager = NS(is_connecting=False)
    atv = Mock()
    atv.audio = AsyncMock(volume=32)
    atv.power.power_state = PowerState.On
    atv.metadata.app = NS(name="Example", identifier="org.example")
    atv.remote_control = AsyncMock()
    atv.features.in_state.side_effect = lambda state, f: (
        f
        in {
            FeatureName.App,
            FeatureName.Volume,
            FeatureName.Artist,
            FeatureName.Album,
            FeatureName.PowerState,
            FeatureName.Repeat,
            FeatureName.Shuffle,
        }
    )
    atv.features.all_features.return_value = {
        f: NS(state=FeatureState.Available)
        for f in SUPPORT_FEATURE_MAPPING
        if f != FeatureName.StreamFile
    }
    media = AppleTvMediaPlayer("Den", "stable", manager)
    remote = AppleTVRemote("Den", "stable", manager)
    disconnected = int(
        media.supported_features & ~MediaPlayerEntityFeature.BROWSE_MEDIA
    )
    media.atv = remote.atv = atv
    media.async_device_connected(atv)
    result = {
        "disconnected_features": disconnected,
        "features": int(
            media.supported_features & ~MediaPlayerEntityFeature.BROWSE_MEDIA
        ),
        "remote": remote.state,
    }
    for state in (DeviceState.Playing, DeviceState.Stopped, DeviceState.Loading):
        media._playing = Playing(
            media_type=MediaType.Music,
            device_state=state,
            title="Track",
            album="Album",
            artist="Artist",
            position=8,
            total_time=80,
            repeat=RepeatState.Track,
            shuffle=ShuffleState.Off,
        )
        result[state.name] = [media.state, media.state_attributes]
    await remote.async_send_command(["up", "menu"], num_repeats=1, delay_secs=0)
    await media.async_media_play_pause()
    await media.async_media_seek(3.7)
    await media.async_set_volume_level(0.42)
    result["calls"] = [
        [c[0], *c.args]
        for c in atv.remote_control.method_calls + atv.audio.method_calls
    ]
    print(json.dumps(result, sort_keys=True, indent=2))


asyncio.run(main())
