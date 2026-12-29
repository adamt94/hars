"""Run with HA 2026.6.1 and aiowebostv 0.7.5 using python -P."""

import json
from types import SimpleNamespace as NS

from aiowebostv import WebOsTvInfo, WebOsTvState
from homeassistant.components.webostv.media_player import LgWebOSMediaPlayerEntity

s = WebOsTvState(
    is_on=True,
    current_app_id="com.webos.app.livetv",
    current_channel={"channelName": "News"},
    apps={"app": {"id": "app", "title": "Stream", "largeIcon": "", "icon": ""}},
    inputs={"input": {"id": "HDMI_1", "appId": "hdmi", "label": "Console"}},
    volume=32,
    muted=False,
)
e = LgWebOSMediaPlayerEntity(
    NS(
        title="Den",
        unique_id="stable",
        options={},
        runtime_data=NS(tv_state=s, tv_info=WebOsTvInfo()),
    )
)
result = {}
for output, app, play in [
    ("tv_speaker", "com.webos.app.livetv", "playing"),
    ("external_speaker", "app", "paused"),
    ("lineout", "hdmi", "unloaded"),
]:
    s.current_app_id = app
    s.sound_output = output
    s.media_state = [{"playState": play}]
    e._update_states()
    result[output] = [
        e.state,
        int(e.supported_features),
        {
            **e.state_attributes,
            **e.extra_state_attributes,
            "source_list": e.source_list,
        },
    ]
print(json.dumps(result, sort_keys=True, indent=2))
