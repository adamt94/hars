"""Android TV Remote Service v2 on the hars stdio plugin protocol."""

import asyncio
import json
import os
import re
import sys
from pathlib import Path

FEATURES = {"remote": 4, "media_player": 22457}  # HA without browse_media
KEYS = {
    "media_play": "MEDIA_PLAY",
    "media_play_pause": "MEDIA_PLAY_PAUSE",
    "media_pause": "MEDIA_PAUSE",
    "media_stop": "MEDIA_STOP",
    "media_next_track": "MEDIA_NEXT",
    "media_previous_track": "MEDIA_PREVIOUS",
    "volume_up": "VOLUME_UP",
    "volume_down": "VOLUME_DOWN",
}


def identity(mac):
    digits = re.sub("[:.-]", "", mac.lower())
    if not re.fullmatch("[0-9a-f]{12}", digits):
        raise ValueError("Invalid MAC")
    return ":".join(digits[i : i + 2] for i in range(0, 12, 2))


def send(**message):
    print(json.dumps({"jsonrpc": "2.0", **message}, separators=(",", ":")), flush=True)


class TV:
    def __init__(self, api, params, emit):
        self.api = api
        self.emit = emit
        self.entry = params["entry_id"]
        self.data = params["data"]
        self.uid = identity(self.data["mac"])
        self.apps = params["options"].get("apps", {})
        self.available = True
        self.closed = False
        self.channel = None

    def notify(self, method, **params):
        self.emit(method=method, params={"entry_id": self.entry, **params})

    def register(self):
        info = self.api.device_info or {}
        self.notify(
            "device.upsert",
            identifier=self.uid,
            name=self.data["name"],
            manufacturer=info.get("manufacturer"),
            model=info.get("model"),
        )
        for domain, features in FEATURES.items():
            self.notify(
                "entity.upsert",
                unique_id=f"{domain}:{self.uid}",
                domain=domain,
                device_identifier=self.uid,
                object_id_base="",
                supported_features=features,
                direct_play_pause=domain == "media_player",
                device_class="tv" if domain == "media_player" else None,
            )
        self.api.add_is_available_updated_callback(self.availability)
        self.api.add_is_on_updated_callback(self.publish)
        self.api.add_current_app_updated_callback(self.publish)
        self.api.add_volume_info_updated_callback(self.publish)
        self.api.keep_reconnecting(self.lost_pairing)
        self.publish()

    def report_auth_error(self):
        self.notify(
            "entry.status",
            state="setup_error",
            reason="Pairing lost. Remove and add this TV again.",
        )

    def lost_pairing(self):
        if not self.closed:
            self.availability(False)
            self.report_auth_error()
            self.close()

    def availability(self, value):
        self.available = value
        self.publish()

    def publish(self, _=None):
        if self.closed:
            return
        state = "on" if self.api.is_on else "off"
        if not self.available:
            state = "unavailable"
        app = self.api.current_app
        name = self.apps.get(app, {}).get("app_name", app)
        remote = {"activity_list": [a.get("app_name", "") for a in self.apps.values()]}
        media = {"assumed_state": True}
        if app is not None:
            remote["current_activity"] = name
            if state == "on":
                media.update(app_name=name, app_id=app)
        volume = self.api.volume_info
        if state == "on" and volume and volume.get("max"):
            media.update(
                volume_level=volume["level"] / volume["max"],
                is_volume_muted=volume["muted"],
            )
        for domain, attrs in (("remote", remote), ("media_player", media)):
            self.notify(
                "state.set",
                unique_id=f"{domain}:{self.uid}",
                state=state,
                attributes=attrs,
            )

    def close(self):
        self.closed = True
        if self.channel:
            self.channel.cancel()
        self.api.disconnect()

    async def sequence(self, commands, repeats, hold, delay):
        if (
            not commands
            or repeats < 1
            or len(commands) * repeats * (delay + hold) > 25
            or len(commands) * repeats > 256
        ):
            raise ValueError("Invalid sequence")
        for _ in range(repeats):
            for key in commands:
                if self.closed or not self.available:
                    raise ValueError("Disconnected")
                if hold:
                    self.api.send_key_command(key, "START_LONG")
                    try:
                        await asyncio.sleep(hold)
                    finally:
                        self.api.send_key_command(key, "END_LONG")
                else:
                    self.api.send_key_command(key, "SHORT")
                await asyncio.sleep(delay)

    async def call(self, p):
        if (
            self.closed
            or not self.available
            or p["unique_id"] != f"{p['domain']}:{self.uid}"
        ):
            raise ValueError("Unavailable")
        service, data = p["service"], p["data"]
        if service in KEYS:
            self.api.send_key_command(KEYS[service], "SHORT")
        elif service in ("turn_on", "turn_off"):
            if bool(self.api.is_on) != (service == "turn_on"):
                self.api.send_key_command("POWER", "SHORT")
            if service == "turn_on" and (activity := data.get("activity")):
                self.api.send_launch_app_command(
                    next(
                        (
                            key
                            for key, app in self.apps.items()
                            if app.get("app_name") == activity
                        ),
                        activity,
                    )
                )
        elif service == "volume_mute":
            vol = self.api.volume_info or {}
            if not vol.get("max") or vol["muted"] != data["is_volume_muted"]:
                self.api.send_key_command("VOLUME_MUTE", "SHORT")
        elif service == "send_command":
            await self.sequence(
                data["command"],
                data.get("num_repeats", 1),
                data.get("hold_secs", 0),
                data.get("delay_secs", 0.4),
            )
        elif service == "play_media":
            kind, value = data["media_content_type"], data["media_content_id"]
            if kind in ("url", "app"):
                self.api.send_launch_app_command(value)
            elif kind == "channel" and value.isascii() and value.isdigit():
                # Supersede only the previous channel digits. Independent
                # button presses must not wait for another call's delay.
                if self.channel:
                    self.channel.cancel()
                task = asyncio.create_task(self.sequence(value, 1, 0, 0.1))
                self.channel = task
                try:
                    await task
                except asyncio.CancelledError:
                    if self.closed:
                        raise ValueError("Disconnected") from None
                    if self.channel is task:
                        raise
                finally:
                    if self.channel is task:
                        self.channel = None
            else:
                raise ValueError("Invalid media")
        else:
            raise ValueError("Unsupported service")


def form(step, error=None, **labels):
    return {
        "type": "form",
        "step_id": step,
        "schema": [{"name": "pin" if step == "pair" else "host"}],
        "description_placeholders": labels,
        "errors": {"base": error} if error else {},
    }


class Plugin:
    def __init__(self, library, storage, emit=send):
        self.lib = library
        self.storage = storage
        self.emit = emit
        self.flows = {}
        self.pending = {}
        self.entries = {}
        self.generate = asyncio.Lock()

    def api(self, host, ime):
        return self.lib.AndroidTVRemote(
            client_name="Home Assistant",
            certfile=str(self.storage / "androidtv_remote_cert.pem"),
            keyfile=str(self.storage / "androidtv_remote_key.pem"),
            host=host,
            enable_ime=ime,
        )

    def cancel(self, fid):
        task = self.pending.get(fid)
        if task and task is not asyncio.current_task():
            task.cancel()
        if old := self.flows.pop(fid, None):
            api, _, timer = old
            timer.cancel()
            api.disconnect()

    async def flow(self, p):
        fid, inp = p["flow_id"], p.get("input")
        abort = {"type": "abort", "reason": "cannot_connect"}
        if p["step_id"] == "user":
            self.cancel(fid)
            if inp is None:
                return form("user")
            host = inp["host"].strip()
            if not host:
                return form("user", "cannot_connect")
            api = self.api(host, False)
            try:
                async with self.generate:
                    # The library overwrites both files if either is missing.
                    # Never replace an existing client identity during setup.
                    files = [
                        self.storage / f"androidtv_remote_{part}.pem"
                        for part in ("cert", "key")
                    ]
                    if (
                        any(f.is_symlink() for f in files)
                        or files[0].exists() != files[1].exists()
                    ):
                        return form("user", "cannot_connect")
                    await api.async_generate_cert_if_missing()
                name, mac = await api.async_get_name_and_mac()
                uid = identity(mac)
                if any(tv.uid == uid for tv in self.entries.values()):
                    return {"type": "abort", "reason": "already_configured"}
                await api.async_start_pairing()
                timer = asyncio.get_running_loop().call_later(300, self.cancel, fid)
                self.flows[fid] = (api, {"host": host, "name": name, "mac": mac}, timer)
                return form("pair", name=name)
            except (
                self.lib.CannotConnect,
                self.lib.ConnectionClosed,
                OSError,
                ValueError,
                IndexError,
            ):
                return form("user", "cannot_connect")
            finally:
                if fid not in self.flows:
                    api.disconnect()
        if fid not in self.flows:
            return abort
        api, data, _ = self.flows[fid]
        try:
            try:
                await api.async_finish_pairing(inp["pin"])
            except self.lib.InvalidAuth:
                return form("pair", "invalid_auth", name=data["name"])
            except self.lib.ConnectionClosed:
                await api.async_start_pairing()
                return form("pair", name=data["name"])
        except asyncio.CancelledError:
            api.disconnect()
            raise
        except (self.lib.CannotConnect, self.lib.ConnectionClosed, OSError):
            self.cancel(fid)
            return abort
        self.cancel(fid)
        return {
            "type": "create_entry",
            "title": data["name"],
            "data": data,
            "unique_id": identity(data["mac"]),
        }

    async def handle(self, method, p):
        if method == "initialize":
            return {"protocol_version": 1, "plugin_version": "0.1.0"}
        if method == "flow.step":
            fid = p["flow_id"]
            if fid in self.pending:
                return {"type": "abort", "reason": "already_in_progress"}
            self.pending[fid] = asyncio.current_task()
            try:
                async with asyncio.timeout(15):
                    return await self.flow(p)
            except TimeoutError:
                self.cancel(fid)
                if p["step_id"] == "user":
                    return form("user", "cannot_connect")
                return {"type": "abort", "reason": "cannot_connect"}
            finally:
                self.pending.pop(fid, None)
        if method == "flow.cancel":
            self.cancel(p["flow_id"])
        elif method in ("entry.setup", "entry.unload"):
            eid = p["entry_id"]
            if old := self.entries.pop(eid, None):
                old.close()
            if method == "entry.setup":
                api = self.api(p["data"]["host"], p["options"].get("enable_ime", True))
                tv = TV(api, p, self.emit)
                try:
                    async with asyncio.timeout(5):
                        await api.async_connect()
                    tv.register()
                except self.lib.InvalidAuth:
                    tv.close()
                    tv.report_auth_error()
                    return {}
                except BaseException:
                    tv.close()
                    raise
                self.entries[eid] = tv
        elif method == "entity.call":
            await self.entries[p["entry_id"]].call(p)
        elif method != "shutdown":
            raise ValueError("Unknown method")
        return {}

    def close(self):
        for fid in list(self.flows):
            self.cancel(fid)
        for tv in self.entries.values():
            tv.close()


async def main():
    import androidtvremote2

    os.umask(0o077)
    storage = Path.cwd().parents[1] / ".storage"
    storage.mkdir(exist_ok=True)
    plugin = Plugin(androidtvremote2, storage)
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
            reply = {"error": {"code": -32000, "message": "Android TV request failed"}}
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
        plugin.close()


if __name__ == "__main__":
    asyncio.run(main())
