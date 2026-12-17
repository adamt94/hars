"""Validate the inputs retained in the legacy zone fixture without installing HA."""

import json
import runpy
import unittest
from pathlib import Path


class ZoneMathVectors(unittest.TestCase):
    def test_membership_cases_identify_one_coordinate_pair(self):
        script = Path(__file__).with_name("vectors") / "zone_math.py"
        vectors = json.loads(runpy.run_path(str(script))["OUT"].read_text(encoding="utf-8"))
        # The legacy membership rows refer to the distance rows by metres.
        # A duplicate would make the Rust replay pick an arbitrary pair.
        for case in vectors["inside_test"]:
            pairs = [row for row in vectors["distance"] if row["meters"] == case["zone_dist"]]
            self.assertEqual(len(pairs), 1, case)
            self.assertIsNotNone(case["zone_dist"])
