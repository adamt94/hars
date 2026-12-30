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
                msg.get("method") == "state.set"
                and msg["params"]["state"] == "on"
                and msg["params"]["unique_id"].endswith(key)
            ):
                pushed.set()

        def handle(request):
            requests.append(request)
            if len(requests) == 1:
                return httpx.Response(401, json={"error": {"key": "invalid"}})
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
                data = {
                    "status": [
                        {"key": key, "value": False},
                        {
                            "key": "BSH.Common.Status.OperationState",
                            "value": "BSH.Common.EnumType.OperationState.Run",
                        },
                    ]
                }
            elif request.url.path == "/api/homeappliances/demo/programs":
                data = {
                    "programs": [],
                    "active": {
                        "key": "LaundryCare.Washer.Program.Cotton",
                        "options": [
                            {"key": "BSH.Common.Option.ProgramProgress", "value": 37}
                        ],
                    },
                }
            elif request.url.path == "/api/homeappliances/demo/commands":
                data = {"commands": [{"key": "BSH.Common.Command.PauseProgram"}]}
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
            self.data["token"]["expires_at"] = 4102444800
            account = Account("entry", emit)
            account.setup_id = 42
            worker = asyncio.create_task(account.run(http, self.directory, self.data))
            try:
                await asyncio.wait_for(pushed.wait(), timeout=2)
                self.assertEqual(
                    account.states["demo-BSH.Common.Command.PauseProgram"], "unknown"
                )
                restarted = OAuth(http, self.directory, "entry", self.data)
                self.assertEqual(await restarted.async_get_access_token(), "new")
                self.assertEqual(restarted.token["refresh_token"], "next")
                self.assertEqual(restarted.path.stat().st_mode & 0o777, 0o600)
            finally:
                worker.cancel()
                await asyncio.gather(worker, return_exceptions=True)
        self.assertEqual(
            [
                m["params"]["state"]
                for m in messages
                if m.get("method") == "state.set"
                and m["params"]["unique_id"] == "demo-BSH.Common.Option.ProgramProgress"
            ],
            ["37"],
        )
        ack = messages.index({"id": 42, "result": {}})
        self.assertEqual(messages[ack - 1]["params"]["state"], "loaded")
        self.assertTrue(any(m["method"] == "state.set" for m in messages[:ack]))
        self.assertGreaterEqual(len(requests), 5)
        self.assertEqual(
            parse_qs(requests[1].content.decode())["refresh_token"], ["seed"]
        )
        for req in requests[2:]:
            self.assertEqual(req.headers["authorization"], "Bearer new")

    async def test_button_requests_match_ha(self):
        from types import SimpleNamespace as NS

        from aiohomeconnect.client import Client

        vectors = json.loads(
            (
                Path(__file__).resolve().parents[2]
                / "scripts/vectors/home_connect_buttons.json"
            ).read_text()
        )
        messages = []
        requests = []

        def handle(req):
            requests.append(req)
            return httpx.Response(204)

        account = Account("entry", lambda **msg: messages.append(msg))
        account.devices["demo"] = NS(connected=True)
        account.states = {row[0]: "unknown" for row in vectors}
        account.buttons["demo"] = {row[0].removeprefix("demo-") for row in vectors}
        self.data["token"]["expires_at"] = 4102444800
        async with httpx.AsyncClient(transport=httpx.MockTransport(handle)) as http:
            account.client = Client(OAuth(http, self.directory, "entry", self.data))
            for i, (uid, method, args, kwargs) in enumerate(vectors):
                account.dispatch(
                    i, {"domain": "button", "service": "press", "unique_id": uid}
                )
                await asyncio.gather(*account.calls)
                self.assertEqual(messages[-1], {"id": i, "result": {}})
                req = requests[i]
                base = f"/api/homeappliances/{args[0]}"
                if method == "stop_program":
                    self.assertEqual(
                        (req.method, req.url.path),
                        ("DELETE", base + "/programs/active"),
                    )
                else:
                    key = kwargs["command_key"]
                    self.assertEqual(
                        (req.method, req.url.path), ("PUT", base + "/commands/" + key)
                    )
                    self.assertEqual(
                        json.loads(req.content),
                        {"data": {"key": key, "value": kwargs["value"]}},
                    )
            self.assertEqual(len(requests), len(vectors))

    async def test_unauthorized_press_is_not_replayed(self):
        from aiohomeconnect.client import Client
        from aiohomeconnect.model.error import UnauthorizedError

        calls = []
        sent, release = asyncio.Event(), asyncio.Event()

        async def handle(request):
            if request.method == "DELETE":
                calls.append(request.method)
                sent.set()
                await release.wait()
                return httpx.Response(401, json={"error": {"key": "invalid"}})
            return httpx.Response(
                200,
                json={
                    "access_token": "new",
                    "refresh_token": "next",
                    "expires_in": 3600,
                },
            )

        self.data["token"]["expires_at"] = 4102444800
        async with httpx.AsyncClient(transport=httpx.MockTransport(handle)) as http:
            auth = OAuth(http, self.directory, "entry", self.data)
            pending = asyncio.create_task(Client(auth).stop_program("demo"))
            await asyncio.wait_for(sent.wait(), timeout=2)
            auth.token["expires_at"] = 0
            self.assertEqual(await auth.async_get_access_token(), "new")
            release.set()
            with self.assertRaises(UnauthorizedError):
                await pending
            self.assertGreater(auth.token["expires_at"], 0)
            self.assertEqual(auth.token, json.loads(auth.path.read_text()))
            # The same response for the current token must expire it.
            with self.assertRaises(UnauthorizedError):
                await Client(auth).stop_program("demo")
            self.assertEqual(auth.token["expires_at"], 0)
        self.assertEqual(calls, ["DELETE", "DELETE"])

    async def test_depair_after_interrupted_discovery(self):
        from types import SimpleNamespace as NS
        from unittest.mock import AsyncMock

        from aiohomeconnect.model.error import UnauthorizedError

        account = Account("entry", lambda **msg: None)
        client = NS(
            get_status=AsyncMock(
                side_effect=UnauthorizedError.from_dict({"key": "invalid"})
            )
        )
        appliance = NS(
            ha_id="demo",
            brand="Demo",
            vib="Model",
            name="Washer",
            type="Washer",
            connected=True,
        )
        with self.assertRaises(UnauthorizedError):
            await account.discover(client, appliance)
        await account.event(client, NS(type="DEPAIRED", ha_id="demo"))
        self.assertNotIn("demo", account.devices)

    async def test_reconnect_after_program_ends_offline(self):
        from types import SimpleNamespace as NS
        from unittest.mock import AsyncMock

        from aiohomeconnect.model.error import HomeConnectRequestError
        from home_connect_plugin import OPERATION, PROGRESS

        messages = []
        account = Account("entry", lambda **m: messages.append(m))
        account.status["demo"] = {OPERATION: "run", PROGRESS: "37"}
        appliance = NS(
            ha_id="demo",
            brand="Demo",
            vib="Model",
            name="Washer",
            type="Washer",
            connected=True,
        )
        client = NS(
            get_available_commands=AsyncMock(return_value=NS(commands=[])),
            get_status=AsyncMock(
                return_value=NS(
                    status=[
                        NS(
                            key=OPERATION,
                            value="BSH.Common.EnumType.OperationState.Ready",
                        )
                    ]
                )
            ),
            get_all_programs=AsyncMock(side_effect=HomeConnectRequestError("standby")),
        )
        await account.discover(client, appliance)
        self.assertEqual(account.states["demo-" + OPERATION], "ready")
        self.assertEqual(account.states["demo-" + PROGRESS], "unavailable")
        states = [m["params"]["state"] for m in messages if m["method"] == "state.set"]
        self.assertNotIn("run", states)
        self.assertNotIn("37", states)

    async def test_offline_status_does_not_block_other_appliances(self):
        from types import SimpleNamespace as NS
        from unittest.mock import AsyncMock

        from aiohomeconnect.model.error import HomeConnectRequestError

        key = "BSH.Common.Status.RemoteControlActive"

        async def events():
            yield NS(type="DISCONNECTED", ha_id="first")
            yield NS(type="CONNECTED", ha_id="first")
            yield NS(type="PAIRED", ha_id="third")
            yield NS(type="DISCONNECTED", ha_id="second")
            raise asyncio.CancelledError

        appliances = [
            NS(
                ha_id=aid,
                name=aid,
                type="FridgeFreezer",
                brand="Brand",
                vib="Model",
                connected=True,
            )
            for aid in ("first", "second")
        ]
        client = NS(
            get_home_appliances=AsyncMock(return_value=NS(homeappliances=appliances)),
            get_specific_appliance=AsyncMock(
                side_effect=[
                    NS(
                        ha_id="first",
                        name="first",
                        type="FridgeFreezer",
                        brand="Brand",
                        vib="Model",
                        connected=True,
                    ),
                    HomeConnectRequestError("offline"),
                ]
            ),
            get_available_commands=AsyncMock(return_value=NS(commands=[])),
            get_status=AsyncMock(
                side_effect=[
                    NS(status=[NS(key=key, value=True)]),
                    HomeConnectRequestError("offline"),
                    HomeConnectRequestError("offline"),
                ]
            ),
            stream_all_events=events,
        )
        account = Account("entry", lambda **m: None)
        with self.assertRaises(asyncio.CancelledError):
            await account.monitor(client)
        self.assertEqual(account.states["first-BSH.Common.Appliance.Connected"], "on")
        self.assertEqual(account.states[f"first-{key}"], "on")
        self.assertFalse(account.devices["second"].connected)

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
                return
            if len(delays) == 0:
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
        self.assertEqual(delays, [10, 20, 0])

    async def test_missing_oauth_credentials_report_setup_error(self):
        messages = []
        account = Account("entry", lambda **m: messages.append(m))
        account.setup_id = 1
        await account.run(None, self.directory, {})
        self.assertEqual(messages[-2]["params"]["state"], "setup_error")
        self.assertEqual(messages[-1], {"id": 1, "result": {}})

    async def test_cancel_during_token_rotation(self):
        consumed, release = asyncio.Event(), asyncio.Event()
        requests = []

        async def handle(req):
            requests.append(req)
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
            second = asyncio.create_task(auth.async_get_access_token())
            task.cancel()
            release.set()
            with self.assertRaises(asyncio.CancelledError):
                await task
            self.assertEqual(await second, "new")
            self.assertEqual(len(requests), 1)
            self.assertEqual(
                OAuth(http, self.directory, "entry", self.data).token["refresh_token"],
                "next",
            )

    async def test_stopped_refresh_failure_cannot_set_replacement_status(self):
        consumed, release = asyncio.Event(), asyncio.Event()
        messages = []

        async def handle(req):
            consumed.set()
            await release.wait()
            return httpx.Response(401)

        async with httpx.AsyncClient(transport=httpx.MockTransport(handle)) as http:
            account = Account("entry", lambda **msg: messages.append(msg))
            task = asyncio.create_task(account.run(http, self.directory, self.data))
            await consumed.wait()
            task.cancel()
            release.set()
            with self.assertRaises(asyncio.CancelledError):
                await task
            self.assertEqual(messages, [])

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
