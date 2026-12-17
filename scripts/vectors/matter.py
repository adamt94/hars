"""Run with HA 2026.6.1 and its matter manifest requirements."""
import json
from importlib import import_module
from types import SimpleNamespace
from unittest.mock import patch
from homeassistant.components.matter.entity import MatterEntity
from homeassistant.components.matter.models import MatterEntityInfo
from homeassistant.components.matter.config_flow import get_manual_schema
from homeassistant.components.matter.util import renormalize

def vector(domain, key, bridged=False):
    module = import_module("homeassistant.components.matter." + domain)
    schema = next(s for s in module.DISCOVERY_SCHEMAS if s.entity_description.key == key)
    node = SimpleNamespace(node_id=7, get_compose_parent=lambda _: None,
                           is_bridge_device=False, endpoints={}, available=True)
    ep = SimpleNamespace(endpoint_id=1, get_attribute_value=lambda *_: None, node=node, is_bridged_device=False)
    if bridged:
        node.get_compose_parent = lambda _: SimpleNamespace(endpoint_id=2, is_bridged_device=True, get_attribute_value=lambda *_: True)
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
def reports():
    from homeassistant.components.matter.lock import MatterLock
    from homeassistant.components.matter.fan import MatterFan
    lock = object.__new__(MatterLock)
    fan = object.__new__(MatterFan)
    states = []
    with patch.object(MatterLock, "_calculate_features"), patch.object(MatterLock, "_reset_optimistic_state"):
        for raw in range(4):
            lock.get_matter_attribute_value = lambda attr: raw
            lock._update_from_device()
            states.append(lock.state)
    with patch.object(MatterFan, "_calculate_features"):
        fan.get_matter_attribute_value = lambda attr: False
        fan._update_from_device()
    return {"lock": states, "fan": [fan.state, fan.percentage]}


print(json.dumps({"manual":get_manual_schema({})({}),
                  "brightness": round(renormalize(150,(1,254),(0,255))),
                  "level": round(renormalize(180,(0,255),(1,254))),
                  "reports": reports(), "child":vector("sensor",cases["sensor"],True),
                  "ids":{d:vector(d,k) for d,k in cases.items()}},indent=2))
