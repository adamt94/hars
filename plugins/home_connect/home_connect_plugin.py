"""Home Connect monitoring and controls, based on HA 2026.6.1 home_connect (Apache-2.0)."""

import asyncio
import json
import sys
from datetime import UTC, datetime, timedelta
from pathlib import Path

CATALOG = json.loads(Path(__file__).with_name("binary_sensors.json").read_text())
SENSORS = json.loads(Path(__file__).with_name("sensors.json").read_text())
BUTTONS = json.loads(Path(__file__).with_name("buttons.json").read_text())
STOP = "StopProgram"
RESUME = "BSH.Common.Command.ResumeProgram"
OPERATION = "BSH.Common.Status.OperationState"
PROGRESS = "BSH.Common.Option.ProgramProgress"
PROGRAM_KEYS = tuple(k for k, spec in SENSORS.items() if spec["group"] == "program")
RUNNING = {"delayedstart", "run", "pause", "finished"}
CONNECTED = "BSH.Common.Appliance.Connected"


def sensor_state(key, value):
    if value is None:
        return "unknown"
    device_class = SENSORS[key]["registration"].get("device_class")
    if device_class == "enum":
        return str(value).rsplit(".", 1)[-1].lower()
    if device_class == "timestamp":
        try:
            return (datetime.now(UTC) + timedelta(seconds=value)).isoformat(
                timespec="seconds"
            )
        except (OverflowError, ValueError, TypeError):
            return "unknown"
    return str(value)


async def optional_read(request):
    """An offline endpoint need not prevent reads from the other endpoints."""
    try:
        return await request
    except Exception as exc:
        from aiohomeconnect.model.error import (
            HomeConnectError,
            TooManyRequestsError,
            UnauthorizedError,
        )

        if not isinstance(exc, HomeConnectError) or isinstance(
            exc, (TooManyRequestsError, UnauthorizedError)
        ):
            raise
        return None


def send(**message):
    print(json.dumps({"jsonrpc": "2.0", **message}, separators=(",", ":")), flush=True)


class Account:
    """One stream and one serialized command channel per entry."""

    def __init__(self, entry, emit):
        self.entry = entry
        self.emit = emit
        self.devices = {}
        self.states = {}
        self.setup_id = None
        self.deadline = None
        self.status = {}
        self.units = {}
        self.buttons = {}
        self.client = None
        self.command_lock = asyncio.Lock()
        self.calls = {}

    def notify(self, method, **params):
        self.emit(method=method, params={"entry_id": self.entry, **params})
        # The host uses the status received before the reply to determine
        # startup readiness and whether to advance its retry backoff.
        if method == "entry.status" and self.setup_id is not None:
            self.emit(id=self.setup_id, result={})
            self.setup_id = None

    def set_state(self, uid, state):
        if self.states.get(uid) != state:
            self.states[uid] = state
            self.notify(
                "state.set",
                unique_id=uid,
                state=state,
                attributes={},
            )

    def publish(self, ha_id, key, value):
        if key in SENSORS:
            self.publish_sensor(ha_id, key, value)
            return
        spec = CATALOG[key]
        uid = f"{ha_id}-{key}"
        if uid not in self.states:
            self.notify(
                "entity.upsert",
                domain="binary_sensor",
                unique_id=uid,
                device_identifier=ha_id,
                name=spec["name"],
                device_class=spec.get("device_class"),
                entity_category="diagnostic" if key == CONNECTED else None,
            )
        if not isinstance(value, bool):
            value = spec.get("values", {}).get(value)
        state = "unknown" if value is None else ("on" if value else "off")
        self.set_state(uid, state)

    def publish_sensor(self, aid, key, state):
        spec = SENSORS[key]
        uid = f"{aid}-{key}"
        if uid not in self.states:
            registration = spec["registration"]
            if spec["fetch_unit"] and aid in self.units:
                registration = dict(registration, unit_of_measurement=self.units[aid])
            self.notify(
                "entity.upsert",
                domain="sensor",
                unique_id=uid,
                device_identifier=aid,
                **registration,
            )
        if not self.devices[aid].connected or (
            spec["group"] == "program"
            and self.status[aid].get(OPERATION) not in RUNNING
        ):
            state = "unavailable"
        self.set_state(uid, state)

    def publish_buttons(self, aid, connected):
        for key in self.buttons.get(aid, ()):
            uid = f"{aid}-{key}"
            if uid not in self.states:
                self.notify(
                    "entity.upsert",
                    domain="button",
                    unique_id=uid,
                    device_identifier=aid,
                    name=BUTTONS["names"][key],
                )
            self.set_state(uid, "unknown" if connected else "unavailable")

    def cancel_calls(self, aid=None):
        for task, target in self.calls.items():
            if aid is None or target == aid:
                task.cancel()

    async def press(self, aid, key):
        async with self.command_lock:
            if (
                self.client is None
                or key not in self.buttons.get(aid, ())
                or not self.devices[aid].connected
                or self.states.get(f"{aid}-{key}") != "unknown"
            ):
                raise ValueError("Unavailable button")
            if key == STOP:
                await self.client.stop_program(aid)
            else:
                from aiohomeconnect.model import CommandKey

                await self.client.put_command(
                    aid, command_key=CommandKey(key), value=True
                )

    def dispatch(self, request_id, params):
        uid = params.get("unique_id")
        if (
            params.get("domain") != "button"
            or params.get("service") != "press"
            or not isinstance(uid, str)
        ):
            self.emit(
                id=request_id, error={"code": -32602, "message": "Unsupported action"}
            )
            return
        aid, _, key = uid.rpartition("-")

        async def execute():
            # Leave time for a cancelled token rotation to finish before
            # the host's 30 second RPC deadline. Never replay a write.
            async with asyncio.timeout(17):
                await self.press(aid, key)

        def reply(task):
            self.calls.pop(task)
            if task.cancelled() or task.exception() is not None:
                self.emit(
                    id=request_id,
                    error={"code": -32001, "message": "Home Connect command failed"},
                )
            else:
                self.emit(id=request_id, result={})

        task = asyncio.create_task(execute())
        self.calls[task] = aid
        task.add_done_callback(reply)

    def connection(self, ha_id, connected):
        self.devices[ha_id].connected = connected
        self.publish(ha_id, CONNECTED, connected)
        if not connected:
            self.cancel_calls(ha_id)
        self.publish_buttons(ha_id, connected)
        for key, value in self.status[ha_id].items():
            if connected or key in SENSORS:
                self.publish(ha_id, key, value)
            else:
                self.set_state(f"{ha_id}-{key}", "unavailable")

    def update(self, aid, items, *, status=True, publish=True):
        readings = self.status[aid]
        for item in items:
            key = item.key
            if status and key in CATALOG and key != CONNECTED:
                readings[key] = item.value
                if publish:
                    self.publish(aid, key, item.value)
            elif key in SENSORS and (SENSORS[key]["group"] == "status") == status:
                if not status and key not in readings:
                    continue
                if SENSORS[key]["fetch_unit"]:
                    unit = item.unit
                    if unit and self.units.get(aid) != unit:
                        self.units[aid] = unit
                        self.states.pop(f"{aid}-{key}", None)
                readings[key] = sensor_state(key, item.value)
                if publish:
                    self.publish_sensor(aid, key, readings[key])
                if key == OPERATION:
                    for option in PROGRAM_KEYS:
                        if option in readings:
                            if readings[key] not in RUNNING:
                                readings[option] = "unknown"
                            if publish:
                                self.publish_sensor(aid, option, readings[option])

    async def snapshot(self, client, aid):
        status = await optional_read(client.get_status(aid))
        items = status.status if status else []
        for item in items:
            if (
                item.key in SENSORS
                and SENSORS[item.key]["fetch_unit"]
                and not item.unit
                and aid not in self.units
            ):
                detail = await optional_read(
                    client.get_status_value(aid, status_key=item.key)
                )
                if detail:
                    item.unit = detail.unit
        self.update(aid, items, publish=False)
        if PROGRESS in self.status[aid]:
            programs = await optional_read(client.get_all_programs(aid))
            program = programs and (programs.active or programs.selected)
            if program and program.options:
                self.update(aid, program.options, status=False, publish=False)

    async def discover(self, client, appliance):
        aid = appliance.ha_id
        self.notify(
            "device.upsert",
            identifier=aid,
            manufacturer=appliance.brand,
            model=appliance.vib,
            name=appliance.name,
        )
        old = self.devices.get(aid)
        previous = self.status.setdefault(aid, {})
        previous_buttons = self.buttons.setdefault(aid, set())
        buttons = {STOP} if appliance.type in BUTTONS["program_types"] else set()
        if old and old.name != appliance.name:
            for key in (CONNECTED, *previous, *previous_buttons):
                self.states.pop(f"{aid}-{key}", None)
        self.devices[aid] = appliance
        for key, spec in SENSORS.items():
            if spec["types"] and appliance.type in spec["types"]:
                previous.setdefault(key, spec["default"] or "unknown")
        # Merge partial snapshots into cached readings before notifying
        # automations, so there is no intermediate stale program state.
        if appliance.connected:
            await self.snapshot(client, aid)
            commands = await optional_read(client.get_available_commands(aid))
            if commands:
                buttons.update(
                    c.key
                    for c in commands.commands
                    if c.key in BUTTONS["names"] and c.key != STOP
                )
        # Do not keep a withdrawn door or program action callable.
        for key in previous_buttons - buttons:
            self.set_state(f"{aid}-{key}", "unavailable")
        self.buttons[aid] = buttons
        self.connection(aid, appliance.connected)

    async def event(self, client, event):
        aid = event.ha_id
        if event.type == "PAIRED" or (
            aid in self.devices and event.type == "CONNECTED"
        ):
            await self.discover(client, await client.get_specific_appliance(aid))
        elif aid not in self.devices:
            return
        elif event.type == "DEPAIRED":
            self.cancel_calls(aid)
            for key in self.buttons.pop(aid):
                self.set_state(f"{aid}-{key}", "unavailable")
            self.set_state(f"{aid}-{CONNECTED}", "unavailable")
            for key in self.status.pop(aid):
                self.set_state(f"{aid}-{key}", "unavailable")
            self.units.pop(aid, None)
            del self.devices[aid]
        elif event.type == "DISCONNECTED":
            self.connection(aid, False)
        else:
            if not self.devices[aid].connected:
                self.connection(aid, True)
            if event.type == "STATUS":
                self.update(aid, event.data.items)
                if any(
                    item.key == OPERATION
                    and item.value == "BSH.Common.EnumType.OperationState.Pause"
                    for item in event.data.items
                ):
                    self.buttons[aid].add(RESUME)
                    self.publish_buttons(aid, True)
            elif event.type in ("NOTIFY", "EVENT"):
                self.update(aid, event.data.items, status=False)

    async def monitor(self, client):
        from aiohomeconnect.model.error import (
            EventStreamInterruptedError,
            HomeConnectError,
            HomeConnectRequestError,
            TooManyRequestsError,
            UnauthorizedError,
        )

        # Leave room within the 30 s host RPC for an in-flight 10 s
        # token exchange to finish after cancellation.
        async with asyncio.timeout_at(self.deadline):
            for appliance in (await client.get_home_appliances()).homeappliances:
                try:
                    await self.discover(client, appliance)
                except (TooManyRequestsError, UnauthorizedError):
                    raise
                except HomeConnectError:
                    continue
        self.deadline = None
        self.client = client
        self.notify("entry.status", state="loaded")
        delay = 10
        while True:
            try:
                async for event in client.stream_all_events():
                    delay = 10
                    try:
                        await self.event(client, event)
                    except (TooManyRequestsError, UnauthorizedError):
                        raise
                    except HomeConnectError:
                        # One appliance can still be offline during pairing.
                        continue
            except (EventStreamInterruptedError, HomeConnectRequestError):
                await asyncio.sleep(delay)
                delay = min(delay * 2, 3600)
            else:
                # A clean EOF is a normal stream rotation.
                delay = 10
                await asyncio.sleep(0)

    async def run(self, http, directory, data):
        try:
            from aiohomeconnect.client import Client
            from aiohomeconnect.model.error import UnauthorizedError
            from home_connect_auth import OAuth
        except ImportError:
            self.notify(
                "entry.status",
                state="setup_error",
                reason="Install the Home Connect plugin requirements",
            )
            return

        try:
            auth = OAuth(http, directory, self.entry, data)
            client = Client(auth)
            self.deadline = asyncio.get_running_loop().time() + 17
            try:
                await self.monitor(client)
            except UnauthorizedError:
                self.client = None
                self.cancel_calls()
                # Stream authorization bypasses OAuth.request.
                auth.expire_rejected_token()
                await self.monitor(client)
        except (PermissionError, UnauthorizedError):
            state, reason = "setup_error", "Check Home Connect OAuth credentials"
        except Exception:  # noqa: BLE001 - keep cloud errors and credentials out of RPC responses
            state, reason = "setup_retry", "Home Connect unavailable"
        else:
            return
        self.client = None
        self.cancel_calls()
        for uid in self.states:
            self.set_state(uid, "unavailable")
        self.notify("entry.status", state=state, reason=reason)


async def serve(http):
    reader = asyncio.StreamReader(limit=256 * 1024)
    await asyncio.get_running_loop().connect_read_pipe(
        lambda: asyncio.StreamReaderProtocol(reader), sys.stdin.buffer
    )
    entries = {}

    async def stop(entry):
        account, worker = entry
        account.client = None
        account.cancel_calls()
        worker.cancel()
        await asyncio.gather(worker, *account.calls, return_exceptions=True)

    async def close():
        await asyncio.gather(*(stop(entry) for entry in entries.values()))
        entries.clear()

    try:
        while line := await reader.readline():
            msg = json.loads(line)
            method = msg.get("method")
            params = msg.get("params", {})
            result = {}
            if method == "initialize":
                directory = Path(params["data_dir"])
                directory.mkdir(mode=0o700, exist_ok=True)
                result = {"protocol_version": 1, "plugin_version": "0.2.0"}
            elif method in ("entry.setup", "entry.unload"):
                key = params["entry_id"]
                if previous := entries.pop(key, None):
                    await stop(previous)
                if method == "entry.setup":
                    account = Account(key, send)
                    account.setup_id = msg.get("id")
                    entries[key] = (
                        account,
                        asyncio.create_task(
                            account.run(http, directory, params["data"])
                        ),
                    )
                    continue
            elif method == "entity.call" and "id" in msg:
                entry = entries.get(params.get("entry_id"))
                if entry:
                    entry[0].dispatch(msg["id"], params)
                else:
                    send(
                        id=msg["id"], error={"code": -32001, "message": "Unknown entry"}
                    )
                continue
            elif method == "shutdown":
                await close()
            elif method is None:
                continue
            else:
                if "id" in msg:
                    send(
                        id=msg["id"],
                        error={"code": -32601, "message": "Unsupported method"},
                    )
                continue
            if "id" in msg:
                send(id=msg["id"], result=result)
            if method == "shutdown":
                break
    finally:
        await close()


async def main():
    import httpx

    async with httpx.AsyncClient(follow_redirects=False) as http:
        await serve(http)


if __name__ == "__main__":
    asyncio.run(main())
