"""Count explicit geometry in saved design requests, including repeated attempts."""

import json
from argparse import ArgumentParser
from collections import Counter
from pathlib import Path

from loop import geometry


def measure(request):
    if isinstance(request, dict) and "tool" not in request:
        request = [{"tool": "design_preview", "arguments": request}]
    if isinstance(request, dict):
        request = [request]
    counts = Counter()
    for call in request:
        if call["tool"] != "design_preview":
            continue
        doc = call["arguments"]
        if doc.get("version") != 1:
            raise ValueError("Expected a version 1 design document")
        counts["previews"] += 1
        counts.update(geometry(doc))
    return counts


def main():
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("requests", type=Path, nargs="+")
    args = parser.parse_args()
    total = Counter()
    for path in args.requests:
        counts = measure(json.loads(path.read_text()))
        print(path.name, json.dumps(counts))
        total.update(counts)
    if not total:
        parser.error("No design_preview documents")
    print("total", json.dumps(total))


if __name__ == "__main__":
    main()
