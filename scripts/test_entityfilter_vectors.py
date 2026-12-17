"""Check the glob oracle in CI without installing Home Assistant."""

import fnmatch
import json
import runpy
import unittest
from pathlib import Path


class EntityFilterVectors(unittest.TestCase):
    def test_corpus(self):
        script = Path(__file__).with_name("vectors") / "entityfilter.py"
        inputs = runpy.run_path(str(script))
        vectors = json.loads(inputs["OUT"].read_text(encoding="utf-8"))
        self.assertEqual(inputs["IDS"], vectors["ids"])
        self.assertEqual(inputs["FILTERS"], [(f["include"], f["exclude"]) for f in vectors["filters"]])
        for pattern, case in zip(inputs["PATTERNS"], vectors["globs"], strict=True):
            self.assertEqual(pattern, case["pattern"])
            matches = [s for s in inputs["IDS"] if fnmatch.fnmatchcase(s, pattern)]
            self.assertEqual(matches, case["matches"], pattern)
