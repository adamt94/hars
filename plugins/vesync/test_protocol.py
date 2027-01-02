"""The real pyvesync against a stand-in for VeSync's cloud on 127.0.0.1.

Install requirements.txt, then run
`python -m unittest discover -s plugins/vesync`.
"""

import asyncio
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import vesync_plugin as plugin
from aiohttp import web

VECTORS = json.loads(
    (Path(__file__).resolve().parents[2] / "scripts/vectors/vesync.json").read_text()
)
LOGIN = {"username": "user@example.com", "password": "fake-password"}


class Cloud:
    def __init__(self):
        self.case = "manual"
        self.sent = []
        self.logins = 0
        self.expired = False

    async def handle(self, request):
        body = await request.json()
        path = request.path
        if path.endswith("authByPWDOrOTM"):
            self.logins += 1
            # pyvesync sends the MD5 of the password.
            if body["password"] == "fake-password":
                raise AssertionError("plain password")
            result = {"accountID": "fake-account", "authorizeCode": "fake-code"}
        elif path.endswith("loginByAuthorizeCode4Vesync"):
            self.expired = False
            result = {
                "accountID": "fake-account",
                "token": "fake-token",
                "countryCode": "GB",
                "acceptLanguage": "en",
                "currentRegion": "EU",
                "bizToken": None,
            }
        elif self.expired:
            return web.json_response({"code": -11001000, "msg": "token expired"})
        elif path.endswith("/devices"):
            device = VECTORS["cases"][self.case]["device"]
            item = {
                "deviceRegion": "EU",
                "isOwner": True,
                "deviceName": device["device_name"],
                "cid": device["cid"],
                "connectionType": "wifi",
                "deviceType": device["device_type"],
                "type": "wifi-air",
                "configModule": "fake-module",
                "uuid": "fake-uuid",
                "macID": "02:00:00:00:00:01",
                "deviceStatus": "on",
                "connectionStatus": "online",
            }
            result = {"total": 1, "pageSize": 100, "pageNo": 1, "list": [item]}
        elif path.endswith("getFirmwareUpdateInfoList"):
            update = {
                "currentVersion": "1.0.1",
                "latestVersion": "1.0.1",
                "releaseNotes": "",
                "pluginName": "mainFw",
                "isMainFw": True,
            }
            result = {
                "cidFwInfoList": [
                    {
                        "deviceName": "Bedroom purifier",
                        "deviceCid": "fake-cid",
                        "code": 0,
                        "msg": None,
                        "firmUpdateInfos": [update],
                    }
                ]
            }
        else:
            payload = body["payload"]
            inner = {}
            if payload["method"] == "getPurifierStatus":
                inner = VECTORS["cases"][self.case]["reply"]
            else:
                self.sent.append([payload["method"], payload["data"]])
            result = {"code": 0, "traceId": "0", "result": inner}
        return web.json_response(
            {"code": 0, "msg": "ok", "traceId": "0", "result": result}
        )


class ProtocolTests(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.cloud = Cloud()
        app = web.Application()
        app.router.add_post("/{path:.*}", self.cloud.handle)
        runner = web.AppRunner(app)
        await runner.setup()
        self.addAsyncCleanup(runner.cleanup)
        site = web.TCPSite(runner, "127.0.0.1", 0)
        await site.start()
        base = "http://127.0.0.1:%d" % site._server.sockets[0].getsockname()[1]
        regions = patch.dict("pyvesync.vesync.REGION_API_MAP", {"US": base, "EU": base})
        regions.start()
        self.addCleanup(regions.stop)

        # Short: a Unix socket path is limited to about 100 bytes.
        folder = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / "run/vesync.sock"
        server = asyncio.create_task(plugin.serve_socket(self.path))
        self.addAsyncCleanup(asyncio.gather, server, return_exceptions=True)
        self.addCleanup(server.cancel)
        while not self.path.exists():
            await asyncio.sleep(0.01)
        self.reader, self.writer = await asyncio.open_unix_connection(self.path)
        self.addCleanup(self.writer.close)
        self.number = 0
        self.notes = []

    async def request(self, method, **params):
        self.number += 1
        frame = {"jsonrpc": "2.0", "id": self.number, "method": method, "params": params}
        self.writer.write(json.dumps(frame).encode() + b"\n")
        async with asyncio.timeout(5):
            while True:
                message = json.loads(await self.reader.readline())
                if message.get("id") == self.number:
                    return message
                self.notes.append((message["method"], message["params"]))

    async def setup(self, data=LOGIN):
        return await self.request("entry.setup", entry_id="entry", data=data)

    async def test_socket_is_private(self):
        self.assertEqual(self.path.stat().st_mode & 0o777, 0o600)

    async def test_login_form(self):
        reply = await self.request(
            "flow.step", flow_id="flow", step_id="user", input=LOGIN
        )
        self.assertEqual(reply["result"]["unique_id"], "fake-account")
        self.assertEqual(reply["result"]["data"], LOGIN)

    async def test_states(self):
        for name in ("manual", "auto", "sleep", "off", "night_light", "particles"):
            with self.subTest(name):
                self.cloud.case = name
                self.notes.clear()
                await self.setup()
                states = {
                    p["unique_id"]: (p["state"], p["attributes"])
                    for method, p in self.notes
                    if method == "state.set"
                }
                self.assertEqual(
                    states,
                    {
                        row["unique_id"]: (row["state"], row["attributes"])
                        for row in VECTORS["cases"][name]["entities"]
                    },
                )
                (device,) = (p for m, p in self.notes if m == "device.upsert")
                self.assertEqual(device["sw_version"], "1.0.1")

    async def test_commands_send_what_home_assistant_sends(self):
        for row in VECTORS["commands"]:
            if row["refused"]:
                continue
            with self.subTest(row=row):
                self.cloud.case = row["case"]
                await self.setup()
                self.cloud.sent.clear()
                reply = await self.request(
                    "entity.call",
                    entry_id="entry",
                    unique_id=row["unique_id"],
                    domain=row["domain"],
                    service=row["service"],
                    data=row["data"],
                )
                self.assertEqual(reply.get("result"), {})
                self.assertEqual(self.cloud.sent, row["requests"])

    async def test_expired_token_is_renewed(self):
        await self.setup()
        self.cloud.expired = True
        reply = await self.request(
            "entity.call",
            entry_id="entry",
            unique_id="fake-cid",
            domain="fan",
            service="turn_off",
        )
        self.assertEqual(reply.get("result"), {})
        self.assertEqual(self.cloud.logins, 2)
        self.assertEqual(self.cloud.sent, [["setSwitch", {"enabled": False, "id": 0}]])


if __name__ == "__main__":
    unittest.main()
