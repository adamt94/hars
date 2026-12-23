#!/usr/bin/env python3
"""Vectors for `cast`: discovery, the CastV2 connection, the media player
entity and its services, audio groups, playlists and the config flow, as
Home Assistant 2026.6.1 runs them on PyChromecast 14.0.10.

    python3.14 -m venv .venv-cast
    .venv-cast/bin/pip install homeassistant==2026.6.1 PyChromecast==14.0.10 \
        zeroconf==0.149.16 ifaddr==0.2.0 aiohasupervisor==0.4.3 \
        mutagen==1.47.0 ha-ffmpeg==3.2.2 hassil==3.5.0 \
        home-assistant-intents==2026.6.1 pymicro-vad==1.0.1 \
        pyspeex-noise==1.0.2 serialx==1.8.0
    .venv-cast/bin/python -I scripts/vectors/cast.py
    cargo test -p ha-integrations cast

Writes to crates/ha-integrations/src/cast/vectors/:

- player.json: for each scenario its fake Cast devices, the registry rows HA
  makes, and its steps. A step is a service call, a message a device pushes,
  or a connection a device drops; with it come every message exchanged, in
  order (`c`: HA to device, `d`: device to HA), the error the service raised,
  and the entities' states after it. Heartbeats after a connection's first
  PING are left out, for they go by the clock.
- discovery.json: mDNS packets and the cast devices PyChromecast makes of
  them; `eureka_info` replies and what `dial.py` makes of them.
- playlists.json: playlists and what `parse_playlist` makes of them.
- config_flow.json: the replies of the flow a user starts.

The devices are servers on 127.0.0.1 that a scenario hands to HA directly;
nothing is discovered and nothing reaches the network. All names, UUIDs and
addresses are made up. Run twice: the output must be identical.
"""

import asyncio
import datetime
import importlib.metadata
import ipaddress
import json
import os
import pathlib
import re
import socket
import ssl
import struct
import sys
import tempfile
import uuid as uuidlib
from unittest.mock import patch

from pychromecast.generated.cast_channel_pb2 import CastMessage

PINNED = {"homeassistant": "2026.6.1", "PyChromecast": "14.0.10", "zeroconf": "0.149.16"}
ROOT = pathlib.Path(__file__).resolve().parents[2]
OUT = ROOT / "crates/ha-integrations/src/cast/vectors"

NS = "urn:x-cast:com.google.cast."
CONNECTION, HEARTBEAT = NS + "tp.connection", NS + "tp.heartbeat"
RECEIVER, MEDIA, MULTIZONE = NS + "receiver", NS + "media", NS + "multizone"
SUPLA = "urn:x-cast:fi.ruutu.chromecast"
QUIET = 0.08  # a device answers once HA has said nothing for this long

TV = "11111111-2222-3333-4444-555555555501"
SPEAKER = "11111111-2222-3333-4444-555555555502"
GROUP = "11111111-2222-3333-4444-555555555503"
DYNAMIC = "11111111-2222-3333-4444-555555555504"

APPS = {
    "CC1AD845": ("Default Media Receiver", [MEDIA, NS + "cac"]),
    "E8C28D3C": ("Backdrop", [NS + "debugoverlay", NS + "sse"]),
    "A078F6B0": ("Home Assistant Lovelace", ["urn:x-cast:com.nabucasa.hast", MEDIA]),
    "CC32E753": ("Spotify", ["urn:x-cast:com.spotify.chromecast.secure.v1", MEDIA]),
    "CA5E8412": ("Netflix", ["urn:x-cast:com.netflix.oculus"]),
    "Netflix": ("Netflix", ["urn:x-cast:com.netflix.oculus"]),
    "25456794": ("Audible", [MEDIA]),
    "A41B766D": ("Supla", [SUPLA, MEDIA]),
}
OTHER_APP = ("Some app", [MEDIA])


def check_versions():
    for pkg, want in PINNED.items():
        have = importlib.metadata.version(pkg)
        if have != want:
            sys.exit(f"{pkg} is {have}; these vectors are made with {want}")


def write(name, data):
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / name).write_text(json.dumps(data, indent=1, ensure_ascii=False) + "\n")


def tls_context(tmp):
    """A self-signed certificate, as Cast devices present."""
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import ec
    from cryptography.x509.oid import NameOID

    key = ec.generate_private_key(ec.SECP256R1())
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "fake cast")])
    now = datetime.datetime.now(datetime.UTC)
    cert = (
        x509.CertificateBuilder().subject_name(name).issuer_name(name)
        .public_key(key.public_key()).serial_number(1)
        .not_valid_before(now - datetime.timedelta(days=1))
        .not_valid_after(now + datetime.timedelta(days=2))
        .sign(key, hashes.SHA256())
    )
    pem = pathlib.Path(tmp) / "fake-cast.pem"
    pem.write_bytes(
        cert.public_bytes(serialization.Encoding.PEM)
        + key.private_bytes(serialization.Encoding.PEM,
                            serialization.PrivateFormat.PKCS8,
                            serialization.NoEncryption())
    )
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(pem)
    return context


class FakeCast:
    """A Cast device: it runs apps, plays media and answers as one does.
    `replies` (message type: payloads, or None for silence) overrides how
    the next message of a type is answered."""

    def __init__(self, label, uuid, name, model, cast_type, manufacturer, *,
                 app=None, media=None, volume=None, active=True, members=(), dynamic=False):
        self.label, self.uuid, self.name, self.model = label, uuid, name, model
        self.cast_type, self.manufacturer = cast_type, manufacturer
        self.members, self.dynamic = members, dynamic
        self.volume = volume or {"controlType": "attenuation", "level": 0.5, "muted": False,
                                 "stepInterval": 0.05}
        self.active = active
        self.sessions = 0
        self.app = None
        self.media = media
        self.replies = {}
        self.log = None
        self.writer = None
        self.inbox = []
        self.timer = None
        self.last = 0.0
        self.pinged = False
        if app:
            self.launch(app)

    def launch(self, app_id):
        name, namespaces = APPS.get(app_id, OTHER_APP)
        self.sessions += 1
        self.app = {"appId": app_id, "displayName": name, "iconUrl": "",
                    "isIdleScreen": app_id == "E8C28D3C",
                    "namespaces": [{"name": n} for n in namespaces],
                    "sessionId": f"session-{self.sessions}", "statusText": name,
                    "transportId": f"transport-{self.sessions}"}

    def status(self):
        status = {"applications": [self.app]} if self.app else {}
        if self.cast_type == "cast":
            status |= {"isActiveInput": self.active, "isStandBy": not self.active}
        status["volume"] = self.volume
        return {"type": "RECEIVER_STATUS", "status": status}

    def media_status(self):
        return {"type": "MEDIA_STATUS", "status": [self.media] if self.media else []}

    async def start(self, context):
        self.server = await asyncio.start_server(self.serve, "127.0.0.1", 0, ssl=context)
        self.port = self.server.sockets[0].getsockname()[1]

    async def stop(self):
        self.server.close()
        self.drop()

    def drop(self):
        if self.writer:
            self.writer.close()
            self.writer = None

    async def serve(self, reader, writer):
        self.writer = writer
        self.pinged = False
        try:
            while True:
                (size,) = struct.unpack(">I", await reader.readexactly(4))
                message = CastMessage()
                message.ParseFromString(await reader.readexactly(size))
                self.receive(message, json.loads(message.payload_utf8))
        except (asyncio.IncompleteReadError, OSError):
            pass

    def receive(self, message, data):
        assert (message.protocol_version, message.source_id, message.payload_type) == (0, "sender-0", 0)
        if message.namespace == HEARTBEAT and data["type"] == "PING" and self.pinged:
            self.write("sender-0", "receiver-0", HEARTBEAT, {"type": "PONG"})
            return
        self.last = asyncio.get_running_loop().time()
        self.record("c", message.destination_id, message.namespace, data)
        self.pinged |= data["type"] == "PING"
        self.inbox.append((message.destination_id, message.namespace, data))
        if self.timer:
            self.timer.cancel()
        self.timer = asyncio.get_running_loop().call_later(QUIET, self.answer)

    def record(self, way, peer, namespace, data):
        if self.log is not None:
            self.log.append([self.label, way, peer, namespace, json.loads(json.dumps(data))])

    def write(self, dest, source, namespace, data):
        message = CastMessage(protocol_version=0, source_id=source, destination_id=dest,
                              namespace=namespace, payload_type=0, payload_utf8=json.dumps(data))
        raw = message.SerializeToString()
        self.writer.write(struct.pack(">I", len(raw)) + raw)

    def push(self, source, namespace, data):
        """A device's message: a reply, or one of its own accord."""
        self.last = asyncio.get_running_loop().time()
        self.record("d", source, namespace, data)
        self.write("*" if "requestId" not in data else "sender-0", source, namespace, data)

    def push_status(self):
        self.push("receiver-0", RECEIVER, {"requestId": 0, **self.status()})

    def push_media(self):
        self.push(self.app["transportId"], MEDIA, {"requestId": 0, **self.media_status()})

    def answer(self):
        inbox, self.inbox = self.inbox, []
        for dest, namespace, data in inbox:
            if data["type"] in self.replies:
                payloads = self.replies.pop(data["type"])
            else:
                payloads = self.respond(namespace, data)
            for payload in payloads or []:
                self.push(dest, namespace, {"requestId": data["requestId"], **payload}
                          if "requestId" in data else payload)

    def respond(self, namespace, data):
        kind = data["type"]
        if namespace == HEARTBEAT:
            return [{"type": "PONG"}] if kind == "PING" else []
        if namespace == RECEIVER:
            if kind == "LAUNCH":
                self.launch(data["appId"])
                self.media = None
            elif kind == "STOP":
                self.app = self.media = None
            elif kind == "SET_VOLUME":
                self.volume = {**self.volume, **data["volume"]}
            return [self.status()]
        if namespace == MULTIZONE:
            return [{"type": "MULTIZONE_STATUS", "status": {
                "devices": [{"deviceId": u, "name": n, "capabilities": 4,
                             "volume": {"level": 0.5, "muted": False}} for u, n in self.members],
                "isMultichannel": False}}]
        if namespace == MEDIA:
            media = self.media
            if kind == "LOAD":
                self.media = {"mediaSessionId": self.sessions, "playbackRate": 1,
                              "playerState": "PLAYING" if data["autoplay"] else "PAUSED",
                              "currentTime": data.get("currentTime", 0),
                              "supportedMediaCommands": 274447, "media": data["media"]}
            elif kind == "PLAY":
                media["playerState"] = "PLAYING"
            elif kind == "PAUSE":
                media["playerState"] = "PAUSED"
            elif kind == "SEEK":
                media["currentTime"] = data["currentTime"]
            elif kind == "STOP":
                self.media = {"mediaSessionId": self.sessions, "playbackRate": 1,
                              "playerState": "IDLE", "idleReason": "CANCELLED",
                              "currentTime": 0, "supportedMediaCommands": 274447}
                reply = self.media_status()
                self.media = None
                return [reply]
            return [self.media_status()]
        return []


async def boot_hass(tmpdir, **config):
    import serialx.common
    from homeassistant import bootstrap, core, loader
    from homeassistant.auth import auth_manager_from_config
    from homeassistant.components import zeroconf as ha_zc
    from homeassistant.config_entries import ConfigEntries
    from homeassistant.setup import async_setup_component

    for scheme in [k for k in serialx.common._REGISTERED_URI_HANDLERS if k.startswith("esphome-hass")]:
        serialx.common._REGISTERED_URI_HANDLERS.pop(scheme, None)
    tmp = pathlib.Path(tmpdir)
    (tmp / "configuration.yaml").write_text("")
    hass = core.HomeAssistant(str(tmp))
    hass.config.skip_pip = True
    await hass.config.async_load()
    hass.config.internal_url = config.get("internal_url", "http://192.0.2.10:8123")
    hass.config.external_url = config.get("external_url", "https://ha.example.com")
    loader.async_setup(hass)
    hass.config_entries = ConfigEntries(hass, {})
    await hass.config_entries.async_initialize()
    await bootstrap.async_load_base_functionality(hass)
    hass.auth = await auth_manager_from_config(hass, [{"type": "homeassistant"}], [])
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    conf = {"http": {"server_port": port, "server_host": "127.0.0.1"}}
    for domain in ("homeassistant", "http", "media_player"):
        assert await async_setup_component(hass, domain, conf), domain
    hass.config.api.local_ip = config.get("local_ip", "127.0.0.1")
    hass.config.api.port = 8123
    # Nothing opens an mDNS socket.
    hass.config.components.add("zeroconf")

    async def no_zeroconf(_hass):
        return None

    ha_zc.async_get_instance = no_zeroconf
    return hass


def states(hass):
    out = {}
    for st in sorted(hass.states.async_all("media_player"), key=lambda s: s.entity_id):
        attributes = json.loads(json.dumps(dict(st.attributes), default=str))
        if "media_position_updated_at" in attributes:
            attributes["media_position_updated_at"] = "<time>"
        for key in ("entity_picture", "entity_picture_local"):
            if attributes.get(key):
                attributes[key] = re.sub(r"token=[0-9a-f]+", "token=<token>", attributes[key])
        out[st.entity_id] = {"state": st.state, "attributes": attributes}
    return out


def registries(hass, entry_id):
    from homeassistant.helpers import device_registry as dr, entity_registry as er

    devices = [
        {"identifiers": sorted(map(list, d.identifiers)), "connections": sorted(map(list, d.connections)),
         "name": d.name, "manufacturer": d.manufacturer, "model": d.model,
         "sw_version": d.sw_version, "configuration_url": d.configuration_url,
         "entry_type": d.entry_type}
        for d in dr.async_entries_for_config_entry(dr.async_get(hass), entry_id)]
    entities = [
        {"entity_id": e.entity_id, "unique_id": e.unique_id, "platform": e.platform,
         "original_name": e.original_name, "original_icon": e.original_icon,
         "original_device_class": e.original_device_class, "has_entity_name": e.has_entity_name,
         "object_id_base": e.object_id_base, "capabilities": e.capabilities,
         "supported_features": e.supported_features, "translation_key": e.translation_key,
         "unit_of_measurement": e.unit_of_measurement, "entity_category": e.entity_category,
         "disabled_by": e.disabled_by, "options": dict(e.options)}
        for e in er.async_entries_for_config_entry(er.async_get(hass), entry_id)]
    return {"devices": sorted(devices, key=lambda d: d["identifiers"]),
            "entities": sorted(entities, key=lambda e: e["entity_id"])}


def error_of(err):
    out = {"type": type(err).__name__, "message": str(err)}
    if getattr(err, "translation_key", None):
        out |= {"translation_key": err.translation_key, "translation_domain": err.translation_domain,
                "translation_placeholders": err.translation_placeholders}
    return out


class Run:
    """One Home Assistant with a `cast` entry and some fake devices."""

    def __init__(self, hass, devices, entry):
        self.hass, self.devices, self.entry = hass, {d.label: d for d in devices}, entry
        self.log = []
        for d in devices:
            d.log = self.log
        self.steps = []

    async def settle(self, wait=0.35):
        loop = asyncio.get_running_loop()
        while True:
            await self.hass.async_block_till_done()
            last = max((d.last for d in self.devices.values()), default=0)
            left = last + wait - loop.time()
            if left <= 0:
                return
            await asyncio.sleep(left)

    async def step(self, what, act, wait=0.35):
        """Do `act` and record what it caused."""
        del self.log[:]
        out = dict(what)
        try:
            result = act()
            if asyncio.iscoroutine(result):
                await result
        except Exception as err:  # noqa: BLE001
            out["error"] = error_of(err)
        for d in self.devices.values():
            d.last = asyncio.get_running_loop().time()
        await self.settle(wait)
        out["log"] = self.log
        out["states"] = states(self.hass)
        out = json.loads(re.sub(r"authSig=[\w.-]+", "authSig=<signature>", json.dumps(out)))
        self.steps.append(out)

    async def discover(self, label):
        """The device is found (`async_cast_discovered`)."""
        from homeassistant.components.cast.const import SIGNAL_CAST_DISCOVERED
        from homeassistant.components.cast.helpers import ChromecastInfo
        from homeassistant.helpers.dispatcher import async_dispatcher_send
        from pychromecast.models import CastInfo, HostServiceInfo

        d = self.devices[label]
        port = 8009 if d.cast_type != "group" else 32187
        info = CastInfo({HostServiceInfo("127.0.0.1", d.port)}, uuidlib.UUID(d.uuid), d.model,
                        d.name, "127.0.0.1", port, d.cast_type, d.manufacturer)
        await self.step({"discover": label}, lambda: async_dispatcher_send(
            self.hass, SIGNAL_CAST_DISCOVERED, ChromecastInfo(info, d.dynamic)))

    async def call(self, service, entity_id="media_player.tv", _wait=0.35, **data):
        data = {"entity_id": entity_id, **data}
        await self.step({"call": service, "data": json.loads(json.dumps(data))},
                        lambda: self.hass.services.async_call("media_player", service, data, blocking=True),
                        _wait)

    async def push(self, label, *what, wait=0.35):
        def act():
            d = self.devices[label]
            for w in what:
                {"status": d.push_status, "media": d.push_media}[w]() if isinstance(w, str) else d.push(*w)
        await self.step({"push": label}, act, wait)

    async def media(self, label, media):
        self.devices[label].media = media
        await self.push(label, "media")


async def scenario(context, about, devices, script, data=None, **config):
    from homeassistant.config_entries import ConfigEntry

    with tempfile.TemporaryDirectory() as tmp:
        hass = await boot_hass(tmp, **config)
        for d in devices:
            await d.start(context)
        try:
            entry = ConfigEntry(
                version=1, minor_version=1, domain="cast", title="Google Cast",
                data={"ignore_cec": [], "known_hosts": [], "uuid": [], **(data or {})},
                options={}, source="user", unique_id=None, discovery_keys={}, subentries_data=())
            with patch("homeassistant.components.cast.media_player.setup_internal_discovery"):
                await hass.config_entries.async_add(entry)
                await hass.async_block_till_done()
            assert entry.state.value == "loaded", entry.state
            assert "media_source" not in hass.config.components
            run = Run(hass, devices, entry)
            await script(run)
            return {
                "about": about,
                "data": data or {},
                "internal_url": hass.config.internal_url,
                "external_url": hass.config.external_url,
                "local_ip": hass.config.api.local_ip,
                "devices": [{"label": d.label, "uuid": d.uuid, "name": d.name, "model": d.model,
                             "cast_type": d.cast_type, "manufacturer": d.manufacturer,
                             "dynamic": d.dynamic} for d in devices],
                "steps": run.steps,
                "registries": registries(hass, entry.entry_id),
            }
        finally:
            await hass.async_stop(force=True)
            for d in devices:
                await d.stop()


def tv(**kw):
    return FakeCast("tv", TV, "TV", "Chromecast", "cast", "Google Inc.", **kw)


def speaker(**kw):
    return FakeCast("speaker", SPEAKER, "Kitchen speaker", "Google Home Mini", "audio", "Google Inc.", **kw)


def group(**kw):
    return FakeCast("group", GROUP, "Downstairs", "Google Cast Group", "group", "Google Inc.",
                    members=[(SPEAKER, "Kitchen speaker")], **kw)


MOVIE = {"mediaSessionId": 7, "playbackRate": 1, "playerState": "PLAYING", "currentTime": 12.5,
         "supportedMediaCommands": 274447,
         "media": {"contentId": "http://192.0.2.20/film.mp4", "contentType": "video/mp4",
                   "streamType": "BUFFERED", "duration": 5400.25,
                   "metadata": {"metadataType": 1, "title": "A film",
                                "images": [{"url": "http://192.0.2.20/film.jpg", "height": 10}]}}}
EPISODE = {"mediaSessionId": 8, "playerState": "PAUSED", "currentTime": 3, "supportedMediaCommands": 15,
           "media": {"contentId": "episode-1", "duration": None,
                     "metadata": {"metadataType": 2, "title": "Pilot", "seriesTitle": "A series",
                                  "season": 1, "episode": 2, "images": []}}}
TRACK = {"mediaSessionId": 9, "playerState": "BUFFERING", "currentTime": 0, "supportedMediaCommands": 195,
         "media": {"contentId": "spotify:track:1", "contentType": "application/x-spotify.track",
                   "duration": 200,
                   "metadata": {"metadataType": 3, "title": "A song", "artist": "An artist",
                                "albumName": "An album", "albumArtist": "Another artist", "track": 4,
                                "images": [{"url": "https://i.example.com/a.jpg"},
                                           {"url": "https://i.example.com/b.jpg"}]}}}


async def play_url(run):
    """A TV, off to playing to off."""
    await run.discover("tv")
    await run.call("turn_on")
    await run.call("turn_on")
    await run.call("play_media", media_content_id="http://192.0.2.20/film.mp4", media_content_type="video/mp4",
                   extra={"title": "A film", "thumb": "http://192.0.2.20/film.jpg", "stream_type": "BUFFERED",
                          "subtitles": "http://192.0.2.20/film.vtt", "subtitles_lang": "fr"})
    await run.call("volume_set", volume_level=0.25)
    await run.call("volume_set", volume_level=0)
    await run.call("volume_set", volume_level=1)
    await run.call("volume_up")
    await run.call("volume_down")
    await run.call("volume_mute", is_volume_muted=True)
    await run.call("volume_mute", is_volume_muted=False)
    await run.call("media_pause")
    await run.call("media_play")
    await run.call("media_play_pause")
    await run.call("media_seek", seek_position=61.5)
    await run.call("media_seek", seek_position=90)
    await run.call("media_next_track")
    await run.call("media_previous_track")
    await run.call("media_stop")
    await run.call("turn_off")
    await run.call("toggle")


async def play_variants(run):
    """What `play_media` sends."""
    await run.discover("speaker")

    async def play(content, kind="music", **kw):
        await run.call("play_media", "media_player.kitchen_speaker", media_content_id=content,
                       media_content_type=kind, **kw)

    await play("http://192.0.2.20/a.mp3")
    await play("http://192.0.2.20/b.mp3", "audio/mpeg", enqueue="add")
    await play("http://192.0.2.20/b.mp3", "audio/mpeg", announce=True)
    await play("http://192.0.2.20/b.mp3", "audio/mpeg", extra={"enqueue": True, "current_time": 5})
    await play("http://192.0.2.20/c.mp3", "audio/mpeg", extra={
        "metadata": {"metadataType": 3, "title": "Named", "images": [{"url": "http://192.0.2.20/x.jpg"}]},
        "thumb": "http://192.0.2.20/c.jpg", "autoplay": False, "current_time": 30.5,
        "media_info": {"customData": {"a": 1}, "contentType": "audio/other"}})
    await play("http://192.0.2.20/c.mp3", "audio/mpeg", extra={"metadata": {"title": "Kept", "type": "x"}})
    await play("http://192.0.2.20/c.mp3", "audio/mpeg", extra={"unknown": 1})
    await play("/api/tts_proxy/abc.mp3", "audio/mp3")
    await play("/api/hls/abc/playlist.m3u8", "application/vnd.apple.mpegurl")
    await play("/api/tts_proxy/abc.mp3?token=1", "audio/mp3")
    await play("http://192.0.2.10:8123/api/tts_proxy/abc.mp3", "audio/mp3")
    await play("not a url", "audio/mp3")
    await play("spotify:track:1", "music")


async def play_apps(run):
    """`media_content_type: cast`."""
    await run.discover("tv")

    async def play(data, **kw):
        await run.call("play_media", media_content_id=data if isinstance(data, str) else json.dumps(data),
                       media_content_type="cast", **kw)

    await play({"app_id": "ABCDEF01"})
    await play({"app_id": "ABCDEF01", "media_id": "ignored"})
    await play({"app_name": "bubbleupnp", "media_id": "http://192.0.2.20/a.mp3", "media_type": "audio/mp3"})
    await play({"app_name": "default_media_receiver", "media_id": "http://192.0.2.20/a.mp4"},
               extra={"metadata": {"title": "From extra"}})
    await play({"app_name": "homeassistant_media", "media_id": "http://192.0.2.20/a.mp4"})
    await play({"app_name": "shaka", "media_id": "http://192.0.2.20/a.mpd"})
    await play({"app_name": "nrktv", "media_id": "nrk1"})
    await play({"app_name": "nrkradio", "media_id": "p1"})
    await play({"app_name": "bbcsounds", "media_id": "bbc_radio_one", "is_live": True})
    await play({"app_name": "bbcsounds", "media_id": "m0001", "metadata": {"title": "A show"}})
    await play({"app_name": "bbciplayer", "media_id": "b09w70r2"})
    await play({"app_name": "bbciplayer", "media_id": "b09w70r2", "is_live": True,
                "metadata": {"title": "A show", "subtitle": "Part 1"}})
    await play({"app_name": "supla", "media_id": "3601824", "is_live": True})
    await play({"app_name": "yleareena", "media_id": "0_whwjqpry", "text_lang": "fin"})
    await play({"app_name": "yleareena", "media_id": "0_whwjqpry", "current_time": 4, "audio_lang": "fin"})
    await play({"app_name": "nosuchapp", "media_id": "1"})
    await play({"app_name": "default_media_receiver"})
    await play({"media_id": "1"})
    await play("not json")


async def refusals(run):
    """Commands that fail, and a device that is slow or says no."""
    await run.discover("tv")
    tv = run.devices["tv"]
    await run.call("media_seek", seek_position=5)
    tv.replies["LAUNCH"] = [{"type": "LAUNCH_ERROR", "reason": "CANCELLED"}]
    await run.call("play_media", media_content_id="http://192.0.2.20/a.mp4", media_content_type="video/mp4")
    await run.call("turn_off")
    tv.replies["LAUNCH"] = [{"type": "LAUNCH_ERROR", "reason": "NOT_FOUND"}]
    await run.call("play_media", media_content_type="cast", media_content_id='{"app_id": "00000000"}')
    tv.replies["LAUNCH"] = [{"type": "LAUNCH_ERROR", "reason": "NOT_FOUND"}]
    await run.call("play_media", media_content_id="http://192.0.2.20/a.mp4", media_content_type="video/mp4")
    tv.replies["LOAD"] = [{"type": "LOAD_FAILED", "itemId": 1, "detailedErrorCode": 104}]
    await run.call("play_media", media_content_id="http://192.0.2.20/a.mp4", media_content_type="video/mp4")
    tv.media = {"mediaSessionId": 1, "playerState": "IDLE", "idleReason": "ERROR",
                "media": {"contentId": "http://192.0.2.10:8123/a.mp4"}}
    await run.push("tv", "media")
    tv.replies["SET_VOLUME"] = None
    await run.call("volume_set", volume_level=0.4)


async def showing(run):
    """States for what a TV shows."""
    await run.discover("tv")
    d = run.devices["tv"]
    for app in ("CC32E753", "A078F6B0", "Netflix", "25456794", "ABCDEF01"):
        d.launch(app)
        d.media = MOVIE if app == "A078F6B0" else None
        # PyChromecast waits 1 s before it talks to Audible.
        await run.push("tv", "status", wait=1.6 if app == "25456794" else 0.35)
    await run.media("tv", MOVIE)
    await run.media("tv", EPISODE)
    await run.media("tv", TRACK)
    # Only what changed is sent.
    await run.media("tv", {"mediaSessionId": 9, "playerState": "PLAYING", "currentTime": 1.25})
    await run.media("tv", {"mediaSessionId": 9, "playerState": "PLAYING", "currentTime": 2,
                           "extendedStatus": {"playerState": "LOADING", "media": {"contentId": "next"}}})
    await run.media("tv", {"mediaSessionId": 9, "playerState": "IDLE", "idleReason": "FINISHED"})
    await run.media("tv", None)
    # Another input is shown, then this one again.
    d.active = False
    await run.push("tv", "status")
    await run.call("turn_on")
    d.active = True
    await run.push("tv", "status")
    d.volume = {"controlType": "fixed", "level": 1, "muted": False}
    await run.push("tv", "status")
    d.app = {"appId": "E8C28D3C", "displayName": "Backdrop", "namespaces": [], "sessionId": "s"}
    await run.push("tv", "status")
    # The app closes its channel.
    d.launch("CC1AD845")
    d.media = MOVIE
    await run.push("tv", "status")
    closed = d.app["transportId"]
    d.app = d.media = None
    await run.push("tv", (closed, CONNECTION, {"type": "CLOSE"}))
    await run.push("tv", ("receiver-0", HEARTBEAT, {"type": "PING"}))
    await run.push("tv", ("receiver-0", NS + "unknown", {"type": "WHAT"}),
                   ("receiver-0", RECEIVER, {"type": "LAUNCH_STATUS", "launchRequestId": 1,
                                             "status": "USER_ALLOWED"}))


async def ignored_cec(run):
    await run.discover("tv")
    await run.call("turn_on")


async def lost(run):
    """The device drops the connection, and is connected to again."""
    await run.discover("tv")
    await run.step({"drop": "tv"}, run.devices["tv"].drop, 1.0)


async def groups(run):
    """A speaker shows, and controls, what its group plays."""
    await run.discover("speaker")
    await run.discover("group")
    d = run.devices["group"]
    d.launch("CC32E753")
    d.media = TRACK
    await run.push("group", "status")
    await run.media("group", {**TRACK, "playerState": "PLAYING"})
    await run.call("media_pause", "media_player.kitchen_speaker")
    await run.call("volume_set", "media_player.kitchen_speaker", volume_level=0.3)
    await run.call("media_play", "media_player.downstairs")
    await run.push("group", ("receiver-0", MULTIZONE, {"type": "DEVICE_REMOVED", "deviceId": SPEAKER}))
    await run.push("group", ("receiver-0", MULTIZONE, {"type": "DEVICE_ADDED", "device": {
        "deviceId": SPEAKER, "name": "Kitchen speaker"}}))
    await run.push("group", "media")
    await run.push("group", ("receiver-0", MULTIZONE, {"type": "MULTIZONE_STATUS", "status": {"devices": []}}))
    await run.push("group", ("receiver-0", MULTIZONE, {"type": "DEVICE_UPDATED", "device": {
        "deviceId": SPEAKER, "name": "Kitchen speaker"}}))
    await run.push("group", "media")
    await run.call("turn_off", "media_player.downstairs")


async def group_first(run):
    """The group plays before its speaker is found."""
    await run.discover("group")
    await run.discover("speaker")
    await run.call("turn_on", "media_player.kitchen_speaker")


async def allowed_uuids(run):
    await run.discover("tv")
    await run.discover("speaker")


def scenarios():
    dynamic = FakeCast("dynamic", DYNAMIC, "Dynamic", "Google Cast Group", "group", "Google Inc.",
                       members=[(SPEAKER, "Kitchen speaker")], app="CC32E753",
                       media={**TRACK, "playerState": "PLAYING"}, dynamic=True)
    return [
        ("play_url", "A TV from off to playing to off", [tv()], play_url, {}),
        ("backdrop", "The home screen is an app: turning on quits it first",
         [tv(app="E8C28D3C")], ignored_cec, {}),
        ("speaker_on", "A speaker is turned on by starting an app",
         [speaker()], lambda run: on_off(run), {}),
        ("play_variants", "What play_media sends", [speaker()], play_variants, {}),
        ("play_external", "No internal URL is set", [speaker()], external, {"internal_url": None}),
        ("play_local_ip", "HA's address on the network is known", [speaker()], external,
         {"internal_url": None, "local_ip": "192.0.2.11"}),
        ("play_no_url", "No URL is known", [speaker()], external,
         {"internal_url": None, "external_url": None}),
        ("play_apps", "play_media with the content type cast", [tv()], play_apps, {}),
        ("refusals", "A device that says no", [tv()], refusals, {}),
        ("showing", "What a TV shows", [tv(app="E8C28D3C")], showing, {}),
        ("cec_off", "Another input is shown", [tv(app="CC1AD845", active=False)], ignored_cec, {}),
        ("cec_ignored", "ignore_cec has the TV's name", [tv(app="CC1AD845", active=False)], ignored_cec,
         {"data": {"ignore_cec": ["Living*", "T?"]}}),
        ("lost", "A dropped connection", [tv(app="CC1AD845", media=MOVIE)], lost, {}),
        ("groups", "A speaker and its group", [speaker(), group()], groups, {}),
        ("group_first", "A group that plays before its speaker is found",
         [speaker(), group(app="CC32E753", media=TRACK)], group_first, {}),
        ("dynamic_group", "A dynamic group has no entity, but its speaker shows what it plays",
         [speaker(), dynamic], dynamic_group, {}),
        ("allowed_uuids", "Only listed devices are added", [tv(), speaker()], allowed_uuids,
         {"data": {"uuid": [SPEAKER]}}),
    ]


async def one_scenario(name):
    (_, about, devices, script, kw), = [s for s in scenarios() if s[0] == name]
    with tempfile.TemporaryDirectory() as tmp:
        return await scenario(tls_context(tmp), about, devices, script, **kw)


async def player_vectors():
    """Each scenario in a process of its own: PyChromecast keeps state
    (`IGNORE_CEC`) in its module, and they can run side by side."""
    slots = asyncio.Semaphore(6)

    async def run(name):
        async with slots:
            process = await asyncio.create_subprocess_exec(
                sys.executable, "-I", __file__, "--scenario", name,
                stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE)
            stdout, stderr = await process.communicate()
            if process.returncode:
                sys.exit(f"{name}: exit {process.returncode}: {stderr.decode()}")
            return name, json.loads(stdout)

    return dict(await asyncio.gather(*(run(s[0]) for s in scenarios())))


async def on_off(run):
    await run.discover("speaker")
    await run.call("turn_on", "media_player.kitchen_speaker")
    await run.call("turn_off", "media_player.kitchen_speaker")


async def external(run):
    await run.discover("speaker")
    await run.call("play_media", "media_player.kitchen_speaker", media_content_id="/api/tts_proxy/a.mp3",
                   media_content_type="audio/mp3")


async def dynamic_group(run):
    await run.discover("speaker")
    await run.discover("dynamic")
    await run.push("dynamic", "media")
    await run.call("media_pause", "media_player.kitchen_speaker")


def cast_info(info):
    return {"uuid": str(info.uuid), "model": info.model_name, "name": info.friendly_name,
            "host": info.host, "port": info.port, "cast_type": info.cast_type,
            "manufacturer": info.manufacturer}


def discovery_vectors():
    """mDNS packets, and what PyChromecast's listener makes of the service."""
    import threading

    import zeroconf as zc
    from pychromecast.discovery import AbstractCastListener, HostBrowser, ZeroConfListener

    kind = "_googlecast._tcp.local."

    def service(name, properties, port=8009, host="192.0.2.31"):
        return zc.ServiceInfo(kind, f"{name}.{kind}", port, properties=properties,
                              server=f"{name.lower()}.local.",
                              addresses=[ipaddress.ip_address(host).packed])

    def packet(info, ttl=120):
        out = zc.DNSOutgoing(zc.const._FLAGS_QR_RESPONSE | zc.const._FLAGS_AA)
        out.add_answer_at_time(info.dns_pointer(override_ttl=ttl), 0)
        out.add_additional_answer(info.dns_text())
        out.add_additional_answer(info.dns_service())
        for address in info.dns_addresses():
            out.add_additional_answer(address)
        (raw,) = out.packets()
        return raw.hex()

    tv_txt = {"id": TV.replace("-", ""), "cd": "0", "rm": "", "ve": "05", "md": "Chromecast",
              "ic": "/setup/icon.png", "fn": "Stue-TV ✓", "ca": "201221", "st": "0", "bs": "0", "rs": ""}
    cases = [
        ("a TV", service("Chromecast-1", tv_txt)),
        ("a speaker in capitals", service("Mini-1", {**tv_txt, "id": SPEAKER, "md": "GOOGLE Home MINI"})),
        ("a group", service("Google-Cast-Group-1", {**tv_txt, "id": GROUP, "md": "Google Cast Group"}, 32187)),
        ("a model that isn't known", service("Soundbar-1", {**tv_txt, "md": "Some Soundbar"})),
        ("no model", service("No-Model", {k: v for k, v in tv_txt.items() if k != "md"})),
        ("no name", service("No-Name", {k: v for k, v in tv_txt.items() if k != "fn"})),
        ("no id", service("No-Id", {k: v for k, v in tv_txt.items() if k != "id"})),
        ("a bad id", service("Bad-Id", {**tv_txt, "id": "not-a-uuid"})),
    ]
    mdns = []
    for about, info in cases:
        class Zc:
            def get_service_info(self, *_a):
                return info

        class Listener(AbstractCastListener):
            def add_cast(self, *_a): pass
            def update_cast(self, *_a): pass
            def remove_cast(self, *_a): pass

        devices, lock = {}, threading.Lock()
        listener = ZeroConfListener(Listener(), devices, HostBrowser(Listener(), devices, lock), lock)
        listener.add_service(Zc(), kind, info.name)
        mdns.append({"about": about, "packet": packet(info), "goodbye": packet(info, 0),
                     "service": info.name, "server": info.server,
                     "devices": [cast_info(d) for d in devices.values()]})
    query = zc.DNSOutgoing(zc.const._FLAGS_QR_QUERY)
    query.add_question(zc.DNSQuestion(kind, zc.const._TYPE_PTR, zc.const._CLASS_IN))
    return {"query": query.packets()[0].hex(), "mdns": mdns}


async def eureka_vectors(context):
    """`eureka_info` replies through `dial.py`."""
    from aiohttp import web
    from pychromecast import dial
    from pychromecast.const import CAST_TYPES
    from pychromecast.models import CastInfo, HostServiceInfo

    answer = {}

    async def eureka(request):
        body = answer[request.query["params"]]
        return web.Response(status=500) if body is None else web.json_response(body)

    app = web.Application()
    app.router.add_get("/setup/eureka_info", eureka)
    runner = web.AppRunner(app)
    await runner.setup()
    site = web.TCPSite(runner, "127.0.0.1", 0, ssl_context=context)
    await site.start()
    port = site._server.sockets[0].getsockname()[1]
    udn = SPEAKER.replace("-", "")
    full = {"device_info": {"capabilities": {"display_supported": False, "multizone_supported": True},
                            "manufacturer": "Some maker", "model_name": "Some speaker", "name": "Den",
                            "ssdp_udn": udn}, "name": "Den"}
    out = {"cast_types": CAST_TYPES, "device": [], "multizone": []}
    with patch.object(dial, "FORMAT_BASE_URL_HTTPS", "https://{}:" + str(port)), \
            patch.object(dial, "FORMAT_BASE_URL_HTTP", "https://{}:" + str(port)):
        for body in [
            full,
            {"device_info": {"ssdp_udn": SPEAKER}, "name": "Named outside"},
            {"device_info": {"capabilities": {}, "ssdp_udn": udn}},
            {"ssdp_udn": udn, "name": "Old"},
            {"name": "No id"},
            {},
            None,
        ]:
            answer["device_info,name"] = body
            service = {HostServiceInfo("127.0.0.1", 8009)}
            info = CastInfo(service, None, "Some speaker", "Den", "127.0.0.1", 8009, None, None)
            loop = asyncio.get_running_loop()
            typed = await loop.run_in_executor(None, dial.get_cast_type, info)
            status = await loop.run_in_executor(None, dial.get_device_info, "127.0.0.1")
            out["device"].append({
                "body": body, "cast_type": typed.cast_type, "manufacturer": typed.manufacturer,
                "status": status and {"name": status.friendly_name, "model": status.model_name,
                                      "manufacturer": status.manufacturer,
                                      "uuid": status.uuid and str(status.uuid),
                                      "cast_type": status.cast_type,
                                      "multizone_supported": status.multizone_supported}})
        for body in [
            {"multizone": {"dynamic_groups": [{"name": "Dyn", "uuid": DYNAMIC.replace("-", "")}],
                           "groups": [
                               {"name": "Mine", "uuid": GROUP, "elected_leader": "self", "cast_port": 32187},
                               {"name": "Theirs", "uuid": TV, "elected_leader": "192.0.2.44:8009"},
                               {"elected_leader": "self"}]}},
            {"multizone": {}}, {}, None,
        ]:
            answer["multizone"] = body
            status = await loop.run_in_executor(None, dial.get_multizone_status, "127.0.0.1")
            def groups(gs):
                return [{"name": g.friendly_name, "uuid": g.uuid and str(g.uuid),
                         "host": g.host, "port": g.port} for g in gs]
            out["multizone"].append({"body": body, "status": status and {
                "dynamic_groups": groups(status.dynamic_groups), "groups": groups(status.groups)}})
    await runner.cleanup()
    return out


async def playlist_vectors():
    from aiohttp import web
    from homeassistant.components.cast.helpers import PlaylistError, PlaylistSupported, parse_playlist

    m3u = "audio/x-mpegurl"
    cases = [
        ("a.m3u", m3u, "#EXTM3U\n#EXTINF:123, An artist - A title \nhttp://192.0.2.20/a.mp3\nhttp://192.0.2.20/b.mp3\n"),
        ("b.m3u", m3u, "\r\n# comment\r\n  https://192.0.2.20/a.mp3  \r\n"),
        ("c.m3u", m3u, "#EXTINF:bad\nhttp://192.0.2.20/a.mp3\n"),
        ("d.m3u", m3u, "a.mp3\n"),
        ("e.m3u", m3u, ""),
        ("f.m3u8", m3u, "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-STREAM-INF:BANDWIDTH=1\nlow.m3u8\n"),
        ("g.m3u8", "application/vnd.apple.mpegurl", "#EXTM3U\nlow.m3u8\n"),
        ("h.m3u8", "application/vnd.apple.mpegurl; charset=utf-8", "#EXTM3U\nlow.m3u8\n"),
        ("i.m3u", "audio/x-mpegurl; charset=iso-8859-1", "#EXTINF:1,Caf\u00e9\nhttp://192.0.2.20/a.mp3\n".encode("latin-1")),
        ("j.m3u", m3u, b"#EXTINF:1,\xff\nhttp://192.0.2.20/a.mp3\n"),
        ("a.pls", "audio/x-scpls", "[playlist]\nVersion=2\nNumberOfEntries=2\nFile1=http://192.0.2.20/a.mp3\n"
         "Title1=A title\nLength1=-1\nFile2=http://192.0.2.20/b.mp3\n"),
        ("b.pls", "audio/x-scpls", "[playlist]\nnumberofentries=1\nfile1 : http://192.0.2.20/a.mp3\nversion = 2\n"),
        ("c.pls", "audio/x-scpls", "[playlist]\nVersion=1\nNumberOfEntries=1\nFile1=http://192.0.2.20/a.mp3\n"),
        ("d.pls", "audio/x-scpls", "[playlist]\nVersion=2\nFile1=http://192.0.2.20/a.mp3\n"),
        ("e.pls", "audio/x-scpls", "[playlist]\nVersion=2\nNumberOfEntries=x\n"),
        ("f.pls", "audio/x-scpls", "File1=http://192.0.2.20/a.mp3\n"),
        ("g.pls", "audio/x-scpls", "[playlist]\nVersion=2\nNumberOfEntries=2\nFile2=http://192.0.2.20/b.mp3\n"),
        ("h.pls", "audio/x-scpls", "[playlist]\nVersion=2\nNumberOfEntries=1\nFile1=a.mp3\n"),
        ("i.pls", "audio/x-scpls", "[playlist]\nVersion=2\nNumberOfEntries=0\n"),
        ("j.pls", "audio/x-scpls", "[other]\nVersion=2\nNumberOfEntries=1\nFile1=http://192.0.2.20/a.mp3\n"),
        ("k.pls", "audio/x-scpls", "[playlist]\nVersion=2\nVersion=2\nNumberOfEntries=0\n"),
    ]
    by_name = {name: (kind, body) for name, kind, body in cases}

    async def serve(request):
        kind, body = by_name[request.match_info["name"]]
        body = body.encode() if isinstance(body, str) else body
        return web.Response(body=body, headers={"Content-Type": kind})

    app = web.Application()
    app.router.add_get("/{name}", serve)
    runner = web.AppRunner(app)
    await runner.setup()
    site = web.TCPSite(runner, "127.0.0.1", 0)
    await site.start()
    base = f"http://127.0.0.1:{site._server.sockets[0].getsockname()[1]}/"
    out = []
    with tempfile.TemporaryDirectory() as tmp:
        hass = await boot_hass(tmp)
        for name, kind, body in cases:
            row = {"name": name, "content_type": kind,
                   "body": (body.encode() if isinstance(body, str) else body).hex()}
            try:
                first = (await parse_playlist(hass, base + name))[0]
                row |= {"url": first.url, "title": first.title}
            except PlaylistSupported:
                row["supported"] = True
            except PlaylistError as err:
                row["error"] = str(err).replace(base, "<base>")
            except Exception as err:  # noqa: BLE001
                row["raises"] = type(err).__name__
            out.append(row)
        await hass.async_stop(force=True)
    await runner.cleanup()
    return out


async def flow_vectors():
    import voluptuous_serialize as vs
    from homeassistant.data_entry_flow import InvalidData

    def clean(result):
        out = {"type": result["type"].value}
        for key in ("step_id", "reason", "errors", "title", "description_placeholders"):
            if result.get(key) is not None or (key == "errors" and key in result):
                out[key] = result[key]
        if result.get("data_schema") is not None:
            from homeassistant.helpers import config_validation as cv
            out["data_schema"] = vs.convert(result["data_schema"], custom_serializer=cv.custom_serializer)
        if (entry := result.get("result")) is not None:
            out |= {"data": dict(entry.data), "options": dict(entry.options), "unique_id": entry.unique_id,
                    "version": entry.version, "minor_version": entry.minor_version}
        return out

    out = []
    for user_input in [{}, {"known_hosts": []}, {"known_hosts": [" 192.0.2.31 ", "", "  ", "tv.example"]},
                       {"known_hosts": "192.0.2.31"}, {"known_hosts": [1]}, {"known_hosts": None},
                       {"uuid": []}]:
        with tempfile.TemporaryDirectory() as tmp:
            hass = await boot_hass(tmp)

            async def no_setup(_hass, _entry):
                return True

            with patch("homeassistant.components.cast.async_setup_entry", side_effect=no_setup):
                flow = hass.config_entries.flow
                form = await flow.async_init("cast", context={"source": "user"})
                row = {"input": user_input, "form": clean(form)}
                try:
                    row["result"] = clean(await flow.async_configure(form["flow_id"], user_input))
                    row["again"] = clean(await flow.async_init("cast", context={"source": "user"}))
                except InvalidData as err:
                    row["invalid"] = {k: str(v) for k, v in err.schema_errors.items()}
                out.append(row)
            await hass.async_stop(force=True)
    return out


async def main_async():
    with tempfile.TemporaryDirectory() as tmp:
        context = tls_context(tmp)
        write("discovery.json", {**discovery_vectors(), "eureka": await eureka_vectors(context)})
    write("player.json", await player_vectors())
    write("playlists.json", await playlist_vectors())
    write("config_flow.json", await flow_vectors())


def main():
    check_versions()
    if sys.argv[1:2] == ["--scenario"]:
        print(json.dumps(asyncio.run(one_scenario(sys.argv[2])), ensure_ascii=False), flush=True)
        # PyChromecast's daemon threads can crash the interpreter's teardown.
        os._exit(0)
    asyncio.run(main_async())
    print("Wrote Cast vectors to", OUT)


if __name__ == "__main__":
    main()
