"""HA 2026.6.1 Gen1 relay setup and push, using shelly_coiot.py's environment.

.venv-shelly/bin/python -I scripts/vectors/shelly_gen1.py
"""

import asyncio
import runpy
import tempfile
from pathlib import Path
from unittest.mock import AsyncMock, patch

from aioshelly.block_device import BlockDevice, COAP
from aioshelly.block_device.coap import CoapType
from homeassistant.config_entries import ConfigEntry

base = runpy.run_path(str(Path(__file__).with_name("shelly.py")))


async def main():
    base["check_versions"]()
    mac = "020000ABCDEF"
    info = {
        "type": "SHSW-PM",
        "mac": mac,
        "auth": False,
        "fw": "20230913-113010/v1.14.0",
    }
    settings = {
        "device": {
            "hostname": "shelly1pm-ABCDEF",
            "type": "SHSW-PM",
            "num_outputs": 1,
            "num_meters": 1,
        },
        "name": "Test Relay",
        "coiot": {"update_period": 15},
        "relays": [{"name": "", "btn_type": "toggle"}],
    }
    status = {
        "uptime": 500,
        "wifi_sta": {"rssi": -55},
        "cloud": {"connected": False},
        "update": {
            "has_update": False,
            "old_version": info["fw"],
            "new_version": info["fw"],
        },
    }
    description = {
        "blk": [{"I": 1, "D": "relay_0"}],
        "sen": [
            {"I": 112, "L": 1, "D": "output", "T": "S"},
            {"I": 111, "L": 1, "D": "power", "T": "P", "U": "W"},
            {"I": 113, "L": 1, "D": "energy", "T": "E", "U": "Wmin"},
        ],
    }
    initial = {"G": [[0, 112, 1], [0, 111, 42.5], [0, 113, 90000]]}
    push = {"G": [[0, 112, 0], [0, 111, 0], [0, 113, 90001]]}
    coap = COAP()
    coap.request = AsyncMock()
    devices = []

    async def initialize(self):
        self._shelly = info
        self._settings = settings
        self._status = status
        self._update_d(description)
        self._update_s(initial, CoapType.REPLY)
        self.initialized = True
        devices.append(self)

    with tempfile.TemporaryDirectory() as tmp:
        hass = await base["boot_hass"](tmp)
        try:
            with (
                patch(
                    "homeassistant.components.shelly.get_coap_context",
                    return_value=coap,
                ),
                patch.object(BlockDevice, "initialize", initialize),
            ):
                entry = ConfigEntry(
                    version=1,
                    minor_version=3,
                    domain="shelly",
                    title=settings["name"],
                    data={
                        "host": "127.0.0.1",
                        "port": 80,
                        "sleep_period": 0,
                        "model": info["type"],
                        "gen": 1,
                    },
                    options={},
                    source="user",
                    unique_id=mac,
                    discovery_keys={},
                    subentries_data=(),
                )
                await hass.config_entries.async_add(entry)
                await hass.async_block_till_done()
                out = dict(
                    info=info,
                    settings=settings,
                    status=status,
                    description=description,
                    initial=initial,
                    push=push,
                )
                out["registries"] = base["snapshot_registries"](hass, entry.entry_id, 0)
                out["states"] = base["snapshot_states"](hass, entry.entry_id)
                devices[-1]._update_s(push, CoapType.PERIODIC)
                await hass.async_block_till_done()
                out["after"] = base["snapshot_states"](hass, entry.entry_id)
                assert "switch.test_relay" in out["states"], out
                base["write"]("gen1.json", out)
        finally:
            await hass.async_stop()


if __name__ == "__main__":
    asyncio.run(main())
