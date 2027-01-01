"""Run with python -I scripts/vectors/switchbot_climate.py.

Requires homeassistant==2026.6.1 and switchbot-api==2.11.0.
"""

import asyncio
import json
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock, patch

from homeassistant.components.climate import async_service_temperature_set
from homeassistant.components.switchbot_cloud.climate import SwitchBotCloudAirConditioner
from homeassistant.components.switchbot_cloud.entity import SwitchBotCloudEntity
from homeassistant.const import __version__
from homeassistant.exceptions import ServiceValidationError
from homeassistant.util.unit_system import US_CUSTOMARY_SYSTEM


async def main():
    assert __version__ == "2026.6.1"
    hass = SimpleNamespace(config=SimpleNamespace(units=US_CUSTOMARY_SYSTEM))
    device = SimpleNamespace(device_id="remote", device_name="AC", device_type="DIY Air Conditioner")

    async def remote(last=None):
        api = AsyncMock()
        ac = SwitchBotCloudAirConditioner(api, device, SimpleNamespace(data=None))
        ac.hass = hass
        ac.async_write_ha_state = Mock()
        ac.async_get_last_state = AsyncMock(return_value=last)
        with patch.object(SwitchBotCloudEntity, "async_added_to_hass", new_callable=AsyncMock):
            await ac.async_added_to_hass()
        return ac, api

    ac, api = await remote()
    result = {"capabilities": ac.capability_attributes, "startup": ac.state_attributes}
    result["calls"] = []
    for value in (45, 72, 95, 96, 70):
        call = {"temperature": value}
        try:
            await async_service_temperature_set(ac, SimpleNamespace(data=call))
        except ServiceValidationError as exc:
            result["calls"].append({"data": call, "error": exc.translation_key})
        else:
            result["calls"].append({"data": call, "parameter": api.send_command.call_args.args[-1],
                                    "attributes": ac.state_attributes})
    ac, api = await remote(SimpleNamespace(state=ac.state, attributes=ac.state_attributes))
    result["restored"] = ac.state_attributes
    await ac.async_set_fan_mode("medium")
    result["fan_parameter"] = api.send_command.call_args.args[-1]
    path = Path("crates/ha-integrations/src/switchbot_cloud/vectors/climate_us.json")
    path.write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    asyncio.run(main())
