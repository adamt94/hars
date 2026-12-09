#!/usr/bin/env python3
"""Vectors for adding an MQTT broker from the UI.

    python3.14 -m venv .venv-mqtt
    .venv-mqtt/bin/pip install homeassistant==2026.6.1 paho-mqtt==2.1.0 \
        aiohasupervisor==0.4.3
    .venv-mqtt/bin/python -I scripts/vectors/mqtt_flow.py
    cargo test -p ha-api config_entries

Runs on `config_flow.py`'s Home Assistant 2026.6.1 (its `run`) with `mqtt`
(its `config_flow.py`: the `user` and `broker` steps, and `client.py`'s
`try_connection`) on paho-mqtt 2.1.0, against `mqtt.py`'s fake broker on
127.0.0.1, port 41883. An `api` step changes how the broker answers from
then on: `mqtt_ok` (it takes every connection), `mqtt_refuse` (it answers a
CONNECT with "bad user name or password": 0x86 on MQTT 5, 4 before) or
`mqtt_down` (nothing listens on the port).

It writes crates/ha-api/src/config_entries/vectors/mqtt_flow.json: for each
scenario its steps, as `config_flow.py` writes them, each with `requests`:
the CONNECT packets the broker got during the step (decoded as `mqtt.py`
decodes them, a random client id written as `<random>`), with `then`: the
packets that connection sent afterwards (only for connections that are
closed by the end of the step: the flow's own test; the entry's client
stays connected), and the entries stored at the end. A selector's config
has its keys sorted (HA's order changes from run to run).

The port is written as Home Assistant used it (41883): the Rust test
replaces it with its own broker's. Placeholders are `config_flow.py`'s.
Run it twice: the output must not change.
"""

import asyncio
import importlib.metadata
import json
import os
import pathlib
import sys

# After the standard library: this directory has an `http.py` of its own.
sys.path.append(str(pathlib.Path(__file__).resolve().parent))

import config_flow as cf  # noqa: E402
import mqtt  # noqa: E402

OUT = cf.API_OUT / "mqtt_flow.json"
PINNED = {"homeassistant": "2026.6.1", "paho-mqtt": "2.1.0", "aiohttp": "3.13.5",
          "voluptuous": "0.15.2", "voluptuous-serialize": "2.7.0"}
PORT = 41883
HOST = "127.0.0.1"


class Refusing(mqtt.Broker):
    """`mqtt.py`'s broker, which can refuse a CONNECT or not listen."""

    def __init__(self):
        super().__init__(v5=True)
        self.port = PORT
        self.mode = "mqtt_ok"
        self.packets = {}  # connection index -> its packets, in order

    def answer(self, conn, p):
        self.packets.setdefault(conn.index, []).append(p)
        if p["type"] == "CONNECT" and self.mode == "mqtt_refuse":
            conn.send(b"\x20\x03\x00\x86\x00" if conn.v5 else b"\x20\x02\x00\x04")
            return False
        return super().answer(conn, p)


class Backend:
    """What `cf.run` talks to: the broker."""

    domain = "mqtt"

    def __init__(self):
        self.broker = Refusing()
        self.seen = 0

    async def start(self):
        await self.broker.run()

    async def stop(self):
        await self.broker.close()

    def set(self, mode):
        self.broker.mode = mode
        loop = asyncio.get_event_loop()
        if mode == "mqtt_down":
            self.broker.server.close()
        elif not self.broker.server.is_serving():
            loop.create_task(self.broker.run())

    def take(self):
        """The connections opened since the last step."""
        out = []
        for index in range(self.seen, len(self.broker.conns)):
            packets = self.broker.packets.get(index, [])
            if not packets:
                continue
            connect = dict(packets[0])
            if len(connect.get("client_id", "")) == 22:
                connect["client_id"] = "<random>"
            conn = self.broker.conns[index]
            closed = conn.writer.is_closing() or not conn.connected
            record = {"connect": connect}
            if closed:
                record["then"] = packets[1:]
            out.append(record)
        self.seen = len(self.broker.conns)
        return out


START = cf.http("POST", cf.FLOW, {"handler": "mqtt", "show_advanced_options": False})
BASIC = {"broker": HOST, "port": PORT}


def answer(body):
    return cf.http("POST", f"{cf.FLOW}/<flow:1>", body)


# (name, what it shows, subscriptions, steps)
SCENARIOS = [
    ("add",
     "The broker's address, the connection test, the entry; then a second flow is"
     " refused: `mqtt` allows one entry.",
     cf.SUBSCRIBE,
     [START, answer(BASIC), cf.ENTRIES,
      cf.http("POST", cf.FLOW, {"handler": "mqtt", "show_advanced_options": False})]),
    ("credentials",
     "A user name and password on MQTT 3.1.1: the test connects with them, and the"
     " entry keeps them.",
     [],
     [START, answer({**BASIC, "username": "hars", "password": "secret-one",
                     "protocol": "3.1.1"})]),
    ("refused",
     "The broker refuses the credentials: the form again with `cannot_connect` and"
     " no fields (HA returns before it builds them), so typing again is refused;"
     " sending it empty brings the fields back, and then the broker takes them.",
     [],
     [cf.api("mqtt_refuse"), START,
      answer({**BASIC, "username": "hars", "password": "wrong"}),
      cf.api("mqtt_ok"),
      answer({**BASIC, "username": "hars", "password": "secret-one"}),
      answer({}),
      answer({**BASIC, "username": "hars", "password": "secret-one"})]),
    ("nobody",
     "Nothing listens at the address: `cannot_connect`; the dialog is closed.",
     [],
     [cf.api("mqtt_down"), START, answer(BASIC),
      cf.http("DELETE", f"{cf.FLOW}/<flow:1>")]),
    ("advanced",
     "The advanced options: the form with them, then a client id and keepalive of"
     " the user's own.",
     [],
     [START, answer({**BASIC, "advanced_options": True}),
      answer({**BASIC, "client_id": "hars-test", "keepalive": 30})]),
    ("invalid",
     "Answers the form's schema refuses, one with no broker, then a port sent as"
     " text, which it takes.",
     [],
     [START,
      answer({"broker": HOST, "port": 0}),
      answer({"broker": HOST, "port": 70000.5}),
      answer({"broker": HOST, "port": "x"}),
      answer({"broker": HOST, "port": PORT, "protocol": "4"}),
      answer({"broker": 5, "port": PORT}),
      answer({"port": PORT}),
      answer({**BASIC, "advanced_options": True, "keepalive": 10}),
      answer({**BASIC, "port": str(PORT)})]),
    ("user",
     "A user who isn't an admin can't start the flow.",
     [],
     [cf.http("POST", cf.FLOW, {"handler": "mqtt", "show_advanced_options": False},
              user="user")]),
]


def sort_selectors(value):
    """A selector's config, its keys sorted: HA fills in its defaults in an
    order that changes from run to run."""
    if isinstance(value, dict):
        if isinstance(value.get("selector"), dict):
            for kind, config in value["selector"].items():
                if isinstance(config, dict):
                    value["selector"][kind] = dict(sorted(config.items()))
        for v in value.values():
            sort_selectors(v)
    elif isinstance(value, list):
        for v in value:
            sort_selectors(v)


def check_versions():
    for pkg, want in PINNED.items():
        have = importlib.metadata.version(pkg)
        if have != want:
            sys.exit(f"{pkg} is {have}; these vectors are made with {want}")


def with_configuration_yaml():
    """`mqtt`'s setup reads `configuration.yaml`, which `cf.run`'s config
    directory doesn't have: an empty one."""
    made = cf.tempfile.mkdtemp

    def mkdtemp(*args, **kwargs):
        path = made(*args, **kwargs)
        (pathlib.Path(path) / "configuration.yaml").write_text("{}\n")
        return path

    cf.tempfile.mkdtemp = mkdtemp


async def main():
    check_versions()
    with_configuration_yaml()
    scenarios = []
    for name, doc, subscriptions, steps in SCENARIOS:
        result = await cf.run(subscriptions, json.loads(json.dumps(steps)), Backend())
        result.pop("snapshots")
        for key in ("devices", "entities", "states", "areas"):
            result.pop(key)
        sort_selectors(result)
        scenarios.append({"name": name, "doc": doc, **result})
    cf.write(OUT, {"scenarios": scenarios})


if __name__ == "__main__":
    asyncio.run(main())
    # As `config_flow.py`: skip CPython's teardown.
    sys.stdout.flush()
    os._exit(0)
