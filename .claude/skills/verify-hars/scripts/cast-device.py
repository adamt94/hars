#!/usr/bin/env python3
"""Stand-ins for a TV and a speaker group (the TV is in it) with Google Cast, for
`features/cast.md` and `scripts/perf.sh`. Standard library and `openssl` only.

    cast-device.py MDNS HTTPS HTTP     (ports on 127.0.0.1; the TV is on 8009,
                                        as any other port means a group)
    cast-device.py --multicast ADDRESS (a container's own address: real mDNS
                                        and ports 8443 and 8008)

It answers mDNS queries, `eureka_info`, and the CastV2 protocol. HTTP also
takes `GET /log` (messages received, one JSON per line), `POST /media` (a
JSON object merged into what the TV plays, and pushed), `POST /drop` (cut
every connection) and `POST /away` and `POST /back` (refuse connections).
All names and ids are made up.
"""

import http.server
import json
import pathlib
import socket
import socketserver
import ssl
import struct
import subprocess
import sys
import tempfile
import threading

NS = "urn:x-cast:com.google.cast."
KIND = "_googlecast._tcp.local"
MULTICAST = sys.argv[1] == "--multicast"
ADDRESS = sys.argv[2] if MULTICAST else "127.0.0.1"
MDNS, HTTPS, HTTP = (5353, 8443, 8008) if MULTICAST else map(int, sys.argv[1:4])
APPS = {"CC1AD845": "Default Media Receiver", "CC32E753": "Spotify"}

LOG, AWAY, LOCK = [], threading.Event(), threading.RLock()


def varint(n):
    out = bytearray()
    while n > 127:
        out.append(n & 127 | 128)
        n >>= 7
    return bytes(out) + bytes([n])


def read_varint(raw, at):
    n = shift = 0
    while True:
        n |= (raw[at] & 127) << shift
        shift, at = shift + 7, at + 1
        if raw[at - 1] < 128:
            return n, at


def encode(source, dest, namespace, data):
    out = b"\x08\x00"
    for field, text in ((2, source), (3, dest), (4, namespace)):
        out += varint(field << 3 | 2) + varint(len(text)) + text.encode()
    body = json.dumps(data).encode()
    return out + b"\x28\x00" + b"\x32" + varint(len(body)) + body


def decode(raw):
    fields, at = {}, 0
    while at < len(raw):
        tag, at = read_varint(raw, at)
        size, at = read_varint(raw, at)
        if tag & 7 == 2:
            fields[tag >> 3] = raw[at:at + size].decode()
            at += size
    return fields[3], fields[4], json.loads(fields[6])


class Device:
    def __init__(self, name, uuid, model, members=()):
        self.name, self.uuid, self.model, self.members = name, uuid, model, members
        self.volume = {"controlType": "attenuation", "level": 0.5, "muted": False, "stepInterval": 0.05}
        self.app = self.media = None
        self.sessions, self.peers = 0, set()

    def launch(self, app):
        self.sessions += 1
        name = APPS.get(app, "Some app")
        self.app = {"appId": app, "displayName": name, "iconUrl": "", "isIdleScreen": False,
                    "namespaces": [{"name": NS + "media"}], "sessionId": f"session-{self.sessions}",
                    "statusText": name, "transportId": f"transport-{self.sessions}"}
        self.media = None

    def status(self):
        status = {"applications": [self.app]} if self.app else {}
        if self.model == "Chromecast":
            status |= {"isActiveInput": True, "isStandBy": False}
        return {"type": "RECEIVER_STATUS", "status": {**status, "volume": self.volume}}

    def media_status(self):
        return {"type": "MEDIA_STATUS", "status": [self.media] if self.media else []}

    def push(self, source, namespace, data):
        for peer in list(self.peers):
            peer.write(source, "*", namespace, {"requestId": 0, **data})

    def respond(self, namespace, data):
        """The reply, and whether every connection hears of it."""
        kind = data["type"]
        if namespace == NS + "tp.heartbeat" and kind == "PING":
            return {"type": "PONG"}, False
        if namespace == NS + "receiver":
            if kind == "LAUNCH":
                self.launch(data["appId"])
            elif kind == "STOP":
                self.app = self.media = None
            elif kind == "SET_VOLUME":
                self.volume.update(data["volume"])
            return self.status(), kind != "GET_STATUS"
        if namespace == NS + "multizone":
            return {"type": "MULTIZONE_STATUS", "status": {"isMultichannel": False, "devices": [
                {"deviceId": m.uuid, "name": m.name, "capabilities": 4,
                 "volume": {"level": 0.5, "muted": False}} for m in self.members]}}, False
        if namespace == NS + "media":
            if kind == "LOAD":
                self.media = {"mediaSessionId": self.sessions, "playbackRate": 1, "playerState": "PLAYING",
                              "currentTime": data.get("currentTime", 0), "supportedMediaCommands": 274447,
                              "media": {"duration": 240, **data["media"]}}
            elif self.media and kind in ("PLAY", "PAUSE"):
                self.media["playerState"] = "PLAYING" if kind == "PLAY" else "PAUSED"
            elif self.media and kind == "SEEK":
                self.media["currentTime"] = data["currentTime"]
            elif kind == "STOP":
                self.media = None
            return self.media_status(), kind != "GET_STATUS"
        return None, False


TV = Device("Living Room TV", "11111111-2222-3333-4444-555555555501", "Chromecast")
GROUP = Device("Downstairs", "11111111-2222-3333-4444-555555555503", "Google Cast Group", [TV])
DEVICES = [TV, GROUP]


class Peer(socketserver.BaseRequestHandler):
    def write(self, *message):
        raw = encode(*message)
        try:
            with LOCK:
                self.request.sendall(struct.pack(">I", len(raw)) + raw)
        except OSError:
            pass

    def exactly(self, n):
        out = b""
        while len(out) < n:
            more = self.request.recv(n - len(out))
            if not more:
                raise ConnectionError
            out += more
        return out

    def handle(self):
        device = self.server.device
        if AWAY.is_set():
            return
        try:
            self.request = self.server.tls.wrap_socket(self.request, server_side=True)
            device.peers.add(self)
            while True:
                dest, namespace, data = decode(self.exactly(struct.unpack(">I", self.exactly(4))[0]))
                if namespace != NS + "tp.heartbeat":
                    LOG.append({"device": device.name, "to": dest, "namespace": namespace, **data})
                reply, everyone = device.respond(namespace, data)
                if reply:
                    known = {"requestId": data["requestId"]} if "requestId" in data else {}
                    self.write(dest, "sender-0", namespace, {**known, **reply})
                    if everyone:
                        device.push(dest, namespace, reply)
        except (OSError, ConnectionError):
            pass
        finally:
            device.peers.discard(self)


class Web(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, body):
        body = body.encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/log":
            return self.reply("".join(json.dumps(m) + "\n" for m in LOG))
        if "multizone" in self.path:
            return self.reply(json.dumps({"multizone": {"dynamic_groups": [], "groups": [
                {"name": GROUP.name, "uuid": GROUP.uuid, "elected_leader": "self"}]}}))
        self.reply(json.dumps({"name": TV.name, "device_info": {
            "capabilities": {"display_supported": True}, "manufacturer": "Google Inc.",
            "model_name": TV.model, "name": TV.name, "ssdp_udn": TV.uuid.replace("-", "")}}))

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if self.path == "/media":
            if not TV.app:
                TV.launch("CC32E753")
                TV.media = {"mediaSessionId": 1, "playbackRate": 1, "playerState": "PLAYING",
                            "currentTime": 0, "supportedMediaCommands": 274447}
                TV.push("receiver-0", NS + "receiver", TV.status())
            TV.media.update(json.loads(body or b"{}"))
            TV.push(TV.app["transportId"], NS + "media", TV.media_status())
        if self.path == "/back":
            AWAY.clear()
        if self.path == "/away":
            AWAY.set()
        if self.path in ("/away", "/drop"):
            for device in DEVICES:
                for peer in list(device.peers):
                    try:
                        peer.request.shutdown(socket.SHUT_RDWR)
                    except OSError:
                        pass
        self.reply("ok")


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = daemon_threads = True


def name(text):
    return b"".join(bytes([len(p)]) + p.encode() for p in text.split(".")) + b"\0"


def record(owner, kind, data, unique=True):
    return name(owner) + struct.pack(">HHIH", kind, 0x8001 if unique else 1, 120, len(data)) + data


def announcement(device, port):
    label = f"{device.model.replace(' ', '-')}-{device.uuid.replace('-', '')}"
    owner, host = f"{label}.{KIND}", f"{device.uuid}.local"
    txt = {"id": device.uuid.replace("-", ""), "md": device.model, "fn": device.name}
    text = b"".join(bytes([len(e)]) + e for e in (f"{k}={v}".encode() for k, v in txt.items()))
    return (struct.pack(">6H", 0, 0x8400, 0, 1, 0, 3)
            + record(KIND, 12, name(owner), False) + record(owner, 16, text)
            + record(owner, 33, struct.pack(">3H", 0, 0, port) + name(host))
            + record(host, 1, socket.inet_aton(ADDRESS)))


def main():
    pem = pathlib.Path(tempfile.mkdtemp()) / "cast.pem"
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj",
                    "/CN=fake cast", "-keyout", pem, "-out", f"{pem}.crt"], check=True, capture_output=True)
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(f"{pem}.crt", pem)

    packets = []
    for device in DEVICES:
        first = 8009 if device is TV else 0
        server = Server((ADDRESS, first), Peer)
        server.device, server.tls = device, tls
        threading.Thread(target=server.serve_forever, daemon=True).start()
        packets.append(announcement(device, server.server_address[1]))
    for port, secure in ((HTTPS, True), (HTTP, False)):
        web = http.server.ThreadingHTTPServer((ADDRESS, port), Web)
        if secure:
            web.socket = tls.wrap_socket(web.socket, server_side=True)
        threading.Thread(target=web.serve_forever, daemon=True).start()

    udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    if MULTICAST:
        udp.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        udp.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEPORT, 1)
        udp.bind(("", MDNS))
        member = socket.inet_aton("224.0.0.251") + socket.inet_aton(ADDRESS)
        udp.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP, member)
        udp.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_IF, socket.inet_aton(ADDRESS))
    else:
        udp.bind((ADDRESS, MDNS))
    print(f"fake Cast devices on {ADDRESS}", flush=True)
    while True:
        query, sender = udp.recvfrom(9000)
        if query[2] & 0x80 or b"_googlecast" not in query:
            continue
        for packet in packets:
            udp.sendto(packet, ("224.0.0.251", MDNS) if MULTICAST else sender)


if __name__ == "__main__":
    main()
