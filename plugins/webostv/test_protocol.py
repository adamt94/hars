"""Offline hello and registration frames using aiowebostv 0.7.5."""

import unittest
from unittest.mock import AsyncMock

import aiowebostv
from webostv_plugin import client_factory


class TestProtocol(unittest.IsolatedAsyncioTestCase):
    async def test_registration(self):
        client = client_factory(aiowebostv)("192.0.2.1")
        ws = AsyncMock()
        ws.receive_json.side_effect = [
            {"type": "hello", "payload": {"deviceUUID": "stable"}},
            {"type": "response", "payload": {"pairingType": "PROMPT"}},
            {"type": "registered", "payload": {"client-key": "mock"}},
        ]
        await client._get_hello_info(ws)
        await client._check_registration(ws)
        self.assertEqual(client.client_key, "mock")
        client.expected = "other"
        ws.send_json.reset_mock()
        with self.assertRaises(aiowebostv.WebOsTvPairError):
            await client._check_registration(ws)
        ws.send_json.assert_not_awaited()
