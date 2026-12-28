"""Map HA service data and state to SoCo. All I/O runs on the plugin worker."""

from urllib.parse import urlsplit

# MediaPlayerEntityFeature from HA 2026.6.1. Only expose implemented operations.
FEATURES = (
    1  # PAUSE
    | 2  # SEEK
    | 4  # VOLUME_SET
    | 8  # VOLUME_MUTE
    | 16  # PREVIOUS_TRACK
    | 32  # NEXT_TRACK
    | 512  # PLAY_MEDIA
    | 1024  # VOLUME_STEP
    | 2048  # SELECT_SOURCE
    | 4096  # STOP
    | 8192  # CLEAR_PLAYLIST
    | 16384  # PLAY
    | 32768  # SHUFFLE_SET
    | 262144  # REPEAT_SET
    | 524288  # GROUPING
    | 2097152  # MEDIA_ENQUEUE
)
TRANSPORT = {
    "media_play": "play",
    "media_pause": "pause",
    "media_stop": "stop",
    "media_next_track": "next",
    "media_previous_track": "previous",
    "clear_playlist": "clear_queue",
}
REPEAT = {"one": "ONE", "all": True, "off": False}
SWITCHES = {
    "cross_fade": "Crossfade",
    "loudness": "Loudness",
    "night_mode": "Night sound",
    "dialog_level": "Speech enhancement",
}


def sources(model):
    family = model.upper().split()[-1]
    result = []
    if family in {"CONNECT", "CONNECT:AMP", "PORT", "PLAY:5", "AMP"}:
        result.append("Line-in")
    if family in {"ARC", "BEAM", "PLAYBAR", "PLAYBASE", "ULTRA", "AMP"}:
        result.append("TV")
    return result


def seconds(value):
    if value and value.count(":") == 2:
        parts = value.split(":")
        if all(part.isdecimal() for part in parts):
            h, m, s = map(int, parts)
            return h * 3600 + m * 60 + s
    return None


def playback(player):
    status = player.get_current_transport_info()["current_transport_state"]
    track = player.get_current_track_info()
    state = "idle"
    if status in ("PLAYING", "TRANSITIONING"):
        state = "playing"
    elif status in ("STOPPED", "PAUSED_PLAYBACK") and track.get("title"):
        state = "paused"
    source = player.music_source_from_uri(track.get("uri") or "")
    attrs = {
        "media_content_type": "music",
        "media_title": track.get("title"),
        "media_artist": track.get("artist"),
        "media_album_name": track.get("album"),
        "media_duration": seconds(track.get("duration")) or None,
        "media_position": seconds(track.get("position")),
        "source": {"LINE_IN": "Line-in", "TV": "TV"}.get(source),
        "source_list": sources(player.get_speaker_info()["model_name"]),
        "shuffle": player.shuffle,
        "repeat": {v: k for k, v in REPEAT.items()}.get(player.repeat),
    }
    return state, {k: v for k, v in attrs.items() if v is not None and v != ""}


def favorite(player, key, value):
    favorites = player.music_library.get_sonos_favorites(complete_result=True)
    item = next(f for f in favorites if getattr(f, key) == value)
    ref = item.reference
    uri = ref.get_uri()
    if (
        player.music_source_from_uri(uri) in ("RADIO", "LINE_IN")
        or ref.item_class == "object.item.audioItem.audioBook"
    ):
        player.play_uri(uri, title=item.title, meta=item.resource_meta_data)
    else:
        player.clear_queue()
        player.add_to_queue(ref)
        player.play_from_queue(0)


def play_media(player, data):
    media_id = data["media_content_id"]
    if data.get("announce"):
        raise ValueError("Announcements are unsupported")
    if data["media_content_type"] == "favorite_item_id":
        return favorite(player, "item_id", media_id)
    url = urlsplit(media_id)
    if url.scheme not in {"http", "https"} or not url.hostname:
        raise ValueError("Expected an absolute media URL")
    mode = data.get("enqueue", "replace")
    if mode == "replace":
        player.play_uri(media_id)
    elif mode == "add":
        player.add_uri_to_queue(media_id)
    elif mode in ("next", "play"):
        position = int(player.get_current_track_info()["playlist_position"] or 0)
        inserted = player.add_uri_to_queue(media_id, position=position + 1)
        if mode == "play":
            player.play_from_queue(inserted - 1)
    else:
        raise ValueError("Unknown enqueue mode")


def command(room, service, data, by_id):
    if service == "volume_set":
        room.volume = round(100 * data["volume_level"])
    elif service == "volume_mute":
        room.mute = data["is_volume_muted"]
    elif service in ("volume_up", "volume_down"):
        room.volume = min(
            100, max(0, room.volume + (2 if service == "volume_up" else -2))
        )
    elif service == "unjoin":
        room.unjoin()
    elif service == "join":
        members = [by_id[key] for key in data["group_members"]]
        if room.group.coordinator != room:
            room.unjoin()
        for member in members:
            if member != room:
                member.join(room)
    else:
        leader = room.group.coordinator
        if service in TRANSPORT:
            getattr(leader, TRANSPORT[service])()
        elif service == "media_seek":
            minutes, sec = divmod(int(data["seek_position"]), 60)
            leader.seek(f"{minutes // 60}:{minutes % 60:02}:{sec:02}")
        elif service == "shuffle_set":
            leader.shuffle = data["shuffle"]
        elif service == "repeat_set":
            leader.repeat = REPEAT[data["repeat"]]
        elif service == "play_media":
            play_media(leader, data)
        elif service == "select_source":
            name = data["source"]
            if name == "Line-in":
                leader.switch_to_line_in()
            elif name == "TV":
                leader.switch_to_tv()
            else:
                favorite(leader, "title", name)
        else:
            raise ValueError("Unknown service")
