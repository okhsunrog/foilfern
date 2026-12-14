# /// script
# requires-python = ">=3.13"
# dependencies = [
#     "gerbonara>=1.6.3",
#     "shapely>=2.2.0",
# ]
# ///
"""Audit nominal connectivity from an independent read of fabrication files.

Run with uv. The saved project provides expected terminals and layer spans.
Gerbonara and GEOS reconstruct the image without using routing results,
air wires or DRC. Refuse unsupported input instead of inferring connectivity.
"""

import argparse
import collections
import dataclasses
import hashlib
import itertools
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import warnings
from pathlib import Path

import shapely as sh
from gerbonara import ExcellonFile, GerberFile
from gerbonara import graphic_primitives as gp
from gerbonara.utils import MM, approximate_arc
from shapely import LineString, Point, Polygon, box
from shapely.affinity import rotate

# All distances in mm. Native Gerbers use a nanometer coordinate grid.
GRID = 1e-6
ARC = 0.00002
SIDES = ("Top", "Bot")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def paint(p):
    if isinstance(p, gp.Circle):
        return Point(p.x, p.y).buffer(p.r, quad_segs=64)
    if isinstance(p, gp.Rectangle):
        return rotate(
            box(p.x - p.w / 2, p.y - p.h / 2, p.x + p.w / 2, p.y + p.h / 2),
            -p.rotation,
            origin=(p.x, p.y),
            use_radians=True,
        )
    if isinstance(p, gp.Line):
        return LineString([(p.x1, p.y1), (p.x2, p.y2)]).buffer(
            p.width / 2, quad_segs=64
        )
    if isinstance(p, gp.Arc):
        points = list(
            approximate_arc(
                p.cx, p.cy, p.x1, p.y1, p.x2, p.y2, p.clockwise, max_error=ARC
            )
        )
        return LineString(points).buffer(p.width / 2, quad_segs=64)
    if isinstance(p, gp.ArcPoly):
        ring = Polygon(p.approximate_arcs(ARC).outline)
        if not ring.is_valid:
            # Gerber regions may join an inner contour by a doubled edge.
            fixed = ring.buffer(0)
            require(abs(fixed.area - ring.area) <= 1e-5, "Ambiguous Gerber contour")
            return fixed
        return ring
    raise ValueError(f"Unsupported Gerber primitive {type(p).__name__}")


def layer(file):
    image = Polygon()
    primitives = (
        p for obj in GerberFile.open(file).objects for p in obj.to_primitives(MM)
    )
    # Clear draws affect only earlier artwork. Keep the plot order.
    for dark, chunk in itertools.groupby(primitives, key=lambda p: p.polarity_dark):
        region = sh.union_all([paint(p) for p in chunk], grid_size=GRID)
        image = (sh.union if dark else sh.difference)(image, region, grid_size=GRID)
    require(image.is_valid, f"Invalid artwork in {file.name}")
    return image


def polygons(g):
    if g.geom_type == "Polygon":
        if not g.is_empty:
            yield g
    elif hasattr(g, "geoms"):
        for member in g.geoms:
            yield from polygons(member)


def read_drills(file):
    with warnings.catch_warnings():
        warnings.filterwarnings(
            "ignore",
            message=".*G90 header statement found after end of header.*",
            category=SyntaxWarning,
        )
        drills = ExcellonFile.open(file)
    for obj in drills.objects:
        parts = list(obj.to_primitives(MM))
        require(
            len(parts) == 1 and isinstance(parts[0], gp.Circle),
            f"Only round drills supported in {file.name}",
        )
        p = parts[0]
        yield (p.x, p.y, 2 * p.r)


def artwork(files, board):
    """Match X2 file functions, independent of user-defined filename suffixes."""
    count = board["copper_layers"]
    copper = {}
    holes = []
    surfaces = {}
    hashes = {}
    plated = False
    for file in sorted(files):
        raw = file.read_bytes()
        hashes[file.name] = hashlib.sha256(raw).hexdigest()
        header = raw[:8192].decode("utf-8", errors="replace")

        def attribute(name, header=header, file=file):
            matches = re.findall(r"TF\." + name + r",([^*\r\n]+)", header)
            require(len(matches) == 1, f"Missing or ambiguous TF.{name} in {file.name}")
            return matches[0].split(",")

        require(board["uuid"] in attribute("ProjectId"), f"Wrong board in {file.name}")
        function, *fields = attribute("FileFunction")
        if function == "Copper":
            require(attribute("FilePolarity") == ["Positive"], "Negative copper file")
            require(re.fullmatch("L[0-9]+", fields[0]), "Missing copper layer number")
            n = int(fields[0][1:])
            require(n not in copper, f"Duplicate copper layer {n}")
            copper[n] = layer(file)
        elif function in ("Plated", "NonPlated"):
            start, end = int(fields[0]), int(fields[1])
            require(1 <= start < end <= count, "Invalid drill span")
            plated |= function == "Plated"
            for x, y, d in read_drills(file):
                holes.append(Hole(x, y, d, start, end, function == "Plated"))
        elif function in ("Soldermask", "Paste"):
            key = (function, fields[0])
            require(
                fields[0] in SIDES and key not in surfaces,
                f"Unknown or duplicate surface in {file.name}",
            )
            surfaces[key] = layer(file)
        else:
            require(
                function in ("Legend", "Profile"),
                f"Unsupported file function {function} in {file.name}",
            )
    require(set(copper) == set(range(1, count + 1)), "Missing or extra copper layers")
    require(plated or not board["vias"], "Missing plated drill file")
    return copper, holes, surfaces, hashes


@dataclasses.dataclass
class Hole:
    x: float
    y: float
    diameter: float
    start: int
    end: int
    plated: bool

    def shape(self):
        return Point(self.x, self.y).buffer(self.diameter / 2, quad_segs=64)


def match_drills(board, holes):
    """Require a bijection. Reject missing, duplicate and unexpected plated hits."""
    count = board["copper_layers"]
    layers = {
        "top_cu": 1,
        "bot_cu": count,
        **{f"in{n}_cu": n + 1 for n in range(1, count - 1)},
    }
    by_center = sh.STRtree([Point(h.x, h.y) for h in holes])
    matches = {}
    for via in board["vias"]:
        center = Point(via["position"]["x"], via["position"]["y"])
        # Excellon coordinates are rounded separately on each axis to 1 um.
        ids = [
            int(i)
            for i in by_center.query(center, predicate="dwithin", distance=0.000708)
            if holes[i].plated
            and abs(holes[i].diameter - via["effective_drill"]) <= GRID
            and holes[i].start == layers[via["start_layer"]]
            and holes[i].end == layers[via["end_layer"]]
        ]
        require(
            len(ids) == 1 and ids[0] not in matches,
            f"Missing or ambiguous plated drill at {center}",
        )
        matches[ids[0]] = via
    require(len(matches) == sum(h.plated for h in holes), "Unexpected plated drill")
    return matches


class Connectivity:
    """Copper islands touch across layers only at plated barrel walls."""

    def __init__(self, copper, holes):
        self.parent = {}
        self.barrels = []
        self.trees = {}
        self.pieces = {}
        self.holes = [h.shape() for h in holes]
        self.hole_tree = sh.STRtree(self.holes)
        self.missing_barrels = []
        for n, image in sorted(copper.items()):
            sh.prepare(image)
            cut = sh.union_all(
                [g for h, g in zip(holes, self.holes) if h.start <= n <= h.end],
                grid_size=GRID,
            )
            parts = list(polygons(sh.difference(image, cut, grid_size=GRID)))
            self.pieces[n] = parts
            self.trees[n] = sh.STRtree(parts)
            for i in range(len(parts)):
                self.parent[n, i] = (n, i)
        for index, h in enumerate(holes):
            hits = []
            if h.plated:
                for n in range(h.start, h.end + 1):
                    nodes = self.trees[n].query(
                        self.holes[index], predicate="dwithin", distance=2 * GRID
                    )
                    if len(nodes) != 1 or not copper[n].covers(self.holes[index]):
                        self.missing_barrels.append(
                            {"hole": index, "layer": n, "hits": len(nodes)}
                        )
                    hits.extend((n, int(i)) for i in nodes)
                if hits:
                    for member in hits[1:]:
                        self.parent[self.root(member)] = self.root(hits[0])
            self.barrels.append(hits)

    def root(self, item):
        while self.parent[item] != item:
            self.parent[item] = self.parent[self.parent[item]]
            item = self.parent[item]
        return item

    def terminal(self, position, n):
        point = Point(position["x"], position["y"])
        groups = {
            self.root((n, int(i)))
            for i in self.trees[n].query(point, predicate="intersects")
        }
        # A pad center may coincide with a drilled via. Attach to the real
        # barrel edge on this face, never to copper on an unrelated layer.
        if not groups:
            for i in self.hole_tree.query(point, predicate="intersects"):
                groups.update(self.root(v) for v in self.barrels[i] if v[0] == n)
        return groups


def check(board, files):
    pads = [p for d in board["devices"] for p in d["pads"]] + board["standalone_pads"]
    require(pads, "No pad sites to compare")
    require(
        all(p["side"] in ("top", "bottom") and not p["holes"] for p in pads),
        "This check covers surface pads and round vias only",
    )
    copper, holes, surfaces, hashes = artwork(files, board)
    matches = match_drills(board, holes)
    graph = Connectivity(copper, holes)
    groups = collections.defaultdict(list)
    by_net = collections.defaultdict(set)
    missing = []
    terminal_ids = set()
    nc = 0

    def attach(nodes, net, label):
        if len(nodes) != 1:
            missing.append({"ref": label, "islands": len(nodes)})
            return
        (root,) = nodes
        groups[root].append((net, label))
        by_net[net].add(root)

    for i, pad in enumerate(pads):
        label = pad.get("pad") or f"pad-{pad['uuid']}"
        terminal_ids.add(label)
        if pad["net"] is None:
            nc += 1
        net = ("nc", i) if pad["net"] is None else ("net", pad["net"])
        face = 1 if pad["side"] == "top" else board["copper_layers"]
        attach(graph.terminal(pad["position"], face), net, label)
    for i, via in matches.items():
        name = via["net"]
        attach(
            {graph.root(v) for v in graph.barrels[i]},
            ("net", name) if name is not None else ("via", i),
            "via-" + via["uuid"],
        )
    shorts = []
    for group in groups.values():
        distinct = {net for net, ref in group}
        if len(distinct) > 1:
            shorts.append(
                sorted(
                    {name if k == "net" else "NC " + ref for (k, name), ref in group}
                )
            )
    opens = {
        name: len(nodes)
        for (k, name), nodes in by_net.items()
        if k == "net" and len(nodes) > 1
    }
    unassigned = [
        g.area
        for n, parts in graph.pieces.items()
        for i, g in enumerate(parts)
        if graph.root((n, i)) not in groups
    ]
    surface_counts = {}
    for (kind, side), image in sorted(surfaces.items()):
        n = 1 if side == "Top" else board["copper_layers"]
        sh.prepare(image)
        surface_counts[kind + "_" + side] = sum(
            h.start <= n <= h.end
            and image.intersects(graph.holes[i])
            and image.intersection(graph.holes[i]).area > 0
            for i, h in enumerate(holes)
            if h.plated
        )
    return {
        "ok": not (opens or shorts or missing or graph.missing_barrels),
        "board": board["uuid"],
        "copper_layers": len(copper),
        "plated_drills": len(matches),
        "pad_sites": len(pads),
        "terminals": len(terminal_ids),
        "isolated_pad_sites": nc,
        "named_nets": sum(k == "net" for k, name in by_net),
        "open_island_counts": opens,
        "shorted_groups": shorts,
        "missing": missing,
        "barrel_errors": graph.missing_barrels,
        "unassigned_islands": len(unassigned),
        "unassigned_area_mm2": sum(unassigned),
        "drill_contacts": surface_counts,
        "sha256": hashes,
    }


def read_project(args, root):
    """Use a fresh project copy and a private workspace. Never save the input."""
    src = args.project.resolve(strict=True)
    require(src.suffix == ".lpp", "Expected the saved .lpp file")
    copy = root / "board"
    require(not root.is_relative_to(src.parent), "Choose TMPDIR outside the project")
    shutil.copytree(
        src.parent,
        copy,
        symlinks=True,
        ignore=shutil.ignore_patterns(
            ".git", ".lock", ".backup", ".autosave", "output", "*.bak"
        ),
    )
    require(
        not any(f.is_symlink() for f in copy.rglob("*")), "Project contains symlinks"
    )
    layers = root / "plots"
    board_args = {"board": args.board} if args.board is not None else {}
    batch = [
        {"tool": "server_info", "arguments": {}},
        {"tool": "board_get", "arguments": {**board_args, "include_pads": True}},
    ]
    if not args.cam:
        batch.append(
            {
                "tool": "export_fabrication",
                "arguments": {**board_args, "output_dir": str(layers)},
            }
        )
    path = root / "session.json"
    path.write_text(json.dumps(batch))
    response = subprocess.run(
        [
            args.mcp,
            "--workspace",
            root / "ws",
            "--project",
            copy / src.name,
            "batch",
            "@" + str(path),
        ],
        check=True,
        capture_output=True,
        text=True,
        timeout=300,
    )
    rows = [json.loads(line)["response"] for line in response.stdout.splitlines()]
    require(
        len(rows) == len(batch) and not any(r.get("isError") for r in rows),
        "Incomplete board read",
    )
    results = [r["structuredContent"]["result"] for r in rows]
    require(
        results[0]["build"]["cargo_profile"] == "release",
        "Use a release build for real boards",
    )
    require(
        "standalone_pads" in results[1],
        "Rebuild foilfern-mcp with standalone pad reporting",
    )
    if args.cam:
        files = [
            f
            for f in args.cam.iterdir()
            if f.is_file() and f.suffix.lower() in {".gbr", ".drl"}
        ]
    else:
        files = [Path(f) for f in results[2]["files"]]
        require(
            all(f.resolve().is_relative_to(layers) for f in files),
            "Unexpected output location",
        )
    result = check(results[1], files)
    result["build"] = results[0]["build"]
    return result


def controls():
    """An actual two-layer plot and drill file, then four independent faults."""
    board = {
        "uuid": "00000000-0000-4000-8000-000000000001",
        "copper_layers": 2,
        "devices": [],
        "standalone_pads": [
            {
                "position": {"x": 1, "y": 1},
                "side": "top",
                "holes": [],
                "pad": "J1.1",
                "net": "A",
            },
            {
                "position": {"x": 5, "y": 1},
                "side": "bottom",
                "holes": [],
                "pad": "J2.1",
                "net": "A",
            },
            {
                "position": {"x": 1, "y": 3},
                "side": "top",
                "holes": [],
                "pad": "J1.2",
                "net": "B",
            },
        ],
        "vias": [
            {
                "position": {"x": 3, "y": 1},
                "effective_drill": 0.3,
                "uuid": "barrel",
                "net": "A",
                "start_layer": "top_cu",
                "end_layer": "bot_cu",
            }
        ],
    }
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        ident = f"TF.ProjectId,test,{board['uuid']},1"

        def plot(n, seq):
            content = f"""G04 #@! {ident}*
G04 #@! TF.FileFunction,Copper,L{n},{SIDES[n - 1]}*
G04 #@! TF.FilePolarity,Positive*
%FSLAX66Y66*%
%MOMM*%
%ADD10C,0.6*%
%LPD*%
G01*
D10*
{seq}
M02*
"""
            (folder / f"layer{n}.gbr").write_text(content)

        def drills(x):
            (folder / "holes.drl").write_text(f"""M48
; #@! {ident}
; #@! TF.FileFunction,Plated,1,2,PTH
METRIC,TZ
T1C0.3
%
G05
T1
X{x}.0Y1.0
M30
""")

        def verify():
            return check(board, list(folder.iterdir()))

        top = "X1000000Y1000000D02*X3000000Y1000000D01*X1000000Y3000000D03*"
        plot(1, top)
        plot(2, "X3000000Y1000000D02*X5000000Y1000000D01*")
        drills(3)
        require(verify()["ok"], "Unexpected control failure")
        plot(1, top + "%LPC*%X2000000Y500000D02*X2000000Y1500000D01*")
        cut = verify()
        require(
            not cut["ok"]
            and cut["open_island_counts"] == {"A": 2}
            and not cut["shorted_groups"],
            "Missed clear-polarity open",
        )
        plot(1, top + "X1000000Y1000000D02*X1000000Y3000000D01*")
        bridge = verify()
        require(
            not bridge["ok"] and bridge["shorted_groups"] == [["A", "B"]],
            "Missed bridge",
        )
        plot(1, top)
        plot(2, "X4000000Y1000000D02*X5000000Y1000000D01*")
        require(verify()["barrel_errors"], "Missed absent annulus")
        drills(4)
        try:
            verify()
        except ValueError as exc:
            require("plated drill" in str(exc), str(exc))
        else:
            raise ValueError("Missed shifted hole")
    return {
        "ok": True,
        "controls": ["connected", "open", "short", "missing_annulus", "shifted_drill"],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", nargs="?", type=Path)
    parser.add_argument(
        "--mcp", default=os.environ.get("FOILFERN_MCP", "target/release/foilfern-mcp")
    )
    parser.add_argument("--board")
    parser.add_argument(
        "--cam",
        type=Path,
        help="Inspect an existing flat .gbr/.drl directory instead of a fresh export",
    )
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        require(not args.project and not args.cam, "Self-test takes no board")
        result = controls()
    else:
        if not args.project:
            parser.error("Provide a saved .lpp file or --self-test")
        with tempfile.TemporaryDirectory(prefix="foilfern-cam-") as tmp:
            result = read_project(args, Path(tmp))
    print(json.dumps(result, indent=2, allow_nan=False))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (
        ValueError,
        KeyError,
        IndexError,
        OSError,
        subprocess.SubprocessError,
        sh.errors.GEOSException,
    ) as exc:
        print(json.dumps({"ok": False, "error": str(exc)}), file=sys.stderr)
        sys.exit(2)
