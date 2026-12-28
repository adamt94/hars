"""Run with shelly.py's environment plus aioesphomeapi==45.3.1.

    .venv-shelly/bin/python -I scripts/vectors/shelly_coiot.py

Exercise HA's Gen1 device library with synthetic datagrams and no sockets.
"""

import asyncio
import json
from importlib.metadata import version
from pathlib import Path
from unittest.mock import Mock

from aioshelly.block_device.coap import COAP
from aioshelly.common import ConnectionOptions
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
    (OUT / "coiot.json").write_text(json.dumps(vectors, indent=1) + "\n")


if __name__ == "__main__":
    asyncio.run(main())
