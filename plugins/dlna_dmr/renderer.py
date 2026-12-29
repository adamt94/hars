"""UPnP requests and per-renderer event listener."""

import asyncio
import ipaddress
import secrets
from contextlib import asynccontextmanager

import aiohttp
from aiohttp import web
from async_upnp_client.client import UpnpRequester
from async_upnp_client.client_factory import UpnpFactory
from async_upnp_client.const import HttpRequest, HttpResponse
from async_upnp_client.event_handler import UpnpEventHandler
from async_upnp_client.exceptions import (
    UpnpConnectionError,
    UpnpError,
    UpnpResponseError,
)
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
            for attempt in range(3):
                try:
                    return await self.request_once(request)
                except aiohttp.ClientConnectionError:
                    if attempt == 2:
                        raise
        except (ValueError, LookupError, OSError, aiohttp.ClientError) as exc:
            raise UpnpConnectionError("Renderer request failed") from exc

    async def request_once(self, request):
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


class Renderer(DmrDevice):
    async def stop_before_replace(self):
        # HA tolerates Stop faults such as 701 when already idle.
        try:
            await self.async_stop()
        except UpnpError:
            pass


class Events(UpnpEventHandler):
    def __init__(self, callback, requester):
        super().__init__(callback, requester)
        self.users = 0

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
    def __init__(self):
        self.routes = {}
        app = web.Application(client_max_size=256 * 1024)
        app.router.add_route("NOTIFY", "/{path:.*}", self.notify)
        self.runner = web.AppRunner(app, access_log=None, shutdown_timeout=2)

    async def start(self, local, port):
        await self.runner.setup()
        try:
            await web.TCPSite(self.runner, local, port).start()
            self.port = self.runner.addresses[0][1]
        except BaseException:
            await self.runner.cleanup()
            raise

    async def notify(self, req):
        events = self.routes.get((req.remote, req.path, req.query_string))
        if not events:
            raise web.HTTPForbidden
        async with asyncio.timeout(5):
            body = await req.text()
        sid = req.headers.get("SID")
        if not events.service_for_sid(sid) and len(events._backlog) >= 8:
            raise web.HTTPPreconditionFailed
        status = await events.handle_notify(
            HttpRequest("NOTIFY", events.callback_url, req.headers, body)
        )
        return web.Response(status=status)


class Callback:
    def __init__(self, url):
        self.callback_url = url


class Backend:
    def __init__(self, session):
        self.session = session
        self.listeners = {}
        self.lock = asyncio.Lock()

    @asynccontextmanager
    async def listen(self, requester, url, options):
        _, local = await async_get_local_ip(url)
        port = options.get("listen_port") or 0
        key = (local, port)
        override = options.get("callback_url_override")
        path = URL(override).path if override else "/notify/" + secrets.token_hex(12)
        route = (requester.host, path, URL(override).query_string if override else "")
        async with self.lock:
            listener = self.listeners.get(key)
            if not listener:
                listener = Listener()
                await listener.start(local, port)
                self.listeners[key] = listener
            # Multiple renderers on a single host can advertise the same
            # callback. The UPnP handler dispatches by subscription ID.
            events = listener.routes.get(route)
            if events is None:
                callback = Callback(override or f"http://{local}:{listener.port}{path}")
                events = listener.routes[route] = Events(callback, requester)
            events.users += 1
        try:
            yield events
        finally:
            async with self.lock:
                events.users -= 1
                if not events.users:
                    del listener.routes[route]
                if not listener.routes:
                    del self.listeners[key]
                    await listener.runner.cleanup()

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
        async with self.listen(device.requester, url, options) as handler:
            dmr = Renderer(device, handler)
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
