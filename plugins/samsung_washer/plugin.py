import fcntl
import ipaddress
import json
import logging
import os
import socket
import sys
import threading
import time
from datetime import datetime
from pathlib import Path
from zoneinfo import ZoneInfo

import cbor2

from transport import Transport
from washer import (
    ALARM,
    CORE,
    DIALS,
    SET,
    COURSE,
    LIMITS,
    OP,
    POWER,
    REMOTE,
    VS,
    P,
    Sequence,
    Unsafe,
    guard,
    require,
    snapshot,
)


def save(path, data):
    tmp = path.with_suffix(".new")
    with tmp.open("w") as stream:
        json.dump(data, stream)
        stream.flush()
        os.fsync(stream.fileno())
    tmp.replace(path)


def load(path):
    return json.loads(path.read_text()) if path.exists() else {}


UNITS = {
    "remaining": ("min", "duration"),
    "delay": ("min", "duration"),
    "percentage": ("%", None),
    "water_litres": ("L", "water"),
    "energy_kwh": ("kWh", "energy"),
    "saved_kwh": ("kWh", "energy"),
}


class StorageError(Exception):
    pass


class Worker(threading.Thread):
    def __init__(self, entry, host, folder, send):
        super().__init__(daemon=True)
        self.entry, self.host, self.folder, self.send = entry, host, folder, send
        self.seq = Sequence()
        self.stop = threading.Event()
        self.wake = threading.Event()
        self.cancel = threading.Event()
        self.loss = threading.Event()
        self.interlock = threading.Event()
        self.lock = threading.Lock()
        self.pending = None
        self.buttons = set()
        self.entities = {}
        self.last = {}
        self.file = folder / "sequence.json"
        self.link = None
        self.lease = None
        self.controls = set()
        self.changed = 0

    def emit(self, method, **args):
        if not self.stop.is_set():
            self.send(dict(method=method, params=dict(entry_id=self.entry, **args)))

    def publish(self, key, value, attributes=None, domain=None, **fields):
        domain = domain or ("binary_sensor" if type(value) == bool else "sensor")
        uid = self.entry + "_" + key
        if self.entities.get(key) != (domain, fields):
            self.emit(
                "entity.upsert",
                unique_id=uid,
                device_identifier=self.entry,
                domain=domain,
                name="Washer " + key.replace("_", " "),
                **fields,
            )
            self.entities[key] = (domain, fields)
        state = ("on" if value else "off") if type(value) == bool else str(value)
        if self.last.get(key) != (state, attributes):
            self.emit(
                "state.set", unique_id=uid, state=state, attributes=attributes or {}
            )
            self.last[key] = (state, attributes)

    def report(self, *, failing=False):
        q = self.seq
        data = dict(phase=q.phase, reason=q.reason, step=q.step + 1, last=q.last)
        try:
            save(self.file, data)
        except OSError:
            if not failing:
                raise StorageError from None
        self.publish("sequence", q.phase, data)
        self.publish("failure", q.reason or "none")

    def recover(self):
        data = load(self.file)
        q = self.seq
        q.last = data.get("last", "")
        q.phase = data.get("phase", "idle")
        q.step = data.get("step", 1) - 1
        q.reason = data.get("reason", "")
        if q.busy:
            q.finish("Interrupted during " + q.phase + ". Check panel")
        self.report()

    def observe(self, path, payload):
        # The library orders Observe sequences. A partial representation can veto
        # a write immediately, but never supplies positive evidence for a start.
        if self.stop.is_set():
            return
        try:
            rep = cbor2.loads(payload)
            for href, key, safe in (
                (REMOTE, "value", True),
                (POWER, "value", True),
                (VS, P + "remoteControlEnabled", "true"),
                (ALARM, P + "items", []),
                (OP, P + "delayEndTime", "00:00:00"),
            ):
                if path == href and key in rep and rep[key] != safe:
                    self.interlock.set()
            if (
                path == OP
                and self.seq.phase == "armed"
                and (
                    rep.get(P + "state", "Ready") != "Ready"
                    or rep.get(P + "progress", "None") != "None"
                )
            ):
                self.interlock.set()
            if path == OP and rep.get(P + "state") == "Pause":
                self.interlock.set()
        except Exception:
            self.loss.set()
        self.changed += 1
        self.wake.set()

    def lost(self, *args):
        self.loss.set()
        self.wake.set()

    def submit(self, p):
        name = p["unique_id"].removeprefix(self.entry + "_")
        with self.lock:
            require(p["unique_id"] == self.entry + "_" + name, "Invalid target")
            if name in self.controls:
                number = name == "delay_hours"
                require(
                    p["domain"] == ("number" if number else "select")
                    and p["service"] == ("set_value" if number else "select_option"),
                    "Invalid service",
                )
                name = (name, p["data"]["value" if number else "option"])
            else:
                require(
                    name in self.buttons
                    and p["domain"] == "button"
                    and p["service"] == "press",
                    "Unsupported control",
                )
            if name == "cancel":
                self.cancel.set()
            else:
                require(not self.pending and not self.cancel.is_set(), "Busy")
                require(
                    (name == "overnight" and self.seq.phase == "armed")
                    or (
                        name != "overnight"
                        and not self.seq.busy
                        and (self.seq.phase != "attention" or name == "acknowledge")
                    ),
                    "Sequence locked",
                )
                self.pending = name
            self.wake.set()

    def wall(self):
        return datetime.now(self.zone)

    def read(self, *, guarded=True):
        for _ in range(3):
            generation = self.changed
            r = self.link.read(guarded=guarded)
            if self.loss.is_set():
                raise ConnectionError
            if generation == self.changed:
                break
        else:
            raise TimeoutError
        self.generation = generation
        self.fresh_until = time.monotonic() + 5
        reading = snapshot(r, self.wall())
        s, masks, allowed = reading
        for k, v in s.items():
            attrs = {}
            if k == "course":
                attrs["supported"] = list(masks)
            if k in allowed:
                attrs["allowed"] = allowed[k]
            if k in UNITS:
                unit, device = UNITS[k]
                self.publish(k, v, attrs, unit_of_measurement=unit, device_class=device)
            else:
                self.publish(k, v, attrs)
        for control in self.controls:
            key = control.removeprefix("set_")
            if key == "delay_hours" and "delay" in s:
                self.publish(
                    control,
                    s["delay"] / 60,
                    domain="number",
                    min_value=0,
                    max_value=24,
                    step=1,
                )
            elif key in s and allowed.get(key) and s.get("course") in ("1C", "28"):
                self.publish(
                    control,
                    s[key],
                    {"options": allowed[key]},
                    domain="select",
                    options=allowed[key],
                )
            elif control in self.entities:
                domain, fields = self.entities[control]
                self.publish(control, "unavailable", domain=domain, **fields)
        for k, (domain, _) in list(self.entities.items()):
            if (
                k not in s
                and k not in ("sequence", "failure", "availability", "capabilities")
                and domain in ("sensor", "binary_sensor")
            ):
                self.publish(k, "unavailable", domain=domain, **self.entities[k][1])
        return reading

    def post(self, command):
        self.seq.check(time.monotonic())
        require(
            not (
                self.cancel.is_set()
                or self.stop.is_set()
                or self.interlock.is_set()
                or self.loss.is_set()
            )
            and self.changed == self.generation
            and time.monotonic() < self.fresh_until,
            "Readiness changed",
        )
        self.link.post(*command)

    def manual(self, name, reading):
        if isinstance(name, tuple):
            control, value = name
            key = control.removeprefix("set_")
            delay = key == "delay_hours"
            s = guard(reading, allow_delay=delay)
            self.seq.ready(s)
            require(s["course"] in ("1C", "28"), "Unsupported course")
            if delay:
                require(
                    type(value) in (float, int)
                    and 0 <= value <= 24
                    and value == int(value),
                    "Invalid hours",
                )
                command = OP, {P + "delayEndTime": f"{int(value):02}:00:00"}
                key, value = "delay", value * 60
            else:
                choices = reading[2].get(key, [])
                require(len(choices) > 1 and value in choices, "Setting locked")
                command = SET, {P + key: value}
            self.post(command)
            self.stop.wait(1)
            actual = guard(self.read(), allow_delay=delay)
            require(
                actual["course"] == s["course"] and actual[key] == value,
                "Setting refused",
            )
            return
        s = guard(reading)
        key = "state"
        if name in ("eco", "drain_spin"):
            self.seq.ready(s)
            key = "course"
            expected = "1C" if name == "eco" else "28"
            command = COURSE, {P + "options": ["Course_" + expected]}
        else:
            require(
                s["state"]
                in {
                    "run": ("Ready", "Pause"),
                    "pause": ("Run",),
                    "stop": ("Run", "Pause"),
                }[name],
                "Invalid operation",
            )
            if name == "run":
                require(
                    s["course"] in ("1C", "28"),
                    "Run and resume support only Eco and Drain/Spin",
                )
            if s["state"] == "Ready":
                self.seq.ready(s)
            expected = {"run": "Run", "pause": "Pause", "stop": "Ready"}[name]
            command = OP, {P + "state": expected}
        self.post(command)
        self.stop.wait(1)
        require(
            guard(self.read()).get(key) == expected, "Write unconfirmed. Check panel"
        )

    def tick(self, name):
        q = self.seq
        with self.lock:
            cancelled = self.cancel.is_set()
            if cancelled:
                if q.busy or name or self.pending:
                    q.finish("Cancelled. Check panel")
                self.pending = None
                self.cancel.clear()
        if cancelled:
            self.report()
            return
        if name == "acknowledge":
            if q.phase == "attention":
                q.phase = "idle"
                q.reason = ""
                self.report()
            return
        if not q.busy:
            self.interlock.clear()
        q.check(time.monotonic())
        reading = self.read()
        if not name and not q.busy:
            return
        require(not self.interlock.is_set(), "Interlock changed")
        if name == "arm":
            q.arm(reading, self.wall(), time.monotonic())
            self.report()
            return
        if name and name != "overnight":
            self.manual(name, reading)
            return
        while q.busy:
            before = q.phase
            command = q.advance(
                reading, self.wall(), time.monotonic(), self.limits, name == "overnight"
            )
            if before != q.phase:
                self.report()
            if not command:
                return
            self.post(command)
            if self.stop.wait(1) or self.cancel.is_set():
                return
            reading = self.read()
            if q.phase == "select":
                target = command[1][P + "options"][0].removeprefix("Course_")
                previous = None
                while True:
                    q.check(time.monotonic())
                    require(not self.interlock.is_set(), "Interlock changed")
                    state = guard(reading, settling=True)
                    current = q.signature(state) if state else None
                    if state and current == previous and state["course"] == target:
                        break
                    previous = current
                    if self.stop.wait(1) or self.cancel.is_set():
                        return
                    reading = self.read()

    def run(self):
        error = "Connection lost. Check LAN and certificate profile"
        try:
            self.folder.mkdir(mode=0o700, parents=True, exist_ok=True)
            self.folder.chmod(0o700)
            self.lease = (self.folder / "worker.lock").open("a")
            fcntl.flock(self.lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.emit(
                "device.upsert",
                identifier=self.entry,
                name="Samsung washer",
                manufacturer="Samsung",
            )
            self.recover()
            config = load(self.folder / "owner.json")
            self.zone = ZoneInfo(config.get("timezone", "Europe/London"))
            self.limits = {k: config.get(k, v) for k, v in LIMITS.items()}
            require(
                all(
                    type(x) == int and 0 < x <= LIMITS[k]
                    for k, x in self.limits.items()
                ),
                "Invalid deadlines",
            )
            self.link = Transport(
                self.host, self.folder, self.observe, self.lost, self.stop
            )
            reading = self.read(guarded=False)
            confirmed = self.link.renew()
            if (
                not confirmed
                and config.get("manual") is True
                and set(CORE) <= set(self.link.paths)
            ):
                raise Unsafe(
                    "Observe registration incomplete. Check LAN or disable manual control"
                )
            if (
                config.get("identity") == self.link.fingerprint
                and set(CORE) <= set(self.link.paths)
                and confirmed
                and {"1C", "28"} <= reading[1].keys()
            ):
                if config.get("manual") is True:
                    self.buttons.update(["eco", "drain_spin", "run", "pause", "stop"])
                    if config.get("settings") is True:
                        self.controls = {"set_" + k for k in DIALS}
                        if config.get("delay") is True:
                            self.controls.add("delay_hours")
                        self.read()
                    if config.get("chain") is True:
                        self.buttons.update(["arm", "overnight", "cancel"])
            self.publish(
                "capabilities",
                "chain"
                if "arm" in self.buttons
                else ("manual" if self.buttons else "monitor"),
                {
                    "observed_paths": ["/" + "/".join(p) for p in self.link.watched],
                    "confirmed": bool(confirmed),
                    "courses": list(reading[1]),
                },
            )
            self.buttons.add("acknowledge")
            for key in sorted(self.buttons):
                self.publish(key, "unknown", domain="button")
            self.publish("availability", True)
            self.emit("entry.status", state="loaded")
            renewal = time.monotonic() + 900
            while not self.stop.is_set():
                q = self.seq
                now = time.monotonic()
                due = min(
                    renewal,
                    q.deadline,
                    q.overall,
                    now
                    + (
                        {"start": 5, "returning": 10}.get(q.phase, 60)
                        if q.busy
                        else float("inf")
                    ),
                )
                self.wake.wait(max(0, due - now))
                self.wake.clear()
                if self.stop.is_set():
                    return
                if self.loss.is_set():
                    raise ConnectionError
                if time.monotonic() >= renewal:
                    if not self.link.renew() and "run" in self.buttons:
                        raise ConnectionError
                    renewal = time.monotonic() + 900
                with self.lock:
                    name = self.pending
                try:
                    self.tick(name)
                except Unsafe as e:
                    q.finish(str(e))
                    self.report()
                # Preserve a failed in-flight command until the outer handler
                # records attention, even for a manual Run with a lost ACK.
                if name:
                    with self.lock:
                        self.pending = None
        except StorageError:
            error = "Cannot save sequence. Check disk and permissions"
            self.seq.finish(error)
        except Unsafe as e:
            error = str(e)
        except TimeoutError:
            error = "Timeout. Check LAN and certificate profile"
        except BlockingIOError:
            error = "Previous connection still closing"
        except PermissionError:
            error = "Access rejected. Check owner credentials"
        except Exception:
            pass
        finally:
            try:
                if not self.stop.is_set():
                    if self.seq.busy or self.pending:
                        self.seq.finish(error + ". Check panel before retry")
                    if self.seq.phase == "attention":
                        self.report(failing=True)
                    for key, (domain, _) in list(self.entities.items()):
                        if key not in (
                            "sequence",
                            "failure",
                            "availability",
                            "capabilities",
                        ):
                            self.publish(
                                key,
                                "unavailable",
                                domain=domain,
                                **self.entities[key][1],
                            )
                    self.publish("availability", False)
                    self.emit("entry.status", state="setup_retry", reason=error)
            finally:
                try:
                    if self.link:
                        self.link.close()
                finally:
                    if self.lease:
                        self.lease.close()


class Plugin:
    worker = None

    def __init__(self, send):
        self.send = send

    def close(self):
        if self.worker:
            self.worker.stop.set()
            self.worker.wake.set()
            if self.worker.is_alive():
                self.worker.join(timeout=1.5)
            self.worker = None

    def call(self, m, p):
        if m == "initialize":
            require(p["protocol_version"] == 1, "Protocol mismatch")
            self.root = Path(
                os.environ.get(
                    "WASHER_DATA",
                    Path(__file__).resolve().parent.parent / ".data" / "samsung_washer",
                )
            )
            return dict(protocol_version=1, plugin_version="0.1.0")
        if m == "flow.step":
            host = (p.get("input") or {}).get("host", "")
            try:
                ip = ipaddress.IPv4Address(host)
                if any(
                    ip in ipaddress.ip_network(n)
                    for n in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")
                ):
                    return dict(
                        type="create_entry",
                        title="Samsung washer",
                        unique_id="washer",
                        data=dict(host=str(ip)),
                    )
            except ValueError:
                pass
            return dict(
                type="form",
                step_id="user",
                schema=[dict(name="host", required=True, kind=dict(type="string"))],
                errors={"host": "invalid_host"} if p.get("input") else {},
            )
        if m == "entry.setup":
            host = str(ipaddress.IPv4Address(p["data"]["host"]))
            require(
                self.call("flow.step", dict(input=dict(host=host)))["type"]
                == "create_entry",
                "LAN IP required",
            )
            self.close()
            self.worker = Worker(p["entry_id"], host, self.root / host, self.send)
            self.worker.start()
        elif m == "entity.call":
            require(
                self.worker
                and self.worker.is_alive()
                and self.worker.entry == p["entry_id"],
                "Offline",
            )
            self.worker.submit(p)
        elif m in ("entry.unload", "shutdown"):
            self.close()
        elif m != "flow.cancel":
            raise Unsafe("Unknown method")
        return {}


def serve(reader, writer):
    lock = threading.Lock()

    def send(frame):
        with lock:
            writer.write(json.dumps(dict(jsonrpc="2.0", **frame)).encode() + b"\n")
            writer.flush()

    plugin = Plugin(send)
    try:
        while line := reader.readline(262145):
            if len(line) > 262144:
                return
            req = json.loads(line)
            if "method" not in req:
                continue
            try:
                reply = dict(result=plugin.call(req["method"], req.get("params") or {}))
            except Exception as e:
                reply = dict(
                    error=dict(
                        code=-32000,
                        message=str(e) if isinstance(e, Unsafe) else "Invalid request",
                    )
                )
            if "id" in req:
                send(dict(id=req["id"], **reply))
            if req["method"] == "shutdown":
                return
    finally:
        plugin.close()


if __name__ == "__main__":
    os.umask(0o077)
    logging.disable(logging.CRITICAL)
    if len(sys.argv) == 1:
        serve(sys.stdin.buffer, sys.stdout.buffer)
    else:
        path = Path(sys.argv[1])
        if path.is_socket():
            path.unlink()
        with socket.socket(socket.AF_UNIX) as sock:
            sock.bind(str(path))
            sock.listen(1)
            while True:
                conn, _ = sock.accept()
                with conn, conn.makefile("rb") as r, conn.makefile("wb") as w:
                    try:
                        serve(r, w)
                    except (OSError, ValueError):
                        pass
