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
import math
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
        require(len(parts) == 1, f"Unsupported drill shape in {file.name}")
        p = parts[0]
        if isinstance(p, gp.Circle):
            yield [(p.x, p.y)], 2 * p.r
        elif isinstance(p, gp.Line) and (p.x1, p.y1) != (p.x2, p.y2):
            yield [(p.x1, p.y1), (p.x2, p.y2)], p.width
        else:
            raise ValueError(f"Unsupported drill path in {file.name}")


def artwork(files, board, *, kicad_export=False):
    """Match X2 file functions, independent of user-defined filename suffixes."""
    count = board["copper_layers"]
    copper = {}
    holes = []
    surfaces = {}
    hashes = {}
    plated = False
    projects = set()
    for file in sorted(files):
        raw = file.read_bytes()
        hashes[file.name] = hashlib.sha256(raw).hexdigest()
        header = raw[:8192].decode("utf-8", errors="replace")

        def attribute(name, header=header, file=file):
            matches = re.findall(r"TF\." + name + r",([^*\r\n]+)", header)
            require(len(matches) == 1, f"Missing or ambiguous TF.{name} in {file.name}")
            return matches[0].split(",")

        function, *fields = attribute("FileFunction")
        if kicad_export:
            # Only for files created in this process. KiCad uses the
            # basename for its project ID and omits the ID from drills.
            require(file.name.startswith("check-"), "Unexpected KiCad plot name")
            require(
                attribute("GenerationSoftware")[0].lower() == "kicad",
                "Expected KiCad plot",
            )
            if file.suffix == ".gbr":
                pid = attribute("ProjectId")
                require(
                    pid[0] == "check" and attribute("SameCoordinates") == ["Original"],
                    "Unexpected KiCad board or origin",
                )
                projects.add(tuple(pid))
                require(len(projects) == 1, "Mixed KiCad plot sets")
            else:
                require(
                    file.suffix == ".drl" and function in {"Plated", "NonPlated"},
                    "Unexpected KiCad drill file",
                )
        else:
            require(
                board["uuid"] in attribute("ProjectId"), f"Wrong board in {file.name}"
            )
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
            for path, diameter in read_drills(file):
                holes.append(Hole(path, diameter, start, end, function == "Plated"))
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


def midpoint(path):
    return tuple((a + b) / 2 for a, b in zip(path[0], path[-1]))


@dataclasses.dataclass
class Hole:
    path: list[tuple[float, float]]
    diameter: float
    start: int
    end: int
    plated: bool

    def center(self):
        return midpoint(self.path)

    def shape(self):
        axis = Point(self.path[0]) if len(self.path) == 1 else LineString(self.path)
        return axis.buffer(self.diameter / 2, quad_segs=64)


def match_drills(board, holes, sites):
    """Match round vias and plated pad holes one to one, including straight slots."""
    count = board["copper_layers"]
    layers = {
        "top_cu": 1,
        "bot_cu": count,
        **{f"in{n}_cu": n + 1 for n in range(1, count - 1)},
    }
    # Excellon rounds each axis to micrometers. The additional nanometer
    # covers rounding when mapping local hole coordinates to the board.
    tolerance = 0.000709
    by_center = sh.STRtree([Point(h.center()) for h in holes])
    used = set()

    def claim(path, diameter, first, last):
        center = Point(midpoint(path))
        ids = []
        for i in by_center.query(center, predicate="dwithin", distance=tolerance):
            hole = holes[i]
            if (
                not hole.plated
                or abs(hole.diameter - diameter) > GRID
                or hole.start != first
                or hole.end != last
                or len(hole.path) != len(path)
            ):
                continue
            # Excellon can reverse the slot. Matching just its center
            # would also accept the wrong length or direction.
            if any(
                all(math.dist(a, b) <= tolerance for a, b in zip(path, orientation))
                for orientation in (hole.path, hole.path[::-1])
            ):
                ids.append(int(i))
        require(
            len(ids) == 1 and ids[0] not in used,
            f"Missing or ambiguous plated drill at {center}",
        )
        used.add(ids[0])
        return ids[0]

    vias = {}
    pads = {}
    for via in board["vias"]:
        center = via["position"]
        index = claim(
            [(center["x"], center["y"])],
            via["effective_drill"],
            layers[via["start_layer"]],
            layers[via["end_layer"]],
        )
        vias[index] = via
    for i, (pad, mirrored) in enumerate(sites):
        for drill in pad["holes"]:
            path = drill["path"]
            require(
                len(path) == (2 if drill["slot"] else 1)
                and all(not p.get("arc_deg") for p in path),
                "Only round drills and single straight slots are supported",
            )
            # Native hole paths are relative to the pad. Apply the
            # placement's mirror first, then its absolute pad rotation.
            angle = math.radians(pad["rotation"])
            c, s = math.cos(angle), math.sin(angle)
            points = []
            for p in path:
                x, y = (-p["x"] if mirrored else p["x"]), p["y"]
                points.append(
                    (
                        pad["position"]["x"] + x * c - y * s,
                        pad["position"]["y"] + x * s + y * c,
                    )
                )
            index = claim(points, drill["diameter"], 1, count)
            pads.setdefault(i, []).append(index)
    require(len(used) == sum(h.plated for h in holes), "Unexpected plated drill")
    return vias, pads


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


def check(board, files, *, contacts=None, kicad_export=False):
    sites = [
        (pad, device["side"] == "bottom")
        for device in board["devices"]
        for pad in device["pads"]
    ] + [(p, False) for p in board["standalone_pads"]]
    require(sites, "No pad sites to compare")
    require(
        all(
            (p["side"] == "tht" and p["holes"])
            or (p["side"] in ("top", "bottom") and not p["holes"])
            for p, _ in sites
        ),
        "Unsupported pad side or missing plated hole",
    )
    copper, holes, surfaces, hashes = artwork(files, board, kicad_export=kicad_export)
    matches, pad_holes = match_drills(board, holes, sites)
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

    for i, (pad, _) in enumerate(sites):
        label = pad.get("pad") or f"pad-{pad['uuid']}"
        terminal_ids.add(label)
        if pad["net"] is None:
            nc += 1
        net = ("nc", i) if pad["net"] is None else ("net", pad["net"])
        if i in pad_holes:
            for index in pad_holes[i]:
                attach({graph.root(v) for v in graph.barrels[index]}, net, label)
        else:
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
        affected = {
            i
            for i, h in enumerate(holes)
            if i in matches
            and h.start <= n <= h.end
            and image.intersects(graph.holes[i])
            and image.intersection(graph.holes[i]).area > 0
        }
        label = kind + "_" + side
        surface_counts[label] = len(affected)
        if contacts is not None:
            contacts[label] = {matches[i]["uuid"] for i in affected}
    return {
        "ok": not (opens or shorts or missing or graph.missing_barrels),
        "board": board["uuid"],
        "copper_layers": len(copper),
        "plated_drills": sum(h.plated for h in holes),
        "via_drills": len(matches),
        "pad_drills": sum(map(len, pad_holes.values())),
        "pad_sites": len(sites),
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


def kicad_plots(args, root, board):
    """Export a new, private KiCad plot set with the sibling project rules."""
    source = args.compare_kicad.resolve(strict=True)
    require(source.suffix == ".kicad_pcb", "Provide a matching .kicad_pcb")
    directory = root / "kicad"
    directory.mkdir()
    target = directory / "check.kicad_pcb"
    for suffix in (".kicad_pcb", ".kicad_pro", ".kicad_dru"):
        part = source.with_suffix(suffix)
        if suffix == ".kicad_dru" and not part.exists():
            continue
        shutil.copyfile(part, target.with_suffix(suffix))
    output = directory / "plots"
    output.mkdir()
    layers = [
        "F.Cu",
        *[f"In{i}.Cu" for i in range(1, board["copper_layers"] - 1)],
        "B.Cu",
        "F.Mask",
        "B.Mask",
        "F.Paste",
        "B.Paste",
    ]
    cli = shutil.which(args.kicad_cli)
    require(cli, "Missing kicad-cli")
    cli = Path(cli).resolve(strict=True)

    def invoke(*params):
        job = subprocess.run(
            [cli, *params],
            check=False,
            cwd=directory,
            capture_output=True,
            text=True,
            timeout=420,
        )
        require(
            not job.returncode,
            job.stderr[-500:] or job.stdout[-500:] or "KiCad export failed",
        )
        return job.stdout.strip()

    version = invoke("version")
    require(version.startswith("10."), "Use KiCad 10 for plot comparison")
    dest = ["--output", str(output) + os.sep, target.name]
    invoke(
        "pcb",
        "export",
        "gerbers",
        "--no-protel-ext",
        "--layers",
        ",".join(layers),
        "--precision",
        "6",
        "--check-zones",
        *dest,
    )
    invoke(
        "pcb",
        "export",
        "drill",
        "--format",
        "excellon",
        "--excellon-separate-th",
        "--excellon-units",
        "mm",
        "--excellon-oval-format",
        "route",
        *dest,
    )
    files = [f for f in output.iterdir() if f.suffix in {".gbr", ".drl"}]
    return version, files


def aperture_delta(native, reference):
    """Count changes by matched via, including swaps at equal totals."""
    expected = {kind + "_" + side for kind in ("Soldermask", "Paste") for side in SIDES}
    require(set(native) == set(reference) == expected, "Missing a mask or paste face")
    return {
        label: {
            "only_native": len(native[label] - reference[label]),
            "only_kicad": len(reference[label] - native[label]),
            "sample_vias": sorted(native[label] ^ reference[label])[:8],
        }
        for label in sorted(expected)
        if native[label] != reference[label]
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
    compare = args.compare_kicad is not None
    native = {} if compare else None
    result = check(results[1], files, contacts=native)
    if compare:
        version, source_files = kicad_plots(args, root, results[1])
        reference = {}
        other = check(results[1], source_files, contacts=reference, kicad_export=True)
        other.pop("board")
        other["version"] = version
        delta = aperture_delta(native, reference)
        result["kicad"] = other
        result["via_aperture_deltas"] = delta
        result["ok"] = result["ok"] and other["ok"] and not delta
    result["build"] = results[0]["build"]
    return result


def controls():
    """An actual two-layer plot and drill file, plus negative controls."""
    contacts = {
        "Soldermask_Top": {"a"},
        "Soldermask_Bot": set(),
        "Paste_Top": set(),
        "Paste_Bot": set(),
    }
    changed = {**contacts, "Soldermask_Top": {"b"}}
    require(not aperture_delta(contacts, contacts), "Identical contacts differ")
    swapped = aperture_delta(contacts, changed)["Soldermask_Top"]
    require(
        swapped["only_native"] == swapped["only_kicad"] == 1,
        "Missed changed openings at equal counts",
    )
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

        # Reuse the same artwork with a plated pad instead of a via. The
        # slot is off center, rotated and mirrored, with reversed file
        # endpoints. Both its axis and its length must match.
        plot(2, "X3000000Y1000000D02*X5000000Y1000000D01*")
        board["vias"].clear()
        drill = {"diameter": 0.3, "slot": False, "path": [{"x": 0, "y": 0}]}
        pad = {
            "pad": "J1.1",
            "net": "A",
            "side": "tht",
            "holes": [drill],
            "position": {"x": 3, "y": 1},
            "rotation": 90,
        }
        board["devices"] = [{"side": "bottom", "pads": [pad]}]
        drills(3)
        through = verify()
        require(
            through["ok"] and through["pad_drills"] == 1 and not through["via_drills"],
            "Through pad did not connect the copper faces",
        )
        drill.update(slot=True, path=[{"x": 0.1, "y": 0}, {"x": 0.1, "y": 0.2}])
        pad.update(position={"x": 3.1, "y": 1.1})
        file = folder / "holes.drl"
        source = file.read_text()
        file.write_text(source.replace("X3.0Y1.0", "X2.9Y1.0G85X3.1Y1.0"))
        require(verify()["ok"], "Straight plated slot did not connect")
        for hit in ("X3.0Y1.0", "X2.95Y1.0G85X3.05Y1.0", "X3.0Y0.9G85X3.0Y1.1"):
            file.write_text(source.replace("X3.0Y1.0", hit))
            try:
                verify()
            except ValueError as exc:
                require("plated drill" in str(exc), str(exc))
            else:
                raise ValueError(f"Missed slot substitution {hit}")
    return {
        "ok": True,
        "controls": [
            "connected",
            "open",
            "short",
            "missing_annulus",
            "shifted_drill",
            "through_pad",
            "plated_slot",
            "round_for_slot",
            "wrong_slot_length",
            "wrong_slot_direction",
            "swapped_mask_contacts",
        ],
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
    parser.add_argument(
        "--compare-kicad",
        type=Path,
        metavar="BOARD.kicad_pcb",
        help="Also generate independent KiCad plots, check connectivity and compare mask and paste drill contacts",
    )
    parser.add_argument("--kicad-cli", default=os.environ.get("KICAD_CLI", "kicad-cli"))
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        require(
            not args.project and not args.cam and not args.compare_kicad,
            "Self-test takes no board",
        )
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
