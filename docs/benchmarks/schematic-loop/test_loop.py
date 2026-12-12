import unittest
from copy import deepcopy

from compare import compare
from loop import check_segments, document, expected
from measure import measure


class ReplayTests(unittest.TestCase):
    def test_explicit_coordinates_and_retries(self):
        doc = document(["C5"], False)
        doc["wire_groups"] = [{"paths": [["C5.1", {"x": 0, "y": 2}, "U1.C1"]]}]
        call = {"tool": "design_preview", "arguments": doc}
        counts = measure([call, call, {"tool": "design_apply"}])
        self.assertEqual(counts["positions"], 2)
        self.assertEqual(counts["vertices"], 2)
        self.assertEqual(counts["parts"], 4)
        self.assertEqual(counts["explicit_groups"], 2)

    def test_shared_pin_requires_labels_on_both_segments(self):
        def segment(net, *pins):
            return {
                "net": net,
                "labels": [{}],
                "lines": [{"from": {"pin": pin}, "to": {}} for pin in pins],
            }

        refs = ["C15"]
        sheet = {
            "net_segments": [
                segment("GND", "C15.2"),
                segment("DEC46", "U1.DEC4", "C15.1"),
                segment("DEC46", "U1.DEC6"),
            ]
        }
        self.assertTrue(check_segments(expected(refs), sheet, False))
        self.assertFalse(check_segments(expected(refs), sheet, True))
        sheet["net_segments"][-1]["labels"].clear()
        self.assertFalse(check_segments(expected(refs), sheet, False))
        self.assertIn("U1.DEC6", expected(refs)["DEC46"])

    def test_report_comparison(self):
        old = {
            "library_sha256": "lib",
            "continuous": False,
            "cases": {"bank": {"ok": True, "request_sha256": "a"}},
        }
        new = deepcopy(old)
        new["cases"]["bank"]["ok"] = False
        self.assertEqual(compare(old, new)["bank"], "regression")
        new["cases"]["bank"]["request_sha256"] = "b"
        with self.assertRaises(ValueError):
            compare(old, new)
