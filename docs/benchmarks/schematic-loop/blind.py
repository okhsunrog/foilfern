"""Audit a saved task after a blind run, independently of the agent's answer."""

import json
from argparse import ArgumentParser
from collections import Counter
from pathlib import Path

from loop import audit, batch, scenarios
from measure import measure
from power import power_stage


def session_metrics(lines):
    """Count shell invocations, including failures, for one completed trial."""
    calls = failures = 0
    usage = None
    for line in lines:
        event = json.loads(line)
        if usage is not None:
            raise ValueError("Expected one trial ending at turn.completed")
        if event["type"] == "item.completed":
            item = event["item"]
            if item["type"] == "command_execution":
                calls += 1
                failures += item["exit_code"] != 0
        elif event["type"] == "turn.completed":
            usage = event["usage"]
    if usage is None:
        raise ValueError("Incomplete trial: missing turn.completed")
    return {
        "shell_calls": calls,
        "failed_shell_calls": failures,
        "output_tokens": usage["output_tokens"],
    }


def is_preview(data):
    if isinstance(data, list):
        return any(
            isinstance(item, dict) and item.get("tool") == "design_preview"
            for item in data
        )
    return isinstance(data, dict) and (
        data.get("tool") == "design_preview"
        or (data.get("version") == 1 and "add_components" in data)
    )


def request_metrics(paths):
    rows = []
    total = Counter()
    for path in paths:
        scan = path.is_dir()
        for file in sorted(path.glob("*.json")) if scan else [path]:
            data = json.loads(file.read_text())
            if scan and not is_preview(data):
                continue
            counts = measure(data)
            rows.append({"file": file.name, **counts})
            total.update(counts)
    return rows, total


def main():
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("project", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("requests", nargs="*", type=Path)
    tasks = scenarios(True)
    tasks["power"] = power_stage()
    parser.add_argument("--task", choices=tasks, default="combined")
    parser.add_argument("--events", type=Path, help="Single-turn CLI JSONL event log")
    args = parser.parse_args()
    doc, target = tasks[args.task]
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
    report = audit(target, nets, review, sheet, True)
    checks = report["checks"]
    parts = doc["add_components"]
    checks["parts"] = {
        row["designator"]: (row["value"], row["library_component"]["uuid"])
        for row in components["components"]
    } == {
        name: (part["value"], part["library_component"]) for name, part in parts.items()
    }
    positions = {item["name"]: item["position"] for item in sheet["symbols"]}
    checks["fixed_positions"] = all(
        positions.get(part["designator"]) == part["position"]
        for part in parts.values()
        if "position" in part
    )
    report["task"] = args.task
    checks["no_crossings"] = report["metrics"]["wires"]["crossings"] == 0
    report["ok"] = all(checks.values())
    report["requests"], report["totals"] = request_metrics(args.requests)
    if args.events:
        with args.events.open() as events:
            report["session"] = session_metrics(events)
    (args.output / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2))
    return int(not report["ok"])


if __name__ == "__main__":
    raise SystemExit(main())
