# /// script
# requires-python = ">=3.11"
# ///
"""Route a disposable placement, then verify the saved copper in KiCad 10.

Run with uv and a Python that can import KiCad's pcbnew module. Input is
a KiCad PCB with its sibling project. The tool never opens the original in
a CAD editor. It removes tracks and vias from a copy, preserving the outline,
footprints, rule areas and fixed artwork. Use --retain-pours to keep zones
or --reroute-thermal to also keep source via arrays enclosed in SMD pads.
"""

import argparse
import json
import math
import os
import shutil
import subprocess
import time
from collections import Counter
from pathlib import Path

import pcbnew as pcb


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def run(argv, cwd, timeout=600, stdin=None):
    result = subprocess.run(
        argv,
        check=False,
        cwd=cwd,
        timeout=timeout,
        input=stdin,
        capture_output=True,
        text=True,
    )
    if result.returncode:
        raise RuntimeError(
            f"{argv[0]} failed\n{result.stderr[-600:]}\n{result.stdout[-600:]}"
        )
    return result.stdout


def copy_rules(source, target):
    for suffix in (".kicad_pro", ".kicad_dru"):
        rules = source.with_suffix(suffix)
        if rules.exists():
            shutil.copyfile(rules, target.with_suffix(suffix))


def pad_vias(board, selectors):
    """Match only existing same-net through drills by center on a named land."""
    pads = {}
    for footprint in board.GetFootprints():
        for pad in footprint.Pads():
            key = f"{footprint.GetReference()}.{pad.GetNumber()}"
            if key in selectors:
                require(key not in pads, f"Ambiguous pad {key}")
                require(pad.GetNetCode() > 0, f"Unconnected pad {key}")
                require(
                    pad.GetAttribute() == pcb.PAD_ATTRIB_SMD, f"Expected SMD pad {key}"
                )
                pads[key] = pad
    for key in selectors:
        require(key in pads, f"Pad not present on board: {key}")
    found = set()
    matched = set()
    for via in board.GetTracks():
        if not isinstance(via, pcb.PCB_VIA):
            continue
        for key, pad in pads.items():
            if pad.GetNetCode() != via.GetNetCode() or not pad.HitTest(
                via.GetPosition()
            ):
                continue
            require(
                via.GetViaType() == pcb.VIATYPE_THROUGH,
                f"Only through vias are supported on {key}",
            )
            matched.add(key)
            found.add(via.m_Uuid.AsString())
    require(matched == set(selectors), "A selected pad has no matching through via")
    return found


def placement(source, output, *, retain_pours=False, keep_pad_vias=()):
    original = output / "control.kicad_pcb"
    shutil.copyfile(source, original)
    copy_rules(source, original)
    board = pcb.LoadBoard(str(original))
    for index in reversed(range(board.GetAreaCount())):
        zone = board.GetArea(index)
        if not retain_pours and zone.IsOnCopperLayer() and not zone.GetIsRuleArea():
            board.Delete(zone)
    fixed = pad_vias(board, keep_pad_vias) if keep_pad_vias else set()
    for track in list(board.GetTracks()):
        if track.m_Uuid.AsString() not in fixed:
            board.Delete(track)
    path = output / "placement.kicad_pcb"
    pcb.SaveBoard(str(path), board)
    copy_rules(source, path)
    return path


def verify_with_widths(cli, path):
    report = path.with_suffix(".drc.json")
    run(
        [
            cli,
            "pcb",
            "drc",
            "--format",
            "json",
            "--all-track-errors",
            "--refill-zones",
            "-o",
            report,
            path,
        ],
        path.parent,
    )
    data = json.loads(report.read_text())
    signatures = Counter(
        (issue["type"], tuple(sorted(item["uuid"] for item in issue["items"])))
        for issue in data["violations"]
        if issue["severity"] == "error" and not issue.get("excluded")
    )
    width_warnings = sum(
        item["type"] == "connection_width"
        and item["severity"] == "warning"
        and not item.get("excluded")
        for item in data["violations"]
    )
    return len(data["unconnected_items"]), signatures, width_warnings


def routing_warnings(path):
    """Reuse KiCad's report for loose ends and narrow connections."""
    data = json.loads(path.with_suffix(".drc.json").read_text())
    return dict(
        Counter(
            item["type"]
            for item in data["violations"]
            if item.get("severity") == "warning"
            and not item.get("excluded")
            and item["type"] in {"track_dangling", "via_dangling", "connection_width"}
        )
    )


def verify(cli, path):
    """Keep the geometry-only API used by independent replay tools."""
    left, issues, _ = verify_with_widths(cli, path)
    return left, issues


def inside_pad_copper(trace, pads):
    layer = trace.GetLayer()
    area = pcb.SHAPE_POLY_SET()
    # Subtract inscribed pad polygons from circumscribed track copper.
    # Ambiguous edges must not be interpreted as fully covered.
    trace.TransformShapeToPolygon(area, layer, 0, 500, pcb.ERROR_OUTSIDE)
    require(not area.IsEmpty(), "Empty trace polygon in width check")
    for pad in pads.get(trace.GetNetCode(), []):
        if not pad.IsOnLayer(layer):
            continue
        body = pcb.SHAPE_POLY_SET()
        pad.TransformShapeToPolygon(body, layer, 0, 500, pcb.ERROR_INSIDE)
        area.BooleanSubtract(body)
        if area.IsEmpty():
            break
    return area.IsEmpty()


def width_report(path):
    """Use KiCad's assigned classes and the saved trace cross sections."""
    pro = json.loads(path.with_suffix(".kicad_pro").read_text())
    rules = pro.get("board", {}).get("design_settings", {}).get("rules", {})
    minimum = rules.get("min_connection")
    limit = pcb.FromMM(minimum) if minimum and minimum > 0 else 0
    widths = {
        item["name"]: pcb.FromMM(item["track_width"])
        for item in (pro.get("net_settings", {}).get("classes") or [])
        if item.get("name") and item.get("track_width")
    }
    default = widths.get("Default")
    board = pcb.LoadBoard(str(path))
    pads = {}
    for footprint in board.GetFootprints():
        for pad in footprint.Pads():
            if pad.GetNetCode() > 0:
                pads.setdefault(pad.GetNetCode(), []).append(pad)
    covered = 0
    exposed = Counter()
    by_net = {}
    for trace in board.GetTracks():
        if isinstance(trace, pcb.PCB_VIA):
            continue
        net = trace.GetNetname()
        width = trace.GetWidth()
        # KiCad inherited classes are comma-separated. Do not select
        # between competing explicit track-width preferences.
        assigned = trace.GetNetClassName().split(",")
        choices = {
            widths[key] for key in assigned if key != "Default" and key in widths
        }
        nominal = min(choices) if len(choices) == 1 else 0
        wide = default is not None and nominal > default
        if width >= limit and not wide:
            continue
        inside = (width < limit or width < nominal) and inside_pad_copper(trace, pads)
        if width < limit:
            if inside:
                covered += 1
            else:
                exposed[net] += 1
        if wide:
            row = by_net.setdefault(
                net,
                {
                    "nominal_mm": pcb.ToMM(nominal),
                    "length_by_width_mm": Counter(),
                    "contained_mm": 0.0,
                },
            )
            length = trace.GetLength() / 1e6
            if inside:
                row["contained_mm"] += length
            else:
                row["length_by_width_mm"][str(pcb.ToMM(width))] += length
    for row in by_net.values():
        row["length_by_width_mm"] = {
            w: round(total, 3) for w, total in sorted(row["length_by_width_mm"].items())
        }
        row["contained_mm"] = round(row["contained_mm"], 3)
    narrow = (
        {
            "threshold_mm": minimum,
            "tracks_inside_pads": covered,
            "tracks_outside_pads": sum(exposed.values()),
            "affected_nets": dict(sorted(exposed.items())),
        }
        if limit
        else None
    )
    return {"narrow_copper": narrow, "wide_net_lengths": dict(sorted(by_net.items()))}


def counters(signatures):
    return dict(Counter(kind for kind, _ in signatures.elements()))


def footprint_nets(board, devices):
    """Match physical pins using the reference, pad number and center.

    Net labels can change during conversion, e.g. KiCad overbar markup.
    A name-only replacement can accidentally merge unrelated nets.
    """
    physical, anonymous = {}, {}
    for footprint in board.GetFootprints():
        ref = footprint.GetReference()
        board_only = bool(footprint.GetAttributes() & pcb.FP_BOARD_ONLY)
        placeholder = ref in ("", "REF*", "REF**") or ref.endswith("?")
        side = "bottom" if footprint.GetLayer() == pcb.B_Cu else "top"
        for pad in footprint.Pads():
            layer = pcb.F_Cu if pad.IsOnLayer(pcb.F_Cu) else pcb.B_Cu
            pos = pad.ShapePos(layer)
            site = (pos.x, pos.y, pad.GetNetCode())
            if board_only and placeholder:
                anonymous.setdefault((side, pad.GetNumber()), []).append(site)
            else:
                physical.setdefault((ref, pad.GetNumber()), []).append(site)
    codes = {}
    for device in devices:
        for pad in device["pads"]:
            net = pad.get("net")
            if not net:
                continue
            ref = device["designator"]
            key = (ref, pad["name"])
            sites = physical.get(key, [])
            # Anonymous board-only items get generated references. Require
            # their actual side, pad number and center to agree independently.
            if not sites and ref.startswith("PCB") and ref[3:].isdigit():
                sites = anonymous.get((device["side"], pad["name"]), [])
            point = position(pad)
            matches = {
                code
                for x, y, code in sites
                if abs(x - point.x) <= 2 and abs(y - point.y) <= 2
            }
            require(
                len(matches) == 1 and 0 not in matches,
                f"Unmatched or ambiguous pad {key}",
            )
            code = matches.pop()
            require(
                codes.setdefault(net, code) == code, f"Conflicting source nets on {net}"
            )
    require(
        len(set(codes.values())) == len(codes),
        "Several imported nets map to one source net",
    )
    return codes


def position(obj):
    at = obj["position"]
    return pcb.VECTOR2I(round(at["x"] * 1e6), -round(at["y"] * 1e6))


def copper(items):
    def xy(v):
        return v.x, v.y

    counts = Counter()
    for item in items:
        net = item.GetNetname()
        if isinstance(item, pcb.PCB_VIA):
            key = (
                "via",
                net,
                xy(item.GetPosition()),
                item.GetWidth(pcb.F_Cu),
                item.GetWidth(pcb.B_Cu),
                item.GetDrillValue(),
            )
        else:
            ends = tuple(sorted([xy(item.GetStart()), xy(item.GetEnd())]))
            key = ("trace", net, int(item.GetLayer()), ends, item.GetWidth())
        counts[key] += 1
    return counts


def native_via(board, item, codes):
    require(
        (item["start_layer"], item["end_layer"]) == ("top_cu", "bot_cu"),
        "Only through vias are supported",
    )
    via = pcb.PCB_VIA(board)
    via.SetPosition(position(item))
    via.SetWidth(round(item["effective_size"] * 1e6))
    via.SetDrill(round(item["effective_drill"] * 1e6))
    via.SetLayerPair(pcb.F_Cu, pcb.B_Cu)
    via.SetNetCode(codes[item["net"]])
    return via


def retain_arrays(source, placement_path, imported):
    """Match native selection back to individual, unchanged source drills."""
    board = pcb.LoadBoard(str(source))
    codes = footprint_nets(board, imported["devices"])
    expected = copper(native_via(board, item, codes) for item in imported["vias"])
    retained = set()
    for track in list(board.GetTracks()):
        if isinstance(track, pcb.PCB_VIA) and track.GetViaType() == pcb.VIATYPE_THROUGH:
            key = next(iter(copper([track])))
            if expected[key]:
                expected[key] -= 1
                retained.add(track.m_Uuid.AsString())
                continue
        board.Delete(track)
    require(not +expected, "Thermal import changed or invented a source via")
    pcb.SaveBoard(str(placement_path), board)
    # pcbnew can migrate a sibling .kicad_pro while saving this board.
    # Replay under the exact input rules, including project metadata.
    copy_rules(source, placement_path)
    measure(placement_path, copper(board.GetTracks()))
    return retained


def replay(
    source, target, saved, *, retain_pours=False, keep_pad_vias=(), thermal_ids=()
):
    board = pcb.LoadBoard(str(source))
    fixed = pad_vias(board, keep_pad_vias) if keep_pad_vias else set(thermal_ids)
    require(
        {t.m_Uuid.AsString() for t in board.GetTracks()} == fixed,
        "Unexpected or missing input tracks or vias",
    )
    remaining = copper(board.GetTracks())
    require(
        retain_pours
        or not any(
            z.IsOnCopperLayer() and not z.GetIsRuleArea()
            for z in (board.GetArea(i) for i in range(board.GetAreaCount()))
        ),
        "Source still contains pours",
    )
    codes = footprint_nets(board, saved["devices"])
    layers = {"top_cu": pcb.F_Cu, "bot_cu": pcb.B_Cu}
    for number in range(1, board.GetCopperLayerCount() - 1):
        layers[f"in{number}_cu"] = getattr(pcb, f"In{number}_Cu")
    length = 0.0
    for trace in saved["traces"]:
        start, end = position(trace["from"]), position(trace["to"])
        length += math.hypot(end.x - start.x, end.y - start.y) / 1e6
        if start == end:
            # Native coincident-anchor links carry no track length.
            # KiCad evaluates the existing pad-to-pad contact physically.
            continue
        track = pcb.PCB_TRACK(board)
        track.SetStart(start)
        track.SetEnd(end)
        track.SetWidth(round(trace["width"] * 1e6))
        track.SetLayer(layers[trace["layer"]])
        track.SetNetCode(codes[trace["net"]])
        board.Add(track)
    for item in saved["vias"]:
        via = native_via(board, item, codes)
        key = next(iter(copper([via])))
        if remaining[key]:
            remaining[key] -= 1
        else:
            board.Add(via)
    require(not +remaining, "Native routing changed a fixed through via")
    expected = copper(board.GetTracks())
    pcb.SaveBoard(str(target), board)
    copy_rules(source, target)
    vias, actual = measure(target, expected)
    require(vias == len(saved["vias"]), "Via count changed on KiCad readback")
    require(abs(actual - length) < 0.01, "Track length changed on KiCad readback")
    return vias, round(actual, 3)


def measure(path, expected=None):
    board = pcb.LoadBoard(str(path))
    if expected is not None:
        actual = copper(board.GetTracks())
        require(
            actual == expected,
            f"Copper changed on KiCad readback, e.g. {next(iter(expected - actual), None)}",
        )
    vias, actual = 0, 0.0
    for track in board.GetTracks():
        if isinstance(track, pcb.PCB_VIA):
            vias += 1
        else:
            actual += track.GetLength() / 1e6
    return vias, actual


def freerouting(exe, cli, placed, baseline):
    # Load *after* pairing the project file. Otherwise KiCad exports a
    # DSN with its fallback dimensions instead of the board's rules.
    root = placed.parent
    dsn, ses = root / "placement.dsn", root / "external.ses"
    board = pcb.LoadBoard(str(placed))
    require(pcb.ExportSpecctraDSN(board, str(dsn)), "DSN export failed")
    start = time.monotonic()
    env = os.environ.copy()
    env["JAVA_TOOL_OPTIONS"] = (
        env.get("JAVA_TOOL_OPTIONS", "") + " -Djava.awt.headless=true"
    )
    with (root / "freerouting.log").open("w") as log:
        try:
            proc = subprocess.run(
                [exe, "-de", dsn, "-do", ses, "-mp", "100", "-mt", "4"],
                check=False,
                timeout=1200,
                cwd=root,
                env=env,
                stdout=log,
                stderr=subprocess.STDOUT,
            )
        except subprocess.TimeoutExpired as exc:
            return {
                "binary": str(exe),
                "status": "timeout",
                "limit_s": exc.timeout,
                "routing_s": round(time.monotonic() - start, 2),
            }
    duration = time.monotonic() - start
    require(
        not proc.returncode and ses.exists(), "No session file. See freerouting.log"
    )
    replayed = pcb.LoadBoard(str(placed))
    require(pcb.ImportSpecctraSES(replayed, str(ses)), "SES import failed")
    result = root / "external.kicad_pcb"
    pcb.SaveBoard(str(result), replayed)
    copy_rules(placed, result)
    left, errors, width_warnings = verify_with_widths(cli, result)
    vias, length = measure(result)
    return {
        "binary": str(exe),
        "routing_s": round(duration, 2),
        "connection_width_warnings": width_warnings,
        "routing_warnings": routing_warnings(result),
        **width_report(result),
        "unconnected_after": left,
        "new_errors": counters(errors - baseline),
        "resolved_errors": counters(baseline - errors),
        "vias": vias,
        "length_mm": round(length, 3),
    }


def request_for(placement_path, *, retain_pours=False):
    if retain_pours:
        # A forced Default width also overrides every declared power rail.
        return {"options": {}, "automatic": {"max_time_ms": 300_000}}
    project = json.loads(placement_path.with_suffix(".kicad_pro").read_text())
    default = next(
        c for c in project["net_settings"]["classes"] if c["name"] == "Default"
    )
    return {
        "options": {
            "trace_width": default["track_width"],
            "via_size": default["via_diameter"],
            "via_drill": default["via_drill"],
        },
        "automatic": {"max_time_ms": 300_000},
    }


def section_path(traces, ends):
    """Recover a pad-to-pad section by anchor identity on the saved board."""
    edges, pads = {}, {}

    def anchor(obj):
        if "pad_uuid" in obj:
            key = ("pad", obj["pad"], obj["pad_uuid"])
            p = position(obj)
            pads.setdefault((p.x, -p.y), set()).add(key)
            return key
        for kind in ("junction", "via"):
            if kind in obj:
                return kind, obj[kind]
        raise ValueError(f"Unknown track endpoint {obj}")

    for t in traces:
        a, b = anchor(t["from"]), anchor(t["to"])
        edges.setdefault(a, []).append((b, t))
        edges.setdefault(b, []).append((a, t))
    start, end = [pads.get((p["x"], p["y"]), set()) for p in ends]
    require(len(start) == len(end) == 1, "Missing or ambiguous paired endpoint")
    source, target = next(iter(start)), next(iter(end))
    queue = [source]
    parents = {source: None}
    for node in queue:
        for other, trace in edges[node]:
            if other not in parents:
                parents[other] = node, trace
                queue.append(other)
    require(source != target and target in parents, "Broken paired section")
    path = []
    holes = set()
    while target != source:
        target, trace = parents[target]
        path.append(trace)
        if target[0] == "via":
            holes.add(target[1])
    return path, holes


def check_alignment(pair, span, saved):
    """Check both actual diagonals and the projected, shared length."""
    bands = []
    for net, ends in zip(pair["nets"], span["ends_nm"], strict=True):
        expected = sorted((p["x"], p["y"]) for p in ends)

        def matches(t, net=net, expected=expected):
            if t["net"] != net or t["layer"] != span["layer"]:
                return False
            points = [position(t[key]) for key in ("from", "to")]
            return sorted((p.x, -p.y) for p in points) == expected

        traces = [t for t in saved["traces"] if matches(t)]
        require(len(traces) == 1, f"Missing or ambiguous aligned span on {net}")
        (x, y), (xx, yy) = expected
        require(xx > x and xx - x == abs(yy - y), "Expected a diagonal span")
        sign = 1 if yy > y else -1
        bands.append(
            (
                sign,
                y - sign * x,
                x + sign * y,
                xx + sign * yy,
                round(traces[0]["width"] * 1e6),
            )
        )
    a, b = bands
    require(
        a[0] == b[0] and a[4] == b[4],
        "Aligned spans have incompatible directions or widths",
    )
    pitch = pair["gap_nm"] + a[4]
    require(abs(a[1] - b[1]) == math.isqrt(2 * pitch**2 - 1) + 1, "Wrong pair spacing")
    shared = min(a[3], b[3]) - max(a[2], b[2])
    require(
        shared > 0 and math.isqrt(shared**2 // 2) == span["overlap_nm"],
        "Wrong paired overlap",
    )


def via_section_length(traces):
    """Follow both sides of each via up to the nearest fixed anchor."""
    edges = {}
    for i, t in enumerate(traces):
        for end in (t["from"], t["to"]):
            if "via" in end or "junction" in end:
                key = (
                    ("via", end["via"])
                    if "via" in end
                    else ("junction", end["junction"])
                )
                edges.setdefault(key, []).append(i)
    vias = [key for key in edges if key[0] == "via"]
    require(
        len(vias) == 2 and all(len(edges[v]) == 2 for v in vias),
        "Unexpected via branch",
    )
    todo = [i for v in vias for i in edges[v]]
    used = set()
    length = 0
    while todo:
        i = todo.pop()
        if i in used:
            continue
        used.add(i)
        t = traces[i]
        a, b = position(t["from"]), position(t["to"])
        length += math.isqrt((a.x - b.x) ** 2 + (a.y - b.y) ** 2)
        for end in (t["from"], t["to"]):
            if "junction" not in end:
                continue
            neighbors = edges[("junction", end["junction"])]
            if len(neighbors) == 2:
                todo.extend(
                    n
                    for n in neighbors
                    if traces[n]["width"] == t["width"]
                    and traces[n]["layer"] == t["layer"]
                )
    return length


def check_adjustment(pair, saved):
    """Measure overlap again from the saved tracks, in both directions."""
    result = pair["adjustment"]
    lengths = []
    overlap = []
    for net, mate in (pair["nets"], pair["nets"][::-1]):
        total = common = 0
        for trace in saved["traces"]:
            if trace["net"] != net:
                continue
            a, b = position(trace["from"]), position(trace["to"])
            x, y = b.x - a.x, b.y - a.y
            total += math.isqrt(x * x + y * y)
            if (not x and not y) or (x and y and abs(x) != abs(y)):
                continue
            dx, dy = (x > 0) - (x < 0), (y > 0) - (y < 0)
            scale = math.hypot(dx, dy)
            intervals = []
            for other in saved["traces"]:
                if other["net"] != mate or other["layer"] != trace["layer"]:
                    continue
                p, q = position(other["from"]), position(other["to"])
                if dx * (p.y - q.y) != dy * (p.x - q.x):
                    continue
                distance = abs(dx * (a.y - p.y) - dy * (a.x - p.x)) / scale
                pitch = pair["gap_nm"] + 5e5 * (other["width"] + trace["width"])
                if abs(distance - pitch) > 1.00001:
                    continue
                low, high = sorted(dx * (v.x - a.x) + dy * (v.y - a.y) for v in (p, q))
                intervals.append((max(low, 0), min(high, dx * x + dy * y)))
            end = 0
            for low, high in sorted(intervals):
                if high > max(end, low):
                    common += round((high - max(end, low)) / scale)
                    end = high
        expected = result.get("via_path_nm", [0, 0])[len(lengths)]
        if expected:
            section = via_section_length(
                [t for t in saved["traces"] if t["net"] == net]
            )
            require(expected == section, f"Via section changed on {net}")
        lengths.append(total)
        overlap.append(common)
    require(
        lengths == result["lengths_nm"]
        and abs(lengths[0] - lengths[1]) == result["skew_nm"]
        and min(overlap) == result["parallel_nm"],
        f"Adjusted pair changed on reopening for {pair['nets']}",
    )


def check_series(pair, saved):
    """Both continuations must be planar and the primary via must have moved."""
    series = pair["series"]
    sites = {
        (round(v["position"]["x"] * 1e6), round(v["position"]["y"] * 1e6))
        for v in saved["vias"]
        if v["net"] in pair["nets"]
    }
    old, new = [(p["x"], p["y"]) for p in series["moved_via_nm"]]
    require(old not in sites and new in sites, "Unexpected series breakout location")
    layers = set()
    for net, expected in zip(series["nets"], series["lengths_nm"], strict=True):
        require(
            not any(v["net"] == net for v in saved["vias"]), f"Unexpected via on {net}"
        )
        length = 0
        for trace in saved["traces"]:
            if trace["net"] != net:
                continue
            layers.add(trace["layer"])
            a, b = position(trace["from"]), position(trace["to"])
            length += math.isqrt((a.x - b.x) ** 2 + (a.y - b.y) ** 2)
        require(
            length == expected and length > 0, f"Continuation length changed on {net}"
        )
    require(
        len(layers) == 1 and layers <= {"top_cu", "bot_cu"},
        "Series paths use different layers",
    )


def check_orientations(pair, saved):
    """Walk both orientations from USB contacts to the series parts."""
    paths = pair["plug_paths"]
    tails = pair["series"]["lengths_nm"]
    for starts, expected, skew in zip(
        paths["starts_nm"], paths["lengths_nm"], paths["skews_nm"], strict=True
    ):
        measured = []
        for net, a, b, tail in zip(
            pair["nets"], starts, paths["ends_nm"], tails, strict=True
        ):
            tracks = [t for t in saved["traces"] if t["net"] == net]
            selected, _ = section_path(tracks, [a, b])
            length = tail
            for t in selected:
                u, v = position(t["from"]), position(t["to"])
                length += math.isqrt((u.x - v.x) ** 2 + (u.y - v.y) ** 2)
            measured.append(length)
        require(
            measured == expected and abs(measured[0] - measured[1]) == skew,
            "USB contact path changed on reopening",
        )


def check_pairs(pairs, saved):
    """Verify whole pairs and any explicitly reported sections after reopening."""
    for pair in pairs:
        if pair.get("series"):
            check_series(pair, saved)
        if pair.get("plug_paths"):
            check_orientations(pair, saved)
        if pair.get("adjustment"):
            check_adjustment(pair, saved)
        section = pair.get("section")
        if "aligned_span" in pair:
            require(
                not section and not pair.get("coupled"),
                "Mixed alignment and joint routing",
            )
            check_alignment(pair, pair["aligned_span"], saved)
        require(not section or not pair.get("coupled"), "Mixed whole and partial pair")
        geometry = section["geometry"] if section else pair.get("coupled")
        if not geometry:
            continue
        transitions = geometry.get("transitions", [])
        legacy = geometry.get("via_centers_nm")
        if legacy is not None and not transitions:
            other = "bot_cu" if geometry["layer"] == "top_cu" else "top_cu"
            transitions = [{"layers": [geometry["layer"], other], "centers_nm": legacy}]
        if legacy is not None:
            require(
                len(transitions) == 1 and transitions[0]["centers_nm"] == legacy,
                "Inconsistent single-transition centers",
            )
        current = geometry["layer"]
        expected_layers = {current}
        for change in transitions:
            start, end = change["layers"]
            require(start == current and start != end, "Invalid paired layer sequence")
            require(len(change["centers_nm"]) == 2, "Wrong number of via centers")
            current = end
            expected_layers.add(end)
        lengths = []
        for index, net in enumerate(pair["nets"]):
            traces = [t for t in saved["traces"] if t["net"] == net]
            vias = [v for v in saved["vias"] if v["net"] == net]
            if section:
                traces, selected = section_path(traces, section["ends_nm"][index])
                vias = [v for v in vias if v["uuid"] in selected]
                require(len(vias) == len(selected), "Missing paired via on section")
            holes = [position(v) for v in vias]
            claimed = [t["centers_nm"][index] for t in transitions]
            require(
                Counter((p.x, -p.y) for p in holes)
                == Counter((p["x"], p["y"]) for p in claimed),
                f"Via count or position changed on {net}",
            )
            # Each via must terminate a trace on both of its claimed layers.
            taps = Counter()
            length = 0
            layers = set()
            for trace in traces:
                layers.add(trace["layer"])
                a, b = position(trace["from"]), position(trace["to"])
                if claimed:
                    for p in [a, b]:
                        taps[(p.x, -p.y, trace["layer"])] += 1
                length += math.isqrt((b.x - a.x) ** 2 + (b.y - a.y) ** 2)
            require(layers == expected_layers, f"Wrong layers on {net}")
            for change, center in zip(transitions, claimed):
                for layer in change["layers"]:
                    require(
                        taps[(center["x"], center["y"], layer)] > 0,
                        f"Missing transition contact on {net} at {layer}",
                    )
            lengths.append(length)
        require(
            len(lengths) == 2
            and lengths == geometry["lengths_nm"]
            and abs(lengths[0] - lengths[1]) == geometry["skew_nm"],
            f"Paired lengths changed on reopen for {pair['nets']}",
        )


def route(
    exe, placement_path, request, *, retain_pours=False, keep_pad_vias=(), thermal=False
):
    root = placement_path.parent
    args = [exe, "--workspace", root / "workspace"]

    def invoke(tool, params=None, *, project=None, flags=()):
        prefix = args + (["--project", project] if project else [])
        raw = run([*prefix, "call", tool, json.dumps(params or {}), *flags], root, 1200)
        rows = [json.loads(row) for row in raw.splitlines()]
        require(all(not r["response"].get("isError") for r in rows), f"{tool} failed")
        return rows[0]["response"]["structuredContent"]

    build = invoke("server_info")["result"]["build"]
    require(build["cargo_profile"] == "release", "Build the release binary first")
    mode = "reroute" if retain_pours else "placement"
    source = placement_path
    if thermal:
        source = root / "control.kicad_pcb"
        mode = "reroute_thermal"
    created = invoke(
        "project_create",
        {
            "name": "Trial",
            "directory": str(root / "native"),
            "kicad_board": str(source),
            "kicad_routing": "preserve" if keep_pad_vias else mode,
            "create_board": False,
        },
        flags=["--save"],
    )
    project = created["result"]["path"]
    thermal_ids = set()
    if thermal:
        initial = invoke("board_get", project=project)["result"]
        thermal_ids = retain_arrays(source, placement_path, initial)
    start = time.monotonic()
    patch = root / "routes.ffpatch"
    compare = invoke(
        "routing_compare", request, project=project, flags=["--patch", patch]
    )
    elapsed = time.monotonic() - start
    (root / "candidates.json").write_text(json.dumps(compare["result"], indent=2))
    applied = invoke(
        "routing_apply", project=project, flags=["--patch", patch, "--save"]
    )
    # Rebuild pours and read geometry in the same process after reopening.
    batch = json.dumps([{"tool": "drc_run"}, {"tool": "board_get"}])
    rows = run([*args, "--project", project, "batch", "-"], root, stdin=batch)
    checked, saved = [
        json.loads(row)["response"]["structuredContent"]["result"]
        for row in rows.splitlines()
    ]
    entry = {
        "binary": str(exe),
        "build": build,
        "import_warnings": len(created.get("warnings", [])),
        "request": request,
        "comparison_s": round(elapsed, 2),
        "native_unconnected": len(saved["air_wires"]),
        "native_errors": checked["errors"],
        "native_new_errors": applied["result"]["validation"]["new_error_count"],
    }
    result = compare["result"]
    automatic = result.get("automatic") or {}
    if automatic.get("inferred"):
        entry["inferred"] = automatic["inferred"]
    choice = next(
        c for c in result["candidates"] if c["candidate"] == result["recommended"]
    )
    if automatic.get("attempts"):
        entry["attempt_count"] = len(automatic["attempts"])
        entry["selected_attempt"] = choice["attempt"]
        entry["selected_order"] = choice["order"]
    if choice.get("thermal_relief"):
        entry["thermal_relief"] = choice["thermal_relief"]
    if choice.get("pair_results") or request.get("options", {}).get("pair_preferences"):
        entry["pair_results"] = choice["pair_results"]
        check_pairs(entry["pair_results"], saved)
    return saved, entry, thermal_ids


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("board", type=Path)
    parser.add_argument(
        "output", type=Path, help="new directory for the disposable boards"
    )
    parser.add_argument("--mcp", type=Path, default=Path("target/release/foilfern-mcp"))
    parser.add_argument("--kicad-cli", default="kicad-cli")
    parser.add_argument(
        "--freerouting",
        type=Path,
        help="optionally compare a local Freerouting executable",
    )
    parser.add_argument(
        "--request",
        type=Path,
        help="routing_compare JSON, otherwise use Default class widths",
    )
    parser.add_argument(
        "--retain-pours",
        action="store_true",
        help="Keep copper zones, remove tracks and vias, inherit net-class widths",
    )
    retention = parser.add_mutually_exclusive_group()
    retention.add_argument(
        "--reroute-thermal",
        action="store_true",
        help="Keep pours and through via arrays enclosed in SMD pads, using the native importer",
    )
    retention.add_argument(
        "--keep-pad-vias",
        action="append",
        default=[],
        metavar="REF.PAD",
        help="Retain existing same-net through vias centered inside this SMD pad. Repeat for more pads.",
    )
    flags = parser.parse_args()
    source = flags.board.resolve(strict=True)
    require(source.suffix == ".kicad_pcb", "Supply the KiCad board file")
    require(source.with_suffix(".kicad_pro").is_file(), "Missing sibling .kicad_pro")
    root = flags.output.resolve()
    root.mkdir(exist_ok=False, parents=True)
    cli = shutil.which(flags.kicad_cli)
    require(cli, "Missing kicad-cli")
    version = run([cli, "version"], root).strip()
    require(
        version == pcb.GetBuildVersion(),
        "Use the same KiCad version for pcbnew and kicad-cli",
    )
    geometry = {
        "retain_pours": flags.retain_pours or flags.reroute_thermal,
        "keep_pad_vias": flags.keep_pad_vias,
    }
    placed = placement(source, root, **geometry)
    request = (
        json.loads(flags.request.read_text())
        if flags.request
        else request_for(placed, retain_pours=geometry["retain_pours"])
    )
    saved, report, thermal_ids = route(
        flags.mcp.resolve(strict=True),
        placed,
        request,
        thermal=flags.reroute_thermal,
        **geometry,
    )
    start, before, input_warnings = verify_with_widths(cli, placed)
    target = root / "routed.kicad_pcb"
    vias, length = replay(placed, target, saved, thermal_ids=thermal_ids, **geometry)
    left, after, warnings = verify_with_widths(cli, target)
    report.update(
        kicad=version,
        retained_pours=geometry["retain_pours"],
        retained_pad_vias=flags.keep_pad_vias,
        retained_thermal_vias=sorted(thermal_ids),
        input_vias=measure(placed)[0],
        placement_width_warnings=input_warnings,
        connection_width_warnings=warnings,
        routing_warnings=routing_warnings(target),
        **width_report(target),
        unconnected_before=start,
        unconnected_after=left,
        vias=vias,
        length_mm=length,
        input_errors=counters(before),
        new_errors=counters(after - before),
        resolved_errors=counters(before - after),
    )
    if flags.freerouting:
        report["freerouting"] = freerouting(
            flags.freerouting.resolve(strict=True), cli, placed, before
        )
    print(json.dumps(report, indent=2))
    if report.get("freerouting", {}).get("status") == "timeout":
        return 2
    return int(
        bool(
            left
            or (after - before)
            or report["native_unconnected"]
            or report["native_new_errors"]
        )
    )


if __name__ == "__main__":
    raise SystemExit(main())
