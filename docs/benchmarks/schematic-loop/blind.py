"""Audit the combined task after a blind run, independently of the agent's answer."""

import json
from argparse import ArgumentParser
from pathlib import Path

from loop import CASES, audit, batch, document, expected
from measure import measure


def main():
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("project", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("requests", nargs="*", type=Path)
    args = parser.parse_args()
    args.output.mkdir(parents=True)
    nets, sheet, review, components = batch(
        args.binary.resolve(),
        args.output,
        "verify",
        [
            {"tool": "netlist"},
            {"tool": "schematic_get", "arguments": {"schematic": "Main"}},
            {"tool": "schematic_review", "arguments": {"schematic": "Main"}},
            {"tool": "component_list"},
        ],
        args.project,
    )
    report = audit(expected(CASES["combined"]), nets, review, sheet, True)
    checks = report["checks"]
    parts = document(CASES["combined"], True)["add_components"]
    checks["parts"] = {
        row["designator"]: (row["value"], row["library_component"]["uuid"])
        for row in components["components"]
    } == {
        name: (part["value"], part["library_component"]) for name, part in parts.items()
    }
    checks["fixed_mcu"] = any(
        item["name"] == "U1" and item["position"] == {"x": 91.44, "y": 77.47}
        for item in sheet["symbols"]
    )
    checks["no_crossings"] = report["metrics"]["wires"]["crossings"] == 0
    report["ok"] = all(checks.values())
    report["requests"] = [
        {"file": path.name, **measure(json.loads(path.read_text()))}
        for path in args.requests
    ]
    (args.output / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2))
    return int(not report["ok"])


if __name__ == "__main__":
    raise SystemExit(main())
