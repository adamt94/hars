"""Run with shelly.py's environment plus aioesphomeapi==45.3.1.

    .venv-shelly/bin/python -I scripts/vectors/shelly_coiot.py

Exercise HA's Gen1 device library with synthetic datagrams and no sockets.
"""

import asyncio
import json
from importlib.metadata import version
from pathlib import Path
from unittest.mock import AsyncMock, Mock

from aioshelly.block_device.coap import COAP
from aioshelly.common import ConnectionOptions, is_firmware_supported
from homeassistant.components.shelly.config_flow import BlockDevice


OUT = Path(__file__).resolve().parents[2] / "crates/ha-integrations/src/shelly/vectors"
HOST = "192.0.2.1"


async def main():
    assert version("homeassistant") == "2026.6.1"
    assert version("aioshelly") == "13.26.1"
    packets = []
    coap = COAP(packets.append)
    coap.transport = Mock()
    vectors = {}
    for path in ("s", "d"):
        await coap.request(HOST, path)
        vectors[path] = coap.transport.sendto.call_args.args[0].hex()

    mac = "020000ABCDEF"
    device = BlockDevice(coap, Mock(), ConnectionOptions(HOST, device_mac=mac))
    vectors["reports"] = []
    for code, identity, payload in (
        (
            69,
            mac,
            {
                "blk": [{"I": 1, "D": "relay_0"}],
                "sen": [
                    {"I": 112, "L": 1, "D": "output", "T": "S"},
                    {"I": 111, "L": [1, 2], "D": "power", "T": "P"},
                ],
            },
        ),
        (69, mac, {"G": [[0, 112, 1], [0, 111, 1.5]]}),
        (30, mac[-6:], {"G": [[0, 112, 1], [0, 112, 0]]}),
    ):
        option = f"SHSW-PM#{identity}#2".encode()
        # Uri-Path (11), then option 3332 with extended delta and length.
        wire = (
            bytes([0x50, code, 0, 10])
            + b"\xb3cit\xed"
            + (3332 - 11 - 269).to_bytes(2)
            + bytes([len(option) - 13])
            + option
            + b"\xff"
            + json.dumps(payload, separators=(",", ":")).encode()
        )
        coap.datagram_received(wire, (HOST, 5683))
        msg = packets.pop()
        vectors["reports"].append(
            {
                "wire": wire.hex(),
                "id": next(iter(coap.subscriptions)),
                "kind": msg.coap_type.name,
                "payload": msg.payload,
                "values": device.blocks[0].current_values(),
            }
        )
    # Exercise BlockDevice's real HTTP methods with an in-memory transport.
    calls = vectors["http"] = []
    description = {
        "blk": [{"I": 1, "D": "relay_0"}, {"I": 2, "D": "relay_1"}],
        "sen": [
            {"I": 112, "L": 1, "D": "output", "T": "S"},
            {"I": 212, "L": 2, "D": "output", "T": "S"},
            {"I": 111, "L": [1, 2], "D": "power", "T": "P"},
            {"I": 121, "L": 1, "D": "temperature", "T": "T", "U": "F"},
            {"I": 122, "L": 1, "D": "temperature", "T": "T", "U": "C"},
        ],
    }

    async def request(method, url, params, **kwargs):
        calls.append([method, str(url.with_query(params).relative())])
        return Mock(
            json=AsyncMock(return_value=description if url.path == "/cit/d" else {})
        )

    device.aiohttp_session.request = request
    device._shelly = {"auth": False, "fw": "20210302-000000/v1.10", "type": "SHSW-25"}
    await device.update_settings()
    await device.update_status()
    await device._update_cit_d()
    vectors["description"] = description
    vectors["blocks"] = [
        [block.description, block.sensor_ids] for block in device.blocks
    ]
    await device.blocks[1].set_state(turn="on")
    await device.blocks[0].set_state(turn="off")
    await device.trigger_reboot()
    device._shelly["fw"] = "20210301-000000/v1.9"
    device._update_cit = AsyncMock()
    await device._update_cit_d()
    vectors["legacy_request"] = device._update_cit.call_args.args[0]
    vectors["firmware"] = [
        [model, fw, is_firmware_supported(1, model, fw)]
        for model in ("SHSW-25", "SHSW-44", "SHDM-2", "SHSEN-1", "unknown")
        for fw in ("20201123", "20201124", "20210710")
    ]
    (OUT / "coiot.json").write_text(json.dumps(vectors, indent=1) + "\n")


if __name__ == "__main__":
    asyncio.run(main())
