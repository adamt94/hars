#!/usr/bin/env python3
"""The `tuya` integration's entity descriptions, as a table.

    .venv-tuya/bin/python -I scripts/vectors/tuya_descriptions.py

Imports Home Assistant 2026.6.1's `tuya` platforms and writes what their
descriptions say to crates/ha-integrations/src/tuya/descriptions.txt, which
hars reads. Nothing is set up and nothing reaches the network. Run it twice:
the output must not change.

A block is `[platform categories]`, then a line for each description, in
HA's order:

    key|translation key|English name|field=value|...

`=` for the translation key is the key; `=` for the name is the translation
key spelt out (`child_lock`: Child lock); an empty name is the device's own.
A field left out has HA's default. Fields:

    c device class, e entity category (c config, d diagnostic), i icon,
    x off when first registered, d data point (the key if left out)
    sensor: s state class (m measurement, t total, i total_increasing),
        u unit, g suggested unit, p suggested precision, w wrapper
    binary_sensor: o values that mean on, b bitmap label
    light: b brightness, h its maximum, l its minimum, m mode, k colour
        temperature, r colour data, v fallback for colour data of version 2
    cover: t state, w its wrapper, n position, z set position, y position
        wrapper, q instruction wrapper
    climate: m the mode of one with only a switch
    humidifier: n current humidity, z target humidity

Last, `[units class]` blocks: a line for each unit of a class HA knows
(`const.DEVICE_CLASS_UNITS`), then the other ways Tuya spells it:

    unit|alias|...
"""

import importlib
import importlib.metadata
import json
import pathlib
import sys

PINNED = {
    "homeassistant": "2026.6.1",
    "tuya-device-sharing-sdk": "0.2.8",
    "tuya-device-handlers": "0.0.22",
}
ROOT = pathlib.Path(__file__).resolve().parents[2]
OUT = ROOT / "crates/ha-integrations/src/tuya/descriptions.txt"

# The platforms hars has a component for, and where HA keeps their
# descriptions.
TABLES = {
    "binary_sensor": "BINARY_SENSORS",
    "climate": "CLIMATE_DESCRIPTIONS",
    "cover": "COVERS",
    "fan": "FANS",
    "humidifier": "HUMIDIFIERS",
    "light": "LIGHTS",
    "number": "NUMBERS",
    "select": "SELECTS",
    "sensor": "SENSORS",
    "switch": "SWITCHES",
    "vacuum": "VACUUMS",
    "event": "EVENTS",
    "button": "BUTTONS",
}
COMMON = {
    "key", "translation_key", "translation_placeholders", "name", "device_class",
    "entity_category", "icon", "entity_registry_enabled_default", "dpcode",
}
STATE_CLASSES = {"measurement": "m", "total": "t", "total_increasing": "i"}
WRAPPERS = {
    "CURRENT_WRAPPER": "current", "POWER_WRAPPER": "power", "VOLTAGE_WRAPPER": "voltage",
    "WindDirectionEnumWrapper": "wind",
    "CoverClosedEnumWrapper": None, "DPCodeInvertedBooleanWrapper": "inverted",
    "DPCodeInvertedPercentageWrapper": None,
    "ControlBackModePercentageMappingWrapper": "control_back",
    "CoverInstructionEnumWrapper": None, "CoverInstructionSpecialEnumWrapper": "special",
    "SimpleEventEnumWrapper": "enum",
    "Base64Utf8RawEventWrapper": "raw", "Base64Utf8StringEventWrapper": "string",
}
# Field -> letter, per platform.
FIELDS = {
    "sensor": {
        "state_class": "s", "native_unit_of_measurement": "u",
        "suggested_unit_of_measurement": "g", "suggested_display_precision": "p",
        "wrapper_class": "w",
    },
    "binary_sensor": {"on_value": "o", "bitmap_key": "b"},
    "light": {
        "brightness": "b", "brightness_max": "h", "brightness_min": "l", "color_mode": "m",
        "color_temp": "k", "color_data": "r", "fallback_color_data_mode": "v",
    },
    "cover": {
        "current_state": "t", "current_state_wrapper": "w", "current_position": "n",
        "set_position": "z", "position_wrapper": "y", "instruction_wrapper": "q",
    },
    "climate": {"switch_only_hvac_mode": "m"},
    "humidifier": {"current_humidity": "n", "humidity": "z"},
    "number": {"native_unit_of_measurement": "u"},
    "event": {"wrapper_class": "w"},
}


def spelt(key):
    return key.replace("_", " ").capitalize()


def name_of(platform, d, strings, components):
    """What `Entity._name_internal` makes of a description, in English."""
    from homeassistant.helpers.typing import UNDEFINED

    if d.translation_key:
        name = strings["entity"].get(platform, {}).get(d.translation_key, {}).get("name")
        if name is not None:
            if name.startswith("[%key:"):
                name = resolve(name, strings)
            return name.format(**(d.translation_placeholders or {}))
    if d.name is not UNDEFINED:
        assert d.name is None or isinstance(d.name, str)
        return d.name
    if d.device_class:
        return components(platform)["entity_component"][str(d.device_class)]["name"]
    return None


def resolve(ref, strings):
    raise SystemExit(f"unresolved translation {ref}")


def text(value):
    """A field's value on the line."""
    if isinstance(value, bool):
        return str(value).lower()
    if isinstance(value, (set, frozenset)):
        return ",".join(sorted(text(v) for v in value))
    if isinstance(value, tuple):
        return ",".join(text(v) for v in value)
    out = str(value)
    assert out and not set(out) & set("|,\n="), out
    return out


def line(platform, module, d, strings, components):
    from homeassistant.helpers.typing import UNDEFINED

    key = str(d.key)
    translation = d.translation_key or ""
    # The entities named after their device say so with a class attribute.
    if platform in ("climate", "fan", "humidifier", "vacuum"):
        name = None
    else:
        name = name_of(platform, d, strings, components)
    cells = [
        key,
        "=" if translation and translation == key else translation,
        "=" if name and translation and name == spelt(translation) else (name or ""),
    ]
    if d.device_class:
        cells.append(f"c={d.device_class}")
    if d.entity_category:
        cells.append(f"e={str(d.entity_category)[0]}")
    if d.icon:
        cells.append(f"i={d.icon}")
    if not d.entity_registry_enabled_default:
        cells.append("x")
    if code := getattr(d, "dpcode", None):
        cells.append(f"d={text(code)}")
    fields = FIELDS.get(platform, {})
    for field, letter in fields.items():
        value = getattr(d, field, None)
        if value is None or value is UNDEFINED:
            continue
        if field == "state_class":
            value = STATE_CLASSES[str(value)]
        elif field == "on_value":
            # `True` is HA's default.
            if value is True:
                continue
            assert all(isinstance(v, str) for v in (value if isinstance(value, set) else {value}))
        elif field == "fallback_color_data_mode":
            if str(value) == "v1":
                continue
            assert str(value) == "v2"
            cells.append(letter)
            continue
        elif "wrapper" in field:
            named = [k for k in WRAPPERS if getattr(module, k, None) == value]
            if not named and isinstance(value, tuple) and len(value) == 1:
                named = [value[0].__name__]
            if not named:
                named = [value.__name__]
            value = WRAPPERS[named[0]]
            if value is None:
                continue
        cells.append(f"{letter}={text(value)}")
    # Nothing a description says is left behind.
    import dataclasses

    base = {f.name: f.default for f in dataclasses.fields(d)}
    for f, default in base.items():
        if f in COMMON or f in fields:
            continue
        value = getattr(d, f)
        assert value is default or value == default or value is None, (platform, key, f, value)
    return "|".join(cells).rstrip("|")


def main():
    for pkg, want in PINNED.items():
        have = importlib.metadata.version(pkg)
        if have != want:
            sys.exit(f"{pkg} is {have}; this table is made from {want}")
    import homeassistant

    base = pathlib.Path(homeassistant.__file__).parent / "components"

    def translations(component):
        # The wheel has the resolved English texts; `strings.json` has
        # references.
        return json.loads((base / component / "translations/en.json").read_text())

    strings = translations("tuya")
    out = []
    count = 0
    for platform, table in TABLES.items():
        module = importlib.import_module(f"homeassistant.components.tuya.{platform}")
        blocks = {}
        for category, found in getattr(module, table).items():
            found = found if isinstance(found, tuple) else (found,)
            body = "\n".join(line(platform, module, d, strings, translations) for d in found)
            blocks.setdefault(body, []).append(str(category))
            count += len(found)
        for body, categories in blocks.items():
            out.append(f"[{platform} {' '.join(sorted(categories))}]\n{body}\n")
    from homeassistant.components.tuya.const import DEVICE_CLASS_UNITS

    used = {cell[2:] for block in out for ln in block.splitlines()[1:]
            for cell in ln.split("|")[3:] if cell.startswith("c=")
            if block.startswith(("[sensor", "[number"))}
    for cls in sorted(used & set(DEVICE_CLASS_UNITS)):
        out.append(f"[units {cls}]\n")
        spelt_as = {}
        for alias, uom in DEVICE_CLASS_UNITS[cls].items():
            spelt_as.setdefault(str(uom.unit), set()).add(str(alias))
        for unit, aliases in spelt_as.items():
            out.append("|".join([unit, *sorted(aliases - {unit})]) + "\n")
    OUT.write_text("".join(out))
    print(f"wrote {count} descriptions to {OUT}")


if __name__ == "__main__":
    main()
