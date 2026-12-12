"""Compare two replay reports only when inputs match."""

import json
from argparse import ArgumentParser
from pathlib import Path


def compare(before, after):
    for key in ("library_sha256", "continuous"):
        if before[key] != after[key]:
            raise ValueError(f"Different {key}")
    old, new = before["cases"], after["cases"]
    if old.keys() != new.keys() or not old:
        raise ValueError("Different or empty case set")
    changes = {}
    for name, row in old.items():
        other = new[name]
        if row["request_sha256"] != other["request_sha256"]:
            raise ValueError(f"Different request for {name}")
        changes[name] = {
            (True, True): "pass",
            (True, False): "regression",
            (False, True): "fixed",
            (False, False): "still failing",
        }[row["ok"], other["ok"]]
    return changes


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("reports", type=Path, nargs=2)
    args = parser.parse_args()
    changes = compare(*(json.loads(path.read_text()) for path in args.reports))
    for name, status in changes.items():
        print(name, status)
    raise SystemExit(int("regression" in changes.values()))
