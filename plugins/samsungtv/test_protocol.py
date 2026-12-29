"""Exercise the actual aiohttp transport against a loopback TV."""

import unittest
from unittest.mock import Mock

from aiohttp import ClientSession, ServerDisconnectedError, TraceConfig, web
from aiohttp.test_utils import TestServer
from samsungtv_plugin import Transport, key, reject_redirect


class Protocol(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        app = web.Application()
        app.router.add_get("/api/v2/", self.info)
        app.router.add_get("/socket.io/1/", self.socket_info)
        app.router.add_get("/api/v2/channels/samsung.remote.control", self.control)
        self.server = TestServer(app)
        await self.server.start_server()
        self.addAsyncCleanup(self.server.close)
        trace = TraceConfig()
        trace.on_request_redirect.append(reject_redirect)
        session = ClientSession(trace_configs=[trace])
        self.addAsyncCleanup(session.close)
        # Rewrite only the destination. Keep the actual path, query and HTTP stack.
        proxy = Mock()
        proxy.get = lambda url, **kwargs: session.get(
            self.server.make_url("/" + url.split("/", 3)[3]), **kwargs
        )
        proxy.ws_connect = lambda url, **kwargs: session.ws_connect(
            self.server.make_url("/" + url.split("/", 3)[3]), **kwargs
        )
        self.transport = Transport(proxy)
        self.data = {"host": "192.0.2.1", "port": 8002, "token": "mock"}
        self.redirect = False
        self.received = []
        self.failure = None

    async def info(self, request):
        return web.json_response(
            {"device": {"type": "Samsung SmartTV", "udn": "uuid:stable"}}
        )

    async def control(self, request):
        if self.redirect:
            raise web.HTTPFound("/api/v2/")
        self.received.append(dict(request.query))
        ws = web.WebSocketResponse()
        await ws.prepare(request)
        if self.failure:
            await ws.send_json({"event": self.failure})
            await ws.close()
            return ws
        await ws.send_json({"event": "ms.channel.connect", "data": {"token": "mock"}})
        self.received.append(await ws.receive_json())
        await ws.close()
        return ws

    async def test_handshake(self):
        uid, _ = await self.transport.info(self.data["host"], 8002)
        self.assertEqual(uid, "stable")
        async with self.transport.connect(self.data) as (ws, token):
            self.assertEqual(token, "mock")
            await ws.send_json(key("KEY_UP"))
            await ws.receive()
        self.assertEqual(
            self.received,
            [{"name": "SG9tZUFzc2lzdGFudA==", "token": "mock"}, key("KEY_UP")],
        )

    async def test_no_redirects(self):
        self.redirect = True
        with self.assertRaises(PermissionError):
            async with self.transport.connect(self.data):
                self.fail("redirect followed")

    async def test_transient_handshake(self):
        for event in ("ms.channel.timeOut", "ms.error"):
            self.failure = event
            with self.assertRaises(ConnectionError):
                async with self.transport.connect(self.data):
                    self.fail("unexpected connection")

    async def socket_info(self, request):
        return web.Response(text=self.handshake)

    async def test_encrypted_service(self):
        self.handshake = "session:60:60:websocket,xhr-polling"
        self.assertTrue(await self.transport.encrypted_service(self.data["host"]))
        self.handshake = "<html>unrelated service</html>"
        self.assertFalse(await self.transport.encrypted_service(self.data["host"]))
        self.transport.session.get = Mock(side_effect=ServerDisconnectedError())
        self.assertFalse(await self.transport.encrypted_service(self.data["host"]))
