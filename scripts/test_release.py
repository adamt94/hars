"""Exercise the tag publishing script without contacting GitHub."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


class ReleaseTests(unittest.TestCase):
    def publish(self, tag, existing=False):
        with tempfile.TemporaryDirectory() as directory:
            gh = Path(directory) / "gh"
            gh.write_text("""#!/bin/sh
echo "$@" >> calls
if [ "$2" = view ]; then exit "$VIEW_STATUS"; fi
""")
            gh.chmod(0o755)
            env = dict(os.environ, PATH=directory + os.pathsep + os.environ["PATH"],
                       GITHUB_REPOSITORY="Example/Hars", GITHUB_REF_NAME=tag,
                       VIEW_STATUS="0" if existing else "1")
            subprocess.run(["bash", Path(__file__).resolve().with_name("release.sh")],
                           cwd=directory, env=env, check=True, capture_output=True)
            calls = Path(directory) / "calls"
            return calls.read_text().splitlines() if calls.exists() else []

    def test_versioned_image_and_notes(self):
        view, create = self.publish("v0.12.3")
        self.assertEqual(view, "release view v0.12.3 --repo Example/Hars")
        self.assertIn("release create v0.12.3 --repo Example/Hars --verify-tag", create)
        self.assertIn("--generate-notes", create)
        self.assertIn("INTEGRATIONS.md#homekit-bridge", create)
        self.assertIn("ghcr.io/example/hars:0.12.3", create)
        self.assertIn("/blob/v0.12.3/docs/INSTALL.md#install-a-specific-version", create)

    def test_rerun_preserves_release(self):
        self.assertEqual(self.publish("v1.0.0", existing=True),
                         ["release view v1.0.0 --repo Example/Hars"])

    def test_only_stable_versions(self):
        for tag in ("main", "v1", "v1.2", "v01.2.3", "v1.2.3-rc.1", "v1.2.3+build"):
            with self.subTest(tag=tag):
                self.assertEqual(self.publish(tag), [])
