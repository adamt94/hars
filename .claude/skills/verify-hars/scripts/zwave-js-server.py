"""Loopback Z-Wave JS Server stand-in for the manual setup recipe."""
from aiohttp import web

NODE = 7
CURRENT = {"commandClass": 37, "endpoint": 0, "property": "currentValue"}
TARGET = {**CURRENT, "property": "targetValue"}


async def server(request):
    ws = web.WebSocketResponse()
    await ws.prepare(request)
    await ws.send_json({"type": "version", "homeId": 42, "minSchemaVersion": 1,
                        "maxSchemaVersion": 48, "driverVersion": "15.0.0",
                        "serverVersion": "3.0.0"})
    on = False
    async for frame in ws:
        msg = frame.json()
        cmd = msg["command"]
        print(cmd, flush=True)
        reply = {"type": "result", "messageId": msg["messageId"], "success": True}
        if cmd == "initialize":
            assert msg["schemaVersion"] == 48
            result = {}
        elif cmd == "driver.get_log_config":
            result = {"config": {}}
        elif cmd == "start_listening":
            node = {"nodeId": NODE, "name": "Test plug", "ready": True,
                    "values": [{**v, "value": on} for v in (CURRENT, TARGET)]}
            result = {"state": {"controller": {"homeId": 42}, "nodes": [node]}}
        elif cmd == "node.set_value":
            assert msg["nodeId"] == NODE and msg["valueId"] == TARGET
            on = msg["value"]
            await ws.send_json({"type": "event", "event": {
                "source": "node", "event": "value updated", "nodeId": NODE,
                "args": {**CURRENT, "newValue": on},
            }})
            result = {"result": {"status": 255}}
        else:
            raise ValueError(cmd)
        await ws.send_json({**reply, "result": result})
    return ws


if __name__ == "__main__":
    app = web.Application()
    app.router.add_get("/", server)
    web.run_app(app, host="127.0.0.1", port=18596, shutdown_timeout=0.2)
