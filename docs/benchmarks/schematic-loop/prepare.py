"""Prepare a fresh blind layout case. Give the worker only case/, the binary and the prompt."""

import json
import shutil
import subprocess
from argparse import ArgumentParser
from pathlib import Path

from loop import scenarios
from power import power_stage


def prompt(parts):
    lines = [
        (
            "Use /home/foilfern-mcp CLI to edit the empty project in /home/case/project, sheet Main. "
            "Use only its public commands for project access. Save and check the result, inspect a render. "
            "Keep every CLI request as a separate JSON file under /home/case for measurement. "
            "Do not fetch anything or change the library. You have 4 minutes. This is a layout exercise. "
            "Leave all other IC pins unused. Use exactly the values and identities below. "
            "Draw each signal net as one continuous local connection including all its listed pins, "
            "with a separate labeled GND stub on each ground pin. Avoid overlaps and crossings. Report limitations."
        )
    ]
    for part in parts.values():
        at = f"at {part['position']} mm" if "position" in part else ""
        lines.append(
            f"{part['designator']} {part['value']} device {part['device']} "
            f"component {part['library_component']} pins {part['connections']} {at}"
        )
    return "\n".join(lines) + "\n"


def main():
    tasks = scenarios(True)
    tasks["power"] = power_stage()
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("library", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("task", choices=tasks)
    args = parser.parse_args()
    doc, _ = tasks[args.task]
    root = args.output.resolve()
    root.mkdir(parents=True)
    project = root / "case" / "project"
    project.parent.mkdir()
    binary = root / "foilfern-mcp"
    shutil.copy2(args.binary, binary)
    request = {
        "directory": str(project),
        "author": "Benchmark",
        "name": "Probe",
        "create_board": False,
    }
    subprocess.run(
        [binary, "call", "project_create", json.dumps(request)],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    shutil.copytree(args.library, project / "library", dirs_exist_ok=True)
    (root / "prompt").write_text(prompt(doc["add_components"]))


if __name__ == "__main__":
    main()
