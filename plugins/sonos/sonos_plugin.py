"""Single-household Sonos stdio plugin. Serialize SOAP and topology changes."""

import json
import logging
import os
import queue
import sys
import threading
import time
from collections import deque

from speaker import FEATURES, SWITCHES, command, playback

# Tests can run without the optional library. Transport and XML failures vary
# across requests, SoCo and the parser selected by the installed interpreter.
DEVICE_ERRORS = (
    OSError,
    ValueError,
    LookupError,
    TypeError,
    AttributeError,
    SyntaxError,
    queue.Empty,
)

SERVICES = ("zoneGroupTopology", "avTransport", "renderingControl", "deviceProperties")


def queue_page(player, start):
    page = player.get_queue(start=start, max_items=64)
    tracks = []
    size = 0
    for item in page:
        track = {
            "media_title": getattr(item, "title", None),
            "media_album_name": getattr(item, "album", None),
            "media_artist": getattr(item, "creator", None),
            "media_content_id": item.get_uri(),
        }
        size += len(json.dumps(track)) + 2
        if size > 250 * 1024:
            if not tracks:
                raise ValueError("Sonos track exceeds frame limit")
            break
        tracks.append(track)
    return {
        "tracks": tracks,
        "total": page.total_matches,
        "revision": f"{player.uid}/{page.update_id}",
    }


class Events:
    """SoCo event_queue adapter. Keep one wakeup and latest topology per burst."""

    def __init__(self, inbox):
        self.inbox = inbox
        self.lock = threading.Condition()
        self.pending = {}

    def put(self, event):
        service = event.service
        self.schedule(
            service.soco,
            service.service_type,
            event.variables
            if service.service_type in ("AVTransport", "RenderingControl")
            else event.variables.get("zone_group_state"),
        )

    def schedule(self, room, kind, value=None):
        with self.lock:
            if not self.pending:
                self.inbox.put(self)
            if kind == "ZoneGroupTopology":
                # Each XML snapshot describes the entire household. Keep one
                # marker in the inbox even when a waiting command reads it.
                self.pending[None, kind] = (room, value)
                self.lock.notify()
                return
            # A later event for an existing key must also move to the end.
            previous = self.pending.pop((room, kind), None)
            if kind == "RenderingControl" and previous and value:
                value = previous | value
            self.pending[room, kind] = value

    def discard_topology(self):
        with self.lock:
            key = (None, "ZoneGroupTopology")
            if key in self.pending:
                self.pending[key] = None

    def wait_topology(self, deadline):
        key = (None, "ZoneGroupTopology")
        with self.lock:
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not self.lock.wait_for(
                lambda: self.pending.get(key) is not None, remaining
            ):
                raise TimeoutError("Sonos did not confirm group change")
            self.pending[key] = None

    def drain(self):
        with self.lock:
            pending, self.pending = self.pending, {}
        return pending


class Household:
    def __init__(self, host, discover, entry):
        self.host = host
        self.entry = entry
        self.discover = discover
        self.events = Events(host.inbox)
        self.household_id = None
        self.transport = {}
        self.rooms = {}
        self.entities = {}
        self.ids = {}
        self.last = {}
        self.subscriptions = {}
        self.retry = None
        self.backoff = 5
        self.battery_due = None
        self.events.schedule(None, "discover")

    def send(self, method, **fields):
        return self.host.send(method, dict(entry_id=self.entry, **fields))

    def entity(self, room, field, domain, suffix="", **extra):
        uid = room.uid + ("-" + field if field else "")
        if uid not in self.entities:
            result = self.send(
                "entity.upsert",
                unique_id=uid,
                domain=domain,
                device_identifier=room.uid,
                name=room.player_name + suffix,
                object_id_base=suffix.strip(),
                **extra,
            )
            self.entities[uid] = (room.uid, field)
            if not field:
                self.ids[room.uid] = result["entity_id"]
        return uid

    def publish(self, uid, state, **attrs):
        if self.last.get(uid) != (state, attrs):
            self.send("state.set", unique_id=uid, state=state, attributes=attrs)
            self.last[uid] = state, attrs

    def disconnect(self, room):
        self.transport.pop(room, None)
        for sub in self.subscriptions.pop(room, []):
            sub.unsubscribe(strict=False)
        for uid, (owner, _) in self.entities.items():
            if owner == room.uid:
                self.publish(uid, "unavailable")

    def close(self):
        for subs in self.subscriptions.values():
            for sub in subs:
                sub.unsubscribe(strict=False)
        self.subscriptions.clear()

    def connect(self, room):
        info = room.get_speaker_info(refresh=True, timeout=3)
        self.send(
            "device.upsert",
            identifier=room.uid,
            name=room.player_name,
            manufacturer="Sonos",
            model=info["model_name"],
            sw_version=info.get("software_version"),
        )
        self.entity(
            room,
            "",
            "media_player",
            supported_features=FEATURES,
            device_class="speaker",
            volume_step=0.02,
        )
        subs = self.subscriptions[room] = []
        for name in SERVICES:
            sub = self.host.subscribe(
                getattr(room, name),
                requested_timeout=600,
                auto_renew=True,
                event_queue=self.events,
            )
            if not sub.is_subscribed:
                raise ConnectionError("Rejected Sonos subscription")
            subs.append(sub)
            sub.auto_renew_fail = lambda exc: self.events.schedule(room, "lost")
        self.battery(room)

    def battery(self, room):
        try:
            level = room.get_battery_info().get("Level")
        except DEVICE_ERRORS:
            level = None
        if level is None and room.uid + "-battery" not in self.entities:
            return
        uid = self.entity(
            room,
            "battery",
            "sensor",
            " Battery",
            device_class="battery",
            entity_category="diagnostic",
            unit_of_measurement="%",
        )
        self.publish(uid, str(level) if level is not None else "unavailable")
        if self.battery_due is None:
            self.battery_due = time.monotonic() + 900

    def reconcile(self, visible):
        rooms = {r.uid: r for r in visible}
        for uid, old in self.rooms.items():
            if rooms.get(uid) != old:
                self.disconnect(old)
        self.rooms = rooms
        for room in rooms.values():
            if room not in self.subscriptions:
                try:
                    self.connect(room)
                except DEVICE_ERRORS:
                    self.disconnect(room)
                    self.recover()

    @staticmethod
    def control(room, field):
        if field == "cross_fade":
            return room.group.coordinator, field
        if field == "dialog_level" and room.is_arc_ultra_soundbar:
            return room, "speech_enhance_enabled"
        return room, field

    def refresh(self, room, media):
        group = room.group
        leader = group.coordinator
        if leader not in media:
            media[leader] = playback(leader, self.transport.get(leader))
        state, attrs = media[leader]
        old_state, old_attrs = self.last.get(room.uid, (None, {}))
        if (
            state == old_state == "paused"
            and "media_position_updated_at" in old_attrs
            and "media_position_updated_at" in attrs
            and all(
                old_attrs.get(key) == attrs.get(key)
                for key in ("media_content_id", "media_title", "media_position")
            )
        ):
            attrs = dict(
                attrs, media_position_updated_at=old_attrs["media_position_updated_at"]
            )
        members = [self.ids[leader.uid]] + sorted(
            self.ids[m.uid]
            for m in group.members
            if m != leader and m.uid in self.rooms and m.uid in self.ids
        )
        self.publish(
            room.uid,
            state,
            **attrs,
            group_members=members,
            volume_level=room.volume / 100,
            is_volume_muted=room.mute,
        )
        for field, label in SWITCHES.items():
            if field in ("night_mode", "dialog_level") and not room.is_soundbar:
                continue
            target, attr = self.control(room, field)
            value = self.optional(room, field, target, attr)
            if value is not None:
                uid = self.entity(
                    room, field, "switch", " " + label, entity_category="config"
                )
                self.publish(uid, "on" if value else "off")
        for field in ("bass", "treble"):
            value = self.optional(room, field, room, field)
            if value is not None:
                uid = self.entity(
                    room,
                    field,
                    "number",
                    " " + field.title(),
                    entity_category="config",
                    min_value=-10,
                    max_value=10,
                    step=1,
                )
                self.publish(uid, str(value))

    def optional(self, room, field, target, attr):
        # Firmware and speaker capabilities differ. Losing an EQ setting
        # must not take a working transport down with it.
        try:
            value = getattr(target, attr)
        except DEVICE_ERRORS:
            value = None
        if value is None and room.uid + "-" + field in self.entities:
            self.publish(room.uid + "-" + field, "unavailable")
        return value

    def apply_topology(self, sender, payload):
        if sender in self.subscriptions and payload:
            sender.zone_group_state.process_payload(payload, "event", sender.ip_address)

    def sync_group(self, room):
        # Notifications from different players have no shared sequence number.
        # SoCo skips its own poll while subscribed. Never use a cached leader
        # to route a command or decide whether a group change has completed.
        service = room.zoneGroupTopology
        try:
            xml = service.GetZoneGroupState()["ZoneGroupState"]
        except DEVICE_ERRORS as exc:
            if getattr(exc, "error_code", None) != "501":
                raise
            # Large households can exceed the SOAP response limit. Request
            # an initial snapshot on a separate, short-lived subscription.
            events = queue.Queue()
            sub = self.host.subscribe(
                service, event_queue=events, requested_timeout=60, auto_renew=False
            )
            try:
                xml = events.get(timeout=1).variables["zone_group_state"]
            finally:
                sub.unsubscribe(strict=False)
        if not xml:
            raise ValueError("Missing Sonos topology")
        room.zone_group_state.process_payload(xml, "poll", room.ip_address)

    def regroup(self, room, members):
        deadline = time.monotonic() + 20

        def change(member, leader):
            if time.monotonic() >= deadline:
                raise TimeoutError("Sonos grouping timed out")
            self.events.discard_topology()
            if leader == member:
                member.unjoin()
            else:
                member.join(leader)
            while True:
                self.events.wait_topology(deadline)
                self.sync_group(member)
                group = member.group
                if (
                    group
                    and group.coordinator == leader
                    and (
                        member != leader
                        or all(
                            m == member or m.uid not in self.rooms
                            for m in group.members
                        )
                    )
                ):
                    return

        if members is None:
            if any(m != room and m.uid in self.rooms for m in room.group.members):
                change(room, room)
            return
        if room.group.coordinator != room:
            change(room, room)
        for member in members:
            if member != room:
                self.sync_group(member)
                if member.group.coordinator != room:
                    change(member, room)

    def call(self, params):
        owner, field = self.entities[params["unique_id"]]
        room = self.rooms[owner]
        service, data = params["service"], params["data"]
        if room not in self.subscriptions:
            raise ValueError("Unavailable")
        try:
            if field == "cross_fade" or (
                not field
                and service
                not in {"volume_set", "volume_mute", "volume_up", "volume_down"}
            ):
                self.sync_group(room)
            if not field and service == "get_queue":
                return queue_page(room.group.coordinator, data["start"])
            if not field and service in ("play_queue", "remove_from_queue"):
                position = data.get("queue_position", 0)
                if type(position) is not int or position < 0:
                    raise ValueError("Invalid queue position")
                if service == "play_queue":
                    room.play_from_queue(position)
                else:
                    room.group.coordinator.remove_from_queue(position)
            elif not field and service in ("join", "unjoin"):
                by_id = {self.ids[r.uid]: r for r in self.subscriptions}
                members = (
                    [by_id[key] for key in data["group_members"]]
                    if service == "join"
                    else None
                )
                self.regroup(room, members)
            elif not field:
                try:
                    command(room, service, data)
                except DEVICE_ERRORS as exc:
                    if service not in {
                        "media_play",
                        "media_pause",
                        "media_stop",
                        "media_next_track",
                        "media_previous_track",
                        "media_seek",
                        "shuffle_set",
                        "repeat_set",
                    } or getattr(exc, "error_code", None) not in {"701", "711", "712"}:
                        raise
            elif field in SWITCHES and service in ("turn_on", "turn_off"):
                target, attr = self.control(room, field)
                setattr(target, attr, service == "turn_on")
            elif field in ("bass", "treble") and service == "set_value":
                value = int(data["value"])
                if not -10 <= value <= 10:
                    raise ValueError("Out of range")
                setattr(room, field, value)
            else:
                raise ValueError("Unsupported control")
        finally:
            if service != "get_queue":
                self.events.schedule(room, "command")

    def recover(self):
        if self.retry is None:
            self.retry = time.monotonic() + self.backoff
            self.backoff = min(600, self.backoff * 2)
            self.host.send(
                "log", {"level": "warn", "message": "Sonos connection lost, retrying"}
            )

    def timeout(self):
        due = [t for t in (self.retry, self.battery_due) if t is not None]
        return max(0, min(due) - time.monotonic()) if due else None

    def rendering(self, room, values):
        # Relative volume changes often generate many notifications per second.
        # Only use complete master values, otherwise read back the room.
        if (
            not values
            or not values.keys() <= {"volume", "mute"}
            or room.uid not in self.last
        ):
            return False
        state, attrs = self.last[room.uid]
        if state == "unavailable":
            return False
        attrs = attrs.copy()
        for key, channels in values.items():
            if not isinstance(channels, dict) or "Master" not in channels:
                return False
            raw = str(channels["Master"])
            if not raw.isdecimal() or len(raw) > 3:
                return False
            if key == "volume" and int(raw) <= 100:
                attrs["volume_level"] = int(raw) / 100
            elif key == "mute" and raw in ("0", "1"):
                attrs["is_volume_muted"] = raw == "1"
            else:
                return False
        self.publish(room.uid, state, **attrs)
        return True

    def update(self):
        changes = self.events.drain()
        now = time.monotonic()
        if self.retry is not None and self.retry <= now:
            self.retry = None
            changes[None, "discover"] = None
        if self.battery_due is not None and self.battery_due <= now:
            self.battery_due = None
            for room in self.subscriptions:
                if room.uid + "-battery" in self.entities:
                    self.battery(room)
        dirty = set()
        for (room, kind), payload in changes.items():
            if kind == "discover":
                found = self.discover(household_id=self.household_id or "Sonos")
                if found:
                    self.household_id = (
                        self.household_id or next(iter(found)).household_id
                    )
                    found = {r for r in found if r.household_id == self.household_id}
                if found:
                    self.reconcile(found)
                else:
                    self.recover()
            elif kind == "ZoneGroupTopology":
                if payload is not None:
                    self.apply_topology(*payload)
                if self.subscriptions:
                    self.reconcile(next(iter(self.subscriptions)).visible_zones)
                    if not self.rooms:
                        self.recover()
            elif room not in self.subscriptions:
                continue
            elif kind == "lost":
                self.disconnect(room)
                self.recover()
            elif kind == "DeviceProperties":
                self.battery(room)
                continue
            elif kind == "AVTransport":
                self.transport[room] = payload
                dirty.update(room.group.members)
                continue
            elif kind == "RenderingControl":
                if not self.rendering(room, payload):
                    dirty.add(room)
                continue
            dirty.update(self.subscriptions)
        media = {}
        for room in dirty.intersection(self.subscriptions):
            try:
                self.refresh(room, media)
            except DEVICE_ERRORS:
                self.disconnect(room)
                self.recover()
        if self.retry is None:
            self.backoff = 5


class Host:
    def __init__(self, discover, subscribe=None):
        self.subscribe = subscribe or (lambda service, **kw: service.subscribe(**kw))
        self.discover = discover
        self.inbox = queue.Queue()
        self.replies = queue.Queue()
        self.sequence = 0
        self.house = None

    def read(self):
        try:
            # A private buffer avoids holding the interpreter's stdin lock
            # during shutdown while the host still has its pipe open.
            stream = os.fdopen(os.dup(sys.stdin.fileno()), "rb")
            for line in stream:
                msg = json.loads(line)
                if "method" in msg:
                    self.inbox.put((time.monotonic(), msg))
                else:
                    self.replies.put(msg)
        finally:
            self.inbox.put(None)

    @staticmethod
    def write(**frame):
        print(json.dumps(dict(jsonrpc="2.0", **frame), allow_nan=False), flush=True)

    def send(self, method, params):
        if method != "entity.upsert":
            self.write(method=method, params=params)
            return
        # One outstanding request. Host IDs respect registry renames and collisions.
        self.sequence += 1
        self.write(method=method, params=params, id=self.sequence)
        while True:
            reply = self.replies.get(timeout=5)
            if reply["id"] == self.sequence:
                return reply["result"]

    def handle(self, method, params):
        if method == "initialize":
            return {"protocol_version": 1, "plugin_version": "0.2.0"}
        if method == "flow.step":
            if self.house:
                return {"type": "abort", "reason": "single_instance_allowed"}
            if params.get("input") is None:
                return {"type": "form", "step_id": "confirm", "schema": []}
            if not self.discover():
                return {"type": "abort", "reason": "no_devices_found"}
            return {
                "type": "create_entry",
                "unique_id": "sonos",
                "title": "Sonos",
                "data": {},
            }
        if method == "entry.setup":
            if self.house:
                if self.house.entry != params["entry_id"]:
                    raise ValueError("Only one household is supported")
                self.house.close()
            self.house = Household(self, self.discover, params["entry_id"])
        elif method == "entry.unload":
            if self.house and self.house.entry == params["entry_id"]:
                self.house.close()
                self.house = None
        elif method == "entity.call":
            if not self.house or params["entry_id"] != self.house.entry:
                raise ValueError("Unknown entry")
            result = self.house.call(params)
            if result is not None:
                return result
        elif method not in ("shutdown", "flow.cancel"):
            raise ValueError("Unknown request")
        return {}

    @staticmethod
    def is_unjoin(item):
        return (
            isinstance(item, tuple)
            and item[1].get("method") == "entity.call"
            and item[1]["params"].get("service") == "unjoin"
        )

    def unjoin_order(self, first, deferred):
        # The host dispatches a multi-target call concurrently. Detach members
        # before their coordinator so they don't inherit a playing queue.
        batch = [first]
        deadline = time.monotonic() + 0.1
        while True:
            try:
                item = self.inbox.get(timeout=max(0, deadline - time.monotonic()))
            except queue.Empty:
                break
            if isinstance(item, Events):
                deferred.append(item)
                continue
            if not self.is_unjoin(item):
                deferred.append(item)
                break
            batch.append(item)
            if time.monotonic() >= deadline:
                break

        def leader(item):
            room = self.house.rooms.get(item[1]["params"]["unique_id"])
            return bool(room and room.group and room.group.coordinator == room)

        try:
            return sorted(batch, key=leader)
        except DEVICE_ERRORS:
            return batch

    def run(self):
        threading.Thread(target=self.read, daemon=True).start()
        deferred = deque()
        batch = deque()
        try:
            while True:
                timeout = self.house.timeout() if self.house else None
                try:
                    if batch:
                        item = batch.popleft()
                    else:
                        item = (
                            deferred.popleft()
                            if deferred
                            else self.inbox.get(timeout=timeout)
                        )
                        if self.house and self.is_unjoin(item):
                            batch.extend(self.unjoin_order(item, deferred))
                            item = batch.popleft()
                except queue.Empty:
                    item = self.house.events
                if item is None:
                    break
                if isinstance(item, Events):
                    if self.house and item is self.house.events:
                        try:
                            self.house.update()
                        except DEVICE_ERRORS:
                            self.house.recover()
                    continue
                queued, msg = item
                try:
                    if (
                        msg["method"] == "entity.call"
                        and time.monotonic() - queued > 25
                    ):
                        raise TimeoutError
                    result = self.handle(msg["method"], msg.get("params", {}))
                    if "id" in msg:
                        self.write(id=msg["id"], result=result)
                except Exception as exc:  # noqa: BLE001 - isolate and redact each RPC failure
                    if "id" in msg:
                        self.write(
                            id=msg["id"],
                            error={
                                "code": -32000,
                                "message": "Sonos request failed ("
                                + type(exc).__name__
                                + ")",
                            },
                        )
                if msg["method"] == "shutdown":
                    break
        finally:
            if self.house:
                self.house.close()


if __name__ == "__main__":
    import soco
    from soco.exceptions import SoCoException

    DEVICE_ERRORS += (SoCoException,)

    logging.disable(logging.CRITICAL)  # Never log raw SOAP metadata or media URLs.
    soco.config.REQUEST_TIMEOUT = 3
    from subscriptions import Subscription

    def subscribe(service, event_queue, **kwargs):
        return Subscription(service, event_queue).subscribe(**kwargs)

    Host(lambda **kw: soco.discover(timeout=3, **kw), subscribe).run()
