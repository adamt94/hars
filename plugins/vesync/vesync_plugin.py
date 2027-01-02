"""VeSync air purifiers, based on HA 2026.6.1 vesync (Apache-2.0).

Mirrors `components/vesync/` `config_flow.py`, `coordinator.py`, `fan.py`,
`sensor.py` and `switch.py` for devices that pyvesync calls purifiers.

Deliberate differences: only purifiers are polled, which spends less of
VeSync's daily request quota; and when a renewed login is refused, the entry
is set up again instead of showing its last readings forever.
"""

import argparse
import asyncio
import json
import logging
import os
import stat
import sys
from pathlib import Path

VERSION = "0.1.0"
POLL_SECONDS = 60  # const.py UPDATE_INTERVAL, chosen there for the daily quota
# The host gives each request 30 s.
RPC_SECONDS = 25
MAX_FRAME = 256 * 1024

# fan.py: SET_SPEED | PRESET_MODE | TURN_OFF | TURN_ON
FAN_FEATURES = 1 | 8 | 16 | 32
PRESETS = ("auto", "sleep", "turbo", "pet", "normal")
MANUAL_MODES = ("manual", "normal")

PM = {"unit_of_measurement": "μg/m³", "state_class": "measurement"}
SENSORS = {
    "filter-life": (
        "filter_life",
        {
            "name": "Filter lifetime",
            "unit_of_measurement": "%",
            "state_class": "measurement",
            "entity_category": "diagnostic",
        },
    ),
    "air-quality": ("air_quality_string", {"name": "Air quality"}),
    "pm1": ("pm1", {"name": "PM1", "device_class": "pm1", **PM}),
    "pm10": ("pm10", {"name": "PM10", "device_class": "pm10", **PM}),
    "pm25": ("pm25", {"name": "PM2.5", "device_class": "pm25", **PM}),
}
SWITCHES = {
    "display": ("display_set_status", "toggle_display", {"name": "Display"}),
    "child_lock": ("child_lock", "toggle_child_lock", {"name": "Child lock"}),
}


class CommandError(Exception):
    """VeSync refused a command, or the command isn't valid."""


def device_id(device):
    """entity.py `base_unique_id`."""
    sub = device.sub_device_no
    return f"{device.cid}{sub}" if isinstance(sub, int) else device.cid


def presets(device):
    return sorted(mode for mode in map(str, device.modes) if mode in PRESETS)


def percentage(device):
    level = device.state.fan_level
    if device.state.mode not in MANUAL_MODES or level is None:
        return None
    if level == 0:
        return 0
    levels = device.fan_levels
    if level not in levels:
        return None
    return (levels.index(level) + 1) * 100 // len(levels)


def speed_level(device, percent):
    """homeassistant.util.percentage `percentage_to_ordered_list_item`."""
    levels = device.fan_levels
    for index, level in enumerate(levels):
        if percent <= (index + 1) * 100 // len(levels):
            return level
    return levels[-1]


def fan_state(device):
    state = device.state
    attributes = {
        "percentage": percentage(device),
        "preset_mode": str(state.mode) if state.mode in PRESETS else None,
        "active_time": state.active_time,
    }
    if state.display_status is not None:
        attributes["display_status"] = str(state.display_status)
    if state.child_lock is not None:
        attributes["child_lock"] = state.child_lock
    if state.nightlight_status is not None:
        attributes["night_light"] = str(state.nightlight_status)
    attributes["mode"] = None if state.mode is None else str(state.mode)
    return ("on" if state.device_status == "on" else "off"), attributes


def sensor_state(device, key):
    value = getattr(device.state, SENSORS[key][0])
    return "unknown" if value is None else str(value)


def switch_state(device, key):
    value = getattr(device.state, SWITCHES[key][0])
    return "on" if value is True or value == "on" else "off"


def entities(device):
    """(domain, key, registration) for what HA would add for this device."""
    yield (
        "fan",
        None,
        {
            "supported_features": FAN_FEATURES,
            "speed_count": len(device.fan_levels),
            "preset_modes": presets(device),
        },
    )
    for key, (attribute, registration) in SENSORS.items():
        if getattr(device.state, attribute) is not None:
            yield "sensor", key, registration
    for key, (attribute, _, registration) in SWITCHES.items():
        if getattr(device.state, attribute) is not None:
            yield "switch", key, registration


async def check(device, request):
    if not await request:
        response = getattr(device, "last_response", None)
        raise CommandError(getattr(response, "message", None) or "No response")


async def set_percentage(device, percent):
    if percent == 0:
        await check(device, device.turn_off())
        return
    if not device.is_on:
        await check(device, device.turn_on())
    if device.state.mode not in MANUAL_MODES:
        await check(device, device.set_manual_mode())
    await check(device, device.set_fan_speed(speed_level(device, percent)))


async def set_preset(device, mode):
    method = getattr(device, f"set_{mode}_mode", None)
    if mode not in presets(device) or method is None:
        raise CommandError("Unsupported preset mode")
    if not device.is_on:
        await device.turn_on()
    await check(device, method())


async def call_fan(device, service, data):
    if service == "turn_off":
        await check(device, device.turn_off())
    elif service in ("turn_on", "set_preset_mode") and data.get("preset_mode"):
        await set_preset(device, data["preset_mode"])
    elif service in ("turn_on", "set_percentage") and "percentage" in data:
        await set_percentage(device, data["percentage"])
    elif service == "turn_on":
        await check(device, device.turn_on())
    else:
        raise CommandError("Unsupported action")


async def call_switch(device, key, service):
    if service not in ("turn_on", "turn_off"):
        raise CommandError("Unsupported action")
    toggle = getattr(device, SWITCHES[key][1])
    await check(device, toggle(service == "turn_on"))


def new_manager(http, data):
    from pyvesync import VeSync

    return VeSync(data["username"], data["password"], session=http)


class Account:
    """One login, one poll loop and one serialized command queue per entry."""

    def __init__(self, entry, emit):
        self.entry = entry
        self.emit = emit
        self.setup_id = None
        self.targets = {}
        self.published = {}
        # A poll that began before a command must not publish older readings.
        self.lock = asyncio.Lock()

    def notify(self, method, **params):
        self.emit(method=method, params={"entry_id": self.entry, **params})

    def status(self, state, reason=None):
        self.notify("entry.status", state=state, **({"reason": reason} if reason else {}))
        # The host reads the status before the reply to choose its next retry.
        if self.setup_id is not None:
            self.emit(id=self.setup_id, result={})
            self.setup_id = None

    def set_state(self, uid, state, attributes):
        if self.published.get(uid) != (state, attributes):
            self.published[uid] = (state, attributes)
            self.notify("state.set", unique_id=uid, state=state, attributes=attributes)

    def register(self, device):
        identifier = device_id(device)
        self.notify(
            "device.upsert",
            identifier=identifier,
            name=device.device_name,
            manufacturer="VeSync",
            model=device.device_type,
            sw_version=device.current_firm_version,
        )
        for domain, key, registration in entities(device):
            uid = identifier if key is None else f"{identifier}-{key}"
            self.targets[uid] = (device, domain, key)
            self.notify(
                "entity.upsert",
                unique_id=uid,
                domain=domain,
                device_identifier=identifier,
                **registration,
            )
            self.publish(uid)

    def publish(self, uid):
        device, domain, key = self.targets[uid]
        if device.state.connection_status != "online":
            self.set_state(uid, "unavailable", {})
        elif domain == "fan":
            self.set_state(uid, *fan_state(device))
        elif domain == "sensor":
            self.set_state(uid, sensor_state(device, key), {})
        else:
            self.set_state(uid, switch_state(device, key), {})

    async def update(self, devices):
        """`VeSync.update_all_devices`, which keeps going past a failed device."""
        from pyvesync.utils.errors import VeSyncLoginError, VeSyncTokenError

        results = await asyncio.gather(
            *(device.update() for device in devices), return_exceptions=True
        )
        for result in results:
            if isinstance(result, (VeSyncLoginError, VeSyncTokenError)):
                raise result

    async def setup(self, manager):
        await manager.login()
        await manager.get_devices()
        devices = list(manager.devices.air_purifiers)
        await self.update(devices)
        if devices:
            try:
                await manager.check_firmware()
            except Exception:  # noqa: BLE001 - an unexpected reply fails to parse
                pass  # Only the version shown on the device page is missing.
        for device in devices:
            self.register(device)
        return devices

    async def run(self, http, data):
        try:
            from pyvesync.utils.errors import VeSyncLoginError
        except ImportError:
            self.status("setup_error", "Install the VeSync plugin requirements")
            return
        try:
            manager = new_manager(http, data)
            async with asyncio.timeout(RPC_SECONDS):
                devices = await self.setup(manager)
            self.status("loaded")
            while devices:
                await asyncio.sleep(POLL_SECONDS)
                async with self.lock:
                    await self.update(devices)
                    for uid in self.targets:
                        self.publish(uid)
        except VeSyncLoginError:
            state, reason = "setup_error", "Check the VeSync email and password"
        except Exception:  # noqa: BLE001 - keep account details out of the reason
            state, reason = "setup_retry", "VeSync is unavailable"
        else:
            return
        for uid in self.targets:
            self.set_state(uid, "unavailable", {})
        self.targets = {}
        self.status(state, reason)

    async def call(self, params):
        uid = params.get("unique_id")
        async with self.lock:
            device, domain, key = self.targets.get(uid, (None, None, None))
            if domain not in ("fan", "switch") or params.get("domain") != domain:
                raise CommandError("Unknown entity")
            if domain == "fan":
                await call_fan(device, params.get("service"), params.get("data") or {})
            else:
                await call_switch(device, key, params.get("service"))
            self.publish(uid)


class Plugin:
    """One connection from hars."""

    def __init__(self, http, emit):
        self.http = http
        self.emit = emit
        self.entries = {}
        self.flows = {}
        self.calls = set()

    async def flow(self, data):
        form = {
            "type": "form",
            "step_id": "user",
            "schema": [
                {"name": name, "required": True, "kind": {"type": "string"}}
                for name in ("username", "password")
            ],
            "errors": {},
        }
        if not data:
            return form
        try:
            from pyvesync.utils.errors import VeSyncError
        except ImportError:
            return {**form, "errors": {"base": "missing_requirements"}}
        manager = new_manager(self.http, data)
        try:
            async with asyncio.timeout(RPC_SECONDS):
                await manager.login()
        except (VeSyncError, TimeoutError):
            return {**form, "errors": {"base": "invalid_auth"}}
        return {
            "type": "create_entry",
            "title": data["username"],
            "unique_id": manager.account_id,
            "data": {key: data[key] for key in ("username", "password")},
        }

    async def call(self, params):
        entry = self.entries.get(params.get("entry_id"))
        if entry is None:
            raise CommandError("Unknown entry")
        async with asyncio.timeout(RPC_SECONDS):
            await entry[0].call(params)
        return {}

    def background(self, request_id, work):
        """Answer when `work` ends, so one slow request can't hold up others."""

        async def answer():
            try:
                reply = {"result": await work}
            except asyncio.CancelledError:
                reply = {"error": {"code": -32001, "message": "Cancelled"}}
            except CommandError as error:
                reply = {"error": {"code": -32001, "message": str(error)}}
            except Exception:  # noqa: BLE001 - keep account details out of replies
                reply = {"error": {"code": -32001, "message": "VeSync request failed"}}
            self.emit(id=request_id, **reply)

        task = asyncio.create_task(answer())
        self.calls.add(task)
        task.add_done_callback(self.calls.discard)
        return task

    async def unload(self, entry_id):
        if entry := self.entries.pop(entry_id, None):
            entry[0].targets = {}
            entry[1].cancel()
            await asyncio.gather(entry[1], return_exceptions=True)

    async def close(self):
        pending = list(self.calls)
        for task in pending:
            task.cancel()
        await asyncio.gather(*pending, return_exceptions=True)
        for entry_id in list(self.entries):
            await self.unload(entry_id)

    async def handle(self, message):
        """Act on one message. True means hars asked the plugin to stop."""
        method = message.get("method")
        params = message.get("params") or {}
        request_id = message.get("id")
        if method is None:
            return False  # A reply. This plugin sends only notifications.
        if method == "flow.step":
            flow = params["flow_id"]
            task = self.background(request_id, self.flow(params.get("input")))
            self.flows[flow] = task
            task.add_done_callback(lambda _: self.flows.pop(flow, None))
            return False
        if method == "entity.call":
            self.background(request_id, self.call(params))
            return False
        if method == "entry.setup":
            entry_id = params["entry_id"]
            await self.unload(entry_id)
            account = Account(entry_id, self.emit)
            account.setup_id = request_id
            task = asyncio.create_task(account.run(self.http, params["data"]))
            self.entries[entry_id] = (account, task)
            return False
        result = {}
        if method == "initialize":
            result = {"protocol_version": 1, "plugin_version": VERSION}
        elif method == "flow.cancel":
            if task := self.flows.get(params.get("flow_id")):
                task.cancel()
        elif method == "entry.unload":
            await self.unload(params.get("entry_id"))
        elif method == "shutdown":
            await self.close()
        elif request_id is not None:
            self.emit(
                id=request_id, error={"code": -32601, "message": "Unsupported method"}
            )
            return False
        if request_id is not None:
            self.emit(id=request_id, result=result)
        return method == "shutdown"


async def serve(reader, write):
    import aiohttp

    def emit(**message):
        frame = json.dumps({"jsonrpc": "2.0", **message}, separators=(",", ":"))
        write(frame.encode() + b"\n")

    async with aiohttp.ClientSession() as http:
        plugin = Plugin(http, emit)
        try:
            while line := await reader.readline():
                if await plugin.handle(json.loads(line)):
                    break
        finally:
            await plugin.close()


async def serve_stdio():
    reader = asyncio.StreamReader(limit=MAX_FRAME)
    await asyncio.get_running_loop().connect_read_pipe(
        lambda: asyncio.StreamReaderProtocol(reader), sys.stdin.buffer
    )

    def write(frame):
        sys.stdout.buffer.write(frame)
        sys.stdout.buffer.flush()

    await serve(reader, write)


async def serve_socket(path):
    """Listen for hars from a sidecar container."""
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.exists():
        if not stat.S_ISSOCK(path.lstat().st_mode):
            raise SystemExit(f"{path} exists and is not a socket")
        path.unlink()

    async def connected(reader, writer):
        try:
            await serve(reader, writer.write)
        finally:
            writer.close()

    server = await asyncio.start_unix_server(connected, path=path, limit=MAX_FRAME)
    os.chmod(path, 0o600)
    async with server:
        await server.serve_forever()


def main():
    parser = argparse.ArgumentParser(description="hars VeSync plugin")
    parser.add_argument("--socket", type=Path, help="listen here instead of on stdin")
    path = parser.parse_args().socket
    # hars shows failures as the entry's reason, without the library's detail.
    logging.getLogger("pyvesync").setLevel(logging.CRITICAL + 1)
    asyncio.run(serve_socket(path) if path else serve_stdio())


if __name__ == "__main__":
    main()
