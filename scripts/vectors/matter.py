"""Run with HA 2026.6.1 and its matter manifest requirements."""
import json
from importlib import import_module
from types import SimpleNamespace
from unittest.mock import patch
from homeassistant.components.matter.entity import MatterEntity
from homeassistant.components.matter.models import MatterEntityInfo
from homeassistant.components.matter.config_flow import get_manual_schema

def vector(domain, key):
    module = import_module("homeassistant.components.matter." + domain)
    schema = next(s for s in module.DISCOVERY_SCHEMAS if s.entity_description.key == key)
    node = SimpleNamespace(node_id=7, get_compose_parent=lambda _: None,
                           is_bridge_device=False, endpoints={}, available=True)
    ep = SimpleNamespace(endpoint_id=1, get_attribute_value=lambda *_: None, node=node, is_bridged_device=False)
    client = SimpleNamespace(server_info=SimpleNamespace(compressed_fabric_id=42))
    info = MatterEntityInfo(ep, schema.platform, list(schema.required_attributes),
                            schema.entity_description, schema.entity_class, schema)
    with patch.object(MatterEntity, "_get_name_modifier", return_value=None), \
         patch.object(MatterEntity, "_update_from_device", return_value=None):
        entity = MatterEntity(client, ep, info)
    return entity.unique_id

cases = {"switch":"MatterPlug","light":"MatterLight","sensor":"TemperatureSensor",
         "binary_sensor":"OccupancySensor","button":"IdentifyButton","climate":"MatterThermostat",
         "cover":"MatterCover","fan":"MatterFan","lock":"MatterLock","vacuum":"MatterVacuumCleaner",
         "select":"MatterModeSelect","number":"on_level"}
print(json.dumps({"manual":get_manual_schema({})({}),
                  "ids":{d:vector(d,k) for d,k in cases.items()}},indent=2))
