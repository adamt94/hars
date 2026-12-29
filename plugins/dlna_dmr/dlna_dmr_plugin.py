"""DLNA Digital Media Renderer stdio plugin."""

import asyncio
import json
import mimetypes
import sys
from datetime import timedelta
from urllib.parse import urlsplit

FEATURES = {
    "can_pause": 1,
    "can_seek_rel_time": 2,
    "has_volume_level": 4,
    "has_volume_mute": 8,
    "can_previous": 16,
    "can_next": 32,
    "has_play_media": 512,
    "can_stop": 4096,
    "can_play": 16384,
}
STATES = {
    "PLAYING": "playing",
    "TRANSITIONING": "playing",
    "PAUSED_PLAYBACK": "paused",
    "PAUSED_RECORDING": "paused",
    "VENDOR_DEFINED": "unknown",
    None: "on",
}
COMMANDS = {
    "media_play": "async_play",
    "media_pause": "async_pause",
    "media_stop": "async_stop",
    "media_previous_track": "async_previous",
    "media_next_track": "async_next",
}
CLASSES = {
    "music": "object.item.audioItem.musicTrack",
    "video": "object.item.videoItem",
    "movie": "object.item.videoItem.movie",
    "image": "object.item.imageItem",
    "playlist": "object.item.playlistItem",
    "url": "object.item.bookmarkItem",
    "podcast": "object.item.audioItem.audioBook",
    "tvshow": "object.item.videoItem.videoBroadcast",
}
TYPES = {v: k for k, v in CLASSES.items()}
TYPES.update(
    {
        "object.item.audioItem": "music",
        "object.item.audioItem.audioBroadcast": "music",
        "object.item.imageItem.photo": "image",
        "object.item": "url",
    }
)


def send(**msg):
    print(json.dumps({"jsonrpc": "2.0", **msg}, separators=(",", ":")), flush=True)


def snapshot(d):
    features = sum(bit for attr, bit in FEATURES.items() if getattr(d, attr))
    state = STATES.get(getattr(d.transport_state, "value", d.transport_state), "idle")
    attrs = {
        k: getattr(d, k)
        for k in (
            "volume_level",
            "is_volume_muted",
            "media_duration",
            "media_position",
            "media_artist",
            "media_album_name",
            "media_album_artist",
        )
    }
    attrs.update(
        media_title=d.media_program_title or d.media_title,
        media_track=d.media_track_number,
        media_content_id=d.current_track_uri,
        media_content_type=TYPES.get(d.media_class),
    )
    if d.media_position_updated_at:
        attrs["media_position_updated_at"] = d.media_position_updated_at.isoformat()
    return features, state, {k: v for k, v in attrs.items() if v is not None}


async def play_media(d, data):
    url = data["media_content_id"]
    parts = urlsplit(url)
    if (
        parts.scheme not in ("http", "https")
        or not parts.hostname
        or parts.username is not None
    ):
        raise ValueError
    kind = data["media_content_type"]
    extra = data.get("extra") or {}
    title = (
        extra.get("title")
        or (extra.get("metadata") or {}).get("title")
        or "Home Assistant"
    )
    mime = (
        kind
        if "/" in kind
        else (await asyncio.to_thread(mimetypes.guess_type, parts.path))[0]
        or "application/octet-stream"
    )
    # Supply both overrides so the library never downloads the media itself.
    metadata = await d.construct_play_media_metadata(
        media_url=url,
        media_title=title,
        override_upnp_class=CLASSES.get(kind),
        override_mime_type=mime,
        override_dlna_features="*",
    )
    if d.can_stop:
        await d.stop_before_replace()
    await d.async_set_transport_uri(url, title, metadata)
    if not extra.get("autoplay", True):
        return
    # Stop and SetAVTransportURI may return before the transport event.
    # A cached PLAYING state can still refer to the previous track.
    if d.transport_state == "PLAYING":
        await d.async_update(do_ping=True)
    if d.transport_state != "PLAYING":
        await d.async_wait_for_can_play()
        await d.async_play()


class Player:
    def __init__(self, plugin, p):
        self.plugin = plugin
        self.entry = p["entry_id"]
        self.data = p["data"]
        self.uid = self.data["device_id"]
        self.options = p["options"]
        self.title = p["title"]
        self.device = None
        self.closed = False
        self.features = None
        self.last = None
        self.lock = asyncio.Lock()
        self.refresh = asyncio.Event()
        self.failed = False
        self.task = asyncio.create_task(self.run())

    def notify(self, method, **params):
        if not self.closed:
            self.plugin.emit(method=method, params={"entry_id": self.entry, **params})

    def publish(self):
        features, state, attrs = (
            snapshot(self.device)
            if self.device
            else (self.features or 0, "unavailable", {})
        )
        if self.last == (features, state, attrs):
            return
        self.last = (features, state, attrs)
        if features != self.features:
            self.notify(
                "entity.upsert",
                domain="media_player",
                unique_id=self.uid,
                device_identifier=self.uid,
                object_id_base="",
                supported_features=features,
            )
            self.features = features
        self.notify("state.set", unique_id=self.uid, state=state, attributes=attrs)

    def event(self, service, variables):
        if self.closed or not self.device:
            return
        if not variables:
            self.failed = True
            self.refresh.set()
            return
        self.publish()
        if any(
            v.name == "TransportState" and v.value in ("PLAYING", "PAUSED_PLAYBACK")
            for v in variables
        ):
            self.refresh.set()

    async def run(self):
        self.notify("device.upsert", identifier=self.uid, name=self.title)
        while not self.closed:
            try:
                url = self.data["url"]
                try:
                    dev = await self.plugin.backend.describe(url)
                except ValueError:
                    self.publish()
                    self.notify(
                        "entry.status",
                        state="setup_error",
                        reason="Enter a private IPv4 device description URL.",
                    )
                    return
                if not dev or dev.udn != self.uid:
                    self.publish()
                    self.notify(
                        "entry.status",
                        state="setup_error",
                        reason="Check the renderer URL and device identity.",
                    )
                    return
                self.notify(
                    "device.upsert",
                    identifier=self.uid,
                    name=self.title,
                    manufacturer=dev.manufacturer,
                    model=dev.model_name,
                )
                async with self.plugin.backend.connect(
                    dev, url, self.options
                ) as device:
                    self.failed = False
                    self.refresh.clear()
                    self.device = device
                    device.on_event = self.event
                    try:
                        while not self.closed:
                            if self.failed:
                                raise ConnectionError
                            async with self.lock:
                                await device.async_update(
                                    do_ping=self.options.get("poll_availability", True)
                                )
                                self.publish()
                            try:
                                async with asyncio.timeout(10):
                                    await self.refresh.wait()
                            except TimeoutError:
                                pass
                            self.refresh.clear()
                    finally:
                        self.device = None
                        device.on_event = None
            except Exception:  # noqa: BLE001 - devices disappear while asleep
                self.publish()
                await asyncio.sleep(10)

    async def close(self):
        self.closed = True
        self.task.cancel()
        await asyncio.gather(self.task, return_exceptions=True)

    async def call(self, p):
        async with self.lock:
            d = self.device
            if self.closed or not d or p["unique_id"] != self.uid:
                raise ConnectionError
            service, data = p["service"], p["data"]
            if service in COMMANDS:
                await getattr(d, COMMANDS[service])()
            elif service == "volume_set":
                await d.async_set_volume_level(data["volume_level"])
            elif service == "volume_mute":
                await d.async_mute_volume(data["is_volume_muted"])
            elif service == "media_seek":
                await d.async_seek_rel_time(timedelta(seconds=data["seek_position"]))
            elif service == "play_media":
                await play_media(d, data)
            else:
                raise ValueError
            self.refresh.set()


def form(error=None):
    return {
        "type": "form",
        "step_id": "user",
        "schema": [{"name": "url"}],
        "errors": {"base": error} if error else {},
    }


class Plugin:
    def __init__(self, backend, emit=send):
        self.backend = backend
        self.emit = emit
        self.entries = {}
        self.pending = {}

    async def flow(self, p):
        if p.get("input") is None:
            return form()
        url = p["input"]["url"].strip()
        fid = p["flow_id"]
        self.pending[fid] = asyncio.current_task()
        try:
            dev = await self.backend.describe(url)
            if not dev or not dev.udn:
                return form("not_dmr")
            if any(
                entry.uid == dev.udn and entry.data["url"] == url
                for entry in self.entries.values()
            ):
                return {"type": "abort", "reason": "already_configured"}
            return {
                "type": "create_entry",
                "title": dev.name or urlsplit(url).hostname,
                "unique_id": dev.udn,
                "data": {
                    "url": url,
                    "device_id": dev.udn,
                    "type": dev.device_type,
                    "mac": None,
                },
            }
        except ValueError:
            return form("invalid_url")
        except Exception:  # noqa: BLE001 - do not send device errors to the host
            return form("cannot_connect")
        finally:
            self.pending.pop(fid, None)

    async def handle(self, method, p):
        if method == "initialize":
            return {"protocol_version": 1, "plugin_version": "0.1.0"}
        if method == "flow.step":
            if p["flow_id"] in self.pending:
                return {"type": "abort", "reason": "already_in_progress"}
            return await self.flow(p)
        if method == "flow.cancel":
            fid = p["flow_id"]
            if task := self.pending.get(fid):
                task.cancel()
        elif method == "entry.setup":
            eid = p["entry_id"]
            if old := self.entries.pop(eid, None):
                await old.close()
            self.entries[eid] = Player(self, p)
        elif method == "entry.unload":
            if player := self.entries.pop(p["entry_id"], None):
                await player.close()
        elif method == "entity.call":
            await self.entries[p["entry_id"]].call(p)
        elif method != "shutdown":
            raise ValueError("Unknown method")
        return {}

    async def close(self):
        await asyncio.gather(*(player.close() for player in self.entries.values()))


async def main():
    import aiohttp
    from renderer import Backend

    async with aiohttp.ClientSession(cookie_jar=aiohttp.DummyCookieJar()) as session:
        await serve(Plugin(Backend(session)))


async def serve(plugin):
    reader = asyncio.StreamReader(limit=256 * 1024)
    await asyncio.get_running_loop().connect_read_pipe(
        lambda: asyncio.StreamReaderProtocol(reader), sys.stdin.buffer
    )
    tasks = set()

    async def respond(msg):
        try:
            async with asyncio.timeout(28):
                result = await plugin.handle(msg["method"], msg.get("params", {}))
            reply = {"result": result}
        except Exception:  # noqa: BLE001 - never send device exceptions or media URLs to the host
            reply = {
                "error": {"code": -32000, "message": "DLNA renderer request failed"}
            }
        if "id" in msg:
            send(id=msg["id"], **reply)

    try:
        while line := await reader.readline():
            msg = json.loads(line)
            if "method" not in msg:
                continue
            if msg["method"] == "shutdown":
                await respond(msg)
                break
            task = asyncio.create_task(respond(msg))
            tasks.add(task)
            task.add_done_callback(tasks.discard)
    finally:
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        await plugin.close()


if __name__ == "__main__":
    asyncio.run(main())
