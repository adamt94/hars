"""Local pyatv client for the hars stdio plugin protocol."""

import asyncio
import json
import sys
from datetime import UTC, datetime
from ipaddress import IPv4Address
from urllib.parse import urlsplit

# HA 2026.6.1 SUPPORT_FEATURE_MAPPING, excluding browsing and file streaming.
FLAGS = {
    "PlayUrl": 512,
    "Pause": 1,
    "Play": 16384,
    "SetPosition": 2,
    "Stop": 4096,
    "Next": 32,
    "Previous": 16,
    "VolumeUp": 1024,
    "VolumeDown": 1024,
    "SetRepeat": 262144,
    "SetShuffle": 32768,
    "SetVolume": 4,
    "AppList": 2048,
    "LaunchApp": 2048,
}
POWER = 128 | 256
KEYS = {
    "media_play": "play",
    "media_pause": "pause",
    "media_play_pause": "play_pause",
    "media_stop": "stop",
    "media_previous_track": "previous",
    "media_next_track": "next",
}
BUTTONS = {
    "up",
    "down",
    "left",
    "right",
    "select",
    "home",
    "home_hold",
    "menu",
    "top_menu",
    "play",
    "pause",
    "play_pause",
    "stop",
    "previous",
    "next",
    "skip_forward",
    "skip_backward",
    "channel_up",
    "channel_down",
    "screensaver",
    "guide",
    "control_center",
}
ALIASES = {"wakeup": "turn_on", "suspend": "turn_off"}


def send(**message):
    print(json.dumps({"jsonrpc": "2.0", **message}, separators=(",", ":")), flush=True)


def form(step, error=None, **labels):
    return {
        "type": "form",
        "step_id": step,
        "schema": [{"name": "address" if step == "user" else "pin"}],
        "description_placeholders": labels,
        "errors": {"base": error} if error else {},
    }


class Pairing:
    def __init__(self, lib, config):
        self.lib = lib
        self.config = config
        self.services = iter(config.services)
        self.credentials = {}
        self.handler = None

    async def close(self):
        if self.handler:
            handler, self.handler = self.handler, None
            await handler.close()

    async def begin(self, error=None):
        await self.close()
        protocol = self.protocol
        kwargs = (
            {"name": "Home Assistant"}
            if protocol.name in ("AirPlay", "Companion")
            else {}
        )
        self.handler = await self.lib.pair(
            self.config, protocol, asyncio.get_running_loop(), **kwargs
        )
        await self.handler.begin()
        return form(
            "pair_with_pin", error, name=self.config.name, protocol=protocol.name
        )

    async def advance(self, pin=None):
        if self.handler:
            if (
                not isinstance(pin, str)
                or not pin.isascii()
                or not pin.isdigit()
                or len(pin) != 4
            ):
                return form(
                    "pair_with_pin",
                    "invalid_auth",
                    name=self.config.name,
                    protocol=self.protocol.name,
                )
            self.handler.pin(int(pin))
            try:
                await self.handler.finish()
            except self.lib.exceptions.PairingError:
                return await self.begin("invalid_auth")
            if not self.handler.has_paired or not self.handler.service.credentials:
                return await self.begin("invalid_auth")
            self.credentials[str(self.protocol.value)] = (
                self.handler.service.credentials
            )
            await self.close()
        for service in self.services:
            if not service.enabled or service.protocol.name not in (
                "MRP",
                "AirPlay",
                "Companion",
                "RAOP",
            ):
                continue
            if service.requires_password:
                continue
            requirement = service.pairing.name
            if requirement in ("Unsupported", "Disabled"):
                continue
            self.protocol = service.protocol
            if requirement == "NotNeeded":
                self.credentials[str(self.protocol.value)] = None
            else:
                return await self.begin()
        if not self.credentials.keys() - {"5"}:
            return {"type": "abort", "reason": "setup_failed"}
        cfg = self.config
        return {
            "type": "create_entry",
            "title": cfg.name,
            "unique_id": cfg.identifier,
            "data": {
                "name": cfg.name,
                "address": str(cfg.address),
                "credentials": self.credentials,
                "identifiers": list(cfg.all_identifiers),
            },
        }


class Connection:
    """One listener generation. Ignore late callbacks from a closed connection."""

    def __init__(self, tv, atv):
        self.tv = tv
        self.atv = atv
        self.playing = None
        self.updated = None
        self.apps = {}
        self.stream = None
        self.stream_lock = asyncio.Lock()

    def available(self, name):
        c = self.tv.lib.const
        return self.atv.features.in_state(
            c.FeatureState.Available, getattr(c.FeatureName, name)
        )

    def start(self):
        a = self.atv
        a.listener = a.audio.listener = a.power.listener = self
        features = POWER
        for name, info in a.features.all_features().items():
            if info.state.name != "Unsupported":
                features |= FLAGS.get(name.name, 0)
        self.tv.register(features)
        if self.available("PushUpdates"):
            a.push_updater.listener = self
            a.push_updater.start()
        if self.available("AppList"):
            self.tv.spawn(self.load_apps())
        self.publish()

    async def load_apps(self):
        apps = await self.atv.apps.app_list()
        self.apps = {
            app.name: app.identifier
            for app in sorted(apps, key=lambda app: (app.name or "").lower())
            if app.name
        }
        self.publish()

    def connection_lost(self, exception=None):
        if self.tv.conn is self:
            self.tv.detach()
            self.tv.offline("unknown")
            self.tv.notify(
                "entry.status", state="setup_retry", reason="Apple TV disconnected"
            )

    connection_closed = connection_lost

    def playstatus_update(self, updater, playstatus):
        self.playing = playstatus
        self.updated = datetime.now(UTC).isoformat() if playstatus else None
        self.publish()

    def playstatus_error(self, updater, exception):
        self.playstatus_update(updater, None)

    def publish(self, *args):
        if self.tv.conn is not self:
            return
        self.tv.state("remote", "on", {})
        attrs = {"source_list": list(self.apps)}
        if self.available("PowerState") and self.atv.power.power_state.name == "Off":
            self.tv.state("media_player", "off", attrs)
            return
        if self.available("Volume"):
            attrs["volume_level"] = self.atv.audio.volume / 100
        if self.available("App") and (app := self.atv.metadata.app):
            attrs.update(app_id=app.identifier, app_name=app.name)
        state = "unknown"
        if p := self.playing:
            state = {
                "Playing": "playing",
                "Paused": "paused",
                "Stopped": "paused",
                "Seeking": "paused",
            }.get(p.device_state.name, "idle")
            attrs.update(
                media_title=p.title,
                media_content_type={
                    "Music": "music",
                    "Video": "video",
                    "TV": "tvshow",
                }.get(p.media_type.name),
                media_content_id=p.content_identifier,
                media_duration=p.total_time,
                media_position=p.position,
                media_position_updated_at=self.updated
                if state in ("playing", "paused")
                else None,
            )
            for feature, field, key in (
                ("Artist", "artist", "media_artist"),
                ("Album", "album", "media_album_name"),
                ("SeriesName", "series_name", "media_series_title"),
                ("SeasonNumber", "season_number", "media_season"),
                ("EpisodeNumber", "episode_number", "media_episode"),
            ):
                if self.available(feature) and (value := getattr(p, field)) is not None:
                    attrs[key] = str(value)
            if self.available("Repeat") and p.repeat:
                attrs["repeat"] = {"Track": "one", "All": "all"}.get(
                    p.repeat.name, "off"
                )
            if self.available("Shuffle") and p.shuffle:
                attrs["shuffle"] = p.shuffle.name != "Off"
        self.tv.state(
            "media_player", state, {k: v for k, v in attrs.items() if v is not None}
        )

    powerstate_update = volume_update = volume_device_update = outputdevices_update = (
        publish
    )

    async def key(self, key, hold=False):
        key = ALIASES.get(key, key)
        if key in ("turn_on", "turn_off"):
            await getattr(self.atv.power, key)()
        elif key in ("volume_up", "volume_down"):
            await getattr(self.atv.audio, key)()
        elif key in BUTTONS:
            kwargs = {"action": self.tv.lib.const.InputAction.Hold} if hold else {}
            await getattr(self.atv.remote_control, key)(**kwargs)
        else:
            raise ValueError("Unsupported key")

    async def call(self, service, data):
        a = self.atv
        c = self.tv.lib.const
        if service == "send_command":
            commands = data["command"]
            delay = data.get("delay_secs", 0.4)
            repeats = data.get("num_repeats", 1)
            if len(commands) * repeats > 256 or len(commands) * repeats * delay > 25:
                raise ValueError("Sequence too long")
            for _ in range(repeats):
                for key in commands:
                    if self.tv.conn is not self:
                        raise ValueError("Disconnected")
                    await self.key(key, data.get("hold_secs", 0) >= 1)
                    await asyncio.sleep(delay)
        elif service == "volume_set":
            await a.audio.set_volume(data["volume_level"] * 100)
        elif service == "media_seek":
            await a.remote_control.set_position(round(data["seek_position"]))
        elif service == "repeat_set":
            await a.remote_control.set_repeat(
                {
                    "one": c.RepeatState.Track,
                    "all": c.RepeatState.All,
                    "off": c.RepeatState.Off,
                }[data["repeat"]]
            )
        elif service == "shuffle_set":
            await a.remote_control.set_shuffle(
                c.ShuffleState.Songs if data["shuffle"] else c.ShuffleState.Off
            )
        elif service == "select_source":
            await a.apps.launch_app(self.apps[data["source"]])
        elif service == "play_media":
            url = data["media_content_id"]
            if data["media_content_type"] in ("app", "url"):
                await a.apps.launch_app(url)
                return
            parsed = urlsplit(url)
            if (
                parsed.scheme not in ("http", "https")
                or not parsed.hostname
                or not self.available("PlayUrl")
            ):
                raise ValueError("Unsupported URL")
            async with self.stream_lock:
                if self.stream and not self.stream.done():
                    self.stream.cancel()
                    await asyncio.gather(self.stream, return_exceptions=True)
                if self.tv.conn is not self:
                    raise ValueError("Disconnected")
                # pyatv keeps this request open for the whole playback.
                self.stream = self.tv.spawn(a.stream.play_url(url))
                await asyncio.sleep(0)
                if self.stream.done() and not self.stream.cancelled():
                    self.stream.result()
        elif service in ("turn_on", "turn_off"):
            if (
                service == "turn_off"
                and self.available("PowerState")
                and a.power.power_state.name != "On"
            ):
                return
            if self.available("TurnOn" if service == "turn_on" else "TurnOff"):
                await self.key(service)
        else:
            await self.key(KEYS.get(service, service))


class TV:
    def __init__(self, lib, p, emit):
        self.lib = lib
        self.emit = emit
        self.entry = p["entry_id"]
        self.uid = p["unique_id"]
        self.data = p["data"]
        self.ids = set(self.data.get("identifiers", [])) | {self.uid}
        self.conn = None
        self.tasks = set()
        self.closed = False
        self.wanted = not p["options"].get("start_off", False)
        self.lock = asyncio.Lock()

    def spawn(self, coro):
        task = asyncio.create_task(coro)
        self.tasks.add(task)

        def done(task):
            self.tasks.discard(task)
            if not task.cancelled() and task.exception():
                print("Apple TV background request failed", file=sys.stderr)

        task.add_done_callback(done)
        return task

    def notify(self, method, **params):
        if not self.closed:
            self.emit(method=method, params={"entry_id": self.entry, **params})

    def register(self, features):
        self.notify(
            "device.upsert",
            identifier=self.uid,
            name=self.data["name"],
            manufacturer="Apple",
        )
        for domain in ("remote", "media_player"):
            self.notify(
                "entity.upsert",
                unique_id=f"{domain}:{self.uid}",
                domain=domain,
                device_identifier=self.uid,
                object_id_base="",
                supported_features=features if domain == "media_player" else 0,
                direct_play_pause=domain == "media_player",
            )

    def state(self, domain, state, attrs):
        self.notify(
            "state.set", unique_id=f"{domain}:{self.uid}", state=state, attributes=attrs
        )

    def offline(self, state="off"):
        # HA advertises these controls while disconnected. The host checks
        # features before dispatch, so a power-only profile would reject scripts.
        features = POWER
        for name, flag in FLAGS.items():
            if name not in ("AppList", "LaunchApp"):
                features |= flag
        self.register(features)
        self.state("remote", "off", {})
        self.state("media_player", state, {"source_list": []})

    def detach(self):
        conn, self.conn = self.conn, None
        for task in list(self.tasks):
            task.cancel()
        if conn:
            conn.atv.close()

    async def connect(self):
        if self.conn or self.closed or not self.wanted:
            return
        loop = asyncio.get_running_loop()
        creds = {
            self.lib.const.Protocol(int(k)): v
            for k, v in self.data["credentials"].items()
        }
        if not creds or not self.uid:
            raise ValueError("Incomplete configuration")
        async with asyncio.timeout(20):
            results = await self.lib.scan(
                loop,
                identifier=self.ids,
                protocol=set(creds),
                hosts=[self.data["address"]],
            )
            cfg = next(
                (
                    dev
                    for dev in results
                    if not self.ids.isdisjoint(dev.all_identifiers)
                    and str(dev.address) == self.data["address"]
                ),
                None,
            )
            if not cfg:
                raise ValueError("Apple TV not found")
            for proto, value in creds.items():
                if not cfg.get_service(proto):
                    raise ValueError("Missing service")
                cfg.set_credentials(proto, value)
            atv = await self.lib.connect(cfg, loop)
        if self.closed or not self.wanted:
            atv.close()
            return
        self.conn = Connection(self, atv)
        try:
            self.conn.start()
        except Exception:
            self.detach()
            raise

    async def call(self, p):
        service = p["service"]
        if self.closed or p["unique_id"] != f"{p['domain']}:{self.uid}":
            raise ValueError("Unknown entity")
        if p["domain"] == "remote" and service in ("turn_on", "turn_off"):
            self.wanted = service == "turn_on"
            async with self.lock:
                if self.wanted:
                    await self.connect()
                else:
                    self.detach()
                    self.offline()
        elif self.conn:
            await self.conn.call(service, p["data"])
        elif service == "send_command":
            print("Apple TV remote is disconnected", file=sys.stderr)


class Plugin:
    def __init__(self, lib, emit=send):
        self.lib = lib
        self.emit = emit
        self.entries = {}
        self.flows = {}
        self.pending = {}

    async def cancel(self, fid):
        if (task := self.pending.get(fid)) and task is not asyncio.current_task():
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
        if old := self.flows.pop(fid, None):
            pair, timer = old
            timer.cancel()
            await pair.close()

    async def flow(self, p):
        fid = p["flow_id"]
        inp = p.get("input")
        if p["step_id"] == "user":
            if inp is None:
                return form("user")
            try:
                address = str(IPv4Address(inp["address"].strip()))
            except ValueError:
                return form("user", "cannot_connect")
            devices = await self.lib.scan(
                asyncio.get_running_loop(), hosts=[address], timeout=3
            )
            cfg = next(
                (
                    dev
                    for dev in devices
                    if str(dev.address) == address and dev.identifier
                ),
                None,
            )
            if not cfg:
                return form("user", "cannot_connect")
            if any(
                not tv.ids.isdisjoint(cfg.all_identifiers)
                for tv in self.entries.values()
            ):
                return {"type": "abort", "reason": "already_configured"}
            await self.cancel(fid)
            pair = Pairing(self.lib, cfg)
            timer = asyncio.get_running_loop().call_later(
                300, lambda: asyncio.create_task(self.cancel(fid))
            )
            self.flows[fid] = (pair, timer)
            return await pair.advance()
        if fid not in self.flows:
            return {"type": "abort", "reason": "cannot_connect"}
        return await self.flows[fid][0].advance(inp["pin"])

    async def handle(self, method, p):
        if method == "initialize":
            return {"protocol_version": 1, "plugin_version": "0.1.0"}
        if method == "flow.step":
            fid = p["flow_id"]
            if fid in self.pending:
                return {"type": "abort", "reason": "already_in_progress"}
            self.pending[fid] = asyncio.current_task()
            try:
                async with asyncio.timeout(20):
                    result = await self.flow(p)
                if result["type"] != "form":
                    await self.cancel(fid)
                return result
            except Exception:  # noqa: BLE001 - device exceptions can contain credentials
                await self.cancel(fid)
                return {"type": "abort", "reason": "cannot_connect"}
            finally:
                self.pending.pop(fid, None)
        if method == "flow.cancel":
            await self.cancel(p["flow_id"])
        elif method == "entry.unload":
            if old := self.entries.pop(p["entry_id"], None):
                old.closed = True
                old.detach()
        elif method == "entry.setup":
            # The host retries by replaying setup without an unload. Keep
            # the user's current connection choice and any in-flight connect.
            eid = p["entry_id"]
            tv = self.entries.get(eid)
            if tv is None:
                tv = self.entries[eid] = TV(self.lib, p, self.emit)
            async with tv.lock:
                if not tv.wanted:
                    tv.offline()
                else:
                    try:
                        await tv.connect()
                    except (
                        self.lib.exceptions.AuthenticationError,
                        self.lib.exceptions.InvalidCredentialsError,
                    ):
                        tv.detach()
                        tv.notify(
                            "entry.status",
                            state="setup_error",
                            reason="Remove and pair Apple TV again.",
                        )
                    except BaseException:
                        tv.detach()
                        raise
        elif method == "entity.call":
            await self.entries[p["entry_id"]].call(p)
        elif method != "shutdown":
            raise ValueError("Unknown method")
        return {}

    async def close(self):
        for fid in list(self.flows):
            await self.cancel(fid)
        for tv in self.entries.values():
            tv.closed = True
            tv.detach()


async def main():
    import pyatv

    plugin = Plugin(pyatv)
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
        except Exception:  # noqa: BLE001 - never send device exceptions or PINs to the host
            reply = {"error": {"code": -32000, "message": "Apple TV request failed"}}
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
