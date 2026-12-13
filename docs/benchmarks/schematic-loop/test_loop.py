import unittest
from copy import deepcopy

from blind import is_preview, session_metrics
from compare import compare
from loop import (
    automatic,
    best_selected,
    check_segments,
    document,
    expected,
    scenarios,
    with_rotations,
)
from measure import measure
from power import opposing_obstacles, power_stage
from prepare import prompt


class ReplayTests(unittest.TestCase):
    def test_power_stage(self):
        doc, nets = power_stage()
        self.assertEqual(len(doc["add_components"]), 15)
        self.assertEqual(len(nets), 15)
        self.assertEqual(len(nets["GND"]), 10)
        variants = with_rotations({"power": (doc, nets)})
        self.assertEqual(len(variants), 4)
        for angle in (90, 180, 270):
            variant, target = variants[f"power-{angle}"]
            self.assertEqual(variant["add_components"]["U2"]["rotation"], angle)
            self.assertEqual(nets, target)
        self.assertNotIn("rotation", doc["add_components"]["U2"])
        self.assertEqual(measure(doc)["positions"], 1)
        buck, expected_nets = scenarios(True)["buck"]
        for name in ("C23", "L4"):
            self.assertEqual(doc["add_components"][name], buck["add_components"][name])
        for net in ("BUCK3", "LX3"):
            self.assertEqual(nets[net], expected_nets[net])

    def test_opposing_obstacles(self):
        doc, nets = opposing_obstacles()
        self.assertEqual(automatic(doc), doc)
        self.assertEqual(len(doc["notes"]), 2)
        self.assertEqual(len(nets), 4)
        self.assertEqual(nets["BUCK1"], ["L2.2", "U2.FB1"])
        self.assertEqual(nets["LX3"], ["L4.1", "U2.LX3"])

    def test_completed_shell_calls(self):
        events = [
            '{"type":"item.started","item":{"type":"command_execution"}}',
            '{"type":"item.completed","item":{"type":"command_execution","exit_code":1}}',
            '{"type":"item.completed","item":{"type":"command_execution","exit_code":0}}',
            '{"type":"item.completed","item":{"type":"agent_message"}}',
            '{"type":"turn.completed","usage":{"output_tokens":45}}',
        ]
        self.assertEqual(
            session_metrics(events),
            {"shell_calls": 2, "failed_shell_calls": 1, "output_tokens": 45},
        )
        for invalid in [events[:-1], events + events]:
            with self.assertRaises(ValueError):
                session_metrics(invalid)

    def test_rotated_inputs_leave_reference_unchanged(self):
        base = scenarios(True)
        expanded = with_rotations(base)
        self.assertEqual(len(expanded), len(base) + 9)
        for key, name in (("clock", "U1"), ("buck", "U2"), ("bank", "U1")):
            doc, nets = base[key]
            self.assertNotIn("rotation", doc["add_components"][name])
            for angle in (90, 180, 270):
                rotated, expected_nets = expanded[f"{key}-{angle}"]
                self.assertEqual(nets, expected_nets)
                self.assertEqual(rotated["add_components"][name]["rotation"], angle)

    def test_auto_layout(self):
        doc = automatic(document(["C5", "C6"], True))
        self.assertEqual(
            set(doc), {"version", "schematic", "add_components", "auto_layout"}
        )
        self.assertEqual(measure(doc)["auto_layout"], 1)
        score = {
            "blockers": 0,
            "defects": 0,
            "overlaps": 0,
            "crossings": 0,
            "wire_um": 100,
            "bends": 3,
            "off_grid_anchors": 0,
        }
        selection = {
            "candidates": [
                {"error": "blocked"},
                {"score": score},
                {"score": dict(score, wire_um=90, crossings=1)},
                {"score": score},
            ],
            "selected": 1,
        }
        self.assertTrue(best_selected(selection))
        for index in (0, 2, 3):
            selection["selected"] = index
            self.assertFalse(best_selected(selection))

    def test_preview_discovery(self):
        doc = document(["C5"], True)
        self.assertTrue(is_preview(doc))
        self.assertTrue(is_preview([{"tool": "design_preview", "arguments": doc}]))
        self.assertFalse(is_preview({"uuid": "symbol"}))
        self.assertFalse(is_preview([{"tool": "project_save"}]))

    def test_blind_task_omits_layout_hints(self):
        doc = document(["C5"], True)
        doc["add_components"]["C5"]["rotation"] = 90
        text = prompt(doc["add_components"])
        self.assertIn("91.44", text)
        self.assertIn("DEC1", text)
        self.assertNotIn("rotation", text)
        self.assertNotIn("anchor", text)

    def test_explicit_coordinates_and_retries(self):
        doc = document(["C5"], False)
        doc["anchors"][0]["distance"] = 5.08
        doc["wire_groups"] = [{"paths": [["C5.1", {"x": 0, "y": 2}, "U1.C1"]]}]
        call = {"tool": "design_preview", "arguments": doc}
        counts = measure([call, call, {"tool": "design_apply"}])
        self.assertEqual(counts["positions"], 2)
        self.assertEqual(counts["distances"], 2)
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
