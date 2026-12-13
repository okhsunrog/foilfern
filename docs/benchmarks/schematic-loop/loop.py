"""Replay small schematic tasks through the release CLI and audit saved projects."""

import argparse
import hashlib
import json
import shutil
import subprocess
from copy import deepcopy
from pathlib import Path

from power import opposing_obstacles, power_stage

CASES = {
    "dec1": ("C5",),
    "dec5": ("C9",),
    "shared": ("C15",),
    "bank": ("C5", "C6"),
    "combined": ("C5", "C6", "C9", "C15"),
}
# Physical pad references in the request, independent logical signals on readback.
CAPS = {
    "C5": ("C1", "DEC1", "100n"),
    "C6": ("C1", "DEC1", "4u7"),
    "C9": ("N24", "DEC5", "820p"),
    "C15": ("B5", "DEC46", "1u"),
}
SIGNALS = {"DEC1": ["U1.DEC1"], "DEC5": ["U1.DEC5"], "DEC46": ["U1.DEC4", "U1.DEC6"]}


def expected(refs):
    nets = {"GND": []}
    for ref in refs:
        net = CAPS[ref][1]
        nets.setdefault(net, SIGNALS[net].copy()).append(ref + ".1")
        nets["GND"].append(ref + ".2")
    return {net: sorted(pins) for net, pins in nets.items()}


def document(refs, continuous):
    ic = {
        "designator": "U1",
        "library_component": "5b965d72-67c6-410b-ba40-8faf13fd4549",
        "device": "f709fd10-ec5b-4e27-9c9c-d0380c24312c",
        "value": "nRF52840-QIAA",
        "position": {"x": 91.44, "y": 77.47},
        "connections": {},
    }
    parts = {"U1": ic}
    anchors = []
    groups = []
    for ref in refs:
        pad, net, value = CAPS[ref]
        ic["connections"][pad] = net
        parts[ref] = {
            "designator": ref,
            "library_component": "d167e0e3-6a92-4b76-b013-77b9c230e5f1",
            "device": "2704f5e1-f8c2-4565-b8bd-5a7ea9946f08",
            "value": value,
            "connections": {"1": net, "2": "GND"},
        }
        anchors.append({"component": ref, "pin": "1", "target": "U1." + pad})
        if net == "DEC46":
            ic["connections"]["E24"] = net
            if continuous:
                groups.append({"net": net, "pins": ["U1.B5", "U1.E24", "C15.1"]})
    return {
        "version": 1,
        "schematic": "Main",
        "add_components": parts,
        "anchors": anchors,
        "wire_groups": groups,
        "add_nets": list(expected(refs)),
    }


def geometry(doc):
    parts = doc.get("add_components", {})
    paths = [
        path for group in doc.get("wire_groups", []) for path in group.get("paths", [])
    ]
    return {
        "parts": len(parts),
        "positions": sum("position" in p for p in parts.values()),
        "auto_layout": int(doc.get("auto_layout", False)),
        "anchors": len(doc.get("anchors", [])),
        "distances": sum(a.get("distance") is not None for a in doc.get("anchors", [])),
        "groups": len(doc.get("wire_groups", [])),
        "explicit_groups": sum(
            bool(g.get("paths")) for g in doc.get("wire_groups", [])
        ),
        "paths": len(paths),
        "vertices": sum(
            isinstance(v, dict) and "x" in v and "y" in v
            for path in paths
            for v in path
        ),
    }


class ToolError(Exception):
    """An ordinary rejected tool request."""


def batch(binary, folder, phase, calls, project=None):
    cmd = [binary]
    if project:
        cmd.extend(["--project", project])
    request = json.dumps(calls, indent=2)
    (folder / f"{phase}.json").write_text(request + "\n")
    proc = subprocess.run(
        [*cmd, "batch", "-"],
        input=request,
        capture_output=True,
        text=True,
        check=False,
        timeout=60,
    )
    (folder / f"{phase}.jsonl").write_text(proc.stdout)
    rows = [json.loads(line)["response"] for line in proc.stdout.splitlines()]
    for row in rows:
        if row.get("isError"):
            raise ToolError(row["content"][0]["text"])
    if proc.returncode or len(rows) != len(calls):
        raise RuntimeError(proc.stderr or "incomplete CLI response")
    return [row["structuredContent"]["result"] for row in rows]


def check_segments(target, sheet, continuous):
    target = {key: list(pins) for key, pins in target.items()}
    wanted = [(net, pins) for net, pins in target.items() if net != "GND"]
    wanted.extend(("GND", [pin]) for pin in target.get("GND", []))
    if "DEC46" in target and not continuous:
        target["DEC46"].remove("U1.DEC6")
        wanted.append(("DEC46", ["U1.DEC6"]))
    found = []
    for segment in sheet["net_segments"]:
        pins = {
            end["pin"]
            for line in segment["lines"]
            for end in (line["from"], line["to"])
            if "pin" in end
        }
        if (
            segment["net"] == "GND" or (segment["net"] == "DEC46" and not continuous)
        ) and not segment["labels"]:
            return False
        found.append((segment["net"], sorted(pins)))
    return sorted(found) == sorted(wanted)


def audit(target, nets, review, sheet, continuous):
    metrics = review["metrics"]
    actual = {name: sorted(pins) for name, pins in nets["nets"].items()}
    checks = {
        "connectivity": actual == target,
        "symbols": metrics["symbols"]
        == len({p.split(".")[0] for pins in target.values() for p in pins}),
        "wired": metrics["nets"]["unwired_pins"] == 0,
        "geometry": metrics["defect_count"] == 0,
        "annotations": not review["annotation_overlaps"],
    }
    checks["segments"] = check_segments(target, sheet, continuous)
    return {
        "ok": all(checks.values()),
        "checks": checks,
        "actual": actual,
        "metrics": metrics,
    }


def saved_patch(binary, folder, doc):
    request = folder / "document.json"
    request.write_text(json.dumps(doc, indent=2) + "\n")
    patch = folder / "layout.ffpatch"

    def call(tool, *args):
        process = subprocess.run(
            [binary, "--project", folder / "project", "call", tool, *args],
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        (folder / f"{tool}.jsonl").write_text(process.stdout)
        rows = [json.loads(line) for line in process.stdout.splitlines()]
        if process.returncode:
            raise ToolError(process.stderr or process.stdout[:500])
        expected = [tool, "project_save"] if tool == "design_apply" else [tool]
        if [row["tool"] for row in rows] != expected:
            raise ToolError("Unexpected CLI call sequence")
        return rows[0]["response"]["structuredContent"]["result"]

    preview = call(
        "design_preview",
        f"@{request}",
        "--patch",
        patch,
        "--png",
        folder / "preview.png",
    )
    call("design_apply", "--patch", patch, "--save")
    call(
        "design_review",
        json.dumps({"schematic": doc["schematic"]}),
        "--png",
        folder / "saved.png",
    )
    return preview


def run(
    binary, library, folder, doc, target, continuous, patch=False, expected_targets=None
):
    folder.mkdir()
    project = folder / "project"
    batch(
        binary,
        folder,
        "create",
        [
            {
                "tool": "project_create",
                "arguments": {
                    "name": "Probe",
                    "author": "Benchmark",
                    "directory": str(project),
                    "create_board": False,
                },
            }
        ],
    )
    shutil.copytree(library, project / "library", dirs_exist_ok=True)
    result = {
        "input": geometry(doc),
        "request_sha256": hashlib.sha256(
            json.dumps(doc, sort_keys=True).encode()
        ).hexdigest(),
    }
    try:
        if patch:
            preview = saved_patch(binary, folder, doc)
        else:
            preview, _, _ = batch(
                binary,
                folder,
                "edit",
                [
                    {"tool": "design_preview", "arguments": doc},
                    {
                        "tool": "design_apply",
                        "arguments": {
                            "preview": {"$ref": "0#/structuredContent/result/preview"}
                        },
                    },
                    {"tool": "project_save"},
                ],
                project,
            )
        nets, sheet, review = batch(
            binary,
            folder,
            "readback",
            [
                {"tool": "netlist"},
                {"tool": "schematic_get", "arguments": {"schematic": "Main"}},
                {"tool": "schematic_review", "arguments": {"schematic": "Main"}},
            ],
            project,
        )
        result.update(audit(target, nets, review, sheet, continuous))
        if patch:
            result["checks"]["identical_png"] = (
                folder / "preview.png"
            ).read_bytes() == (folder / "saved.png").read_bytes()
            result["patch_bytes"] = (folder / "layout.ffpatch").stat().st_size
        if doc.get("auto_layout"):
            fixed = next(p for p in doc["add_components"].values() if "position" in p)
            result["checks"]["fixed_ic"] = any(
                s["name"] == fixed["designator"]
                and s["position"] == fixed["position"]
                and s["rotation"] % 360 == fixed.get("rotation", 0)
                for s in sheet["symbols"]
            )
            if expected_targets is not None:
                result["checks"]["mixed_directions"] = {
                    edit["component"]: edit["target"]
                    for edit in preview["diff"]
                    if edit["field"] == "anchor_position"
                } == expected_targets
            result["selection"] = preview["auto_layout"]
            result["checks"]["best_candidate"] = best_selected(result["selection"])
            result["checks"]["no_crossings"] = (
                result["metrics"]["wires"]["crossings"] == 0
            )
        result["ok"] = all(result["checks"].values())
    except ToolError as error:
        result.update(ok=False, error=str(error))
    return result


def scenarios(continuous):
    tasks = {
        name: (document(refs, continuous), expected(refs))
        for name, refs in CASES.items()
    }
    for name in ("clock", "buck"):
        fixture = json.loads(Path(__file__).with_name(name + ".json").read_text())
        tasks[name] = fixture["document"], fixture["expected"]
    return tasks


def best_selected(selection):
    order = (
        "blockers",
        "defects",
        "overlaps",
        "crossings",
        "wire_um",
        "bends",
        "off_grid_anchors",
    )
    scored = [
        (tuple(candidate["score"][key] for key in order), i)
        for i, candidate in enumerate(selection["candidates"])
        if "score" in candidate
    ]
    return bool(scored) and min(scored)[1] == selection["selected"]


def automatic(doc):
    return {
        "version": doc["version"],
        "schematic": doc["schematic"],
        "auto_layout": True,
        "add_components": doc["add_components"],
        **({"notes": doc["notes"]} if "notes" in doc else {}),
    }


def with_rotations(tasks):
    expanded = tasks.copy()
    for name in ("clock", "buck", "bank", "power"):
        if name not in tasks:
            continue
        doc, target = tasks[name]
        for angle in (90, 180, 270):
            variant = deepcopy(doc)
            fixed = next(
                p for p in variant["add_components"].values() if "position" in p
            )
            fixed["rotation"] = angle
            expanded[f"{name}-{angle}"] = variant, target
    return expanded


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("library", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument(
        "--continuous",
        action="store_true",
        help="Require a continuous wire across DEC4 and DEC6",
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--connections-only",
        action="store_true",
        help="Keep net declarations but remove all layout hints. Implies --continuous.",
    )
    mode.add_argument(
        "--auto-layout",
        action="store_true",
        help="Infer placement, nets and groups from connections. Implies --continuous.",
    )
    parser.add_argument(
        "--rotations",
        action="store_true",
        help="Also rotate the fixed IC in clock, buck, bank and optional power. Requires --auto-layout.",
    )
    parser.add_argument(
        "--patch",
        action="store_true",
        help="Run preview, apply and review in separate processes and compare PNGs.",
    )
    parser.add_argument(
        "--power",
        action="store_true",
        help="Include the PMIC and opposing obstacle exercises with --auto-layout.",
    )
    args = parser.parse_args()
    if args.power and not args.auto_layout:
        parser.error("--power requires --auto-layout")
    if args.rotations and not args.auto_layout:
        parser.error("--rotations requires --auto-layout")
    if args.auto_layout or args.connections_only:
        args.continuous = True
    binary = args.binary.resolve()
    root = args.output.resolve()
    root.mkdir(parents=True)
    (info,) = batch(binary, root, "info", [{"tool": "server_info"}])
    if info["build"]["cargo_profile"] != "release":
        parser.error("use a release binary")
    digest = hashlib.sha256()
    for path in sorted(args.library.rglob("*")):
        if path.is_file():
            digest.update(path.relative_to(args.library).as_posix().encode() + b"\0")
            digest.update(hashlib.sha256(path.read_bytes()).digest())
    report = {
        "library_sha256": digest.hexdigest(),
        "continuous": args.continuous,
        "patch": args.patch,
        "binary": str(binary),
        "build": info["build"],
        "api": info["api_capability_version"],
        "sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "cases": {},
    }
    tasks = scenarios(args.continuous)
    if args.power:
        tasks["power"] = power_stage()
        tasks["opposing"] = opposing_obstacles()
    if args.rotations:
        tasks = with_rotations(tasks)
    for name, (doc, target) in tasks.items():
        if args.auto_layout:
            doc = automatic(doc)
        elif args.connections_only:
            doc.pop("anchors")
            doc.pop("wire_groups")
        row = run(
            binary,
            args.library,
            root / name,
            doc,
            target,
            args.continuous,
            args.patch,
            expected_targets={"L2": "U2.21", "L4": "U2.5"}
            if name == "opposing"
            else None,
        )
        report["cases"][name] = row
        print(name, row.get("error", row.get("checks")), flush=True)
    (root / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    return int(not all(row["ok"] for row in report["cases"].values()))


if __name__ == "__main__":
    raise SystemExit(main())
