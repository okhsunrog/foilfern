"""AXP2101 layout exercise. The values are fixture inputs, not a reference design."""

import json
from pathlib import Path


def power_stage():
    source = json.loads(Path(__file__).with_name("buck.json").read_text())
    templates = source["document"]["add_components"]
    pads = {}
    parts = {"U2": dict(templates["U2"], connections=pads)}
    nets = {"GND": []}

    def capacitor(number, net):
        ref = f"C{number}"
        parts[ref] = dict(
            templates["C23"], designator=ref, connections={"1": net, "2": "GND"}
        )
        nets[net].append(f"{ref}.1")
        nets["GND"].append(f"{ref}.2")

    # Physical pad pairs (LX, FB). Readback uses logical signal names.
    for i, (lx, fb) in enumerate([(22, 21), (25, 26), (5, 4), (8, 9)], 1):
        switch, output, ref = f"LX{i}", f"BUCK{i}", f"L{i + 1}"
        pads[str(lx)], pads[str(fb)] = switch, output
        parts[ref] = dict(
            templates["L4"], designator=ref, connections={"1": switch, "2": output}
        )
        nets[switch] = [f"U2.LX{i}", f"{ref}.1"]
        nets[output] = [f"U2.FB{i}", f"{ref}.2"]
        capacitor(20 + i, output)

    for i, (pad, name) in enumerate(
        [
            (18, "ALDO1"),
            (19, "ALDO2"),
            (16, "ALDO3"),
            (15, "ALDO4"),
            (12, "BLDO1"),
            (14, "BLDO2"),
        ],
        25,
    ):
        pads[str(pad)] = name
        nets[name] = [f"U2.{name}"]
        capacitor(i, name)

    doc = {
        "version": 1,
        "schematic": "Main",
        "auto_layout": True,
        "add_components": parts,
    }
    return doc, {name: sorted(pins) for name, pins in nets.items()}
