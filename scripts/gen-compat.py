#!/usr/bin/env python3
"""Regenerate the sensor, recorder, Labs and case-fold tables.

Run with CPython 3.14.7 (Unicode 16.0.0), Home Assistant 2026.6.1 and
voluptuous 0.15.2. See scripts/vectors/README.md for recorder dependencies.

    python -I scripts/gen-compat.py --check
    python -I scripts/gen-compat.py
"""

import argparse
import json
import sys
import unicodedata
from importlib.metadata import version
from pathlib import Path

CRATES = Path(__file__).resolve().parents[1] / "crates"


def check_versions():
    if sys.version_info[:3] != (3, 14, 7) or unicodedata.unidata_version != "16.0.0":
        sys.exit("Expected Python 3.14.7 with Unicode 16.0.0")
    for package, pin in {"homeassistant": "2026.6.1", "voluptuous": "0.15.2"}.items():
        if (actual := version(package)) != pin:
            sys.exit(f"Expected {package} {pin}, found {actual}")


def sensor_order(unit):
    # HA sorts a set by casefold alone. Keep the original snapshot's order
    # for ties (MWh before mWh, but mHz/mW/mV before MHz/MW/MV).
    text = str(unit)
    return text.casefold(), text in {"mWh", "MHz", "MW", "MV"}, text


def sensor_units():
    from homeassistant.components.sensor import websocket_api as sensor

    return {
        "numeric": sorted(sensor._NUMERIC_DEVICE_CLASSES),
        "units": {
            key: sorted(values, key=sensor_order)
            for key, values in sensor.DEVICE_CLASS_UNITS.items()
            if key in sensor.UNIT_CONVERTERS
        },
    }


def statistic_units():
    import voluptuous as vol
    from homeassistant.components.recorder.websocket_api import UNIT_SCHEMA

    result = {}
    for key, validator in UNIT_SCHEMA.schema.items():
        units = validator.container
        try:
            UNIT_SCHEMA({str(key): "invalid"})
        except vol.Invalid as error:
            result[str(key)] = {
                "msg": error.msg,
                "null": None in units,
                "units": sorted(unit for unit in units if unit is not None),
            }
        else:
            raise ValueError(f"Expected {key} to reject the invalid unit")
    return result


def labs():
    from homeassistant.generated.labs import LABS_PREVIEW_FEATURES

    lines = ["const FEATURES: &[(&str, &str, &str, &str, &str)] = &["]
    for domain, features in LABS_PREVIEW_FEATURES.items():
        for feature, urls in features.items():
            fields = [domain, feature, urls["feedback_url"], urls["learn_more_url"],
                      urls["report_issue_url"]]
            values = [json.dumps(field, ensure_ascii=False) for field in fields]
            row = "    (" + ", ".join(values) + "),"
            if len(row) <= 100:
                lines.append(row)
            else:
                lines.extend(["    (", *(f"        {v}," for v in values), "    ),"])
    return "\n".join([*lines, "];"])


def folds():
    rows = []
    for cp in range(sys.maxunicode + 1):
        char = chr(cp)
        if (fold := char.casefold()) != char.lower():
            escaped = "".join(c if c.isascii() else f"\\u{{{ord(c):x}}}" for c in fold)
            rows.append(f'(0x{cp:x}, "{escaped}"),')
    lines = [f"static FOLDS: [(u32, &str); {len(rows)}] = ["]
    line = ""
    for row in rows:
        if len(line) + 1 + len(row) > 96:
            lines.append(line)
            line = ""
        line += (" " if line else "    ") + row
    return "\n".join([*lines, line, "];"])


def replace_table(source, prefix, table):
    if source.count(prefix) != 1:
        raise ValueError(f"Expected one {prefix} declaration")
    start = source.index(prefix)
    # The type of FOLDS contains a semicolon. Only search the initializer,
    # and fail closed if its first statement ends in an unexpected format.
    declaration, _, _ = source[start:].partition("\n")
    if declaration.partition("=")[2] not in (" [", " &["):
        raise ValueError(f"Unexpected {prefix} initializer")
    end = source.index(";", start + len(declaration)) + 1
    if source[end - 3:end] != "\n];":
        raise ValueError(f"Unexpected {prefix} terminator")
    return source[:start] + table + source[end:]


def compact(data):
    return json.dumps(data, sort_keys=True, ensure_ascii=False, separators=(",", ":"))


def update(outputs, *, check):
    clean = True
    for path, text in outputs.items():
        data = text.encode()
        if not path.exists() or path.read_bytes() != data:
            if check:
                print(f"Out of date: {path}", file=sys.stderr)
                clean = False
            else:
                path.write_bytes(data)
                print(f"Updated {path}")
    return clean


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="report differences without writing")
    args = parser.parse_args()
    check_versions()
    api = CRATES / "ha-api/src"
    features = api / "labs.rs"
    casefold = CRATES / "ha-core/src/casefold.rs"
    outputs = {
        api / "sensor_units.json": compact(sensor_units()),
        api / "ws/statistic_units.json": compact(statistic_units()) + "\n",
        features: replace_table(features.read_text(), "const FEATURES:", labs()),
        casefold: replace_table(casefold.read_text(), "static FOLDS:", folds()),
    }
    if not update(outputs, check=args.check):
        sys.exit(1)


if __name__ == "__main__":
    main()
