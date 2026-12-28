"""One synchronous transport per worker. Never log upstream exceptions."""

import hashlib
import json
import time

import cbor2
from smartthings_local.protocol.auth import CertificateAuth, FragmentingCertificateAuth
from smartthings_local.protocol.dtls_probe import probe_dtls_ports
from smartthings_local.protocol.dtls_session import DtlsCoapSession
from smartthings_local.protocol.ocf_discovery import discover_ocf_secure_ports

from washer import CORE, COURSE, ENERGY, EXTRA, OP, SET, WATER, require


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
    if isinstance(body, dict):
        body = body.get("links", [])
    return {
        r["href"]: r
        for r in body
        if isinstance(r, dict) and isinstance(r.get("href"), str)
    }


class Transport:
    session = None

    def __init__(self, host, folder, observe, lost, stop):
        self.folder = folder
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
            provider = FragmentingCertificateAuth if fragment else CertificateAuth
            self.session = DtlsCoapSession(
                host,
                port,
                auth=provider.from_files(cert, key),
                write_max_attempts=1,
                on_notification=observe,
                on_observe_error=lost,
            )
            try:
                self.session.connect(timeout=6)
                self.session.start_reader()
                self.validate()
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

    def close(self):
        if self.session:
            self.session.abort()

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
            all(isinstance(x, str) and x for x in identity)
            and {OP, COURSE, SET} <= directory.keys(),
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
        self.paths = [
            path for path in (*CORE, *EXTRA, ENERGY, WATER) if path in directory
        ]
        self.batch = "/device/0" in directory
        self.watched = [
            parts(h) for h in self.paths if directory[h].get("p", {}).get("bm", 0) & 2
        ]
        self.fingerprint = fingerprint

    def renew(self):
        if self.watched:
            _, errors = self.session.refresh_observes(self.watched)
            if errors:
                raise ConnectionError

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
