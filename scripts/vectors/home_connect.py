"""Generate the Home Connect catalog and test vectors with HA 2026.6.1.

python -P scripts/vectors/home_connect.py /path/to/core-2026.6.1
"""

import asyncio
import json
import sys
from datetime import UTC, datetime
from pathlib import Path
from types import SimpleNamespace as NS
from unittest.mock import AsyncMock, patch

from aiohomeconnect.model import StatusKey
from homeassistant.components.home_connect.binary_sensor import (
    BINARY_SENSORS,
    CONNECTED_BINARY_ENTITY_DESCRIPTION,
    _get_entities_for_appliance,
)
from homeassistant.components.home_connect.button import COMMAND_BUTTONS
from homeassistant.components.home_connect.button import (
    _get_entities_for_appliance as get_buttons,
)
from homeassistant.components.home_connect.const import (
    APPLIANCES_WITH_PROGRAMS,
    BSH_OPERATION_STATE_RUN,
)
from homeassistant.components.home_connect.sensor import (
    BSH_PROGRAM_SENSORS,
    EVENT_SENSORS,
    SENSORS,
    HomeConnectEventSensor,
    HomeConnectProgramSensor,
    HomeConnectSensor,
)
from homeassistant.const import __version__

assert __version__ == "2026.6.1"
source = Path(sys.argv[1]) / "homeassistant/components"
names = json.loads((source / "home_connect/strings.json").read_text())["entity"][
    "binary_sensor"
]
catalog = {}
vectors = []
info = NS(ha_id="demo", connected=True)
data = NS(info=info, status={})
coordinator = NS(data=data, last_update_success=True)
for desc in (CONNECTED_BINARY_ENTITY_DESCRIPTION, *BINARY_SENSORS):
    connected = desc is CONNECTED_BINARY_ENTITY_DESCRIPTION
    spec = {
        "name": "Connectivity" if connected else names[desc.translation_key]["name"]
    }
    if desc.device_class:
        spec["device_class"] = desc.device_class
    mapping = getattr(desc, "boolean_map", None) or {}
    if mapping:
        spec["values"] = mapping
    catalog[desc.key] = spec
    for value in [True, False] if connected else [True, False, "unknown", *mapping]:
        info.connected = value if connected else True
        data.status = {} if connected else {desc.key: NS(value=value)}
        entity = _get_entities_for_appliance(coordinator)[-1]
        assert entity.bsh_key == desc.key
        vectors.append(
            [
                desc.key,
                value,
                entity.unique_id,
                entity._stringify_state(entity.available),
            ]
        )
root = Path(__file__).resolve().parents[2]
(root / "plugins/home_connect/binary_sensors.json").write_text(
    json.dumps(catalog, indent=2) + "\n"
)
(root / "scripts/vectors/home_connect.json").write_text(
    json.dumps(vectors, indent=2) + "\n"
)

icons = json.loads((source / "home_connect/icons.json").read_text())
(root / "plugins/home_connect/icons.json").write_text(
    json.dumps(
        {
            "entity": {
                k: icons["entity"][k] for k in ("binary_sensor", "sensor", "button")
            }
        },
        indent=2,
    )
    + "\n"
)

sensor_names = json.loads((source / "home_connect/strings.json").read_text())["entity"][
    "sensor"
]
sensors = {}
samples = []
data.events = {}
for group, descriptions, cls in (
    ("status", SENSORS, HomeConnectSensor),
    ("event", EVENT_SENSORS, HomeConnectEventSensor),
    ("program", BSH_PROGRAM_SENSORS, HomeConnectProgramSensor),
):
    for desc in descriptions:
        spec = {
            "name": sensor_names[desc.translation_key]["name"]
            if desc.translation_key
            else "Battery",
            "device_class": desc.device_class,
            "entity_category": desc.entity_category,
            "state_class": desc.state_class,
            "unit_of_measurement": desc.native_unit_of_measurement,
            "options": desc.options,
        }
        data.status = {
            StatusKey.BSH_COMMON_OPERATION_STATE: NS(value=BSH_OPERATION_STATE_RUN)
        }
        data.events = {}
        target = data.status if group == "status" else data.events
        if group == "status":
            target[desc.key] = NS(value=None)
        entity = cls(coordinator, desc)
        entity.platform_data = NS(
            platform_name="home_connect",
            domain="sensor",
            default_language_platform_translations={},
        )
        if not entity.entity_registry_enabled_default:
            spec["disabled_by_default"] = True
        sensors[desc.key] = {
            "group": group,
            "types": desc.appliance_types,
            "default": desc.default_value,
            "fetch_unit": desc.fetch_unit,
            "registration": {k: v for k, v in spec.items() if v is not None},
        }
        values = [
            None,
            *(
                ["Demo.Enum." + v.capitalize() for v in desc.options]
                if desc.options
                else [0, 42]
            ),
        ]
        for value in values:
            target[desc.key] = NS(value=value)
            with patch(
                "homeassistant.components.home_connect.sensor.dt_util.utcnow",
                return_value=datetime(2026, 1, 1, tzinfo=UTC),
            ):
                entity.update_native_value()
                samples.append(
                    [
                        desc.key,
                        value,
                        entity.unique_id,
                        entity._stringify_state(entity.available),
                    ]
                )
(root / "plugins/home_connect/sensors.json").write_text(
    "{\n  "
    + ",\n  ".join(
        json.dumps(key) + ": " + json.dumps(spec) for key, spec in sensors.items()
    )
    + "\n}\n"
)
(root / "scripts/vectors/home_connect_sensors.json").write_text(
    "[\n  " + ",\n  ".join(json.dumps(row) for row in samples) + "\n]\n"
)


async def generate_buttons():
    names = json.loads((source / "home_connect/strings.json").read_text())["entity"][
        "button"
    ]
    appliance = NS(
        info=NS(ha_id="demo", type="Washer", connected=True),
        commands={desc.key for desc in COMMAND_BUTTONS},
    )
    client = AsyncMock()
    buttons = {}
    calls = []
    for button in get_buttons(
        NS(data=appliance, client=client, last_update_success=True)
    ):
        buttons[button.bsh_key] = names[button.translation_key]["name"]
        await button.async_press()
        method, args, kwargs = client.method_calls[-1]
        calls.append([button.unique_id, method, args, kwargs])
    (root / "plugins/home_connect/buttons.json").write_text(
        json.dumps(
            {"names": buttons, "program_types": APPLIANCES_WITH_PROGRAMS}, indent=2
        )
        + "\n"
    )
    (root / "scripts/vectors/home_connect_buttons.json").write_text(
        json.dumps(calls, indent=2) + "\n"
    )


asyncio.run(generate_buttons())
