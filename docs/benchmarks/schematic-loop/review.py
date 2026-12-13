"""Cross-check a saved single-page trial against the individual inspection tools."""

import base64
import json
import subprocess
from argparse import ArgumentParser
from pathlib import Path

from loop import batch


def segments(sheet):
    rows = []
    for segment in sheet["net_segments"]:
        pins = {
            end["pin"]
            for line in segment["lines"]
            for end in (line["from"], line["to"])
            if "pin" in end
        }
        rows.append((segment["net"], sorted(pins), len(segment["labels"])))
    return sorted(rows)


def verify(binary, project, folder):
    folder.mkdir(parents=True)
    png = folder / "Main.png"
    request = folder / "review.json"
    request.write_text('{"schematic":"Main"}\n')
    raw = subprocess.run(
        [
            binary,
            "--project",
            project,
            "call",
            "design_review",
            f"@{request}",
            "--png",
            png,
        ],
        check=True,
        capture_output=True,
        timeout=60,
    ).stdout
    (folder / "review.jsonl").write_bytes(raw)
    response = json.loads(raw)["response"]
    review = response["structuredContent"]["result"]
    sheet, layout, parts, erc, render = batch(
        binary,
        folder,
        "individual",
        [
            {"tool": name}
            for name in (
                "schematic_get",
                "schematic_review",
                "component_list",
                "erc_run",
                "render",
            )
        ],
        project,
    )
    separate = (folder / "individual.jsonl").read_bytes()
    blocks = json.loads(separate.splitlines()[-1])["response"]["content"]
    image = next(b["data"] for b in blocks if b["type"] == "image")
    rows = sorted(
        (net["net"], sorted(segment["pins"]), segment["labels"])
        for net in review["connectivity"]
        for segment in net["segments"]
    )

    def pose(name, symbol):
        point = symbol["position"]
        return (
            name,
            symbol["gate"],
            point["x"],
            point["y"],
            symbol["rotation"],
            symbol["mirrored"],
        )

    checks = {
        "saved": not review["unsaved_changes"],
        "layout": all(review[k] == v for k, v in layout.items()),
        "parts": sorted(
            (c["designator"], c["value"], c["library_component"])
            for c in review["components"]
        )
        == sorted(
            (c["designator"], c["value"], c["library_component"]["uuid"])
            for c in parts["components"]
        ),
        "poses": sorted(
            pose(c["designator"], symbol)
            for c in review["components"]
            for symbol in c["symbols"]
        )
        == sorted(pose(symbol["component"], symbol) for symbol in sheet["symbols"]),
        "segments": rows == segments(sheet),
        "erc": all(
            review["erc"][k] == erc[k]
            for k in ("errors", "warnings", "hints", "approved")
        )
        and review["erc"]["has_metadata_gaps"] == erc["coverage"]["has_metadata_gaps"]
        and review["erc"]["messages"]
        == [
            {k: m[k] for k in ("severity", "message", "schematic")}
            for m in erc["messages"][:10]
        ]
        and len(review["erc"]["messages"]) + review["erc"]["omitted"]
        == len(erc["messages"]),
        "image": review["render"] == render
        and png.read_bytes() == base64.b64decode(image)
        and all(b["type"] != "image" for b in response["content"]),
    }
    return {
        "ok": all(checks.values()),
        "checks": checks,
        "review_bytes": len(raw),
        "individual_bytes_excluding_base64": len(separate) - len(image),
    }


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("project", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    result = verify(args.binary.resolve(), args.project, args.output)
    print(json.dumps(result))
    raise SystemExit(int(not result["ok"]))
