"""P110M entity identities from HA 2026.6.1 and python-kasa 0.10.2.

Run python -I scripts/vectors/tplink.py in the pinned HA environment.
Uses only a synthetic device and HA's entity descriptions, with no I/O to a plug.
"""
from importlib.metadata import version
import json
from pathlib import Path
from types import SimpleNamespace

from homeassistant.components.tplink.entity import CoordinatedTPLinkFeatureEntity
from homeassistant.components.tplink.sensor import SENSOR_DESCRIPTIONS
from homeassistant.components.tplink.switch import SWITCH_DESCRIPTIONS
from homeassistant.helpers.device_registry import format_mac

assert version("homeassistant") == "2026.6.1"
assert version("python-kasa") == "0.10.2"
device = SimpleNamespace(device_id="plug001", mac="02-00-00-00-00-AA")
keys = {"state", "current_consumption", "consumption_today", "consumption_this_month"}
rows = {
    desc.key: CoordinatedTPLinkFeatureEntity._get_feature_unique_id(device, desc)
    for desc in (*SWITCH_DESCRIPTIONS, *SENSOR_DESCRIPTIONS) if desc.key in keys
}
assert rows.keys() == keys
out = Path(__file__).resolve().parents[2] / "crates/ha-integrations/src/tplink/vectors"
(out / "identity.json").write_text(json.dumps({
    "mac": format_mac(device.mac), "device_id": device.device_id, "entities": rows,
}, indent=2) + "\n")
