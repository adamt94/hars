"""LG webOS local push media player for hars."""

import argparse
import asyncio
import json
import os
import re
import socket
import sys
from pathlib import Path

LIVE = "com.webos.app.livetv"
BASE = 23345  # HA SUPPORT_WEBOSTV
MAX_FRAME = 256 * 1024
# What may wait for a hars that stopped reading: the largest frame, and some.
MAX_UNSENT = 2 * MAX_FRAME
KEYS = {
    "turn_off": "power_off",
    "volume_up": "volume_up",
    "volume_down": "volume_down",
    "media_play": "play",
    "media_pause": "pause",
    "media_stop": "stop",
}


def encode(message):
    return json.dumps({"jsonrpc": "2.0", **message}, separators=(",", ":"))


def send(**message):
    print(encode(message), flush=True)


def client_factory(lib):
    class Client(lib.WebOsClient):
        # aiowebostv receives the hello frame before it asks for registration.
        # Refuse a reused address before sending the stored client key.
        expected = None

        def registration_msg(self):
            if (
                self.expected
                and self.tv_info.hello.get("deviceUUID", "").lower()
                != self.expected.lower()
            ):
                raise lib.WebOsTvPairError("Wrong TV")
            return super().registration_msg()

    return Client


def sources(s, filters, previous):
    result = {}
    current = None
    apps = list(s.apps.values())
    inputs = list(s.inputs.values())
    live = any(a["id"] == LIVE for a in apps) or any(i["appId"] == LIVE for i in inputs)
    for app in apps:
        title, uid = app["title"], app["id"]
        if uid == s.current_app_id:
            current = title
        elif filters and not any(word in title or word in uid for word in filters):
            continue
        result[title] = ("launch_app", uid)
    for item in inputs:
        label = item["label"]
        if item["appId"] == s.current_app_id:
            current = label
        elif filters and not any(word in label for word in filters):
            continue
        result[label] = ("set_input", item["id"])
    if not result and previous:
        return previous, current
    if not live:
        if s.current_app_id == LIVE:
            current = "Live TV"
        if (
            s.current_app_id == LIVE
            or not filters
            or any(word in "Live TV" or word in LIVE for word in filters)
        ):
            result["Live TV"] = ("launch_app", LIVE)
    return result, current


class Player:
    def __init__(self, p, emit, wake):
        self.emit = emit
        self.wake = wake
        self.uid = p["unique_id"]
        self.entry = p["entry_id"]
        self.title = p["title"]
        self.data = p["data"]
        self.mac = self.data.get("mac")
        self.filters = p["options"].get("sources", [])
        self.sources = {}
        self.features = 0
        self.paused = False
        self.client = None
        self.closed = False
        self.retry = None
        self.connecting = None
        self.registered = None

    def notify(self, method, **params):
        if not self.closed:
            self.emit(method=method, params={"entry_id": self.entry, **params})

    def publish(self, state, attrs, output=None):
        if state not in ("off", "unavailable") or not self.features:
            self.features = BASE | (128 if self.mac else 0)
            if output != "lineout":
                self.features |= 1024 | 8
                if output != "external_speaker":
                    self.features |= 4
        if self.features != self.registered:
            self.notify(
                "entity.upsert",
                domain="media_player",
                unique_id=self.uid,
                device_identifier=self.uid,
                object_id_base="",
                device_class="tv",
                supported_features=self.features,
                direct_play_pause=True,
                source_list=sorted(self.sources),
            )
            self.registered = self.features
        attrs["source_list"] = sorted(self.sources)
        self.notify(
            "state.set",
            unique_id=self.uid,
            state=state,
            attributes={k: v for k, v in attrs.items() if v is not None},
        )

    async def update(self, s):
        if not self.client or self.closed:
            return
        self.sources, source = sources(s, self.filters, self.sources)
        attrs = {"assumed_state": True, "sound_output": s.sound_output}
        state = "off"
        if s.is_on:
            state = "on"
            attrs.update(
                source=source,
                is_volume_muted=s.muted,
                volume_level=s.volume / 100 if s.volume is not None else None,
            )
            if s.media_state:
                attrs.pop("assumed_state")
                for item in s.media_state:
                    state = {
                        "playing": "playing",
                        "paused": "paused",
                        "unloaded": "idle",
                    }.get(item.get("playState"), state)
            if s.current_app_id == LIVE:
                attrs.update(
                    media_content_type="channel",
                    media_title=(s.current_channel or {}).get("channelName"),
                )
        self.publish(state, attrs, s.sound_output)

    def offline(self):
        if self.closed:
            return
        self.publish("off" if self.mac else "unavailable", {"assumed_state": True})
        # Sleeping is normal. HA retries disconnected TVs every ten seconds.
        # The generic host setup backoff would eventually wait ten minutes.
        self.retry = asyncio.get_running_loop().call_later(10, self.reconnect)

    def reconnect(self):
        self.retry = None
        if not self.closed:
            self.connecting = asyncio.create_task(self.setup(self.plugin))

    async def close(self):
        self.closed = True
        if self.retry:
            self.retry.cancel()
        if self.connecting and not self.connecting.done():
            self.connecting.cancel()
            await asyncio.gather(self.connecting, return_exceptions=True)
        await self.disconnect()

    def lost(self, task):
        if not task.cancelled():
            task.exception()
        if self.client and task is self.client.connect_task and not self.closed:
            self.client = None
            self.offline()

    async def disconnect(self):
        client, self.client = self.client, None
        if client:
            client.clear_state_update_callbacks()
            await client.disconnect()

    async def setup(self, plugin):
        self.plugin = plugin
        if not self.registered:
            self.notify(
                "device.upsert", identifier=self.uid, name=self.title, manufacturer="LG"
            )
        client = self.client = plugin.client(
            self.data["host"], self.data["client_secret"]
        )
        client.expected = self.uid
        try:
            async with asyncio.timeout(20):
                if not await client.connect():
                    raise ConnectionError
            if self.closed or self.client is not client:
                return
            if client.client_key != self.data["client_secret"]:
                raise plugin.lib.WebOsTvPairError("Pairing changed")
            self.notify(
                "device.upsert",
                identifier=self.uid,
                name=self.title,
                manufacturer="LG",
                model=client.tv_info.system.get("modelName"),
            )
            await client.register_state_update_callback(self.update)
            client.connect_task.add_done_callback(self.lost)
        except plugin.lib.WebOsTvPairError:
            await self.disconnect()
            self.publish("unavailable", {})
            self.notify(
                "entry.status",
                state="setup_error",
                reason="Check the TV address, then remove and pair again.",
            )
        except asyncio.CancelledError:
            await self.disconnect()
            raise
        except Exception:  # noqa: BLE001 - offline TVs can fail anywhere in the handshake
            await self.disconnect()
            self.offline()

    async def call(self, p):
        if self.closed or p["unique_id"] != self.uid:
            raise ValueError("Unknown TV")
        service, data = p["service"], p["data"]
        if service == "turn_on" and self.mac:
            await asyncio.to_thread(self.wake, self.mac)
            return
        client = self.client
        if not client or not client.is_connected():
            if service == "turn_off":
                return
            raise ValueError("TV is disconnected")
        if not client.tv_state.is_on and service != "turn_off":
            raise ValueError("TV is off")
        if service == "media_play_pause":
            service = "media_play" if self.paused else "media_pause"
        if service in KEYS:
            if service in ("media_play", "media_pause"):
                self.paused = service == "media_pause"
            await getattr(client, KEYS[service])()
        elif service == "volume_set":
            await client.set_volume(round(data["volume_level"] * 100))
        elif service == "volume_mute":
            await client.set_mute(data["is_volume_muted"])
        elif service == "select_source":
            method, uid = self.sources[data["source"]]
            await getattr(client, method)(uid)
        elif service in ("media_next_track", "media_previous_track"):
            live = client.tv_state.current_app_id == LIVE
            if service == "media_next_track":
                await (client.channel_up() if live else client.fast_forward())
            else:
                await (client.channel_down() if live else client.rewind())
        elif service == "play_media":
            if data["media_content_type"] != "channel":
                return
            value = data["media_content_id"].lower()
            exact = partial = None
            for channel in client.tv_state.channels or []:
                name = channel["channelName"].lower()
                if value in (channel["channelNumber"], name):
                    exact = channel["channelId"]
                elif value in name:
                    partial = channel["channelId"]
            if exact or partial:
                await client.set_channel(exact or partial)
        else:
            raise ValueError("Unsupported command")


def form(step, error=None):
    return {
        "type": "form",
        "step_id": step,
        "schema": [{"name": "host"}, {"name": "mac", "required": False}]
        if step == "user"
        else [],
        "errors": {"base": error} if error else {},
    }


class Plugin:
    def __init__(self, lib, wake, emit=send):
        self.lib = lib
        self.client = client_factory(lib)
        self.wake = wake
        self.emit = emit
        self.entries = {}
        self.flows = {}
        self.pending = {}

    async def flow(self, p):
        fid, inp = p["flow_id"], p.get("input")
        if p["step_id"] == "user":
            if inp is None:
                return form("user")
            host = inp["host"].strip()
            if not re.fullmatch(r"[a-zA-Z0-9_.-]+", host):
                return form("user", "invalid_host")
            if any(tv.data["host"] == host for tv in self.entries.values()):
                return {"type": "abort", "reason": "already_configured"}
            data = {"host": host}
            if mac := (inp.get("mac") or "").strip():
                if not re.fullmatch(r"(?:[0-9A-Fa-f]{2}[:-]?){5}[0-9A-Fa-f]{2}", mac):
                    return form("user", "invalid_mac")
                data["mac"] = mac.replace(":", "").replace("-", "")
            self.flows[fid] = data
            return form("pairing")
        if fid not in self.flows:
            return {"type": "abort", "reason": "cannot_connect"}
        data = self.flows[fid]
        client = self.client(data["host"])
        self.pending[fid] = asyncio.current_task()
        try:
            async with asyncio.timeout(23):
                if not await client.connect() or not client.client_key:
                    return form("pairing", "cannot_connect")
            uid = client.tv_info.hello["deviceUUID"]
            if not uid:
                return form("pairing", "cannot_connect")
            model = client.tv_info.system.get("modelName")
            self.flows.pop(fid, None)
            return {
                "type": "create_entry",
                "unique_id": uid,
                "title": "LG webOS TV" + (" " + model if model else ""),
                "data": {**data, "client_secret": client.client_key},
            }
        except self.lib.WebOsTvPairError:
            return form("pairing", "error_pairing")
        except Exception:  # noqa: BLE001 - keep protocol payloads out of replies
            return form("pairing", "cannot_connect")
        finally:
            self.pending.pop(fid, None)
            await client.disconnect()

    async def handle(self, method, p):
        if method == "initialize":
            return {"protocol_version": 1, "plugin_version": "0.1.0"}
        if method == "flow.step":
            if p["flow_id"] in self.pending:
                return {"type": "abort", "reason": "already_in_progress"}
            return await self.flow(p)
        if method == "flow.cancel":
            fid = p["flow_id"]
            self.flows.pop(fid, None)
            if task := self.pending.get(fid):
                task.cancel()
        elif method == "entry.setup":
            eid = p["entry_id"]
            if old := self.entries.pop(eid, None):
                await old.close()
            tv = self.entries[eid] = Player(p, self.emit, self.wake)
            await tv.setup(self)
        elif method == "entry.unload":
            if tv := self.entries.pop(p["entry_id"], None):
                await tv.close()
        elif method == "entity.call":
            await self.entries[p["entry_id"]].call(p)
        elif method != "shutdown":
            raise ValueError("Unknown method")
        return {}

    async def close(self):
        for tv in self.entries.values():
            await tv.close()


async def serve(lib, wake, reader, emit=send):
    """Serve one connection from hars until it closes or asks for shutdown."""
    plugin = Plugin(lib, wake, emit)
    tasks = set()

    async def respond(msg):
        try:
            async with asyncio.timeout(28):
                result = await plugin.handle(msg["method"], msg.get("params", {}))
            reply = {"result": result}
        except Exception:  # noqa: BLE001 - never send device exceptions or PINs to the host
            reply = {"error": {"code": -32000, "message": "LG webOS TV request failed"}}
        if "id" in msg:
            emit(id=msg["id"], **reply)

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


async def serve_stdio(lib, wake):
    reader = asyncio.StreamReader(limit=MAX_FRAME)
    await asyncio.get_running_loop().connect_read_pipe(
        lambda: asyncio.StreamReaderProtocol(reader), sys.stdin.buffer
    )
    await serve(lib, wake, reader)


def remove_stale(path):
    """Remove a socket that a stopped container left. One in use stays."""
    with socket.socket(socket.AF_UNIX) as probe:
        probe.settimeout(1)
        try:
            probe.connect(str(path))
        except ConnectionRefusedError:
            path.unlink()
            return
        except TimeoutError:
            pass  # Its queue is full: somebody listens.
    raise SystemExit(f"{path} is in use by another webostv sidecar")


async def serve_socket(lib, wake, path):
    """Listen for hars from a sidecar container. hars reconnects after a restart."""
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.is_socket():
        remove_stale(path)  # Anything else there fails to bind.

    async def connected(reader, writer):
        def emit(**message):
            if writer.transport.is_closing():
                return
            writer.write(encode(message).encode() + b"\n")
            if writer.transport.get_write_buffer_size() > MAX_UNSENT:
                # hars stopped reading. Cut off, it connects again and gets
                # the states afresh.
                print("hars stopped reading: disconnected", file=sys.stderr)
                writer.transport.abort()

        try:
            await serve(lib, wake, reader, emit)
        finally:
            writer.close()

    server = await asyncio.start_unix_server(connected, path=path, limit=MAX_FRAME)
    os.chmod(path, 0o600)
    async with server:
        await server.serve_forever()


def main():
    import aiowebostv
    from wakeonlan import send_magic_packet

    parser = argparse.ArgumentParser(description="hars LG webOS TV plugin")
    parser.add_argument("--socket", type=Path, help="listen here instead of on stdin")
    path = parser.parse_args().socket
    if path:
        asyncio.run(serve_socket(aiowebostv, send_magic_packet, path))
    else:
        asyncio.run(serve_stdio(aiowebostv, send_magic_packet))


if __name__ == "__main__":
    main()
