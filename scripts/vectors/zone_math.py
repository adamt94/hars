"""Refresh ha-components/src/vectors/zone_math.json with Home Assistant 2026.6.1.

    python3.14 -m venv /tmp/zone-math
    /tmp/zone-math/bin/pip install homeassistant==2026.6.1
    /tmp/zone-math/bin/python -I scripts/vectors/zone_math.py
    cargo test --locked -p ha-components zone

Only p1 and p2 in the committed distance rows are inputs. HA's util/location.py
computes the distances. components/zone runs the membership checks against a
single active zone in a temporary Home Assistant instance.
"""

import asyncio
import json
import sys
import tempfile
from importlib.metadata import version
from pathlib import Path

OUT = Path(__file__).resolve().parents[2] / "crates/ha-components/src/vectors/zone_math.json"


async def generate(pairs):
    from homeassistant.components.zone import async_in_zones, async_setup_track_zone_entity_ids
    from homeassistant.core import HomeAssistant
    from homeassistant.util.location import distance, vincenty

    distances = [
        {"p1": a, "p2": b, "meters": distance(*a, *b), "vincenty_km": vincenty(tuple(a), tuple(b))}
        for a, b in pairs
    ]
    inside = []
    with tempfile.TemporaryDirectory() as config:
        hass = HomeAssistant(config)
        try:
            center = {"latitude": 0.5, "longitude": 0.5}
            hass.states.async_set("zone.home", "0", {**center, "radius": 100})
            async_setup_track_zone_entity_ids(hass)
            # The original membership cases use two northward offsets.
            for latitude in (0.501349, 0.5044966):
                point = [latitude, 0.5]
                if ([0.5, 0.5], point) not in pairs:
                    raise ValueError(f"Missing distance input for {point}")
                for radius in (100, 150.0):
                    hass.states.async_set("zone.home", "0", {**center, "radius": radius})
                    for accuracy in (0, 10, 49.9, 50, 50.5, 60, 1000):
                        _, zones = async_in_zones(hass, *point, accuracy)
                        inside.append({
                            "zone_dist": distance(0.5, 0.5, *point),
                            "radius": radius,
                            "accuracy": accuracy,
                            "inside": "zone.home" in zones,
                        })
        finally:
            await hass.async_stop(force=True)
    return {"distance": distances, "inside_test": inside}


def main():
    if version("homeassistant") != "2026.6.1":
        sys.exit("Expected Home Assistant 2026.6.1")
    rows = json.loads(OUT.read_text(encoding="utf-8"))["distance"]
    data = asyncio.run(generate([(row["p1"], row["p2"]) for row in rows]))
    OUT.write_text(json.dumps(data, indent=1), encoding="utf-8")


if __name__ == "__main__":
    main()
