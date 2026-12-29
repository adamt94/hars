"""Local Samsung Smart TV remote and media player."""

import asyncio
import base64
import ipaddress
import json
import re
import sys
import time
from contextlib import asynccontextmanager

# HA SUPPORT_SAMSUNGTV without absolute volume (UPnP only).
WS_FEATURES = 24381 & ~4
APP_LIST = "ed.installedApp.get"
SOURCES = {"TV": "KEY_TV", "HDMI": "KEY_HDMI"}
KEYS = {
    "volume_up": "KEY_VOLUP",
    "volume_down": "KEY_VOLDOWN",
    "volume_mute": "KEY_MUTE",
    "media_play": "KEY_PLAY",
    "media_pause": "KEY_PAUSE",
    "media_stop": "KEY_STOP",
    "media_next_track": "KEY_CHUP",
    "media_previous_track": "KEY_CHDOWN",
    "turn_off": "KEY_POWER",
}


def send(**msg):
    print(json.dumps({"jsonrpc": "2.0", **msg}, separators=(",", ":")), flush=True)


def key(code, action="Click"):
    return {
        "method": "ms.remote.control",
        "params": {
            "Cmd": action,
            "DataOfCmd": code,
            "Option": "false",
            "TypeOfRemote": "SendRemoteKey",
        },
    }


def app_command(uid=None):
    params = {"event": APP_LIST, "to": "host"}
    if uid is not None:
        params.update(
            event="ed.apps.launch",
            data={"action_type": "DEEP_LINK", "appId": uid, "metaTag": ""},
        )
    return {"method": "ms.channel.emit", "params": params}


def mac(value):
    if value and re.fullmatch(r"(?:[a-fA-F0-9]{2}[:-]?){5}[a-fA-F0-9]{2}", value):
        return ":".join(re.findall("[a-f0-9]{2}", value.lower()))
    return None


def address(value):
    ip = ipaddress.IPv4Address(value)
    if (
        ip.is_multicast
        or ip.is_unspecified
        or ip.is_loopback
        or ip.is_link_local
        or int(ip) == 0xFFFFFFFF
    ):
        raise ValueError
    return str(ip)


async def reject_redirect(*args):
    raise PermissionError


class UnsupportedTV(Exception):
    """The TV needs a different remote protocol."""


def check_event(msg):
    event = msg.get("event")
    if event == "ms.channel.unauthorized":
        raise PermissionError
    if (
        event == "ms.error"
        and (msg.get("data") or {}).get("message")
        == "unrecognized method value : ms.remote.control"
    ):
        raise UnsupportedTV
    if event == "ms.channel.timeOut":
        raise ConnectionError


class Transport:
    def __init__(self, session):
        self.session = session

    async def encrypted_service(self, host):
        from aiohttp import ClientError

        # H/J is only a hint. Check for the port 8000 Socket.IO handshake
        # during pairing, never when loading a known WebSocket entry.
        url = f"http://{host}:8000/socket.io/1/?t={round(time.time() * 1000)}"
        try:
            async with (
                asyncio.timeout(4),
                self.session.get(url, allow_redirects=False) as response,
            ):
                if response.status != 200:
                    return False
                raw = bytearray()
                async for part in response.content.iter_chunked(512):
                    raw.extend(part)
                    if len(raw) > 512:
                        return False
                fields = raw.strip().split(b":", 3)
                return (
                    len(fields) == 4
                    and bool(fields[0])
                    and b"websocket" in fields[3].split(b",")
                )
        except (OSError, TimeoutError, ClientError):
            return False

    async def info(self, host, port):
        url = f"{'https' if port == 8002 else 'http'}://{host}:{port}/api/v2/"
        async with (
            asyncio.timeout(4),
            self.session.get(url, ssl=False, allow_redirects=False) as response,
        ):
            if response.status != 200:
                raise ConnectionError
            raw = bytearray()
            async for part in response.content.iter_chunked(4096):
                raw.extend(part)
                if len(raw) > 65536:
                    raise ValueError
            info = json.loads(raw)
            device = info["device"]
            uid = (device.get("udn") or info["id"]).removeprefix("uuid:")
            if device.get("type") != "Samsung SmartTV" or not uid:
                raise PermissionError
            return uid, device

    @asynccontextmanager
    async def connect(self, data):
        port = data["port"]
        url = f"{'wss' if port == 8002 else 'ws'}://{data['host']}:{port}/api/v2/channels/samsung.remote.control"
        params = {"name": base64.b64encode(b"HomeAssistant").decode()}
        if port == 8002 and data.get("token"):
            params["token"] = str(data["token"])
        async with self.session.ws_connect(
            url, ssl=False, params=params, heartbeat=30, max_msg_size=1024 * 1024
        ) as ws:
            while True:
                msg = await ws.receive_json()
                if msg["event"] == "ms.channel.connect":
                    break
                check_event(msg)
                if msg["event"] == "ms.error":
                    raise ConnectionError
            yield ws, (msg.get("data") or {}).get("token")


class Player:
    def __init__(self, plugin, p):
        self.plugin = plugin
        self.entry = p["entry_id"]
        self.uid = p.get("unique_id") or self.entry
        self.expected = p.get("unique_id")
        self.data = p["data"].copy()
        self.title = p["title"]
        self.mac = mac(self.data.get("mac"))
        self.ws = None
        self.apps = {}
        self.playing = True
        self.lock = asyncio.Lock()
        self.task = None
        self.closed = False
        self.powering_off = False

    def notify(self, method, **params):
        if not self.closed:
            self.plugin.emit(method=method, params={"entry_id": self.entry, **params})

    def register(self):
        self.notify(
            "device.upsert",
            identifier=self.uid,
            name=self.title,
            manufacturer="Samsung",
            model=self.data.get("model"),
        )
        for domain in ("media_player", "remote"):
            media = domain == "media_player"
            self.notify(
                "entity.upsert",
                unique_id=f"{domain}:{self.uid}",
                domain=domain,
                device_identifier=self.uid,
                object_id_base="",
                supported_features=(WS_FEATURES | (128 if self.mac else 0))
                if media
                else 0,
                direct_play_pause=media,
                device_class="tv" if media else None,
            )
        self.task = asyncio.create_task(self.run())

    def publish(self, error=False):
        state = (
            "unavailable"
            if error
            else "on"
            if self.ws and not self.powering_off
            else "off"
            if self.mac or self.powering_off
            else "unavailable"
        )
        for domain in ("media_player", "remote"):
            attrs = (
                {"source_list": [*SOURCES, *sorted(self.apps)]}
                if domain == "media_player"
                else {}
            )
            self.notify(
                "state.set",
                unique_id=f"{domain}:{self.uid}",
                state=state,
                attributes=attrs,
            )

    async def device(self):
        uid, dev = await self.plugin.transport.info(
            address(self.data["host"]), self.data["port"]
        )
        if (self.expected and uid != self.expected) or (
            not self.expected and mac(dev.get("wifiMac")) != self.mac
        ):
            raise PermissionError
        # Opening the socket can wake a sleeping TV.
        if dev.get("PowerState") not in (None, "on"):
            raise ConnectionError
        return dev

    async def messages(self, ws, monitor):
        # Some TVs leave the channel open in standby. Only these models
        # report PowerState. Keep the deadline independent of push traffic.
        loop = asyncio.get_running_loop()
        due = loop.time() + 10 if monitor else None
        while True:
            if due is not None and loop.time() >= due:
                await self.device()
                due = loop.time() + 10
            timer = asyncio.timeout_at(due)
            try:
                async with timer:
                    msg = await ws.receive_json()
            except TimeoutError:
                if timer.expired():
                    continue
                raise
            check_event(msg)
            if msg.get("event") == APP_LIST:
                payload = msg.get("data")
                if not isinstance(payload, dict) or not isinstance(
                    payload.get("data"), list
                ):
                    continue
                self.apps = {
                    a["name"]: a["appId"]
                    for a in payload["data"]
                    if isinstance(a, dict)
                    and isinstance(a.get("name"), str)
                    and a.get("name")
                    and a.get("appId")
                }
                self.publish()

    async def run(self):
        while not self.closed:
            try:
                d = self.data
                if (
                    d.get("method") != "websocket"
                    or d.get("port") not in (8001, 8002)
                    or (not self.expected and not self.mac)
                ):
                    raise PermissionError
                async with asyncio.timeout(18) as deadline:
                    dev = await self.device()
                    self.frame = dev.get("FrameTVSupport") == "true"
                    async with self.plugin.transport.connect(d) as (ws, token):
                        if d["port"] == 8002 and token:
                            # Entry data is read-only. Retain renewals for reconnects.
                            d["token"] = token
                        deadline.reschedule(None)
                        self.ws = ws
                        self.publish()
                        await ws.send_json(app_command())
                        await self.messages(ws, dev.get("PowerState") is not None)
            except (PermissionError, UnsupportedTV) as err:
                self.ws = None
                self.publish(True)
                self.notify(
                    "entry.status",
                    state="setup_error",
                    reason="This TV needs the encrypted remote protocol."
                    if isinstance(err, UnsupportedTV)
                    else "Verify the WebSocket TV address and pair again.",
                )
                return
            except Exception:  # noqa: BLE001 - sleeping TVs drop HTTP and WebSocket connections
                self.ws = None
                self.publish()
            await asyncio.sleep(20 if self.powering_off else 10)
            self.powering_off = False

    async def close(self):
        self.closed = True
        self.ws = None
        self.task.cancel()
        await asyncio.gather(self.task, return_exceptions=True)

    async def call(self, p):
        async with self.lock:
            if self.closed or p["unique_id"] != f"{p['domain']}:{self.uid}":
                raise ValueError
            service, data = p["service"], p["data"]
            if service == "turn_on" and self.mac:
                await asyncio.to_thread(
                    self.plugin.wake, self.mac, ip_address=address(self.data["host"])
                )
                await asyncio.to_thread(self.plugin.wake, self.mac)
                return
            if self.powering_off or not (ws := self.ws):
                if service == "turn_off":
                    return
                raise ConnectionError
            if service == "media_play_pause":
                service = "media_pause" if self.playing else "media_play"
            if service == "send_command":
                commands = data["command"]
                repeats = data.get("num_repeats", 1)
                if (
                    not commands
                    or repeats < 1
                    or len(commands) * repeats > 25
                    or any(not re.fullmatch("KEY_[A-Za-z0-9_]+", k) for k in commands)
                ):
                    raise ValueError
                keys = commands * repeats
            elif service == "select_source":
                src = data["source"]
                if src not in SOURCES:
                    return await ws.send_json(app_command(self.apps[src]))
                keys = [SOURCES[src]]
            elif service == "play_media":
                value = data["media_content_id"]
                if data["media_content_type"] == "app":
                    return await ws.send_json(app_command(value))
                if data["media_content_type"] != "channel" or not re.fullmatch(
                    "[0-9]{1,12}", value
                ):
                    raise ValueError
                keys = [f"KEY_{n}" for n in value] + ["KEY_ENTER"]
            else:
                keys = [KEYS[service]]
            if service == "turn_off":
                self.powering_off = True
                try:
                    if self.frame:
                        await ws.send_json(key("KEY_POWER", "Press"))
                        try:
                            # samsungtvws adds a second after each key.
                            await asyncio.sleep(4)
                        finally:
                            await ws.send_json(key("KEY_POWER", "Release"))
                    else:
                        await ws.send_json(key("KEY_POWER"))
                    await asyncio.sleep(1)
                finally:
                    if self.ws is ws:
                        self.publish()
                        await ws.close()
                return
            for i, k in enumerate(keys):
                if i:
                    await asyncio.sleep(1)
                if self.ws is not ws:
                    raise ConnectionError
                await ws.send_json(key(k))
            if service in ("media_play", "media_pause"):
                self.playing = service == "media_play"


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
    def __init__(self, transport, wake, emit=send):
        self.transport = transport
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
            try:
                host = address(inp["host"].strip())
            except ValueError:
                return form("user", "invalid_host")
            override = (inp.get("mac") or "").strip()
            if override and not mac(override):
                return form("user", "invalid_mac")
            if any(tv.data["host"] == host for tv in self.entries.values()):
                return {"type": "abort", "reason": "already_configured"}
            self.flows[fid] = (host, mac(override))
            return form("pairing")
        if fid not in self.flows:
            return {"type": "abort", "reason": "cannot_connect"}
        host, override = self.flows[fid]
        self.pending[fid] = asyncio.current_task()
        try:
            async with asyncio.timeout(24):
                try:
                    port = 8002
                    uid, dev = await self.transport.info(host, port)
                except PermissionError:
                    raise
                except Exception:  # noqa: BLE001 - some models only expose port 8001
                    port = 8001
                    uid, dev = await self.transport.info(host, port)
                model = dev.get("modelName") or ""
                if (
                    len(model) > 4
                    and model[4] in ("H", "J")
                    and await self.transport.encrypted_service(host)
                ):
                    raise UnsupportedTV
                if dev.get("PowerState") not in (None, "on"):
                    raise ConnectionError
                if any(tv.uid == uid for tv in self.entries.values()):
                    return {"type": "abort", "reason": "already_configured"}
                data = {
                    "host": host,
                    "port": port,
                    "method": "websocket",
                    "model": dev.get("modelName"),
                    "manufacturer": "Samsung",
                    "mac": override or mac(dev.get("wifiMac")),
                }
                async with self.transport.connect(data) as (_, token):
                    if token and port == 8002:
                        data["token"] = token
                name = (dev.get("name") or "Samsung SmartTV").removeprefix("[TV] ")
                if data["model"]:
                    name += f" ({data['model']})"
                self.flows.pop(fid, None)
                return {
                    "type": "create_entry",
                    "title": name,
                    "unique_id": uid,
                    "data": data,
                }
        except UnsupportedTV:
            self.flows.pop(fid, None)
            return {"type": "abort", "reason": "unsupported_model"}
        except PermissionError:
            return form("pairing", "error_pairing")
        except Exception:  # noqa: BLE001 - redact device details
            return form("pairing", "cannot_connect")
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
            self.flows.pop(fid, None)
            if task := self.pending.get(fid):
                task.cancel()
        elif method == "entry.setup":
            eid = p["entry_id"]
            if old := self.entries.pop(eid, None):
                await old.close()
            tv = self.entries[eid] = Player(self, p)
            tv.register()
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


async def main():
    import aiohttp
    from wakeonlan import send_magic_packet

    trace = aiohttp.TraceConfig()
    trace.on_request_redirect.append(reject_redirect)
    async with aiohttp.ClientSession(
        trace_configs=[trace], cookie_jar=aiohttp.DummyCookieJar()
    ) as session:
        await serve(Plugin(Transport(session), send_magic_packet))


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
        except Exception:  # noqa: BLE001 - never send device exceptions or PINs to the host
            reply = {"error": {"code": -32000, "message": "Samsung TV request failed"}}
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
