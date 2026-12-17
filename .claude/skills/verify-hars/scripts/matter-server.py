"""Loopback Matter Server for verify-hars. Requires aiohttp."""
from aiohttp import web

attributes = {"0/40/5": "Test plug", "1/29/0": [{"0": 266, "1": 1}],
              "1/6/0": False, "1/1026/0": 2150}


async def serve(request):
    ws = web.WebSocketResponse()
    await ws.prepare(request)
    await ws.send_json({"schema_version": 11, "min_supported_schema_version": 9,
                        "compressed_fabric_id": 42, "fabric_id": 1, "sdk_version": "test",
                        "wifi_credentials_set": False, "thread_credentials_set": False,
                        "bluetooth_enabled": False})
    async for message in ws:
        call = message.json()
        reply = {"message_id": call["message_id"]}
        if call["command"] == "start_listening":
            reply["result"] = [{"node_id": 7, "available": True, "attributes": attributes}]
        elif call["command"] == "device_command":
            args = call["args"]
            assert (args["node_id"], args["endpoint_id"], args["cluster_id"]) == (7, 1, 6)
            assert args["command_name"] in ("On", "Off")
            attributes["1/6/0"] = args["command_name"] == "On"
            print(args["command_name"], flush=True)
            await ws.send_json({"event": "attribute_updated", "data": [7, "1/6/0", attributes["1/6/0"]]})
            reply["result"] = None
        await ws.send_json(reply)
    return ws


app = web.Application()
app.router.add_get("/ws", serve)
web.run_app(app, host="127.0.0.1", port=18595)
