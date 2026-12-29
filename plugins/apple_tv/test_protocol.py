"""Use pyatv's actual service and pairing objects, with no network."""

import unittest
from ipaddress import IPv4Address
from unittest.mock import AsyncMock, patch

import pyatv
from apple_tv_plugin import Plugin
from pyatv.conf import AppleTV, ManualService
from pyatv.const import PairingRequirement, Protocol


class TestProtocol(unittest.IsolatedAsyncioTestCase):
    async def test_pin_sessions_closed(self):
        device = AppleTV(IPv4Address("192.0.2.1"), "Den")
        for proto in (Protocol.AirPlay, Protocol.Companion, Protocol.MRP):
            device.add_service(
                ManualService(
                    proto.name,
                    proto,
                    1234,
                    {},
                    pairing_requirement=PairingRequirement.Mandatory,
                )
            )
        host = Plugin(pyatv)
        self.addAsyncCleanup(host.close)
        original = pyatv.pair
        handlers = []

        async def pair(*args, **kwargs):
            handler = await original(*args, **kwargs)
            handlers.append(handler)
            handler.begin = AsyncMock()

            async def finish():
                handler.service.credentials = "mock"
                handler._has_paired = True

            handler.finish = finish
            handler.close = AsyncMock(wraps=handler.close)
            return handler

        with (
            patch.object(pyatv, "scan", AsyncMock(return_value=[device])),
            patch.object(pyatv, "pair", pair),
        ):
            step = await host.handle(
                "flow.step",
                {
                    "flow_id": "f",
                    "step_id": "user",
                    "input": {"address": str(device.address)},
                },
            )
            for proto in ("AirPlay", "Companion", "MRP"):
                self.assertEqual(step["description_placeholders"]["protocol"], proto)
                handler = handlers[-1]
                step = await host.handle(
                    "flow.step",
                    {
                        "flow_id": "f",
                        "step_id": "pair_with_pin",
                        "input": {"pin": "0023"},
                    },
                )
                self.assertEqual(handler.pin_code, "0023")
                handler.close.assert_awaited_once()
            self.assertEqual(step["unique_id"], device.identifier)
            self.assertEqual(set(step["data"]["credentials"]), {"2", "3", "4"})
