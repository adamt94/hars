"""The VeSync plugin against Home Assistant's own results.

`scripts/vectors/vesync.json` is made by `scripts/vectors/vesync.py`. pyvesync
isn't installed here; `plugins/vesync/test_protocol.py` runs the real library.
"""

import asyncio
import copy
import importlib.util
import json
import sys
import types
import unittest
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import AsyncMock, patch

ROOT = Path(__file__).resolve().parents[1]
VECTORS = json.loads((ROOT / "scripts/vectors/vesync.json").read_text())
spec = importlib.util.spec_from_file_location(
    "vesync_plugin", ROOT / "plugins/vesync/vesync_plugin.py"
)
plugin = importlib.util.module_from_spec(spec)
spec.loader.exec_module(plugin)

errors = types.ModuleType("pyvesync.utils.errors")
errors.VeSyncError = type("VeSyncError", (Exception,), {})
for name in ("VeSyncLoginError", "VeSyncTokenError", "VeSyncServerError"):
    setattr(errors, name, type(name, (errors.VeSyncError,), {}))
MODULES = {
    "pyvesync": types.ModuleType("pyvesync"),
    "pyvesync.utils": types.ModuleType("pyvesync.utils"),
    "pyvesync.utils.errors": errors,
}


class Device:
    """A pyvesync purifier that records calls and applies their effect."""

    def __init__(self, case, refuse=False):
        fields = copy.deepcopy(VECTORS["cases"][case]["device"])
        self.state = NS(**fields.pop("state"))
        self.__dict__.update(fields)
        self.refuse = refuse
        self.log = []
        self.last_response = NS(message="device offline")
        self.update = AsyncMock()

    @property
    def is_on(self):
        return self.state.device_status == "on"

    def __getattr__(self, name):
        if not name.startswith(("set_", "toggle_", "turn_")):
            raise AttributeError(name)

        async def call(*args):
            self.log.append([name, *args])
            if self.refuse:
                self.state.connection_status = "offline"
                return False
            state = self.state
            if name in ("turn_on", "turn_off"):
                state.device_status = name[5:]
            elif name == "set_fan_speed":
                state.fan_level, state.mode = args[0], "manual"
                state.device_status = "on"
            elif name == "set_manual_mode":
                state.fan_level, state.mode = state.fan_level or 1, "manual"
            elif name == "toggle_display":
                state.display_set_status = "on" if args[0] else "off"
            elif name == "toggle_child_lock":
                state.child_lock = args[0]
            else:
                state.mode = name[4:-5]
                state.device_status = "on"
            return True

        return call


def manager(*devices, **methods):
    return NS(
        account_id="fake-account",
        devices=NS(air_purifiers=devices),
        login=AsyncMock(),
        get_devices=AsyncMock(),
        check_firmware=AsyncMock(),
        **methods,
    )


class VeSyncTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.messages = []
        self.plugin = plugin.Plugin(None, lambda **message: self.messages.append(message))
        modules = patch.dict(sys.modules, MODULES)
        modules.start()
        self.addCleanup(modules.stop)

    async def asyncTearDown(self):
        await self.plugin.close()

    def sent(self, method):
        return [m["params"] for m in self.messages if m.get("method") == method]

    def last(self, uid):
        return [p for p in self.sent("state.set") if p["unique_id"] == uid][-1]

    async def reply(self, request_id):
        async with asyncio.timeout(2):
            while True:
                for message in self.messages:
                    if message.get("id") == request_id:
                        return message
                await asyncio.sleep(0)

    async def setup(self, source, request_id=1):
        data = {"username": "user@example.com", "password": "fake-password"}
        with patch.object(plugin, "new_manager", return_value=source):
            await self.plugin.handle(
                {
                    "id": request_id,
                    "method": "entry.setup",
                    "params": {"entry_id": "entry", "data": data},
                }
            )
            return await self.reply(request_id)

    async def call(self, request_id, uid, domain, service, data=None):
        await self.plugin.handle(
            {
                "id": request_id,
                "method": "entity.call",
                "params": {
                    "entry_id": "entry",
                    "unique_id": uid,
                    "domain": domain,
                    "service": service,
                    "data": data or {},
                },
            }
        )
        return await self.reply(request_id)

    async def test_entities_match_home_assistant(self):
        for name, case in VECTORS["cases"].items():
            with self.subTest(name):
                self.messages.clear()
                await self.setup(manager(Device(name)))
                entities = {}
                for params in self.sent("entity.upsert"):
                    self.assertEqual(params.pop("entry_id"), "entry")
                    self.assertEqual(params.pop("device_identifier"), "fake-cid")
                    uid = params.pop("unique_id")
                    state = self.last(uid)
                    entities[uid] = {
                        "domain": params.pop("domain"),
                        "unique_id": uid,
                        "registration": params,
                        "state": state["state"],
                        "attributes": state["attributes"],
                    }
                self.assertEqual(
                    entities, {row["unique_id"]: row for row in case["entities"]}
                )

    async def test_commands_match_home_assistant(self):
        for number, row in enumerate(VECTORS["commands"], start=10):
            with self.subTest(row=row):
                device = Device(row["case"], refuse=row["refused"])
                await self.setup(manager(device), request_id=number * 2)
                reply = await self.call(
                    number * 2 + 1,
                    row["unique_id"],
                    row["domain"],
                    row["service"],
                    row["data"],
                )
                self.assertEqual(device.log, row["calls"])
                self.assertEqual("error" in reply, row["failed"])
                if not row["failed"]:
                    state = self.last(row["unique_id"])
                    self.assertEqual(state["state"], row["state"])
                    self.assertEqual(state["attributes"], row["attributes"])

    async def test_unknown_targets_never_reach_the_device(self):
        device = Device("manual")
        await self.setup(manager(device))
        for number, call in enumerate(
            (
                ("fake-cid-pm25", "sensor", "turn_on"),
                ("fake-cid", "switch", "turn_on"),
                ("fake-cid", "fan", "oscillate"),
                ("fake-cid", "fan", "set_preset_mode", {"preset_mode": "turbo"}),
                ("fake-cid-display", "switch", "toggle"),
                ("other", "fan", "turn_on"),
            ),
            start=2,
        ):
            self.assertIn("error", await self.call(number, *call))
        self.assertEqual(device.log, [])

    async def test_polls_each_minute_and_sends_only_changes(self):
        device = Device("manual")
        waits = []
        polled = asyncio.Event()
        resume = asyncio.Event()

        async def sleep(seconds):
            waits.append(seconds)
            polled.set()
            await resume.wait()
            resume.clear()

        with patch.object(plugin.asyncio, "sleep", sleep):
            source = manager(device)
            with patch.object(plugin, "new_manager", return_value=source):
                await self.plugin.handle(
                    {
                        "id": 1,
                        "method": "entry.setup",
                        "params": {"entry_id": "entry", "data": {}},
                    }
                )
                await asyncio.wait_for(polled.wait(), 2)
            self.messages.clear()
            for change in ({}, {"pm25": 9}, {"connection_status": "offline"}):
                self.messages.clear()
                polled.clear()
                vars(device.state).update(change)
                resume.set()
                await asyncio.wait_for(polled.wait(), 2)
                changed = {p["unique_id"]: p["state"] for p in self.sent("state.set")}
                if not change:
                    self.assertEqual(self.messages, [])
                elif "pm25" in change:
                    self.assertEqual(changed, {"fake-cid-pm25": "9"})
                else:
                    self.assertEqual(set(changed.values()), {"unavailable"})
                    self.assertEqual(len(changed), 6)
        self.assertEqual(waits, [60] * 4)
        source.get_devices.assert_awaited_once()

    async def test_one_failed_device_does_not_stop_the_others(self):
        broken, working = Device("manual"), Device("auto")
        broken.cid = "other-cid"
        broken.update.side_effect = errors.VeSyncServerError("secret detail")
        await self.setup(manager(broken, working))
        self.assertEqual(self.sent("entry.status")[-1]["state"], "loaded")
        self.assertEqual(self.last("fake-cid")["attributes"]["preset_mode"], "auto")

    async def test_firmware_check_is_optional(self):
        source = manager(Device("manual"))
        source.check_firmware.side_effect = ValueError("unexpected reply")
        await self.setup(source)
        self.assertEqual(self.sent("entry.status")[-1]["state"], "loaded")

    async def test_setup_failures(self):
        for number, (error, state) in enumerate(
            (
                (errors.VeSyncLoginError("secret detail"), "setup_error"),
                (errors.VeSyncServerError("secret detail"), "setup_retry"),
                (OSError("secret detail"), "setup_retry"),
            ),
            start=1,
        ):
            with self.subTest(error=error):
                source = manager()
                source.login.side_effect = error
                reply = await self.setup(source, number)
                self.assertEqual(self.sent("entry.status")[-1]["state"], state)
                # The status has to arrive before the reply.
                self.assertIs(self.messages[-1], reply)
        self.assertNotIn("secret", json.dumps(self.messages))

    async def test_refused_login_while_running_sets_up_again(self):
        device = Device("manual")
        with patch.object(plugin, "POLL_SECONDS", 0):
            device.update.side_effect = [None, errors.VeSyncTokenError("expired")]
            await self.setup(manager(device))
            await asyncio.wait_for(self.plugin.entries["entry"][1], 2)
        self.assertEqual(
            [p["state"] for p in self.sent("entry.status")], ["loaded", "setup_retry"]
        )
        self.assertEqual(self.last("fake-cid")["state"], "unavailable")
        self.assertIn("error", await self.call(2, "fake-cid", "fan", "turn_on"))

    async def flow(self, request_id, data):
        await self.plugin.handle(
            {
                "id": request_id,
                "method": "flow.step",
                "params": {"flow_id": "flow", "step_id": "user", "input": data},
            }
        )
        return (await self.reply(request_id))["result"]

    async def test_config_flow(self):
        data = {"username": "user@example.com", "password": "fake-password"}
        form = await self.flow(1, None)
        self.assertEqual([f["name"] for f in form["schema"]], list(data))
        source = manager()
        with patch.object(plugin, "new_manager", return_value=source):
            source.login.side_effect = errors.VeSyncLoginError("secret detail")
            self.assertEqual(
                (await self.flow(2, data))["errors"], {"base": "invalid_auth"}
            )
            source.login.side_effect = None
            self.assertEqual(
                await self.flow(3, data),
                {
                    "type": "create_entry",
                    "title": "user@example.com",
                    "unique_id": "fake-account",
                    "data": data,
                },
            )

    async def test_cancelled_flow_and_shutdown(self):
        source = manager()
        source.login.side_effect = asyncio.Event().wait
        with patch.object(plugin, "new_manager", return_value=source):
            await self.plugin.handle(
                {
                    "id": 1,
                    "method": "flow.step",
                    "params": {"flow_id": "flow", "input": {"username": "a"}},
                }
            )
            await asyncio.sleep(0)
            await self.plugin.handle(
                {"id": 2, "method": "flow.cancel", "params": {"flow_id": "flow"}}
            )
            self.assertIn("error", await self.reply(1))
        self.assertTrue(await self.plugin.handle({"id": 3, "method": "shutdown"}))
        await asyncio.sleep(0)
        self.assertFalse(self.plugin.calls)

    def test_manifests_agree(self):
        folder = ROOT / "plugins/vesync"
        local = json.loads((folder / "plugin.json").read_text())
        sidecar = json.loads((folder / "plugin.sidecar.json").read_text())
        self.assertEqual(local.pop("transport")["command"], "bin/hars-vesync")
        self.assertEqual(sidecar.pop("transport"), {"type": "unix_socket"})
        self.assertEqual(local, sidecar)
        self.assertEqual(local["version"], plugin.VERSION)


if __name__ == "__main__":
    unittest.main()
