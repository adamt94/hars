"""Release decisions with fake GitHub, Git and registry responses."""
import json
import subprocess
import unittest
from unittest.mock import patch

import weekly


class WeeklyTests(unittest.TestCase):
    def setUp(self):
        self.subjects = "fix: a\nfeat(light): b"
        self.main = "abc"
        self.status = "success"
        self.arches = ["amd64", "arm64"]
        self.calls = []
        self.existing = None

    def fake(self, *args):
        self.calls.append(" ".join(args))
        if args[:3] == ("gh", "run", "list"):
            return self.status
        if args[:2] == ("git", "tag"):
            return "v0.9.9\nv0.10.1\nv0.11.0-rc.1\nv01.4.0"
        if args[:2] == ("git", "log"):
            return self.subjects
        if args[:2] == ("gh", "api"):
            return self.main
        if args[3:4] == ("inspect",):
            if args[-1] == "{{.Manifest.Digest}}":
                if self.existing is None:
                    raise subprocess.CalledProcessError(1, args, stderr=f"ERROR: {args[4]}: not found")
                return self.existing
            return json.dumps({"digest": "sha256:" + args[4].split(":")[1],
                               "manifests": [{"platform": {"os": "linux", "architecture": a}}
                                             for a in self.arches]})
        return ""

    def release(self):
        with patch.object(weekly, "run", self.fake):
            weekly.promote("Example/Hars", "abc")
        return "\n".join(self.calls)

    def test_feature_week(self):
        calls = self.release()
        self.assertIn("release create v0.11.0 --target abc", calls)
        self.assertIn("inspect ghcr.io/example/hars:sha-abc", calls)
        self.assertIn("create -t ghcr.io/example/hars:stable ghcr.io/example/hars@sha256:sha-abc", calls)
        self.assertNotIn(":latest", calls)
        self.assertIn("INTEGRATIONS.md#homekit-bridge", calls)

    def test_retry_does_not_move_an_existing_version(self):
        self.existing = "sha256:older"
        with self.assertRaises(SystemExit):
            self.release()
        self.assertNotIn("create", "\n".join(self.calls))
        self.existing = "sha256:sha-abc"
        self.assertIn("release create v0.11.0", self.release())

    def test_patch_week(self):
        self.subjects = "fix: a"
        self.assertIn("release create v0.10.2", self.release())

    def test_unchanged_head_reconciles_without_new_release(self):
        self.subjects = ""
        calls = self.release()
        self.assertNotIn("release create", calls)
        self.assertIn("release view v0.10.1", calls)
        self.assertIn("inspect ghcr.io/example/hars:0.10.1", calls)

    def test_fail_closed(self):
        for key, value in [("main", "new"), ("status", "failure"), ("status", ""),
                           ("arches", ["arm64"])]:
            with self.subTest(key=key), patch.object(self, key, value):
                with self.assertRaises(SystemExit):
                    self.release()
                self.assertNotIn("create", "\n".join(self.calls))
