"""Exercise pysmartthings 4.0.1 and aiohttp transport against a loopback SmartThings cloud."""

from __future__ import annotations

import asyncio
import json
import unittest

import aiohttp
from aiohttp import web
from aiohttp.test_utils import TestServer
from smartthings_plugin import LiveBackend, Plugin, reject_redirect
from yarl import URL


class SmartThingsProtocolTests(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self) -> None:
        self.commands: list[dict] = []
        self.deleted_subs: list[str] = []
        self.sse_queue: asyncio.Queue[str | None] = asyncio.Queue()
        self.redirect_target: str | None = None

        app = web.Application()
        app.router.add_post("/oauth/token", self.handle_oauth)
        app.router.add_get("/v1/locations", self.handle_locations)
        app.router.add_get("/v1/locations/{loc}/rooms", self.handle_rooms)
        app.router.add_get("/v1/devices", self.handle_devices)
        app.router.add_get("/v1/devices/{did}/status", self.handle_status)
        app.router.add_get("/v1/devices/{did}/health", self.handle_health)
        app.router.add_get("/v1/scenes", self.handle_scenes)
        app.router.add_post("/v1/devices/{did}/commands", self.handle_command)
        app.router.add_post("/subscriptions", self.handle_create_sub)
        app.router.add_delete("/subscriptions/{sub_id}", self.handle_delete_sub)
        app.router.add_get("/sse", self.handle_sse)

        self.server = TestServer(app)
        await self.server.start_server()
        self.addAsyncCleanup(self.server.close)

        trace = aiohttp.TraceConfig()
        trace.on_request_redirect.append(reject_redirect)
        self.raw_session = aiohttp.ClientSession(
            cookie_jar=aiohttp.DummyCookieJar(), trace_configs=[trace]
        )
        self.addAsyncCleanup(self.raw_session.close)

        server = self.server
        raw = self.raw_session

        class LoopbackProxy:
            def _rewrite(self, url):
                u = URL(str(url))
                path = u.path
                if path.startswith("/v1/") or path.startswith("/subscriptions") or path in ("/oauth/token", "/sse"):
                    base = server.make_url(path)
                    return base.with_query(u.query)
                return url

            def request(self, method, url, **kwargs):
                return raw.request(method, self._rewrite(url), **kwargs)

            def post(self, url, **kwargs):
                return raw.post(self._rewrite(url), **kwargs)

            def get(self, url, **kwargs):
                return raw.get(self._rewrite(url), **kwargs)

        self.proxy = LoopbackProxy()
        self.backend = LiveBackend(
            self.proxy, token_url=str(self.server.make_url("/oauth/token"))
        )

    async def handle_oauth(self, request: web.Request) -> web.Response:
        auth = aiohttp.BasicAuth.decode(request.headers["Authorization"])
        form = await request.post()
        if auth.login != "cid" or auth.password != "csec" or form.get("refresh_token") != "ref-ok":
            return web.json_response({"error": "invalid_grant"}, status=401)
        return web.json_response(
            {
                "access_token": "tok-live",
                "refresh_token": "ref-rotated",
                "expires_in": 3600,
            }
        )

    async def handle_locations(self, request: web.Request) -> web.Response:
        if self.redirect_target:
            raise web.HTTPFound(self.redirect_target)
        if request.headers.get("Authorization") != "Bearer tok-live":
            return web.Response(status=401, text="Unauthorized")
        return web.json_response(
            {"items": [{"locationId": "loc-1", "name": "Home"}], "_links": {}}
        )

    async def handle_rooms(self, request: web.Request) -> web.Response:
        return web.json_response(
            {
                "items": [
                    {"locationId": "loc-1", "roomId": "room-1", "name": "Kitchen"}
                ],
                "_links": {},
            }
        )

    async def handle_devices(self, request: web.Request) -> web.Response:
        return web.json_response(
            {
                "items": [
                    {
                        "deviceId": "plug-1",
                        "name": "plug",
                        "label": "Coffee Plug",
                        "manufacturerName": "Samsung",
                        "presentationId": "ST-PLUG",
                        "locationId": "loc-1",
                        "roomId": "room-1",
                        "components": [
                            {
                                "id": "main",
                                "label": "main",
                                "capabilities": [{"id": "switch", "version": 1}],
                                "categories": [
                                    {"name": "SmartPlug", "categoryType": "manufacturer"}
                                ],
                            }
                        ],
                        "createTime": "2026-01-01T00:00:00Z",
                        "type": "VIPER",
                    }
                ],
                "_links": {},
            }
        )

    async def handle_status(self, request: web.Request) -> web.Response:
        return web.json_response(
            {
                "components": {
                    "main": {
                        "switch": {
                            "switch": {
                                "value": "off",
                                "timestamp": "2026-06-01T00:00:00Z",
                            }
                        }
                    }
                }
            }
        )

    async def handle_health(self, request: web.Request) -> web.Response:
        return web.json_response(
            {
                "deviceId": "plug-1",
                "state": "ONLINE",
                "lastUpdatedDate": "2026-06-01T00:00:00Z",
            }
        )

    async def handle_scenes(self, request: web.Request) -> web.Response:
        return web.json_response({"items": [], "_links": {}})

    async def handle_command(self, request: web.Request) -> web.Response:
        body = await request.json()
        self.commands.append(body)
        return web.json_response({"results": [{"id": "cmd-1", "status": "ACCEPTED"}]})

    async def handle_create_sub(self, request: web.Request) -> web.Response:
        return web.json_response(
            {
                "subscriptionId": "sub-live",
                "registrationUrl": str(self.server.make_url("/sse")),
                "name": "ha",
                "version": 1,
                "subscriptionFilters": [],
            }
        )

    async def handle_delete_sub(self, request: web.Request) -> web.Response:
        self.deleted_subs.append(request.match_info["sub_id"])
        return web.json_response({})

    async def handle_sse(self, request: web.Request) -> web.StreamResponse:
        resp = web.StreamResponse(
            status=200, headers={"Content-Type": "text/event-stream"}
        )
        await resp.prepare(request)
        while True:
            chunk = await self.sse_queue.get()
            if chunk is None:
                break
            await resp.write(chunk.encode("utf-8"))
        return resp

    async def test_live_oauth_sse_push_command_and_unload(self) -> None:
        out: list[dict] = []
        host = Plugin(self.backend, lambda **m: out.append(m))
        self.addAsyncCleanup(host.close)

        await host.handle(
            "entry.setup",
            {
                "entry_id": "e1",
                "title": "Home",
                "data": {
                    "location_id": "loc-1",
                    "client_id": "cid",
                    "client_secret": "csec",
                    "token": {
                        "access_token": "stale",
                        "refresh_token": "ref-ok",
                        "expires_at": 1.0,
                        "installed_app_id": "app-1",
                    },
                },
                "options": {},
            },
        )
        for _ in range(30):
            if any(
                m["method"] == "entry.status" and m["params"]["state"] == "loaded"
                for m in out
            ):
                break
            await asyncio.sleep(0.02)

        states = [m["params"] for m in out if m["method"] == "state.set"]
        self.assertEqual(states[-1]["state"], "off")

        # Push SSE DEVICE_EVENT through real pysmartthings SSE parser
        sse_event = json.dumps(
            {
                "eventTime": 1767000000000,
                "eventType": "DEVICE_EVENT",
                "deviceEvent": {
                    "eventId": "ev-1",
                    "locationId": "loc-1",
                    "ownerId": "own-1",
                    "ownerType": "LOCATION",
                    "deviceId": "plug-1",
                    "componentId": "main",
                    "capability": "switch",
                    "attribute": "switch",
                    "value": "on",
                    "valueType": "string",
                    "stateChange": True,
                    "data": {},
                    "subscriptionName": "sub-live",
                },
            }
        )
        await self.sse_queue.put(f"event: DEVICE_EVENT\ndata: {sse_event}\n\n")
        for _ in range(30):
            if any(
                m["method"] == "state.set" and m["params"]["state"] == "on"
                for m in out
            ):
                break
            await asyncio.sleep(0.02)
        self.assertEqual(
            [m["params"] for m in out if m["method"] == "state.set"][-1]["state"],
            "on",
        )

        # Service call executes real pysmartthings POST /v1/devices/plug-1/commands
        await host.handle(
            "entity.call",
            {
                "entry_id": "e1",
                "unique_id": "switch:plug-1_main_switch_switch_switch",
                "service": "turn_off",
                "data": {},
            },
        )
        self.assertEqual(
            self.commands,
            [{"commands": [{"component": "main", "capability": "switch", "command": "off"}]}],
        )

        await self.sse_queue.put(None)
        await host.handle("entry.unload", {"entry_id": "e1"})
        self.assertIn("sub-live", self.deleted_subs)

    async def test_rejects_cross_host_redirect(self) -> None:
        self.redirect_target = "http://evil.example.invalid/steal"
        with self.assertRaises(PermissionError):
            await self.raw_session.get(
                self.server.make_url("/v1/locations"),
                headers={"Authorization": "Bearer tok-live"},
            )


if __name__ == "__main__":
    unittest.main()
