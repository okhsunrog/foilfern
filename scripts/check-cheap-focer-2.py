# /// script
# requires-python = ">=3.11"
# ///
"""Reproduce the Cheap FOCer 2 import check and leave two native projects.

Run with uv run scripts/check-cheap-focer-2.py SOURCE_DIRECTORY NEW_DIRECTORY.
The input is the original KiCad 5 source directory at the documented revision.
Only the standard library and an already built release MCP binary are needed.
"""

import argparse
import hashlib
import json
import subprocess
from collections import Counter
from pathlib import Path
from tempfile import TemporaryDirectory

STEM = "Cheap FOCer 2 60mm"
BOARD_SHA = "28e0c4a4c483158e3533965d6814f56bd892c48873a2196013b8ef6834d82521"


def require(condition, reason):
    if not condition:
        raise SystemExit(reason)


def call(tool, **arguments):
    return {"tool": tool, "arguments": arguments}


def batch(exe, ws, calls, project=None):
    command = [exe, "--workspace", ws]
    if project:
        command.extend(["--project", project])
    request = ws.parent / "requests.json"
    request.write_text(json.dumps(calls))
    command.extend(["batch", f"@{request}"])
    proc = subprocess.run(
        command, check=False, capture_output=True, text=True, timeout=600
    )
    results = {}
    warnings = []
    for line in proc.stdout.splitlines():
        row = json.loads(line)
        response = row["response"]
        if response.get("isError"):
            raise SystemExit(response["content"][0]["text"])
        content = response["structuredContent"]
        results[row["tool"]] = content["result"]
        warnings.extend(content.get("warnings", []))
    require(proc.returncode == 0 and len(calls) == len(results), proc.stderr)
    return results, warnings


def pin_groups(netlist):
    # KiCad 5 also gives names to some single unconnected pins on the PCB.
    groups = [tuple(sorted(pins)) for pins in netlist["nets"].values()]
    groups.extend((pin,) for pin in netlist["unconnected_pins"])
    return Counter(groups)


def assignments(board):
    return Counter(
        (
            device["designator"],
            p["name"],
            p["position"]["x"],
            p["position"]["y"],
            p["net"],
        )
        for device in board["devices"]
        for p in device["pads"]
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--mcp", type=Path, default=Path("target/release/foilfern-mcp"))
    args = parser.parse_args()
    exe = args.mcp.resolve()
    source = args.source.resolve()
    output = args.output.resolve()
    pcb = source / f"{STEM}.kicad_pcb"
    require(
        hashlib.sha256(pcb.read_bytes()).hexdigest() == BOARD_SHA,
        "Unexpected source PCB",
    )
    schematic = {"kicad_schematic": str(source / f"{STEM}.sch")}
    board = {"kicad_board": str(pcb)}
    with TemporaryDirectory() as work:
        ws = Path(work) / "workspace"
        info, _ = batch(exe, ws, [call("server_info")])
        build = info["server_info"]["build"]
        require(build["cargo_profile"] == "release", "Use the release build")
        output.mkdir(parents=True, exist_ok=False)

        def create(folder, **inputs):
            commands = [
                call(
                    "project_create",
                    name="Cheap FOCer 2",
                    directory=str(folder),
                    create_board=False,
                    **inputs,
                ),
                call("project_save"),
            ]
            made, warnings = batch(exe, ws, commands)
            # Always check the saved .lpp in a second process.
            commands = [call("project_summary"), call("netlist")]
            if "kicad_board" in inputs:
                commands.extend([call("planes_rebuild"), call("board_get")])
            if inputs.get("kicad_routing") == "preserve":
                commands.extend(
                    [
                        call("drc_run", include_approved=True),
                        call("erc_run", include_approved=True),
                    ]
                )
            read, _ = batch(exe, ws, commands, made["project_create"]["path"])
            return read, warnings

        sch, _ = create(Path(work) / "schematic", **schematic)
        raw, _ = create(Path(work) / "pcb", **board)
        routed, warnings = create(
            output / "original", kicad_routing="preserve", **board, **schematic
        )
        empty, _ = create(
            output / "placement", kicad_routing="placement", **board, **schematic
        )
        pages = routed["project_summary"]["schematics"]
        require(
            len(pages) == 8 and sum(s["symbols"] for s in pages) == 294,
            "Unexpected sheet or symbol count",
        )
        require(not raw["project_summary"]["schematics"], "Unexpected generated sheets")
        require(
            pin_groups(sch["netlist"])
            == pin_groups(routed["netlist"])
            == pin_groups(empty["netlist"]),
            "Schematic pin groups changed",
        )
        require(len(routed["netlist"]["nets"]) == 131, "Net count changed")
        original = routed["board_get"]
        expected = assignments(raw["board_get"])
        require(
            sum(expected.values()) == 542
            and sum(count for key, count in expected.items() if key[-1]) == 539,
            "Unexpected physical pad count",
        )
        for project in (raw, routed, empty):
            b = project["board_get"]
            require(
                len(b["devices"]) == 193 and assignments(b) == expected,
                "Physical pin assignments disagree",
            )
            require(
                len(b["net_ties"]) == 6
                and all(
                    t["active"] and len({p["net"] for p in t["pads"]}) == 2
                    for t in b["net_ties"]
                ),
                "Inactive or shorted net tie",
            )
        for b in (original, raw["board_get"]):
            require(
                len(b["vias"]) == 727 and len(b["planes"]) == 32 and not b["air_wires"],
                "Routed PCB changed or has opens",
            )
        placement = empty["board_get"]
        require(
            not any(placement[k] for k in ("vias", "traces", "planes")),
            "Original routing leaked into the placement",
        )
        counts = Counter(m["kind"] for m in routed["drc_run"]["messages"])
        report = {
            "build": build,
            "binary": str(exe),
            "board_sha256": BOARD_SHA,
            "pages": [s["name"] for s in pages],
            "nets": len(routed["netlist"]["nets"]),
            "pads": sum(expected.values()),
            "traces": len(original["traces"]),
            "vias": len(original["vias"]),
            "opens": len(original["air_wires"]),
            "placement_air_wires": len(placement["air_wires"]),
            "erc_errors": routed["erc_run"]["errors"],
            "erc_warnings": routed["erc_run"]["warnings"],
            "drc_errors": routed["drc_run"]["errors"],
            "drc_warnings": routed["drc_run"]["warnings"],
            "drc_by_kind": counts,
            "import_messages": Counter(warnings),
        }
        text = json.dumps(report, indent=2, ensure_ascii=False)
        (output / "report.json").write_text(text + "\n")
        print(text)
        require(
            not counts["CopperCopperClearanceViolation"] and not report["erc_errors"],
            "Unexpected net-tie clearance or electrical errors",
        )


if __name__ == "__main__":
    main()
