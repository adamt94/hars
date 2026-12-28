"""Synthetic Table_02 data only. No socket or appliance required."""

import io
import json
import tempfile
import threading
import unittest
from datetime import datetime, timedelta
from pathlib import Path
from unittest.mock import MagicMock, patch
from zoneinfo import ZoneInfo
import cbor2
import plugin
import transport
from washer import (
    P,
    OP,
    POWER,
    REMOTE,
    VS,
    COURSE,
    TABLE,
    SET,
    ALARM,
    DIALS,
    Sequence,
    Unsafe,
    LIMITS,
    guard,
    snapshot,
)

AT = datetime(2026, 12, 20, 3, tzinfo=ZoneInfo("Europe/London"))


def sample(code="1C", state="Ready", stage="None"):
    d = {
        POWER: {"value": True},
        REMOTE: {"value": True},
        VS: {P + "remoteControlEnabled": "true"},
        ALARM: {},
        TABLE: {P + "st.courseTable": "Table_02"},
        COURSE: {
            P + "options": ["Course_" + code, "WashingTimes_3", "DrumCleanProposal_40"],
            P + "supportedOptions": ["31C8410923FA67F2880009000A67E"],
        },
        OP: {
            P + "state": state,
            P + "progress": stage,
            P + "delayEndTime": "00:00:00",
            P + "remainingTime": "00:00:00",
        },
        SET: {},
    }
    for k, v in zip(DIALS, ("40", "2", "1400"), strict=True):
        d[SET][P + k] = v
        d[SET][P + "supported" + k[0].upper() + k[1:]] = DIALS[k]
    return d


def read(*args):
    return snapshot(sample(*args), AT)


class Tests(unittest.TestCase):
    def setUp(self):
        self.q = Sequence()
        self.q.arm(read(), AT - timedelta(seconds=60), 0)
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.frames = []
        self.w = plugin.Worker("e", "unused", self.root, self.frames.append)
        self.w.wall = lambda: AT
        self.w.link = MagicMock()
        self.w.link.read.return_value = sample()
        self.w.limits = LIMITS

    def advance(self, *args, trigger=False):
        return self.q.advance(read(*args), AT, 60, LIMITS, trigger)

    def test_epochs(self):
        cmd = self.advance(trigger=True)
        for code in ("1C", "28", "28"):
            self.assertEqual(cmd, (COURSE, {P + "options": ["Course_" + code]}))
            self.assertEqual(self.advance(code), (OP, {P + "state": "Run"}))
            self.assertIsNone(self.advance(code))
            self.assertIsNone(
                self.advance(code, "Run", "Wash" if code == "1C" else "Spin")
            )
            self.assertIsNone(self.advance(code, "Ready", "Finish"))
            self.assertIsNone(self.advance(code, "Ready", "Finish"))
            cmd = self.advance(code)
        self.assertIsNone(cmd)
        self.assertEqual(self.q.phase, "complete")
        with self.assertRaises(Unsafe):
            self.q.arm(read(), AT - timedelta(seconds=60), 70)

    def test_finish_requires_run(self):
        self.advance(trigger=True)
        self.advance()
        with self.assertRaises(Unsafe):
            self.advance("1C", "Ready", "Finish")
        self.advance("1C", "Run", "Wash")
        for args in [(), ("1C", "Pause", "Wash"), ("28", "Run", "Spin")]:
            with self.assertRaises(Unsafe):
                self.advance(*args)

    def test_deadlines(self):
        for phase in ("armed", "select", "start", "running", "returning"):
            self.q.phase = phase
            with self.assertRaises(Unsafe):
                self.q.check(self.q.deadline)
        self.q.overall = 1
        with self.assertRaises(Unsafe):
            self.q.check(1)
        for when in (
            AT.replace(fold=1),
            AT + timedelta(minutes=5),
            AT - timedelta(seconds=1),
        ):
            with self.assertRaises(Unsafe):
                self.q.advance(read(), when, 61, LIMITS, True)

    def test_masks(self):
        s, _, allowed = read()
        self.assertEqual(s["clean_remaining"], 37)
        self.assertEqual(allowed["waterTemperature"], ["40"])
        self.assertNotIn("RinseHold", read("28")[2]["spinLevel"])
        for path, key, value in [
            (TABLE, P + "st.courseTable", "Table_01"),
            (COURSE, P + "supportedOptions", ["bad"]),
            (VS, P + "remoteControlEnabled", "false"),
            (REMOTE, "value", False),
            (ALARM, P + "items", [{}]),
            (SET, P + "waterTemperature", "90"),
            (OP, P + "delayEndTime", "01:00:00"),
        ]:
            data = sample()
            data["/remotectrl/vsvs"] = {P + "remoteControlEnabled": "true"}
            data[path][key] = value
            with self.assertRaises(Unsafe):
                guard(snapshot(data, AT))
        for path in sample():
            data = sample()
            del data[path]
            with self.assertRaises(Unsafe):
                guard(snapshot(data, AT))

    def test_recovery_and_cancel(self):
        self.w.seq = self.q
        self.w.report()
        self.w.seq = Sequence()
        self.w.recover()
        self.assertEqual(self.w.seq.phase, "attention")
        self.w.tick("acknowledge")
        self.assertEqual(self.w.seq.phase, "idle")
        self.w.seq = self.q
        self.w.buttons = {"overnight", "cancel"}

        def press(key):
            self.w.submit(dict(unique_id="e_" + key, domain="button", service="press"))

        press("overnight")
        with self.assertRaises(Unsafe):
            press("overnight")
        press("cancel")
        self.w.tick(self.w.pending)
        self.w.link.post.assert_not_called()
        self.assertEqual(self.q.phase, "attention")

    def test_observations_cannot_grant(self):
        self.w.seq = self.q
        for flag in ("false", "true", "true"):
            self.w.observe(VS, cbor2.dumps({P + "remoteControlEnabled": flag}))
        with patch("plugin.time.monotonic", return_value=60), self.assertRaises(Unsafe):
            self.w.tick("overnight")
        self.w.link.post.assert_not_called()

    def test_lost_run_ack(self):
        self.w.seq = self.q
        self.w.link.post.side_effect = [None, TimeoutError()]
        with (
            patch("plugin.time.monotonic", return_value=60),
            patch.object(self.w.stop, "wait", return_value=False),
            self.assertRaises(TimeoutError),
        ):
            self.w.tick("overnight")
        self.assertEqual(self.w.link.post.call_count, 2)
        self.w.recover()
        self.assertEqual(self.w.seq.phase, "attention")

    def test_manual_readback(self):
        self.w.read()
        with patch.object(self.w.stop, "wait", return_value=False):
            with self.assertRaises(Unsafe):
                self.w.manual(("set_waterTemperature", "60"), read())
            self.w.link.post.assert_not_called()
            with self.assertRaises(Unsafe):
                self.w.manual("drain_spin", read())
            self.w.link.post.assert_called_once_with(
                COURSE, {P + "options": ["Course_28"]}
            )
            self.w.link.read.return_value = sample("1C", "Run", "Wash")
            self.w.manual("run", read())
            self.w.link.post.assert_called_with(OP, {P + "state": "Run"})

    def test_auth(self):
        args = ("unused", self.root, None, None, threading.Event())
        with self.assertRaises(Unsafe):
            transport.Transport(*args)
        (self.root / "cert.pem").touch()
        (self.root / "key.pem").touch(mode=0o600)
        with (
            patch("transport.endpoint", return_value=49154),
            patch("transport.DtlsCoapSession") as session,
            patch.object(transport.Transport, "validate"),
            patch.object(args[-1], "wait", return_value=False) as wait,
        ):
            session.return_value.connect.side_effect = [
                PermissionError(),
                TimeoutError(),
                None,
            ]
            with self.assertRaises(PermissionError):
                transport.Transport(*args)
            wait.assert_not_called()
            transport.Transport(*args)
            wait.assert_called_once_with(12)
            self.assertIsInstance(
                session.call_args.kwargs["auth"], transport.FragmentingCertificateAuth
            )
            self.assertTrue((self.root / "fragment").exists())

    def test_identity(self):
        t = transport.Transport.__new__(transport.Transport)
        t.folder = self.root
        for device in ("first", "other"):
            t.get = MagicMock(
                side_effect=[
                    {"di": device},
                    {"pi": "test", "mnmo": "washer", "mnfv": "version"},
                    [{"di": device, "links": [{"href": "/oic/p"}, {"href": "/oic/d"}]}],
                    [{"href": h, "rep": rep} for h, rep in sample().items()],
                ]
            )
            if device == "first":
                t.validate()
                self.assertEqual(set(t.paths), set(sample()))
                self.assertEqual(
                    t.watched, [transport.parts(h) for h in transport.PUSH]
                )
            else:
                with self.assertRaises(Unsafe):
                    t.validate()

    def test_rpc(self):
        out = io.BytesIO()
        calls = [
            ("initialize", {"protocol_version": 1}),
            ("flow.step", {}),
            ("flow.step", {"input": {"host": "127.0.0.1"}}),
            ("flow.step", {"input": {"host": "192.168.1.2"}}),
            ("flow.cancel", {}),
            ("entry.setup", {"entry_id": "e", "data": {"host": "192.168.1.2"}}),
            ("entry.unload", {}),
            ("shutdown", {}),
        ]
        with patch.object(plugin.Worker, "start") as start:
            plugin.serve(
                io.BytesIO(
                    b"".join(
                        json.dumps(dict(method=m, params=p, id=i)).encode() + b"\n"
                        for i, (m, p) in enumerate(calls)
                    )
                ),
                out,
            )
            start.assert_called_once()
        results = [json.loads(line)["result"] for line in out.getvalue().splitlines()]
        self.assertEqual(
            [r["type"] for r in results[1:4]], ["form", "form", "create_entry"]
        )

    def test_examples(self):
        import yaml

        start, alert = yaml.safe_load(
            Path(__file__).with_name("automations.yaml").read_text()
        )
        self.assertEqual(start["triggers"][0]["at"], "03:00:00")
        self.assertEqual(start["conditions"][0]["state"], "armed")
        self.assertEqual(alert["actions"][0]["action"], "notify.send_message")
        self.assertEqual(set(alert["triggers"][1]), {"trigger", "entity_id", "to"})
        for phase in ("armed", "select", "start", "running", "returning"):
            self.assertIn(phase, alert["conditions"][0]["value_template"])

    def test_worker_loss(self):
        link = self.w.link
        link.fingerprint = "verified"
        link.paths = list(sample())
        link.watched = [transport.parts(h) for h in link.paths]
        plugin.save(
            self.root / "owner.json",
            {"identity": "verified", "manual": True, "chain": True},
        )

        def dispatch(frame):
            self.frames.append(frame)
            if (
                frame["method"] == "entry.status"
                and frame["params"]["state"] == "loaded"
            ):
                self.w.submit(dict(unique_id="e_arm", domain="button", service="press"))
            if frame["params"].get("state") == "armed":
                self.w.lost()

        self.w.send = dispatch
        self.w.wall = lambda: AT - timedelta(minutes=10)
        with patch("plugin.Transport", return_value=link):
            self.w.run()
        self.assertEqual(self.w.seq.phase, "attention")
        self.assertEqual(self.frames[-1]["params"]["state"], "setup_retry")
        link.post.assert_not_called()
        link.close.assert_called_once()

    def test_batch_and_post(self):
        t = transport.Transport.__new__(transport.Transport)
        t.session = MagicMock()
        t.stop = threading.Event()
        t.batch = True
        t.paths = [POWER, OP]
        t.session.get.side_effect = [
            (69, cbor2.dumps([{"href": POWER, "rep": {"value": True}}])),
            (69, cbor2.dumps(sample()[OP])),
        ]
        self.assertEqual(t.read(), {POWER: sample()[POWER], OP: sample()[OP]})
        t.session.post.return_value = (131, b"")
        with self.assertRaises(Unsafe):
            t.post(OP, {P + "state": "Run"})
        t.session.post.assert_called_once_with(
            transport.parts(OP), cbor2.dumps({P + "state": "Run"}), timeout=6
        )

    def test_summary_cannot_authorize(self):
        t = transport.Transport.__new__(transport.Transport)
        t.batch = True
        t.paths = [REMOTE]
        t.get = MagicMock(
            side_effect=[[{"href": REMOTE, "rep": {"value": True}}], {"value": False}]
        )
        self.assertIs(t.read(guarded=True)[REMOTE]["value"], False)

    def test_worker_sequence(self):
        self.w.seq = self.q
        replies = [sample()]
        commands = []
        for code in ("1C", "28", "28"):
            replies.extend(
                [
                    sample(code),
                    sample(code),
                    sample(code, "Run", "Wash" if code == "1C" else "Spin"),
                    sample(code, "Ready", "Finish"),
                    sample(code),
                ]
            )
            commands.extend(
                [
                    (COURSE, {P + "options": ["Course_" + code]}),
                    (OP, {P + "state": "Run"}),
                ]
            )
        self.w.link.read.side_effect = replies
        with (
            patch("plugin.time.monotonic", return_value=60),
            patch.object(self.w.stop, "wait", return_value=False),
        ):
            self.w.tick("overnight")
            for _ in range(6):
                self.w.tick(None)
        self.assertEqual(self.q.phase, "complete")
        self.assertEqual(
            [call.args for call in self.w.link.post.call_args_list], commands
        )
        self.assertTrue(
            all(call.kwargs["guarded"] for call in self.w.link.read.call_args_list)
        )

    def test_manual_timeout_persists_attention(self):
        link = self.w.link
        link.fingerprint = "verified"
        link.paths = list(sample())
        link.watched = [transport.parts(h) for h in link.paths]
        link.post.side_effect = TimeoutError
        plugin.save(self.root / "owner.json", {"identity": "verified", "manual": True})

        def dispatch(frame):
            if (
                frame["method"] == "entry.status"
                and frame["params"]["state"] == "loaded"
            ):
                self.w.submit(dict(unique_id="e_run", domain="button", service="press"))

        self.w.send = dispatch
        with patch("plugin.Transport", return_value=link):
            self.w.run()
        self.assertEqual(plugin.load(self.w.file)["phase"], "attention")
        link.post.assert_called_once_with(OP, {P + "state": "Run"})

    def test_cancel_after_worker_sample(self):
        self.w.buttons = {"run", "arm", "cancel"}
        for name in ("arm", "run"):
            self.w.seq = Sequence()
            sampled = self.w.pending
            for key in (name, "cancel"):
                self.w.submit(
                    dict(unique_id="e_" + key, domain="button", service="press")
                )
            self.w.tick(sampled)
            self.assertIsNone(self.w.pending)
            self.assertEqual(self.w.seq.phase, "attention")
            self.w.link.post.assert_not_called()

    def test_disk_failure(self):
        link = self.w.link
        link.fingerprint = "verified"
        link.paths = list(sample())
        link.watched = [transport.parts(h) for h in transport.PUSH]
        plugin.save(
            self.root / "owner.json",
            {"identity": "verified", "manual": True, "chain": True},
        )

        def dispatch(frame):
            self.frames.append(frame)
            if (
                frame["method"] == "entry.status"
                and frame["params"]["state"] == "loaded"
            ):
                self.w.submit(dict(unique_id="e_arm", domain="button", service="press"))

        self.w.send = dispatch
        self.w.wall = lambda: AT - timedelta(minutes=10)
        with (
            patch("plugin.Transport", return_value=link),
            patch(
                "plugin.save",
                side_effect=[None, OSError(28, "full"), OSError(28, "full")],
            ),
        ):
            self.w.run()
        self.assertIn("attention", [f["params"].get("state") for f in self.frames])
        self.assertEqual(self.frames[-1]["params"]["state"], "setup_retry")
        self.assertTrue(self.w.lease.closed)
        link.close.assert_called_once()
        link.post.assert_not_called()

    def test_settle(self):
        self.w.seq = self.q
        mixed = sample()
        mixed[SET][P + "waterTemperature"] = "None"
        self.w.link.read.side_effect = [
            sample(),
            sample("28"),
            mixed,
            sample(),
            sample(),
            sample("1C", "Run", "Wash"),
        ]
        with (
            patch("plugin.time.monotonic", return_value=60),
            patch.object(self.w.stop, "wait", return_value=False),
        ):
            self.w.tick("overnight")
        self.assertEqual(self.q.phase, "running")
        self.assertEqual(self.w.link.post.call_count, 2)

    def test_reader_and_registrations(self):
        t = transport.Transport.__new__(transport.Transport)
        t.session = MagicMock()
        t.stop = threading.Event()
        t.closed = threading.Event()
        t.established = True
        t.registered = threading.Event()
        t.observe = MagicMock()
        t.lost = MagicMock()
        t.watched = [transport.parts(h) for h in transport.PUSH]

        def register(paths):
            if len(paths) > 1:
                paths = [p for p in paths if p != transport.parts(OP)]
            for path in paths:
                t.delivery(
                    MagicMock(
                        href="/" + "/".join(path),
                        registration=True,
                        sequence=0,
                        payload=b"",
                    )
                )
            return (), 0

        t.session.refresh_observes.side_effect = register
        with patch.object(
            t.registered, "wait", side_effect=lambda _: t.registered.is_set()
        ):
            self.assertTrue(t.renew())
        self.assertEqual(t.session.refresh_observes.call_count, 2)
        t.session.refresh_observes.assert_called_with([transport.parts(OP)])
        t.monitor()
        t.lost.assert_called_once()
        t.close()
        t.session.close.assert_called_once()

    def test_idle_push_refreshes_core(self):
        self.w.observe(OP, cbor2.dumps({P + "progress": "Finish"}))
        self.w.tick(None)
        self.w.link.read.assert_called_once_with(guarded=True)

    def test_settling_still_checks_interlocks(self):
        mixed = sample()
        mixed[SET][P + "waterTemperature"] = "None"
        for path, key, value in [
            (POWER, "value", False),
            (VS, P + "remoteControlEnabled", "false"),
            (OP, P + "state", "Run"),
            (ALARM, P + "items", [{}]),
        ]:
            data = {**mixed, path: {**mixed[path], key: value}}
            with self.assertRaises(Unsafe):
                guard(snapshot(data, AT), settling=True)
