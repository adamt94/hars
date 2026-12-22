"""Run python -P scripts/vectors/image.py under HA 2026.6.1 and redirect stdout to crates/ha-api/src/vectors/image.json."""
import json
from datetime import datetime
from unittest.mock import patch

from homeassistant.components.image import ImageEntity
from homeassistant.const import __version__

assert __version__ == "2026.6.1"
with patch("homeassistant.components.image.get_async_client"):
    entity = ImageEntity(None)
entity.entity_id = "image.map"
entity._attr_image_last_updated = datetime.fromisoformat("2026-06-01T11:00:00.012345Z")
token = entity.state_attributes["access_token"]
print(json.dumps({
    "state": entity.state,
    "picture": entity.entity_picture.replace(token, "{token}"),
    "unrecorded": sorted(entity._entity_component_unrecorded_attributes),
    "tokens": entity.access_tokens.maxlen,
}, indent=2))
