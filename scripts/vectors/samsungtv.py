"""Run with HA 2026.6.1 and samsungtvws 3.0.5 using python -P."""

import json

from homeassistant.components.samsungtv.media_player import SOURCES, SUPPORT_SAMSUNGTV
from samsungtvws.remote import ChannelEmitCommand, SendRemoteKey

print(
    json.dumps(
        {
            "features": int(SUPPORT_SAMSUNGTV),
            "sources": SOURCES,
            "keys": {
                name: SendRemoteKey.click(name).as_dict()
                for name in (
                    "KEY_HDMI",
                    "KEY_7",
                    "KEY_ENTER",
                    "KEY_HOME",
                    "KEY_PAUSE",
                    "KEY_PLAY",
                    "KEY_POWER",
                )
            },
            "apps": ChannelEmitCommand.get_installed_app().as_dict(),
            "launch": ChannelEmitCommand.launch_app("42").as_dict(),
        },
        sort_keys=True,
        indent=2,
    )
)
