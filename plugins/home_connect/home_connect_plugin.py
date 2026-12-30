"""Home Connect push monitoring, based on HA 2026.6.1 home_connect (Apache-2.0)."""

import asyncio
import json
import sys
from pathlib import Path

CATALOG = json.loads(Path(__file__).with_name("binary_sensors.json").read_text())
CONNECTED = "BSH.Common.Appliance.Connected"


def send(**message):
    print(json.dumps({"jsonrpc": "2.0", **message}, separators=(",", ":")), flush=True)


class Account:
    """One stream per entry. Only the stream task makes API requests."""

    def __init__(self, entry, emit):
        self.entry = entry
        self.emit = emit
        self.devices = {}
        self.states = {}
        self.setup_id = None
        self.deadline = None
        self.status = {}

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

    def connection(self, ha_id, connected):
        self.devices[ha_id].connected = connected
        self.publish(ha_id, CONNECTED, connected)
        for key, value in self.status[ha_id].items():
            if connected:
                self.publish(ha_id, key, value)
            else:
                self.set_state(f"{ha_id}-{key}", "unavailable")

    def update(self, ha_id, items):
        for item in items:
            if item.key in CATALOG and item.key != CONNECTED:
                self.status[ha_id][item.key] = item.value
                self.publish(ha_id, item.key, item.value)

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
        if old and old.name != appliance.name:
            for key in (CONNECTED, *previous):
                self.states.pop(f"{aid}-{key}", None)
        self.devices[aid] = appliance
        self.publish(aid, CONNECTED, appliance.connected)
        if not appliance.connected:
            self.connection(aid, False)
            return
        snapshot = (await client.get_status(aid)).status
        self.status[aid] = dict.fromkeys(previous)
        for item in snapshot:
            if item.key in CATALOG and item.key != CONNECTED:
                self.status[aid][item.key] = item.value
        self.connection(aid, True)

    async def event(self, client, event):
        aid = event.ha_id
        if event.type == "PAIRED" or (
            aid in self.devices and event.type == "CONNECTED"
        ):
            await self.discover(client, await client.get_specific_appliance(aid))
        elif aid not in self.devices:
            return
        elif event.type == "DEPAIRED":
            self.set_state(f"{aid}-{CONNECTED}", "unavailable")
            for key in self.status.pop(aid):
                self.set_state(f"{aid}-{key}", "unavailable")
            del self.devices[aid]
        elif event.type == "DISCONNECTED":
            self.connection(aid, False)
        else:
            if not self.devices[aid].connected:
                self.connection(aid, True)
            if event.type == "STATUS":
                self.update(aid, event.data.items)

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
                # A revoked access token can predate its advertised expiry.
                auth.token["expires_at"] = 0
                await self.monitor(client)
        except (PermissionError, UnauthorizedError):
            state, reason = "setup_error", "Check Home Connect OAuth credentials"
        except Exception:  # noqa: BLE001 - keep cloud errors and credentials out of RPC responses
            state, reason = "setup_retry", "Home Connect unavailable"
        else:
            return
        for uid in self.states:
            self.set_state(uid, "unavailable")
        self.notify("entry.status", state=state, reason=reason)


async def serve(http):
    reader = asyncio.StreamReader(limit=256 * 1024)
    await asyncio.get_running_loop().connect_read_pipe(
        lambda: asyncio.StreamReaderProtocol(reader), sys.stdin.buffer
    )
    entries = {}

    async def stop(task):
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)

    async def close():
        await asyncio.gather(*(stop(task) for task in entries.values()))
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
                result = {"protocol_version": 1, "plugin_version": "0.1.0"}
            elif method in ("entry.setup", "entry.unload"):
                key = params["entry_id"]
                if previous := entries.pop(key, None):
                    await stop(previous)
                if method == "entry.setup":
                    account = Account(key, send)
                    account.setup_id = msg.get("id")
                    entries[key] = asyncio.create_task(
                        account.run(http, directory, params["data"])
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
