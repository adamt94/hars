"""One synchronous transport per worker. Never log upstream exceptions."""

import hashlib
import json
import threading
import time

import cbor2
from smartthings_local.protocol.auth import CertificateAuth, FragmentingCertificateAuth
from smartthings_local.protocol.dtls_probe import probe_dtls_ports
from smartthings_local.protocol.dtls_session import DtlsCoapSession
from smartthings_local.protocol.ocf_discovery import discover_ocf_secure_ports

from washer import (
    ALARM,
    REMOTE,
    POWER,
    CORE,
    COURSE,
    ENERGY,
    EXTRA,
    OP,
    SET,
    WATER,
    require,
)


def endpoint(host):
    for port in (5683, 49153):
        ports = discover_ocf_secure_ports(
            host, discovery_port=port, timeout=1, retries=0
        ).ports
        for candidate in dict.fromkeys((49154, 49155, *ports)):
            if candidate in ports and 49152 <= candidate <= 49160:
                return candidate
    selected = probe_dtls_ports(
        host, range(49152, 49161), preferred_port=49154, timeout=2, retries=0
    ).selected_port
    if not selected or not 49152 <= selected <= 49160:
        raise TimeoutError
    return selected


def parts(path):
    return path.strip("/").split("/")


def links(body):
    # Some OCF directories group the links by device. Never combine
    # different device directories into one authorized resource set.
    if isinstance(body, list) and any(
        isinstance(row, dict) and "links" in row for row in body
    ):
        require(len(body) == 1, "Ambiguous device directory")
        body = body[0]
    if isinstance(body, dict):
        body = body.get("links", [])
    return {
        r["href"]: r
        for r in body or []
        if isinstance(r, dict) and isinstance(r.get("href"), str)
    }


PUSH = (OP, POWER, REMOTE, COURSE, ALARM)


class Transport:
    session = None

    def __init__(self, host, folder, observe, lost, stop):
        self.folder = folder
        self.observe = observe
        self.lost = lost
        self.registered = threading.Event()
        self.pending = set()
        self.closed = threading.Event()
        self.stop = stop
        key = folder / "key.pem"
        cert = folder / "cert.pem"
        require(
            key.is_file() and cert.is_file() and not key.stat().st_mode & 0o077,
            "Install owner certificate and private key (0600)",
        )
        port = endpoint(host)
        memo = folder / "fragment"
        for fragment in [True] if memo.exists() else [False, True]:
            self.closed.clear()
            provider = FragmentingCertificateAuth if fragment else CertificateAuth
            self.session = DtlsCoapSession(
                host,
                port,
                auth=provider.from_files(cert, key),
                write_max_attempts=1,
                on_observe_delivery=self.delivery,
                on_observe_error=lost,
            )
            try:
                self.established = False
                self.session.connect(timeout=6)
                self.established = True
                self.session.start_reader()
                self.validate()
                if lost:
                    threading.Thread(target=self.monitor, daemon=True).start()
                if fragment:
                    memo.touch()
                break
            except TimeoutError:
                self.close()
                if fragment or stop.wait(12):
                    raise
            except Exception:
                self.close()
                raise

    def monitor(self):
        self.session.join()
        if not self.closed.is_set() and not self.stop.is_set():
            self.lost()

    def close(self):
        self.closed.set()
        if self.session:
            if self.established:
                self.session.close()
            else:
                self.session.abort()

    def delivery(self, event):
        if event.registration and event.sequence is not None:
            self.pending.discard(event.href)
            if not self.pending:
                self.registered.set()
        self.observe(event.href, event.payload)

    def get(self, path, query=()):
        if self.stop.is_set():
            raise ConnectionAbortedError
        code, data = self.session.get(
            parts(path), query=query, timeout=4, max_payload_bytes=131072
        )
        if code in (129, 131):
            raise PermissionError
        if code in (132, 133, 134):
            return None
        if code != 69:
            raise ConnectionError
        return cbor2.loads(data)

    def validate(self):
        d = self.get("/oic/d")
        p = self.get("/oic/p")
        directory = links(self.get("/oic/res"))
        identity = [d.get("di"), p.get("pi"), p.get("mnmo"), p.get("mnfv")]
        require(
            all(isinstance(x, str) and x for x in identity) and directory,
            "Missing washer identity or access",
        )
        fingerprint = hashlib.sha256(json.dumps(identity).encode()).hexdigest()
        pin = self.folder / "identity"
        if not pin.exists():
            with pin.open("x") as f:
                f.write(fingerprint)
        require(
            pin.read_text() == fingerprint,
            "Device or firmware changed. Repeat owner verification",
        )
        # WW90DG6U85LBU1 lists only infrastructure in /oic/res.
        # Probe the known collection on the same authenticated connection.
        try:
            rows = links(self.get("/device/0", ("if=oic.if.b",)))
        except TimeoutError:
            rows = {}
        self.batch = any("rep" in r for r in rows.values())
        self.paths = []
        for path in (*CORE, *EXTRA, ENERGY, WATER):
            if (
                path in rows
                or path in directory
                or (path in CORE and isinstance(self.get(path), dict))
            ):
                self.paths.append(path)
        require({OP, COURSE, SET} <= set(self.paths), "Missing washer resources")
        self.watched = [parts(h) for h in PUSH if h in self.paths]
        self.fingerprint = fingerprint

    def renew(self):
        self.registered.clear()
        self.pending = {"/" + "/".join(p) for p in self.watched}
        if not self.pending:
            return False
        # Registration is a single datagram. Retry only missing relations,
        # never a POST. A late confirmation can arrive during the retry.
        for _ in range(2):
            if self.stop.is_set():
                raise ConnectionAbortedError
            missing = [parts(h) for h in self.pending.copy()]
            if missing:
                self.session.refresh_observes(missing)
            if self.registered.wait(6):
                return len(self.watched) == len(PUSH)
        return False

    def read(self, *, guarded=False):
        start = time.monotonic()
        rows = {}
        if self.batch:
            body = self.get("/device/0", ("if=oic.if.b",))
            rows = links(body or [])
            self.batch = any("rep" in r for r in rows.values())
        result = {}
        for path in self.paths:
            rep = rows.get(path, {}).get("rep")
            # A collection can lag panel changes. Never authorize or confirm
            # an action from the summary, even when it has all the keys.
            if (guarded and path in CORE) or not isinstance(rep, dict):
                rep = self.get(path)
            if isinstance(rep, dict):
                result[path] = rep
        if time.monotonic() - start > 15:
            raise TimeoutError
        return result

    def post(self, path, data):
        if self.stop.is_set():
            raise ConnectionAbortedError
        code, _ = self.session.post(parts(path), cbor2.dumps(data), timeout=6)
        require(code in (68, 69), "Command refused. Check panel")
