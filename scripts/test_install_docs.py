"""Exercise the documented native build without compiling or using the network."""
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest
import zipfile

ROOT = Path(__file__).resolve().parent.parent


class NativeBuildTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        scripts = self.root / "scripts"
        scripts.mkdir()
        shutil.copy(ROOT / "scripts/build-native.sh", scripts)
        (scripts / "patch_frontend_map.py").write_text(
            "import pathlib, sys\n"
            "(pathlib.Path(sys.argv[1]) / 'index.html').write_text('patched')\n"
        )
        with zipfile.ZipFile(self.root / "fixture.whl", "w") as archive:
            archive.writestr("hass_frontend/index.html", "original")
        dockerfile = (ROOT / "Dockerfile").read_text()
        pins = dict(re.findall(r"^ARG (FRONTEND_\w+)=(\S+)$", dockerfile, re.M))
        self.url = pins["FRONTEND_URL"].replace("${FRONTEND_VERSION}", pins["FRONTEND_VERSION"])
        digest = hashlib.sha256((self.root / "fixture.whl").read_bytes()).hexdigest()
        (self.root / "Dockerfile").write_text(dockerfile.replace(pins["FRONTEND_SHA256"], digest))
        for name, command in {
            "cargo": 'test "$*" = "build --release --locked --target-dir target"',
            "curl": 'echo "$3" > url; cp fixture.whl "$5"',
        }.items():
            tool = self.root / name
            tool.write_text("#!/bin/sh\n" + command + "\n")
            tool.chmod(0o755)

    def build(self):
        return subprocess.run(
            ["sh", "scripts/build-native.sh"], cwd=self.root,
            env=dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ["PATH"]),
            text=True, capture_output=True,
        )

    def test_documented_build_uses_pinned_dashboard(self):
        doc = (ROOT / "docs/NATIVE.md").read_text()
        self.assertIn("sh scripts/build-native.sh", doc)
        result = self.build()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(result.stdout.split("Start hars with: ")[1].strip(), doc)
        self.assertEqual((self.root / "url").read_text().strip(), self.url)
        self.assertEqual((self.root / "target/hars-frontend/index.html").read_text(), "patched")

    def test_bad_checksum_preserves_installed_dashboard(self):
        old = self.root / "target/hars-frontend/index.html"
        old.parent.mkdir(parents=True)
        old.write_text("working")
        with zipfile.ZipFile(self.root / "fixture.whl", "a") as archive:
            archive.writestr("hass_frontend/unexpected", "changed")
        self.assertNotEqual(self.build().returncode, 0)
        self.assertEqual(old.read_text(), "working")
