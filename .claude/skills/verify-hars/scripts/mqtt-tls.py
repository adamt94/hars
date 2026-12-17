"""Loopback broker and disposable HA import fixture. Run in the mqtt.py venv."""
import asyncio
import json
from pathlib import Path
import ssl
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[4] / "scripts/vectors"))
from mqtt import Broker


def certificates(folder, san):
    def openssl(*args):
        subprocess.run(["openssl", *args], cwd=folder, check=True)

    key = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"]
    openssl("req", "-x509", *key, "-subj", "/CN=Test CA", "-days", "1",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-keyout", "ca.key", "-out", "ca.pem")
    openssl("req", "-new", *key, "-subj", "/CN=Broker", "-keyout", "server.key",
            "-out", "server.csr")
    (folder / "extensions").write_text(f"subjectAltName={san}\n")
    openssl("x509", "-req", "-in", "server.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-CAcreateserial", "-extfile", "extensions", "-days", "1", "-out", "server.pem")
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(folder / "server.pem", folder / "server.key")
    return context, (folder / "ca.pem").read_text()


class Probe(Broker):
    def answer(self, conn, packet):
        if packet["type"] == "CONNECT":
            print("TLS CONNECT", packet["level"], flush=True)
        if packet["type"] == "PUBLISH":
            print(packet["topic"], packet["payload"], flush=True)
        return super().answer(conn, packet)


async def main(source, mode):
    with tempfile.TemporaryDirectory() as tmp:
        san = "DNS:wrong.example" if mode == "mismatch" else "IP:127.0.0.1"
        context, ca = certificates(Path(tmp), san)
    broker = Probe()
    broker.route("homeassistant/sensor/tls_probe/config",
                 b'{"name":"TLS probe","state_topic":"probe/state"}', 0, True)
    broker.route("probe/state", b"ready", 0, True)
    async with await asyncio.start_server(broker.handle, "127.0.0.1", 0, ssl=context) as server:
        data = {"broker": "127.0.0.1", "port": server.sockets[0].getsockname()[1],
                "protocol": "3.1.1", "certificate": "auto" if mode == "auto" else ca}
        entry = {"entry_id": "probe", "domain": "mqtt", "title": "Probe",
                 "version": 2, "minor_version": 1, "data": data, "options": {}}
        with (source / ".storage/core.config_entries").open("x") as out:
            json.dump({"version": 1, "minor_version": 5, "key": "core.config_entries",
                       "data": {"entries": [entry]}}, out)
        print("ready", flush=True)
        await server.serve_forever()


if __name__ == "__main__":
    asyncio.run(main(Path(sys.argv[1]), sys.argv[2]))
