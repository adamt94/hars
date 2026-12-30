"""Offline Home Connect HA parity and push event tests."""

import json
import sys
import unittest
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import AsyncMock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "plugins/home_connect"))
from home_connect_plugin import CONNECTED, Account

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
            ha_id=aid, brand="Brand", name="Washer", vib="Model", connected=True
        )
        client = NS(
            get_specific_appliance=AsyncMock(
                side_effect=lambda _: NS(**vars(appliance))
            ),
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
        self.assertEqual(
            self.account.states, {f"demo-{CONNECTED}": "on", f"demo-{key}": "off"}
        )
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
