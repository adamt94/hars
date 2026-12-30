"""Generate the Home Connect catalog and test vectors with HA 2026.6.1.

python -P scripts/vectors/home_connect.py /path/to/core-2026.6.1
"""

import json
import sys
from pathlib import Path
from types import SimpleNamespace as NS

from homeassistant.components.home_connect.binary_sensor import (
    BINARY_SENSORS,
    CONNECTED_BINARY_ENTITY_DESCRIPTION,
    _get_entities_for_appliance,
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
        {"entity": {"binary_sensor": icons["entity"]["binary_sensor"]}}, indent=2
    )
    + "\n"
)
