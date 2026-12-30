"""Offline Home Connect HA parity and push event tests."""

import asyncio
import json
import sys
import unittest
from datetime import UTC, datetime
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import AsyncMock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "plugins/home_connect"))
from home_connect_plugin import CONNECTED, OPERATION, PROGRESS, SENSORS, Account

sys.path.pop(0)


class HomeConnectTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.messages = []
        self.account = Account("entry", lambda **m: self.messages.append(m))

    def test_all_binary_sensor_states_and_ids(self):
        self.account.devices["demo"] = NS(name="Washer")
        vectors = json.loads((ROOT / "scripts/vectors/home_connect.json").read_text())
        for key, value, uid, expected in vectors:
            with self.subTest(key=key, value=value):
                self.account.publish("demo", key, value)
                self.assertEqual(self.account.states[uid], expected)
        ids = [
            m["params"]["unique_id"]
            for m in self.messages
            if m["method"] == "entity.upsert"
        ]
        self.assertEqual(len(ids), len(set(ids)))
        self.assertEqual(set(ids), {row[2] for row in vectors})

    async def test_pair_status_disconnect_reconnect_and_depair(self):
        key = "BSH.Common.Status.RemoteControlActive"
        aid = "demo"
        appliance = NS(
            ha_id=aid,
            brand="Brand",
            name="Washer",
            type="FridgeFreezer",
            vib="Model",
            connected=True,
        )
        client = NS(
            get_specific_appliance=AsyncMock(
                side_effect=lambda _: NS(**vars(appliance))
            ),
            get_available_commands=AsyncMock(return_value=NS(commands=[])),
            get_status=AsyncMock(return_value=NS(status=[NS(key=key, value=False)])),
        )

        async def event(kind):
            await self.account.event(
                client,
                NS(
                    ha_id=aid,
                    type=kind,
                    data=NS(
                        items=[NS(key=key, value=True), NS(key="unsupported", value=1)]
                    ),
                ),
            )

        await event("PAIRED")
        self.assertEqual(self.messages[0]["params"]["model"], "Model")
        self.assertEqual(self.account.states[f"demo-{CONNECTED}"], "on")
        self.assertEqual(self.account.states[f"demo-{key}"], "off")
        self.assertNotIn("friendly_name", self.messages[-1]["params"]["attributes"])
        await event("STATUS")
        self.assertEqual(self.account.states[f"demo-{key}"], "on")
        count = len(self.messages)
        await event("STATUS")
        self.assertEqual(len(self.messages), count)
        await event("DISCONNECTED")
        self.assertEqual(self.account.states[f"demo-{CONNECTED}"], "off")
        self.assertEqual(self.account.states[f"demo-{key}"], "unavailable")
        before = len(self.messages)
        await event("CONNECTED")
        self.assertNotIn(
            "unknown", [m["params"].get("state") for m in self.messages[before:]]
        )
        self.assertEqual(self.account.states[f"demo-{key}"], "off")
        # A partial response must not erase the previously reported key.
        await event("DISCONNECTED")
        client.get_status.return_value = NS(status=[])
        await event("CONNECTED")
        self.assertEqual(self.account.states[f"demo-{key}"], "off")
        await event("DEPAIRED")
        await event("STATUS")
        self.assertEqual(set(self.account.states.values()), {"unavailable"})
        await event("PAIRED")
        self.assertEqual(self.account.states[f"demo-{CONNECTED}"], "on")

    def test_ha_sensor_states_and_ids(self):
        vectors = json.loads(
            (ROOT / "scripts/vectors/home_connect_sensors.json").read_text()
        )
        self.account.devices["demo"] = NS(connected=True)
        self.account.status["demo"] = {key: None for key in SENSORS}
        with patch("home_connect_plugin.datetime") as clock:
            clock.now.return_value = datetime(2026, 1, 1, tzinfo=UTC)
            for key, value, uid, expected in vectors:
                with self.subTest(key=key, value=value):
                    self.account.status["demo"][OPERATION] = "run"
                    self.account.update(
                        "demo",
                        [NS(key=key, value=value, unit=None)],
                        status=SENSORS[key]["group"] == "status",
                    )
                    self.assertEqual(self.account.states[uid], expected)

    async def test_washer_events_and_program_lifecycle(self):
        appliance = NS(
            ha_id="demo",
            type="Washer",
            name="Washer",
            brand="Brand",
            vib="Model",
            connected=True,
        )
        client = NS(
            get_available_commands=AsyncMock(return_value=NS(commands=[])),
            get_status=AsyncMock(return_value=NS(status=[])),
            get_all_programs=AsyncMock(return_value=NS(active=None, selected=None)),
        )
        await self.account.discover(client, appliance)
        alert = "BSH.Common.Event.ProgramFinished"
        self.assertEqual(self.account.states["demo-" + alert], "off")
        self.assertNotIn(
            "demo-ConsumerProducts.CoffeeMaker.Event.BeanContainerEmpty",
            self.account.states,
        )

        async def push(kind, key, value):
            await self.account.event(
                client,
                NS(ha_id="demo", type=kind, data=NS(items=[NS(key=key, value=value)])),
            )

        await push("EVENT", alert, "BSH.Common.EnumType.EventPresentState.Present")
        self.assertEqual(self.account.states["demo-" + alert], "present")
        self.assertEqual(self.account.states["demo-" + PROGRESS], "unavailable")
        await push("STATUS", OPERATION, "BSH.Common.EnumType.OperationState.Run")
        await push("NOTIFY", PROGRESS, 42)
        await push("STATUS", OPERATION, "BSH.Common.EnumType.OperationState.Pause")
        self.assertEqual(self.account.states["demo-" + PROGRESS], "42")
        await push("STATUS", OPERATION, "BSH.Common.EnumType.OperationState.Ready")
        self.assertEqual(self.account.states["demo-" + PROGRESS], "unavailable")
        await push("STATUS", OPERATION, "BSH.Common.EnumType.OperationState.Run")
        self.assertEqual(self.account.states["demo-" + PROGRESS], "unknown")

    async def test_temperature_unit_fallback(self):
        key = "Cooking.Oven.Status.CurrentCavityTemperature"
        client = NS(
            get_available_commands=AsyncMock(return_value=NS(commands=[])),
            get_status=AsyncMock(
                return_value=NS(status=[NS(key=key, value=90, unit=None)])
            ),
            get_status_value=AsyncMock(return_value=NS(unit="°C")),
        )
        self.account.devices["demo"] = NS(connected=True)
        self.account.status["demo"] = {}
        await self.account.snapshot(client, "demo")
        self.account.connection("demo", True)
        self.assertEqual(self.messages[-2]["params"]["unit_of_measurement"], "°C")
        await self.account.snapshot(client, "demo")
        client.get_status_value.assert_awaited_once()

        self.account.update("demo", [NS(key=key, value=194, unit="°F")])
        self.assertEqual(self.messages[-2]["params"]["unit_of_measurement"], "°F")
        self.assertEqual(self.messages[-1]["params"]["state"], "194")

    async def test_home_assistant_button_discovery(self):
        vectors = json.loads(
            (ROOT / "scripts/vectors/home_connect_buttons.json").read_text()
        )
        client = AsyncMock()
        client.get_status.return_value = NS(status=[])
        client.get_all_programs.return_value = NS(active=None, selected=None)
        client.get_available_commands.return_value = NS(
            commands=[
                NS(key=kwargs["command_key"])
                for _, _, _, kwargs in vectors
                if kwargs and not kwargs["command_key"].endswith("ResumeProgram")
            ]
            + [NS(key="BSH.Common.Command.AcknowledgeEvent")]
        )
        self.account.client = client
        appliance = NS(
            ha_id="demo",
            brand="Demo",
            vib="Model",
            type="Washer",
            name="Washer",
            connected=True,
        )
        await self.account.discover(client, appliance)
        resume = "demo-BSH.Common.Command.ResumeProgram"
        self.assertNotIn(resume, self.account.states)
        await self.account.event(
            client,
            NS(
                ha_id="demo",
                type="STATUS",
                data=NS(
                    items=[
                        NS(
                            key=OPERATION,
                            value="BSH.Common.EnumType.OperationState.Pause",
                        )
                    ]
                ),
            ),
        )
        self.assertEqual(
            {
                m["params"]["unique_id"]
                for m in self.messages
                if m["params"].get("domain") == "button"
            },
            {row[0] for row in vectors},
        )
        params = {"domain": "button", "service": "press"}
        client.get_available_commands.return_value = NS(commands=[])
        await self.account.discover(client, appliance)
        self.assertEqual(
            self.account.states["demo-BSH.Common.Command.OpenDoor"], "unavailable"
        )
        self.assertEqual(self.account.buttons["demo"], {"StopProgram"})
        client.reset_mock()
        await self.account.event(client, NS(ha_id="demo", type="DISCONNECTED"))
        self.assertEqual(self.account.states[resume], "unavailable")
        self.account.dispatch(6, dict(params, unique_id=resume))
        await asyncio.gather(*self.account.calls, return_exceptions=True)
        self.assertIn("error", self.messages[-1])
        client.put_command.assert_not_awaited()
        await self.account.event(client, NS(ha_id="demo", type="DEPAIRED"))
        self.assertNotIn("demo", self.account.buttons)

    async def test_disconnect_cancels_inflight_and_queued_presses(self):
        started = asyncio.Event()

        async def wait_for_response(_aid):
            started.set()
            await asyncio.Event().wait()

        account = self.account
        account.client = NS(stop_program=AsyncMock(side_effect=wait_for_response))
        account.devices["washer-1"] = NS(connected=True)
        account.status["washer-1"] = {}
        account.buttons["washer-1"] = {"StopProgram"}
        account.connection("washer-1", True)
        params = {
            "domain": "button",
            "service": "press",
            "unique_id": "washer-1-StopProgram",
        }
        account.dispatch(1, params)
        await asyncio.wait_for(started.wait(), timeout=2)
        account.dispatch(2, params)
        account.connection("washer-1", False)
        await asyncio.gather(*account.calls, return_exceptions=True)
        account.client.stop_program.assert_awaited_once_with("washer-1")
        self.assertEqual({m["id"] for m in self.messages if "error" in m}, {1, 2})
        self.assertFalse(account.calls)
