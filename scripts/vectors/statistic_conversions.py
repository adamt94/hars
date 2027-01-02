"""Export HA 2026.6.1 statistic classes and conversions to a common unit."""
import json

from homeassistant import const
from homeassistant.components.recorder import statistics
from homeassistant.components.sensor.recorder import UNIT_CONVERTERS

assert const.__version__ == "2026.6.1"
classes = {}
for name, converter in statistics.UNIT_CLASS_TO_UNIT_CONVERTER.items():
    units = sorted(str(u) for u in converter.VALID_UNITS if u is not None)
    target = {"energy": "Wh", "power": "W", "speed": "m/s", "temperature": "°C"}.get(name, units[0])
    values = {}
    for unit in units:
        if unit == "Beaufort":
            values[unit] = "Beaufort"
            continue
        try:
            offset = converter.convert(0.0, unit, target)
        except ZeroDivisionError:
            offset = None  # reciprocal, e.g. km/kWh to kWh/100 km
        scale = converter.convert(1.0, unit, target) - (offset or 0.0)
        assert scale != 0, (name, unit)
        values[unit] = {"Affine": [scale, offset]} if offset is not None else {"Reciprocal": scale}
    classes[name] = values
print(json.dumps({
    "device": {k: v.UNIT_CLASS for k, v in UNIT_CONVERTERS.items()},
    "unit": {k: v.UNIT_CLASS for k, v in statistics.STATISTIC_UNIT_TO_UNIT_CONVERTER.items() if k},
    "classes": classes,
}, sort_keys=True, ensure_ascii=False))
