"""Exercise the pinned client with a loopback-only renderer."""

import ipaddress
import unittest
from unittest.mock import patch

import aiohttp
import renderer
from aiohttp import web
from aiohttp.test_utils import TestServer
from async_upnp_client.const import HttpRequest
from async_upnp_client.exceptions import UpnpConnectionError
from dlna_dmr_plugin import snapshot

SERVICES = ("AVTransport", "RenderingControl", "ConnectionManager")
DEVICE = (
    """<root xmlns="urn:schemas-upnp-org:device-1-0"><device>
<deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>
<friendlyName>Den</friendlyName><manufacturer>Example</manufacturer><modelName>Demo</modelName><UDN>uuid:demo</UDN>
<serviceList>"""
    + "".join(
        f"""<service>
<serviceType>urn:schemas-upnp-org:service:{name}:1</serviceType>
<serviceId>urn:upnp-org:serviceId:{name}</serviceId><SCPDURL>/{name}</SCPDURL>
<controlURL>/control</controlURL><eventSubURL>/events/{name}</eventSubURL></service>"""
        for name in SERVICES
    )
    + "</serviceList></device></root>"
)
SCPD = """<scpd xmlns="urn:schemas-upnp-org:service-1-0">
<actionList><action><name>Stop</name><argumentList><argument><name>InstanceID</name>
<direction>in</direction><relatedStateVariable>InstanceID</relatedStateVariable>
</argument></argumentList></action></actionList>
<serviceStateTable><stateVariable sendEvents="yes"><name>TransportState</name><dataType>string</dataType></stateVariable>
<stateVariable sendEvents="no"><name>InstanceID</name><dataType>ui4</dataType></stateVariable></serviceStateTable></scpd>"""
STOP = """<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body>
<u:StopResponse xmlns:u="urn:schemas-upnp-org:service:AVTransport:1"/></s:Body></s:Envelope>"""
EVENT = """<e:propertyset xmlns:e="urn:schemas-upnp-org:event-1-0"><e:property>
<TransportState>PLAYING</TransportState></e:property></e:propertyset>"""


class Protocol(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        app = web.Application()
        app.router.add_route("*", "/{path:.*}", self.handle)
        self.server = TestServer(app)
        await self.server.start_server()
        self.addAsyncCleanup(self.server.close)
        self.session = aiohttp.ClientSession()
        self.addAsyncCleanup(self.session.close)
        self.url = str(self.server.make_url("/description.xml"))
        self.backend = renderer.Backend(self.session)
        self.removed = []
        self.reject = False
        self.lease = "Second-900"

    async def handle(self, req):
        if req.method == "GET":
            if req.path == "/second.xml":
                return web.Response(
                    text=DEVICE.replace("uuid:demo", "uuid:second").replace(
                        "/events/", "/second/"
                    )
                )
            return web.Response(text=DEVICE if req.path == "/description.xml" else SCPD)
        if req.method == "SUBSCRIBE":
            if self.reject:
                return web.Response(status=412)
            self.callback = req.headers["CALLBACK"].strip("<>")
            return web.Response(
                headers={
                    "SID": "uuid:" + req.path.removeprefix("/events/").lstrip("/"),
                    "TIMEOUT": self.lease,
                }
            )
        if req.method == "UNSUBSCRIBE":
            self.removed.append(req.headers["SID"])
            return web.Response()
        self.soap = await req.text()
        return web.Response(text=STOP)

    async def test_push_control_unload(self):
        with patch.object(renderer, "LAN", (ipaddress.ip_network("127.0.0.0/8"),)):
            dev = await self.backend.describe(self.url)
            self.assertEqual(dev.udn, "uuid:demo")
            async with self.backend.connect(dev, self.url, {}) as d:
                self.assertTrue(d.is_subscribed)
                events = []
                d.on_event = lambda _, variables: events.extend(variables)
                async with self.session.request(
                    "NOTIFY",
                    self.callback,
                    data=EVENT,
                    headers={
                        "NT": "upnp:event",
                        "NTS": "upnp:propchange",
                        "SID": "uuid:AVTransport",
                        "SEQ": "0",
                    },
                ) as res:
                    self.assertEqual(res.status, 200)
                self.assertEqual(events[0].value, "PLAYING")
                self.assertEqual(d.transport_state.value, "PLAYING")
                self.assertEqual(snapshot(d)[1], "playing")
                await d.async_stop()
                self.assertIn("<InstanceID>0</InstanceID>", self.soap)
            self.assertIn("uuid:AVTransport", self.removed)

    async def test_subscription_rejected(self):
        self.reject = True
        with patch.object(renderer, "LAN", (ipaddress.ip_network("127.0.0.0/8"),)):
            dev = await self.backend.describe(self.url)
            async with self.backend.connect(dev, self.url, {}) as d:
                self.assertFalse(d.is_subscribed)
                await d.async_update()

    async def test_host_scope(self):
        for url in (
            self.url,
            "http://169.254.169.254/",
            "http://example.invalid/",
            "file:///tmp/file",
            "http://user@192.168.0.1/",
        ):
            with self.assertRaises(ValueError):
                renderer.renderer_host(url)
        req = renderer.Requester(None, "192.168.1.1")
        with self.assertRaises(UpnpConnectionError):
            await req.async_http_request(
                HttpRequest("GET", "http://192.168.1.2/", {}, None)
            )

    async def test_short_lease_falls_back_without_busy_loop(self):
        self.lease = "Second-60"
        with patch.object(renderer, "LAN", (ipaddress.ip_network("127.0.0.0/8"),)):
            dev = await self.backend.describe(self.url)
            async with self.backend.connect(dev, self.url, {}) as d:
                self.assertFalse(d.is_subscribed)
                self.assertEqual(len(self.removed), 1)

    async def test_shared_listener(self):
        from aiohttp.test_utils import unused_port

        options = {"listen_port": unused_port()}
        req = renderer.Requester(self.session, "127.0.0.1")
        async with self.backend.listen(req, self.url, options) as first:
            async with self.backend.listen(req, self.url, options) as second:
                self.assertEqual(len(self.backend.listeners), 1)
                self.assertNotEqual(first.callback_url, second.callback_url)
                async with self.session.request(
                    "NOTIFY",
                    second.callback_url,
                    headers={
                        "NT": "upnp:event",
                        "NTS": "upnp:propchange",
                        "SID": "uuid:second",
                        "SEQ": "0",
                    },
                    data=EVENT,
                ) as res:
                    self.assertEqual(res.status, 200)
                self.assertIn("uuid:second", second._backlog)
                self.assertFalse(first._backlog)
            async with self.session.request("NOTIFY", second.callback_url) as res:
                self.assertEqual(res.status, 403)
            self.assertEqual(len(self.backend.listeners), 1)
        self.assertFalse(self.backend.listeners)

    async def test_stop_fault_continues(self):
        from unittest.mock import AsyncMock

        from dlna_dmr_plugin import play_media

        with patch.object(renderer, "LAN", (ipaddress.ip_network("127.0.0.0/8"),)):
            dev = await self.backend.describe(self.url)
            async with self.backend.connect(dev, self.url, {}) as d:
                d.async_stop = AsyncMock(
                    side_effect=renderer.UpnpResponseError(status=500, headers={})
                )
                d.async_set_transport_uri = AsyncMock()
                d.async_wait_for_can_play = AsyncMock()
                d.async_play = AsyncMock()
                await play_media(
                    d,
                    {
                        "media_content_id": "http://media.invalid/song.mp3",
                        "media_content_type": "music",
                    },
                )
                d.async_stop.assert_awaited_once()
                d.async_set_transport_uri.assert_awaited_once()
                d.async_play.assert_awaited_once()

    async def test_connection_retry(self):
        from unittest.mock import AsyncMock

        req = renderer.Requester(self.session, "192.168.1.1")
        request = HttpRequest("POST", "http://192.168.1.1/control", {}, None)
        req.request_once = AsyncMock(
            side_effect=[aiohttp.ServerDisconnectedError(), "ok"]
        )
        self.assertEqual(await req.async_http_request(request), "ok")
        self.assertEqual(req.request_once.await_count, 2)
        req.request_once = AsyncMock(side_effect=aiohttp.ServerDisconnectedError())
        with self.assertRaises(UpnpConnectionError):
            await req.async_http_request(request)
        self.assertEqual(req.request_once.await_count, 3)

    async def test_same_ip_shared_override(self):
        from aiohttp.test_utils import unused_port

        port = unused_port()
        callback = f"http://127.0.0.1:{port}/shared?renderer=pair"
        options = {"listen_port": port, "callback_url_override": callback}

        async def push(sid, state):
            async with self.session.request(
                "NOTIFY",
                callback,
                headers={
                    "NT": "upnp:event",
                    "NTS": "upnp:propchange",
                    "SID": sid,
                    "SEQ": "0",
                },
                data=EVENT.replace("PLAYING", state),
            ) as response:
                self.assertEqual(response.status, 200)

        with patch.object(renderer, "LAN", (ipaddress.ip_network("127.0.0.0/8"),)):
            other = str(self.server.make_url("/second.xml"))
            dev1 = await self.backend.describe(self.url)
            dev2 = await self.backend.describe(other)
            self.assertNotEqual(dev1.udn, dev2.udn)
            async with self.backend.connect(dev1, self.url, options) as first:
                async with self.backend.connect(dev2, other, options) as second:
                    await push("uuid:AVTransport", "PLAYING")
                    await push("uuid:second/AVTransport", "PAUSED_PLAYBACK")
                    self.assertEqual(snapshot(first)[1], "playing")
                    self.assertEqual(snapshot(second)[1], "paused")
                self.assertIn("uuid:second/AVTransport", self.removed)
                self.assertNotIn("uuid:AVTransport", self.removed)
                await push("uuid:AVTransport", "STOPPED")
                self.assertEqual(snapshot(first)[1], "idle")
            self.assertFalse(self.backend.listeners)
