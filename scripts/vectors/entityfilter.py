"""Regenerate ha-core/src/entityfilter/vectors.json from HA 2026.6.1.

    python3.14 -m venv /tmp/entityfilter
    /tmp/entityfilter/bin/pip install homeassistant==2026.6.1
    /tmp/entityfilter/bin/python -I scripts/vectors/entityfilter.py
    cargo test --locked -p ha-core entityfilter

CPython 3.14.7 supplies fnmatch and re. HA uses voluptuous 0.15.2.
"""

import fnmatch
import json
import re
import sys
from importlib.metadata import version
from pathlib import Path

OUT = Path(__file__).resolve().parents[2] / "crates/ha-core/src/entityfilter/vectors.json"

IDS = [
    'sensor.phone_battery_level',
    'sensor.x',
    'light.kitchen_main',
    'a',
    'b',
    'c',
    'd',
    'e',
    '-',
    ']',
    '^',
    '!',
    '\\',
    'x[',
    '[',
    '',
    'sensor.1abc',
    'sensor.a1',
    'zone.home',
    'person.alex',
    'abc',
    'acb',
    'ab',
    'light.kitchen',
    'ébc',
    'a\nb',
    'sensor.phone_x_level',
    'bx',
    '-x',
    ']x',
]

PATTERNS = [
    'sensor.*',
    '*',
    '?',
    'sensor.?',
    '*_battery*',
    'sensor.phone_*_level',
    '[ab]*',
    '[!ab]*',
    '[a-c]*',
    '[!a-c]*',
    '[]a]*',
    '[!]a]*',
    '[a-]*',
    '[-a]*',
    '[c-a]*',
    '[!c-a]*',
    '[a-c-e]*',
    '[c-b-a]*',
    '[a-c-b]*',
    '[z-a-c]*',
    'x[',
    '[',
    '[!]',
    'sensor.[0-9]*',
    '*.*_[!0-9]',
    'light.*kitchen*',
    '**a**',
    'a*b*c',
    '[\\]*',
    '[^a]*',
    '[!^]*',
    '[--a]*',
    '[a--]*',
    '[!-]*',
    '*?',
    '?*?',
    'sensor.phone_battery_level',
    '[a-z][a-z]*.*',
    '[é-ü]*',
    '*\n*',
]

FILTERS = [
    ({}, {}),
    ({'domains': ['zone', 'person']}, {}),
    ({'entities': ['sensor.phone_battery_level']}, {'entity_globs': ['sensor.*']}),
    ({'entities': ['light.kitchen_main']}, {}),
    ({}, {'domains': ['sensor']}),
    ({}, {'entities': ['zone.home']}),
    ({}, {'entity_globs': ['*.*_level']}),
    ({'domains': ['sensor'], 'entities': ['light.kitchen']},
     {'entities': ['sensor.x'], 'entity_globs': ['*battery*']}),
    ({'entity_globs': ['sensor.phone_*']},
     {'domains': ['sensor'], 'entities': ['sensor.phone_x_level']}),
    ({'entities': ['zone.home', 'sensor.x']}, {'entities': ['sensor.x']}),
    ({'entities': ['sensor.x']}, {'domains': ['sensor', 'zone']}),
    ({'domains': ['light'], 'entity_globs': ['zone.*']},
     {'entity_globs': ['light.kitchen*'], 'entities': ['zone.home']}),
]


def main():
    if sys.version_info[:3] != (3, 14, 7):
        sys.exit("Expected Python 3.14.7")
    for package, pin in {"homeassistant": "2026.6.1", "voluptuous": "0.15.2"}.items():
        if version(package) != pin:
            sys.exit(f"Expected {package} {pin}")

    from homeassistant.helpers.entityfilter import INCLUDE_EXCLUDE_FILTER_SCHEMA

    globs = []
    for pattern in PATTERNS:
        match = re.compile(fnmatch.translate(pattern)).match
        globs.append({"pattern": pattern, "matches": list(filter(match, IDS))})

    # As in tests.rs, only the glob cases exercise arbitrary strings.
    entities = [s for s in IDS if "." in s and "\n" not in s]
    filters = []
    for include, exclude in FILTERS:
        config = {"include": include, "exclude": exclude}
        predicate = INCLUDE_EXCLUDE_FILTER_SCHEMA(config)
        filters.append({
            **config,
            "empty": predicate.empty_filter,
            "pass": list(filter(predicate, entities)),
        })

    data = {"ids": IDS, "globs": globs, "filters": filters}
    OUT.write_text(json.dumps(data, ensure_ascii=False, indent=1), encoding="utf-8")


if __name__ == "__main__":
    main()
