#!/usr/bin/env python3
"""What Home Assistant's `sensor` component does with units, as a table.

    python -I scripts/vectors/sensor_units.py
    cargo test -p ha-integrations sensor::units

Reads Home Assistant 2026.6.1's sensor constants, unit converters and unit
systems. Nothing is set up and nothing reaches the network. It writes, to
crates/ha-integrations/src/sensor/:

- units.txt, which hars reads. A line for each device class in `CLASSES`:

      class|unit=ratio,unit=ratio|unit>metric,...|unit>us customary,...|unit,digits

  its units (`DEVICE_CLASS_UNITS`) and their ratios in the class's
  converter (without a ratio: units that are never converted), the unit
  each unit system shows one in, and the unit and number of decimals
  `UNITS_PRECISION` gives the class (the unit with its ratio if it is
  not one of the class's).
- units_vectors.json: values converted between every two units of a class,
  the unit a new sensor is first shown in, and its display precision, all
  computed by HA.

Run it twice: the output must not change.
"""

import importlib.metadata
import json
import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
OUT = ROOT / "crates/ha-integrations/src/sensor"

# The classes hars' integrations convert or check through this table.
CLASSES = [
    "battery", "carbon_dioxide", "carbon_monoxide", "conductivity", "current", "distance",
    "duration", "energy", "frequency", "gas", "humidity", "illuminance", "moisture", "ph", "pm1",
    "pm10", "pm25", "power", "precipitation", "precipitation_intensity", "pressure", "temperature",
    "signal_strength", "sound_pressure", "speed", "volatile_organic_compounds", "voltage", "volume",
    "volume_flow_rate", "volume_storage", "water", "weight", "wind_direction", "wind_speed",
]


def main():
    if (have := importlib.metadata.version("homeassistant")) != "2026.6.1":
        sys.exit(f"homeassistant is {have}; this table is made from 2026.6.1")
    from homeassistant.components.number import const as number
    from homeassistant.components.sensor import const as sensor
    from homeassistant.components.sensor import SensorEntity, SensorEntityDescription
    from homeassistant.util.unit_system import METRIC_SYSTEM, US_CUSTOMARY_SYSTEM

    def first_unit(system, cls, unit):
        """`_get_initial_suggested_unit`, with nothing suggested."""
        conv = sensor.UNIT_CONVERTERS.get(cls)
        return system.get_converted_unit(cls, unit) or (
            conv and system.get_converted_unit(conv.UNIT_CLASS, unit)
        )

    lines, vectors = [], {}
    for cls in CLASSES:
        units = sensor.DEVICE_CLASS_UNITS[cls]
        same = number.DEVICE_CLASS_UNITS.get(cls)
        assert same is None or same == units, cls
        conv = sensor.UNIT_CONVERTERS.get(cls)
        names = sorted(str(u) for u in units if u is not None)
        if conv:
            assert set(names) <= {str(u) for u in conv.VALID_UNITS}, cls
        cells = [cls, ",".join(
            f"{u}={conv._UNIT_CONVERSION[u]!r}" if conv else u for u in names)]
        shown = {}
        for system in (METRIC_SYSTEM, US_CUSTOMARY_SYSTEM):
            to = {u: str(x) for u in names if (x := first_unit(system, cls, u))}
            assert set(to.values()) <= set(names)
            cells.append(",".join(f"{a}>{b}" for a, b in to.items()))
            shown[system._name] = to
        base = sensor.UNITS_PRECISION.get(cls)
        own = "" if not base or base[0] in names else f"={conv._UNIT_CONVERSION[base[0]]!r}"
        cells.append(f"{base[0]}{own},{base[1]}" if base else "")
        lines.append("|".join(cells).rstrip("|"))

        v = {"units": names, "shown": shown, "convert": [], "precision": []}
        for a in names:
            for b in names:
                if conv and a != b:
                    for x in (0.0, 21.7):
                        # No unit here is another's inverse.
                        assert not conv._UNIT_INVERSES
                        v["convert"].append([x, a, b, conv.convert(x, a, b)])
                for suggested in (None, 0, 2):
                    e = SensorEntity()
                    e.entity_description = SensorEntityDescription(
                        key="", device_class=sensor.SensorDeviceClass(cls),
                        native_unit_of_measurement=a, suggested_display_precision=suggested)
                    e._sensor_option_unit_of_measurement = b
                    if conv or a == b:
                        v["precision"].append([suggested, a, b, e._get_adjusted_display_precision()])
        vectors[cls] = v
    OUT.mkdir(exist_ok=True)
    (OUT / "units.txt").write_text("\n".join(lines) + "\n")
    text = json.dumps(vectors, ensure_ascii=False, separators=(",", ":"))
    (OUT / "units_vectors.json").write_text(text + "\n")
    print(f"wrote {len(lines)} classes to {OUT}")


if __name__ == "__main__":
    main()
