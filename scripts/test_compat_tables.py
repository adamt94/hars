"""Check the table generator without installing Home Assistant in CI."""

import runpy
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

GEN = runpy.run_path(str(Path(__file__).with_name("gen-compat.py")))


class CompatibilityTables(unittest.TestCase):
    def test_sensor_ties_are_independent_of_set_order(self):
        expected = ["mHz", "MHz", "mV", "MV", "mW", "MW", "MWh", "mWh"]
        for units in (expected, reversed(expected)):
            self.assertEqual(sorted(units, key=GEN["sensor_order"]), expected)

    def test_only_replaces_the_named_table(self):
        source = 'before\nstatic FOLDS: [(u32, &str); 0] = [\n];\nafter\n'
        table = 'static FOLDS: [(u32, &str); 1] = [\n    (0xdf, "ss"),\n];'
        replace = GEN["replace_table"]
        self.assertEqual(replace(source, "static FOLDS:", table), f"before\n{table}\nafter\n")
        inline = source.replace("[\n];", "[];") + "fn keep() {}\nconst OTHER: &[u8] = &[\n];"
        adjacent = "const FEATURES: &[u8] = &[]; const KEEP: &[u8] = &[\n    1,\n];"
        with self.assertRaises(ValueError):
            replace(adjacent, "const FEATURES:", "NEW")
        for malformed in ("", source + source, source.split("];")[0], inline):
            with self.assertRaises(ValueError):
                replace(malformed, "static FOLDS:", table)

    def test_check_reports_drift_without_writing(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "units.json"
            path.write_bytes(b"old")
            outputs = {path: "new\n"}
            self.assertFalse(GEN["update"](outputs, check=True))
            self.assertEqual(path.read_bytes(), b"old")
            self.assertTrue(GEN["update"](outputs, check=False))
            self.assertEqual(path.read_bytes(), b"new\n")
            self.assertTrue(GEN["update"](outputs, check=True))
