#!/usr/bin/env python3
"""Vectors for adding a HomeKit Bridge in Settings and for its options.

    .venv-homekit/bin/python -I scripts/vectors/homekit_flow.py
    cargo test -p ha-integrations --features homekit homekit::

Runs the flows of Home Assistant 2026.6.1's `homekit` (`config_flow.py`) and
draws the QR code of its setup message with PyQRCode 1.2.1. The entries it
makes aren't served: their set-up only moves their options, as HA's does
first. No socket is opened: which ports are taken is made up. It writes
crates/ha-integrations/src/homekit/vectors/flow.json:

- `domains`: what can be included, with the names shown;
- `runs`: for each of `RUNS` the entity registry, the states, the entries
  there are before, and for each step (a flow started, answered, shown again,
  or started for an entry's options, which `change` changes just before) the answer the entries after it and what was
  told of them;
- `filters`: filters of an entry, and the lists of each that is valid;
- `codes`: the URI of a setup code, and the QR code's rows for it.

The end of a name that was taken is random; it is `??` here. What Home
Assistant takes from a set, in an order that changes, is sorted. hars has no
device triggers, so it leaves out the last form of a bridge's options, which
offers devices: here it is answered with none, and `devices` left out.

Run it twice: the output must not change.
"""

import asyncio
import importlib.metadata
import json
import pathlib
import tempfile
from unittest.mock import patch

PINNED = {"homeassistant": "2026.6.1", "HAP-python": "5.0.0", "PyQRCode": "1.2.1",
          "voluptuous-serialize": "2.7.0"}
OUT = (pathlib.Path(__file__).resolve().parents[2]
       / "crates/ha-integrations/src/homekit/vectors/flow.json")
# Those another program listens on.
TAKEN = {21065, 21068}

STATES = {
    "light.desk": {"friendly_name": "Desk"}, "light.hidden": {}, "light.zone": {},
    "switch.pump": {}, "switch.diagnostic": {},
    "lock.door": {"friendly_name": "Front Door (été)"}, "lock.gate": {},
    "media_player.tv": {"friendly_name": "TV", "device_class": "tv"},
    "media_player.receiver": {"device_class": "receiver"},
    "media_player.speaker": {"device_class": "speaker"},
    "remote.hub": {"supported_features": 4}, "remote.plain": {"supported_features": 1},
    "sensor.outside": {}, "vacuum.robot": {},
}
ROWS = {"light.hidden": {"hidden_by": "user"}, "switch.diagnostic": {"entity_category": "config"}}


def start():
    return {"start": "user"}


def answer(**values):
    return {"answer": values}


def options(title):
    return {"options": title}


def first(mode, how, *domains):
    return answer(mode=mode, include_exclude_mode=how, domains=list(domains))


def again(title, **values):
    return {"change": {"title": title, "options": values}}


MINE = {
    "title": "Mine:21070", "source": "user",
    "data": {"name": "Mine", "port": 21070, "exclude_accessory_mode": True},
    "options": {
        "mode": "bridge", "devices": ["one"],
        "entity_config": {"light.desk": {"name": "Lamp"}},
        "filter": {"include_domains": ["light", "gone"], "exclude_domains": [],
                   "include_entities": [], "exclude_entities": ["light.zone", "light.hidden",
                                                                "light.gone"]},
    },
}
HUB = {
    "title": "Hub:21071", "source": "user",
    "data": {"name": "Hub", "port": 21071},
    "options": {"mode": "accessory",
                "filter": {"include_domains": [], "exclude_domains": [],
                           "include_entities": ["remote.hub"], "exclude_entities": []}},
}
YAML = {
    "title": "Yaml:21064", "source": "import", "data": {"name": "Yaml", "port": 21064},
    "options": {"mode": "bridge", "filter": {"include_domains": ["light"]}},
}

RUNS = {
    "a first bridge, and another": ([], [
        start(),
        answer(include_domains="light"),
        answer(include_domains=["light", "nothing"]),
        answer(include_domains=[1]),
        answer(include_domains=["light"], more=1),
        answer(include_domains=["switch", "camera", "light", "lock", "media_player", "remote"]),
        answer(),
        start(),
        answer(include_domains=["lock", "sensor"]),
        answer(),
        options("HASS Bridge:21064"),
        first("bridge", "exclude", "lock", "sensor"),
        answer(entities=["lock.gate"]),
    ]),
    "as it is offered": ([], [start(), answer(), answer()]),
    "nothing": ([], [start(), answer(include_domains=[]), answer()]),
    "a bridge's options": ([MINE, HUB], [
        options("Mine:21070"),
        first("neither", "exclude", "light"),
        first("bridge", "both", "nothing"),
        answer(mode="bridge", include_exclude_mode="include"),
        options("Mine:21070"),
        first("bridge", "exclude", "light", "switch"),
        answer(entities=["light.hidden"]),
        answer(entities="light.desk"),
        answer(entities=["no entity"]),
        answer(entities=["light.desk", "light.hidden", 1, "gone.light"], more=1),
        answer(entities=["light.desk", "switch.pump"]),
        options("Mine:21070"),
        first("bridge", "include", "light", "switch", "vacuum"),
        answer(entities=["light.hidden", "switch.diagnostic"]),
        options("Mine:21070"),
        first("bridge", "exclude", "light", "vacuum"),
        answer(),
        options("Mine:21070"),
        first("bridge", "include", "vacuum"),
        answer(entities=[]),
        options("Mine:21070"),
        first("bridge", "exclude", "light"),
        answer(entities=["LIGHT.Desk", "0123456789abcdef0123456789abcdef"]),
        options("Mine:21070"),
        first("bridge", "exclude"),
        options("Mine:21070"),
        first("accessory", "include", "vacuum"),
        answer(),
        answer(entities="vacuum.robot"),
        options("Mine:21070"),
    ]),
    "an accessory's options": ([HUB], [
        options("Hub:21071"),
        first("accessory", "exclude", "remote"),
        answer(entities=["remote.plain"]),
        answer(entities="lock.gate"),
        answer(entities="remote.plain"),
        options("Hub:21071"),
        first("accessory", "include", "remote", "lock"),
        answer(entities="0123456789abcdef0123456789abcdef"),
        answer(entities="lock.gate"),
        options("Hub:21071"),
        first("bridge", "include", "lock"),
        answer(entities=["lock.gate", "0123456789abcdef0123456789abcdef"]),
        answer(entities=["lock.gate", "lock.door"]),
        start(),
        answer(include_domains=["lock", "remote"]),
        answer(),
    ]),
    "options that change meanwhile": ([MINE, YAML], [
        options("Mine:21070"),
        again("Mine:21070", mode="bridge", devices=["one"], filter={
            "include_domains": ["lock"], "exclude_domains": [], "include_entities": [],
            "exclude_entities": ["lock.gate"]}),
        first("bridge", "exclude", "lock"),
        answer(entities=["lock.door"]),
        options("Yaml:21064"),
        again("Yaml:21064", mode="bridge", filter={"include_domains": ["lock"]}),
        answer(),
    ]),
    "from YAML": ([YAML], [options("Yaml:21064"), answer(), start()]),
}


FILTERS = [
    {}, None, [], {"include_domains": None}, {"include_domains": "light"},
    {"include_domains": ["light", 1, True]}, {"include_domains": [None]},
    {"exclude_domains": [["light"]]}, {"include_entity_globs": "light.*"},
    {"exclude_entity_globs": ["*.a", 2.5]}, {"include_entities": "light.a, LIGHT.B"},
    {"include_entities": ""}, {"include_entities": None}, {"exclude_entities": []},
    {"exclude_entities": ["Light.A"]}, {"exclude_entities": [" light.a"]},
    {"exclude_entities": ["0123456789abcdef0123456789abcdef"]}, {"exclude_entities": [1]},
    {"include_entities": ["light.a"], "domains": []}, {"include_things": []},
]


def filters():
    from homeassistant.components.homekit import FILTER_SCHEMA

    def config(of):
        try:
            return FILTER_SCHEMA(of).config
        except vol.Invalid:
            return None

    import voluptuous as vol
    return [[of, config(of)] for of in FILTERS]


def check_versions():
    for name, version in PINNED.items():
        got = importlib.metadata.version(name)
        assert got == version, f"{name} is {got}, not {version}"


class Socket:
    def bind(self, at):
        if at[1] in TAKEN:
            raise OSError


async def run(before, steps):
    import voluptuous_serialize
    from homeassistant import bootstrap, core, loader
    from homeassistant.components import homekit
    from homeassistant.components.homekit import config_flow, util
    from homeassistant.config_entries import (
        SIGNAL_CONFIG_ENTRY_CHANGED, ConfigEntries, ConfigEntry)
    from homeassistant.data_entry_flow import InvalidData
    from homeassistant.helpers import config_validation as cv, entity_registry as er
    from homeassistant.helpers.dispatcher import async_dispatcher_connect

    async def set_up(hass, entry):
        homekit._async_import_options_from_data_if_missing(hass, entry)
        return True

    with tempfile.TemporaryDirectory() as tmp:
        hass = core.HomeAssistant(tmp)
        hass.config.skip_pip = True
        await hass.config.async_load()
        loader.async_setup(hass)
        hass.config_entries = ConfigEntries(hass, {})
        await hass.config_entries.async_initialize()
        await bootstrap.async_load_base_functionality(hass)
        hass.set_state(core.CoreState.running)
        hass.config.components |= {"homekit", "ffmpeg", "http", "network", "camera", "zeroconf"}
        rows = er.async_get(hass)
        for entity, attributes in STATES.items():
            domain, name = entity.split(".")
            row = {k: {"hidden_by": er.RegistryEntryHider, "entity_category": er.EntityCategory}[k](v)
                   for k, v in ROWS.get(entity, {}).items()}
            if row:
                rows.async_get_or_create(domain, "test", name, suggested_object_id=name, **row)
            hass.states.async_set(entity, "on", attributes)
        for entry in before:
            entry = json.loads(json.dumps(entry))
            made = ConfigEntry(version=1, minor_version=1, domain="homekit", unique_id=None,
                               discovery_keys={}, subentries_data=(), **entry)
            hass.config_entries._entries[made.entry_id] = made

        def result(got):
            kind = str(got["type"])
            if kind != "form":
                # An options flow's has none.
                return {"type": kind, "title": got["title"], "options": got.get("options")}
            schema = got["data_schema"]
            if schema is not None:
                schema = voluptuous_serialize.convert(
                    schema, custom_serializer=cv.custom_serializer)
            return {"type": kind, "step_id": got["step_id"], "data_schema": schema,
                    "errors": got["errors"],
                    "description_placeholders": got["description_placeholders"]}

        def entries():
            return [{"title": e.title, "source": e.source, "data": dict(e.data),
                     "options": dict(e.options)}
                    for e in hass.config_entries.async_entries("homekit")]

        alone = config_flow._async_get_entity_ids_for_accessory_mode
        domains = config_flow._domains_set_from_entities

        # What subscribers to the entries are told, for each entry.
        told = {}

        @core.callback
        def heard(change, entry):
            told.setdefault(entry.title, []).append([change.value, entry.state.value])

        async_dispatcher_connect(hass, SIGNAL_CONFIG_ENTRY_CHANGED, heard)

        out = []
        with (
            patch.object(config_flow, "_async_get_entity_ids_for_accessory_mode",
                         lambda *of: sorted(alone(*of))),
            patch.object(config_flow, "_domains_set_from_entities",
                         lambda of: dict.fromkeys(sorted(domains(of)))),
            patch.object(util, "_get_test_socket", Socket),
            patch.object(homekit, "async_setup_entry", set_up),
            patch.object(config_flow.random, "choices", lambda *_, k: ["?"] * k),
        ):
            manager = flow = None
            for step in steps:
                try:
                    if "start" in step:
                        manager = hass.config_entries.flow
                        got = await manager.async_init("homekit", context={"source": step["start"]})
                    elif "options" in step:
                        manager = hass.config_entries.options
                        entry = next(e for e in hass.config_entries.async_entries("homekit")
                                     if e.title == step["options"])
                        had = "devices" in entry.options and list(entry.options["devices"])
                        got = await manager.async_init(entry.entry_id)
                    elif change := step.get("change"):
                        of = next(e for e in hass.config_entries.async_entries("homekit")
                                  if e.title == change["title"])
                        hass.config_entries.async_update_entry(of, options=change["options"])
                        got = await manager.async_configure(flow, None)
                    else:
                        got = await manager.async_configure(flow, dict(step["answer"]))
                except InvalidData as e:
                    out.append({**step, "invalid": e.schema_errors})
                    continue
                except ValueError as e:
                    out.append({**step, "raised": str(e)})
                    continue
                flow = got["flow_id"]
                if got.get("step_id") == "bridged_device_triggers":
                    got = await manager.async_configure(flow, {"devices": []})
                    kept = dict(entry.options)
                    del kept["devices"]
                    hass.config_entries.async_update_entry(
                        entry, options=kept if had is False else {**kept, "devices": had})
                for _ in range(3):
                    await hass.async_block_till_done()
                out.append({**step, "result": result(got), "entries": entries(),
                            "told": told})
                told = {}
        got = json.loads(json.dumps(out))
        states = [[s.entity_id, s.state, dict(s.attributes)] for s in hass.states.async_all()]
        await hass.async_stop(force=True)
        return {"before": before, "states": states, "steps": got}


def codes():
    import pyqrcode
    from pyhap.accessory import Accessory

    out = []
    for category, pin, setup_id in (
        (2, b"031-45-154", "AB12"), (6, b"999-99-998", "ZZZZ"), (31, b"000-00-001", "0000"),
        (2, b"518-08-582", "7OSX"), (1, b"123-45-670", "Q9QA"), (32, b"876-54-320", "HOME"),
    ):
        accessory = Accessory.__new__(Accessory)
        accessory.category = category

        class Driver:
            class state:
                pincode = pin
                setup_id = None
        Driver.state.setup_id = setup_id
        accessory.driver = Driver
        uri = accessory.xhm_uri()
        code = pyqrcode.create(uri)
        out.append({"category": category, "pin": pin.decode(), "setup_id": setup_id, "uri": uri,
                    "rows": ["".join(str(c) for c in row) for row in code.code]})
    return out


async def main():
    from homeassistant import core, loader
    from homeassistant.components.homekit import config_flow

    with tempfile.TemporaryDirectory() as tmp:
        hass = core.HomeAssistant(tmp)
        loader.async_setup(hass)
        names = await config_flow._async_name_to_type_map(hass)
        await hass.async_stop(force=True)
    runs = {name: await run(*plan) for name, plan in RUNS.items()}
    out = {"domains": list(names.items()), "rows": ROWS, "taken": sorted(TAKEN), "runs": runs,
           "codes": codes(), "filters": filters()}
    OUT.write_text(json.dumps(out, ensure_ascii=False, sort_keys=True, indent=1) + "\n")
    print(f"wrote {OUT}")


if __name__ == "__main__":
    check_versions()
    asyncio.run(main())
