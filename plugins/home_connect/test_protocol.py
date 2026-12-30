"""Exercise the pinned SDK without opening sockets."""

import asyncio
import json
import tempfile
import unittest
from pathlib import Path
from urllib.parse import parse_qs

import httpx
from home_connect_auth import OAuth
from home_connect_plugin import Account


class ProtocolTests(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.directory = Path(tmp.name)
        (self.directory / "oauth.json").write_text(
            json.dumps({"app": {"client_id": "test"}})
        )
        self.data = {
            "auth_implementation": "app",
            "token": {"access_token": "old", "expires_at": 0, "refresh_token": "seed"},
        }

    async def test_sdk_refresh_discovery_push_and_restart(self):
        key = "BSH.Common.Status.RemoteControlActive"
        requests = []
        pushed = asyncio.Event()
        messages = []

        def emit(**msg):
            messages.append(msg)
            if (
                msg["method"] == "state.set"
                and msg["params"]["state"] == "on"
                and msg["params"]["unique_id"].endswith(key)
            ):
                pushed.set()

        def handle(request):
            requests.append(request)
            if request.url.path == "/security/oauth/token":
                return httpx.Response(
                    200,
                    json={
                        "access_token": "new",
                        "refresh_token": "next",
                        "expires_in": 3600,
                    },
                )
            if request.url.path == "/api/homeappliances":
                data = {
                    "homeappliances": [
                        {
                            "haId": "demo",
                            "name": "Demo",
                            "brand": "Brand",
                            "vib": "Model",
                            "type": "Washer",
                            "enumber": "Test",
                            "connected": True,
                        }
                    ]
                }
            elif request.url.path == "/api/homeappliances/demo/status":
                data = {"status": [{"key": key, "value": False}]}
            elif request.url.path == "/api/homeappliances/events":
                payload = json.dumps(
                    {
                        "items": [
                            {
                                "key": key,
                                "value": True,
                                "timestamp": 1,
                                "level": "info",
                                "handling": "none",
                            }
                        ]
                    }
                )
                return httpx.Response(
                    200,
                    headers={"Content-Type": "text/event-stream"},
                    content=f"id: demo\nevent: STATUS\ndata: {payload}\n\n",
                )
            else:
                raise AssertionError(request.url)
            return httpx.Response(200, json={"data": data})

        async with httpx.AsyncClient(transport=httpx.MockTransport(handle)) as http:
            worker = asyncio.create_task(
                Account("entry", emit).run(http, self.directory, self.data)
            )
            try:
                await asyncio.wait_for(pushed.wait(), timeout=2)
                restarted = OAuth(http, self.directory, "entry", self.data)
                self.assertEqual(await restarted.async_get_access_token(), "new")
                self.assertEqual(restarted.token["refresh_token"], "next")
                self.assertEqual(restarted.path.stat().st_mode & 0o777, 0o600)
            finally:
                worker.cancel()
                await asyncio.gather(worker, return_exceptions=True)
        self.assertEqual(len(requests), 4)
        self.assertEqual(
            parse_qs(requests[0].content.decode())["refresh_token"], ["seed"]
        )
        for req in requests[1:]:
            self.assertEqual(req.headers["authorization"], "Bearer new")

    async def test_offline_status_does_not_block_other_appliances(self):
        from types import SimpleNamespace as NS
        from unittest.mock import AsyncMock

        from aiohomeconnect.model.error import HomeConnectRequestError

        async def events():
            raise asyncio.CancelledError
            yield

        appliances = [
            NS(ha_id=aid, name=aid, brand="Brand", vib="Model", connected=True)
            for aid in ("first", "second")
        ]
        client = NS(
            get_home_appliances=AsyncMock(return_value=NS(homeappliances=appliances)),
            get_status=AsyncMock(
                side_effect=[HomeConnectRequestError("offline"), NS(status=[])]
            ),
            stream_all_events=events,
        )
        account = Account("entry", lambda **m: None)
        with self.assertRaises(asyncio.CancelledError):
            await account.monitor(client)
        self.assertEqual(list(account.devices), ["first", "second"])

    async def test_stream_retry_backoff_and_reset(self):
        from types import SimpleNamespace as NS
        from unittest.mock import AsyncMock, patch

        from aiohomeconnect.model.error import EventStreamInterruptedError

        delays = []

        async def sleep(delay):
            delays.append(delay)
            if len(delays) == 3:
                raise asyncio.CancelledError

        async def events():
            if len(delays) == 2:
                yield NS(ha_id="unknown", type="STATUS")
            raise EventStreamInterruptedError("connection dropped")

        client = NS(
            get_home_appliances=AsyncMock(return_value=NS(homeappliances=[])),
            stream_all_events=events,
        )
        with (
            patch.object(asyncio, "sleep", sleep),
            self.assertRaises(asyncio.CancelledError),
        ):
            await Account("entry", lambda **m: None).monitor(client)
        self.assertEqual(delays, [10, 20, 10])

    async def test_missing_oauth_credentials_report_setup_error(self):
        messages = []
        account = Account("entry", lambda **m: messages.append(m))
        await account.run(None, self.directory, {})
        self.assertEqual(messages[-1]["params"]["state"], "setup_error")

    async def test_cancel_during_token_rotation(self):
        consumed, release = asyncio.Event(), asyncio.Event()

        async def handle(req):
            consumed.set()
            await release.wait()
            return httpx.Response(
                200,
                json={
                    "access_token": "new",
                    "refresh_token": "next",
                    "expires_in": 3600,
                },
            )

        async with httpx.AsyncClient(transport=httpx.MockTransport(handle)) as http:
            auth = OAuth(http, self.directory, "entry", self.data)
            task = asyncio.create_task(auth.async_get_access_token())
            await consumed.wait()
            task.cancel()
            release.set()
            with self.assertRaises(asyncio.CancelledError):
                await task
            self.assertEqual(
                OAuth(http, self.directory, "entry", self.data).token["refresh_token"],
                "next",
            )

    async def test_reject_refresh_redirect(self):
        calls = []

        def handle(req):
            calls.append(req.url.host)
            return httpx.Response(307, headers={"Location": "https://example.invalid/"})

        async with httpx.AsyncClient(
            transport=httpx.MockTransport(handle), follow_redirects=True
        ) as http:
            with self.assertRaises(httpx.HTTPStatusError):
                await OAuth(
                    http, self.directory, "entry", self.data
                ).async_get_access_token()
        self.assertEqual(calls, ["api.home-connect.com"])
