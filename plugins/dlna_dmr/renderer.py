"""UPnP requests and per-renderer event listener."""

import asyncio
import ipaddress
from contextlib import asynccontextmanager

import aiohttp
from aiohttp import web
from async_upnp_client.client import UpnpRequester
from async_upnp_client.client_factory import UpnpFactory
from async_upnp_client.const import HttpRequest, HttpResponse
from async_upnp_client.event_handler import UpnpEventHandler
from async_upnp_client.exceptions import UpnpConnectionError, UpnpResponseError
from async_upnp_client.profiles.dlna import DmrDevice
from async_upnp_client.profiles.profile import find_device_of_type
from async_upnp_client.utils import async_get_local_ip
from yarl import URL

LAN = tuple(
    map(ipaddress.ip_network, ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"))
)


def renderer_host(url):
    parsed = URL(url)
    if (
        parsed.scheme not in ("http", "https")
        or parsed.user is not None
        or not parsed.port
    ):
        raise ValueError
    ip = ipaddress.IPv4Address(parsed.raw_host)
    if not any(ip in net for net in LAN):
        raise ValueError
    return str(ip)


class Requester(UpnpRequester):
    def __init__(self, session, host):
        self.session = session
        self.host = host

    async def async_http_request(self, request):
        # Description XML supplies service, control and event URLs.
        try:
            if renderer_host(request.url) != self.host:
                raise ValueError
            async with (
                asyncio.timeout(6),
                self.session.request(
                    request.method,
                    request.url,
                    headers=request.headers,
                    data=request.body,
                    allow_redirects=False,
                    ssl=False,
                ) as response,
            ):
                body = bytearray()
                async for part in response.content.iter_chunked(16384):
                    body.extend(part)
                    if len(body) > 1024 * 1024:
                        raise ValueError
                return HttpResponse(
                    response.status,
                    response.headers,
                    body.decode(response.charset or "utf-8", errors="replace"),
                )
        except (ValueError, LookupError, OSError, aiohttp.ClientError) as exc:
            raise UpnpConnectionError("Renderer request failed") from exc


class Events(UpnpEventHandler):
    # The pinned library renews 60 seconds early. A short lease would
    # otherwise cause immediate resubscription in a tight loop.
    async def checked(self, subscription):
        sid, timeout = await subscription
        if timeout.total_seconds() < 70:
            await self.async_unsubscribe(sid)
            raise UpnpResponseError(status=412, headers={})
        return sid, timeout

    async def async_subscribe(self, *args, **kwargs):
        return await self.checked(super().async_subscribe(*args, **kwargs))

    async def async_resubscribe(self, *args, **kwargs):
        return await self.checked(super().async_resubscribe(*args, **kwargs))


class Listener:
    def __init__(self, requester):
        self.host = requester.host
        self.events = Events(self, requester)

    async def notify(self, req):
        if req.remote != self.host:
            raise web.HTTPForbidden
        async with asyncio.timeout(5):
            body = await req.text()
        # The library buffers early NOTIFYs before SUBSCRIBE returns.
        sid = req.headers.get("SID")
        if not self.events.service_for_sid(sid) and len(self.events._backlog) >= 8:
            raise web.HTTPPreconditionFailed
        status = await self.events.handle_notify(
            HttpRequest("NOTIFY", self.callback_url, req.headers, body)
        )
        return web.Response(status=status)

    @asynccontextmanager
    async def listen(self, url, options):
        _, local = await async_get_local_ip(url)
        app = web.Application(client_max_size=256 * 1024)
        app.router.add_route("NOTIFY", "/{path:.*}", self.notify)
        runner = web.AppRunner(app, access_log=None, shutdown_timeout=2)
        await runner.setup()
        try:
            site = web.TCPSite(runner, local, options.get("listen_port") or 0)
            await site.start()
            port = runner.addresses[0][1]
            self.callback_url = (
                options.get("callback_url_override") or f"http://{local}:{port}/notify"
            )
            yield self.events
        finally:
            await runner.cleanup()


class Backend:
    def __init__(self, session):
        self.session = session

    async def describe(self, url):
        requester = Requester(self.session, renderer_host(url))
        async with asyncio.timeout(15):
            root = await UpnpFactory(requester, non_strict=True).async_create_device(
                url
            )
        if not DmrDevice.is_profile_device(root):
            return None
        return find_device_of_type(root, DmrDevice.DEVICE_TYPES)

    @asynccontextmanager
    async def connect(self, device, url, options):
        listener = Listener(device.requester)
        async with listener.listen(url, options) as handler:
            dmr = DmrDevice(device, handler)
            try:
                try:
                    await dmr.async_subscribe_services(auto_resubscribe=True)
                except UpnpResponseError:
                    # Rejected subscriptions fall back to HA's polling interval.
                    pass
                yield dmr
            finally:
                dmr.on_event = None
                await dmr.async_unsubscribe_services()
