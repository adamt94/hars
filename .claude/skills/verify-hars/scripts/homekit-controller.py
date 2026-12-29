#!/usr/bin/env python3
"""A stand-in for Apple Home: a controller for hars' HomeKit bridge.

    homekit-controller.py seed CONFIG_DIR PORT   # add a bridge to a config
    homekit-controller.py run PORT               # then commands on stdin

Needs aiohomekit 3.2.20, the library Home Assistant's own HomeKit Device
runs on, in a virtual environment. Talks to 127.0.0.1 only. Commands:

    pair CODE            pair, and list what the bridge has
    list                 list it again
    set NAME CHAR VALUE  e.g. `set Plug 25 true` (25 is On)
    unpair

What the bridge tells is printed as it comes.
"""

import asyncio
import json
import pathlib
import sys
from types import SimpleNamespace

NAME, INFORMATION = "23", "3E"


def seed(directory, port):
    store = pathlib.Path(directory) / ".storage/core.config_entries"
    store.parent.mkdir(parents=True, exist_ok=True)
    kept = {"version": 1, "minor_version": 5, "key": "core.config_entries",
            "data": {"entries": []}}
    if store.exists():
        kept = json.loads(store.read_text())
    now = "2026-01-01T00:00:00+00:00"
    entry = {
        "created_at": now, "modified_at": now, "disabled_by": None, "discovery_keys": {},
        "domain": "homekit", "entry_id": "stand-in-bridge", "minor_version": 1, "version": 1,
        "pref_disable_new_entities": False, "pref_disable_polling": False, "source": "user",
        "subentries": [], "title": f"Test Bridge:{port}", "unique_id": None,
        "data": {"name": "Test Bridge", "port": port, "exclude_accessory_mode": True},
        "options": {"mode": "bridge", "filter": {
            "include_domains": ["climate", "cover", "light", "sensor", "switch"],
            "include_entities": [], "exclude_domains": [], "exclude_entities": []}}}
    kept["data"]["entries"].append(entry)
    store.write_text(json.dumps(kept))


def short(kind):
    return kind.split("-")[0].lstrip("0")


async def run(port):
    from aiohomekit.characteristic_cache import CharacteristicCacheMemory
    from aiohomekit.controller.ip.discovery import IpDiscovery

    controller = SimpleNamespace(pairings={}, _char_cache=CharacteristicCacheMemory())
    at = SimpleNamespace(address="127.0.0.1", addresses=["127.0.0.1"], port=port,
                         feature_flags=0, name="bridge", id="", config_num=0, state_num=0)
    pairing, all_ = None, []

    def told(news):
        print("told", {f"{a}.{i}": v.get("value") for (a, i), v in news.items()}, flush=True)

    async def show():
        nonlocal all_
        all_ = await pairing.list_accessories_and_characteristics()
        events = []
        for accessory in all_:
            for service in accessory["services"]:
                shown = {short(c["type"]): c.get("value") for c in service["characteristics"]}
                print(accessory["aid"], short(service["type"]), shown, flush=True)
                events += [(accessory["aid"], c["iid"]) for c in service["characteristics"]
                           if "ev" in c["perms"]]
        await pairing.subscribe(events)

    lines = asyncio.StreamReader()
    protocol = asyncio.StreamReaderProtocol(lines)
    await asyncio.get_running_loop().connect_read_pipe(lambda: protocol, sys.stdin)
    while line := (await lines.readline()).decode():
        what, *rest = line.split()
        try:
            if what == "pair":
                finish = await IpDiscovery(controller, at).async_start_pairing("it")
                pairing = await finish(rest[0])
                pairing.dispatcher_connect(told)
                await show()
            elif what == "list":
                await show()
            elif what == "set":
                name, kind, value = rest
                for accessory in all_:
                    info, *others = accessory["services"]
                    if not any(c.get("value") == name for c in info["characteristics"]):
                        continue
                    iid = next(c["iid"] for s in others for c in s["characteristics"]
                               if short(c["type"]) == kind)
                    put = [(accessory["aid"], iid, json.loads(value))]
                    print("set", await pairing.put_characteristics(put), flush=True)
            elif what == "unpair":
                print("unpaired", await pairing.remove_pairing(
                    pairing.pairing_data["iOSPairingId"]), flush=True)
        except Exception as e:  # noqa: BLE001
            print(f"{what}: {type(e).__name__}: {e}", flush=True)


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["seed", directory, port]:
            seed(directory, int(port))
        case ["run", port]:
            asyncio.run(run(int(port)))
        case _:
            sys.exit(__doc__)
