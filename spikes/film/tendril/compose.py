"""Cut the Bevy shots, schematic and registered copper images at 30 fps."""

import io
import json
import math
import operator
import os
import re
import subprocess as sp
import sys
from functools import cache, reduce
from pathlib import Path

import numpy as np
import resvg_py
from PIL import Image, ImageChops, ImageDraw, ImageFont

R = Path(os.environ["R"])
F = Path(os.environ["F"])
W, H = SIZE = (1920, 1080)
INK = "#061918"
PAPER = "#F2F2E8"
MINT = "#C3FF60"
PALE = "#BCD2C9"
ORANGE = "#FF7954"
GREEN = "#00634C"


def clamp(x):
    return max(0.0, min(1.0, x))


def smooth(x):
    x = clamp(x)
    return x * x * (3 - 2 * x)


def ease(x):
    return 1 - (1 - clamp(x)) ** 4


def index_for(name):
    path, face = sp.check_output(
        ["fc-match", name, "-f", "%{file}|%{index}"], text=True
    ).split("|")
    return path, int(face)


FACES = [
    index_for(name)
    for name in (
        "Inter Display:style=SemiBold",
        "Inter:style=Medium",
        "JetBrainsMono Nerd Font:style=Medium",
        "Inter Display:style=Bold",
    )
]


@cache
def font(sz, face=0):
    path, index = FACES[face]
    return ImageFont.truetype(path, sz, index=index)


def text(im, x, y, string, sz, color=PAPER, face=0, align="l"):
    ImageDraw.Draw(im).text(
        (round(x), round(y)),
        string,
        fill=color,
        font=font(sz, face),
        anchor=align + "s",
    )


def up(im, t, x, y, string, sz, color=PAPER, face=0, align="l", speed=0.45):
    """Slide a title through a stationary baseline mask."""
    if t <= 0:
        return
    if t >= speed:
        text(im, x, y, string, sz, color, face, align)
        return
    h = round(sz * 1.5)
    mask = Image.new("L", (W, h))
    text(mask, x, sz * 1.15 + (1 - ease(t / speed)) * h, string, sz, 255, face, align)
    top = round(y - sz * 1.15)
    im.paste(color, (0, top, W, top + h), mask)


def rule(im, x, y, x2, y2, c, width=2):
    ImageDraw.Draw(im).line(
        (round(x), round(y), round(x2), round(y2)), fill=c, width=width
    )


def svg(source):
    return Image.open(io.BytesIO(resvg_py.svg_to_bytes(svg_string=source))).convert(
        "RGBA"
    )


@cache
def logo(light):
    source = (
        Path(__file__).resolve().parents[3] / "docs/assets/foilfern.svg"
    ).read_text()
    source = source.replace(
        'viewBox="0 0 1254 1254"', 'width="160" height="160" viewBox="279 259 695 701"'
    )
    source = source.replace("#02553d", GREEN if light else MINT).replace(
        "#eb925b", PAPER if light else INK
    )
    return svg(source).resize((48, 48), Image.Resampling.LANCZOS)


# The original run through batch 020, followed by the review session.
# These are edited time anchors, not the playback time of a screen recording.
CLOCK = [
    (6, 0),
    (12, 0),
    (14, 760),
    (16, 1000),
    (20, 1102),
    (24, 1140),
    (32, 1174),
    (36, 1174),
    (41, 1335),
    (44, 1384),
    (46, 1384),
    (53, 1885),
    (59, 1930),
    (65, 2200),
    (72, 2330),
]


@cache
def counts():
    return json.loads((R / "counts.json").read_text())


def header(im, t, title, light=False):
    mark = logo(light)
    im.paste(mark, (80, 58), mark)
    color = INK if light else PAPER
    accent = GREEN if light else MINT
    text(im, 144, 97, "Foilfern", 44, color)
    if 12 <= t < 76:
        sec = round(np.interp(t, *zip(*CLOCK)))
        text(im, 370, 94, "07B" if t >= 46 else "07", 31, accent, 2)
        text(im, 454, 94, "/  " + title, 31, color, 2)
        text(im, 1840, 95, f"{sec // 60:02d}:{sec % 60:02d}", 40, accent, 2, "r")
        text(im, 1684, 92, "ELAPSED", 25, color, 2, "r")
        if 20 <= t < 46 and not 32 <= t < 36:
            n, v = counts()[round((t - 16) * 30)]
            text(im, 1450, 94, f"{n} traces   {v} vias", 32, color, 2, "r")
    else:
        text(im, 1840, 94, title, 30, color, 2, "r")
    # A small travelling playhead, clear of the bottom titles.
    x = 80 + 1760 * t / 82
    rule(im, 80, 1022, 1840, 1022, "#C3CDC1" if light else "#38504A", 2)
    rule(im, 80, 1022, x, 1022, GREEN if light else MINT, 4)


@cache
def shade(side):
    y, x = np.ogrid[:H, :W]

    def ramp(v):
        s = v.clip(0, 1)
        return s * s * (3 - 2 * s)

    a = ramp((241 - y) / 129)
    # Keep the playhead visible over specular highlights in the macro shot.
    a = np.maximum(a, 0.62 * ramp((y - 935) / 120))
    b = {
        "bottom": ramp((y - 706) / 280) * 0.98,
        "hero": ramp((y - 280) / 616) * 0.98,
        "left": ramp((742 - x) / 255),
        "none": 0,
    }[side]
    return Image.fromarray((255 * (1 - (1 - a) * (1 - b))).astype("uint8")).resize(SIZE)


# Keep highlights neutral. Give the blue-grey Bevy stage a petrol-black toe.
LUT = reduce(
    operator.iadd,
    [
        np.interp(np.arange(256), knots, values).astype(int).tolist()
        for knots, values in [
            ([0, 40, 88, 168, 255], [3, 6, 81, 178, 255]),
            ([0, 46, 95, 168, 255], [9, 29, 97, 178, 255]),
            ([0, 61, 110, 180, 255], [10, 32, 105, 183, 250]),
        ]
    ],
    [],
)


def plate(frame, style="bottom", offset=0, *, fade_caption=0):
    im = frame.point(LUT)
    if offset:
        base = Image.new("RGB", SIZE, INK)
        base.paste(im, (offset, 0))
        im = base
    mask = shade(style)
    if fade_caption == 1:
        mask = shade("none")
    elif fade_caption:
        mask = Image.blend(mask, shade("none"), fade_caption)
    im.paste(INK, (0, 0, W, H), mask)
    return im


@cache
def schematic():
    src = (F / "sheet.svg").read_text()
    src = re.sub(
        r'width=".*?mm" height=".*?mm"', 'width="3600" height="2626"', src, count=1
    )
    for original, target in [
        ("#ffffe1", "#DEEDC3"),
        ("#800000", INK),
        ("#008000", GREEN),
        ("#000080", GREEN),
        ("#808000", "#719589"),
        ("#005ab4", GREEN),
    ]:
        src = src.replace(original, target)
    art = svg(src)
    bg = Image.new("RGB", art.size, PAPER)
    bg.paste(art, mask=art.getchannel("A"))
    return bg


@cache
def excerpts():
    spec = " ".join((F / "spec-en/SPEC.md").read_text().split())
    quotes = [
        ("Power and data from USB-C", "USB-C"),
        ("I2C connector in Qwiic/STEMMA QT format", "I2C"),
        ("Two layers, no larger than 45 × 30 mm.", "45 × 30 mm"),
        ("ERC and DRC without errors, all connections routed.", "without errors"),
    ]
    for line, phrase in quotes:
        if line not in spec:
            raise ValueError(f"Missing passage in SPEC.md: {line}")
    return quotes


def brief(t):
    im = Image.new("RGB", SIZE, PAPER)
    if t < 12:
        d = t - 6
        header(im, t, "AGENT RUN 07   /   INPUT", True)
        up(im, d, 80, 260, "It started with a text file.", 88, INK, 3)
        up(im, d - 0.1, 1836, 253, "SPEC.md", 46, GREEN, 2, "r")
        rule(im, 82, 322, 82 + 1756 * ease(d / 0.52), 322, GREEN, 3)
        for i, (line, phrase) in enumerate(excerpts()):
            age = d - 0.3 - i * 0.34
            y = 435 + 107 * i
            face = font(49, 1)
            start = 158 + face.getlength(line[: line.index(phrase)])
            w = face.getlength(phrase)
            if age > 0.52:
                im.paste(
                    MINT,
                    (
                        round(start - 7),
                        y - 51,
                        round(start - 7 + (w + 14) * ease((age - 0.52) / 0.6)),
                        y + 13,
                    ),
                )
            up(im, age, 84, y, "–", 46, GREEN)
            up(im, age, 158, y, line, 49, INK, 1)
        rule(im, 82, 836, 1838, 836, "#A2B7A9")
        up(im, d - 2.15, 82, 962, "Tendril   /   USB-C → I²C", 74, GREEN)
        up(
            im,
            d - 2.3,
            1836,
            951,
            "EXCERPTS   /   TRANSLATED FROM RUSSIAN",
            26,
            GREEN,
            2,
            "r",
        )
    else:
        d = t - 12
        # Pull out from the MCU block to reveal the complete exported sheet.
        z = 1 + 1.14 * (1 - smooth((d - 0.12) / 2.7)) + 0.05 * (4 - d)
        width = 1150 * z
        cx = (
            1430
            - 241 * width / 900
            + smooth((d - 0.12) / 2.7) * (1260 - 1430 + 241 * width / 900)
        )
        cy = 526 + 125 * width / 900 * (1 - smooth((d - 0.12) / 2.7))
        left = 706 + round(1140 * (1 - ease(d / 0.72)))
        art = schematic()
        k = 3600 / width
        crop = art.transform(
            (1850 - left, 838),
            Image.Transform.AFFINE,
            (k, 0, 1800 + (left - cx) * k, 0, k, 1313 + (135 - cy) * k),
            Image.Resampling.BILINEAR,
            fillcolor=PAPER,
        )
        im.paste(crop, (left, 135))
        up(im, d, 78, 435, str(round(143 * ease(d / 0.96))), 222, GREEN, 3)
        up(im, d - 0.16, 86, 528, "datasheet pages", 58, INK)
        up(im, d - 0.25, 86, 596, "processed.", 58, INK)
        up(im, d - 1.6, 86, 800, "It picked parts", 56, GREEN)
        up(im, d - 1.74, 86, 868, "and drew the circuit.", 56, GREEN)
        header(im, t, "parts_acquire" if d < 2 else "schematic_compose", True)
    return im


def data_trace(state, net, layer="top_cu"):
    traces = json.loads((R / f"{state}.json").read_text())["traces"]
    return sorted(
        (
            tr["width"],
            *(tuple(tr[k]["position"][i] for i in ("x", "y")) for k in ("from", "to")),
        )
        for tr in traces
        if tr["net"] == net and tr["layer"] == layer
    )


def trace_mask(paths, size, transform):
    a, b, c, d, e, f = transform
    wire = Image.new("L", size)
    pen = ImageDraw.Draw(wire)
    for width, p, q in paths:
        coords = [(a * x + c * y + e, b * x + d * y + f) for x, y in [p, q]]
        pen.line(coords, fill=255, width=round(width * a))
        for pt in coords:
            pen.circle(pt, width * a / 2, fill=255)
    return wire


@cache
def layers():
    # Use the same physical crop and viewing direction for both ground planes.
    before, after = "3-stitched", "6-finished"
    traces = []
    for net in ("USB_DP", "USB_DM"):
        path = data_trace(before, net)
        if not path or path != data_trace(after, net):
            raise ValueError(f"{net} changed between snapshots")
        traces.append(path)
    results = []
    for state in [before, after]:
        info = json.loads((R / f"{state}.img.json").read_text())["response"][
            "structuredContent"
        ]["result"]["images"][0]
        a, b, c, d, e, f = info["mm_to_px"]
        assert [a, b, c, d, e, f] == [160, 0, 0, -160, -320, 2720]
        img = Image.open(R / f"{state}.png").convert("RGB")
        _, green, blue = img.split()
        field = Image.new("RGB", img.size, INK)
        field.paste("#14554D", mask=blue.point(lambda v: min(255, v * 255 / 48)))
        # Other bottom traces (notably NRST) are not part of the 5 V detour.
        conductor = blue.point(lambda v: max(0, min(255, (v - 48) * 255 / 72)))
        field.paste("#4C6666", mask=conductor)
        power = trace_mask(
            data_trace(state, "VBUS", "bot_cu"), img.size, (a, b, c, d, e, f)
        )
        field.paste(ORANGE, mask=ImageChops.multiply(conductor, power))
        field.paste(
            "#97C1AC",
            mask=ImageChops.subtract(green, blue).point(lambda v: min(v * 4, 255)),
        )
        results.append(field.resize((1920, 960), Image.Resampling.LANCZOS))
    for paths in traces:
        wire = trace_mask(paths, img.size, (a, b, c, d, e, f))
        results.append(wire.resize((1920, 960), Image.Resampling.LANCZOS))
    return results


@cache
def coverage(state):
    data = json.loads((R / f"{state}.coverage.json").read_text())
    nets = data["response"]["structuredContent"]["result"]["coverage"]["nets"]
    return {n["net"]: f"{n['covered_fraction']:.0%}" for n in nets}


def inspection(t):
    before, after, plus, minus = layers()
    im = Image.new("RGB", SIZE, INK)
    cut = round(W * smooth((t - 52) / 1.2))
    img = before.copy()
    if cut:
        img.paste(after.crop((0, 0, cut, 960)))
    # Separate D+ and D- visually, preserving the common registration.
    for i, (wire, color) in enumerate([(plus, MINT), (minus, "#90EBED")]):
        end = round(W * ease((t - 46 - i * 0.25) / 1.45))
        if end:
            img.paste(color, (0, 0, end, 960), wire.crop((0, 0, end, 960)))
        if 54 < t < 57.7:
            x = round(1500 * (t - 54) / 3.7) + 238
            pulse = Image.new("L", wire.size)
            for j in range(140):
                rule(pulse, x + j, 0, x + j, 960, round(255 * smooth(j / 140)))
            img.paste(PAPER, (0, 0, W, 960), ImageChops.multiply(wire, pulse))
    if 0 < cut < W:
        rule(img, cut, 0, cut, 960, PAPER, 5)
    # 96 px/mm. Centre the pair around y=480 with the complete bypass in view.
    im.paste(img, (0, 53))
    im.paste(INK, (0, 0, W, 174))
    im.paste(INK, (0, 792, W, H))
    header(im, t, "reference_coverage" if t < 52 else "routing_detour_prepare")
    for x, c, label in [
        (80, MINT, "USB D+"),
        (451, "#90EBED", "USB D−"),
        (850, ORANGE, "5 V power"),
        (1375, "#318C80", "Ground layer"),
    ]:
        rule(im, x, 144, x + 55, 144, c, 15)
        text(im, x + 74, 155, label, 33, PAPER, 1)
    if 47 < t < 52 or 55 < t < 58:
        start, stop, x0, x1 = (47, 52, 548, 1070) if t < 52 else (55, 58, 827, 993)
        p = smooth((t - start) / 0.45) * smooth((stop - t) / 0.3)
        for x, h in ((x0, 1), (x1, -1)):
            for y, k in ((494, 1), (646, -1)):
                rule(im, x, y, x + h * p * 38, y, PAPER, 4)
                rule(im, x, y, x, y + k * p * 38, PAPER, 4)
    if t < 49.3:
        up(im, t - 46, 80, 890, "USB needs a nearby path for current to return.", 67)
        up(im, t - 46.32, 80, 963, "The ground layer provides that path.", 53, PALE, 1)
    else:
        done = t >= 52.65
        cov = coverage("6-finished" if done else "3-stitched")
        age = t - (52.65 if done else 49.3)
        up(im, age, 78, 960, cov["USB_DP"], 143, MINT if done else ORANGE, 3)
        up(im, t - 49.3, 480, 876, "of D+ had ground beneath it.", 54)
        msg = (
            "The agent moved the 5 V line."
            if done
            else "The 5 V line cut through the ground."
        )
        if t >= 55.1:
            msg = "One short crossing remains."
            msg_age = t - 55
        else:
            msg_age = age
        up(im, msg_age - 0.12, 480, 953, msg, 45, PALE, 1)
        up(im, age, 1835, 875, "D−", 44, "#90EBED", 0, "r")
        up(im, age, 1835, 957, cov["USB_DM"], 72, "#90EBED", 3, "r")
    return im


def subtitle(im, t, at, until, words, accent="", size=74):
    p = min(t - at, until - t) * 1.35
    gap = 25 if accent else 0
    span = font(size).getlength(words) + gap + font(size).getlength(accent)
    x = (W - span) / 2
    up(im, p, x, 955, words, size)
    up(im, p - 0.09, x + font(size).getlength(words) + gap, 955, accent, size, MINT)


@cache
def vias():
    data = json.loads((R / "1-route1.json").read_text())["vias"]
    return sorted(data, key=lambda v: v["position"]["x"])


def annotate_vias(im, t, offset):
    # The fixed overhead shot has 88 degrees elevation and a 32 degree vertical FOV.
    pitch = math.radians(88)
    focal = 540 / math.tan(math.radians(16))
    count = 0
    for i, v in enumerate(vias()):
        age = t - 33.35 - i * 0.059
        if age < 0:
            continue
        count += 1
        pos = v["position"]
        dy = pos["y"] - 12.5
        k = focal / (42 * 1.5 * 1.26 + dy * math.cos(pitch) - 0.85 * math.sin(pitch))
        x = 960 + offset + (pos["x"] - 21) * k
        y = 540 - (dy * math.sin(pitch) + 0.85 * math.cos(pitch)) * k
        radius = 14 + 19 * (1 - ease(age / 0.32))
        if age < 0.5 or v["net"].startswith("I2C"):
            radius *= smooth((35.95 - t) / 0.22)
            if radius > 2:
                ImageDraw.Draw(im).circle(
                    (x, y),
                    radius,
                    outline=MINT if v["net"].startswith("I2C") else ORANGE,
                    width=3,
                )
    return count


def dimensions(im, t):
    p = min(ease((t - 73) / 0.6), smooth((75.78 - t) / 0.3))
    if p <= 0:
        return
    for sign in [-1, 1]:
        x = 1232 + sign * 492
        y = 540 + sign * 292
        rule(im, x, 896, x, 896 + 34 * p, MINT, 3)
        rule(im, x, 913, x - sign * 344 * p, 913, MINT, 3)
        rule(im, 1765, y, 1765 + 30 * p, y, MINT, 3)
        rule(im, 1780, y, 1780, y - sign * 215 * p, MINT, 3)
    age = min(t - 73.12, 75.78 - t)
    up(im, age, 1232, 934, "42 mm", 57, PAPER, 0, "m")
    up(im, age, 1780, 542, "25", 54, PAPER, 0, "m")
    up(im, age, 1780, 589, "mm", 36, PAPER, 1, "m")


def frame(t, src):
    if t < 6:
        im = plate(src, "hero")
        header(im, t, "TENDRIL   /   AGENT RUN 07")
        if t < 3:
            up(im, t + 0.08, 76, 808, "An AI agent designed", 125, PAPER, 3, speed=0.56)
            up(im, t - 0.24, 75, 949, "this circuit board.", 141, MINT, 3, speed=0.58)
        else:
            up(im, t - 3, 76, 824, "It used Foilfern’s tools.", 126, MINT, 3)
            up(im, t - 3.18, 82, 942, "An open-source PCB editor built in Rust.", 73)
    elif t < 16:
        im = brief(t)
    elif t < 32:
        im = plate(src)
        if t < 16.26:
            im.paste(INK, (0, 846, 575, 1010))
        header(
            im,
            t,
            "design_apply"
            if t < 20
            else "routing_compare"
            if t < 24
            else "routing_apply",
        )
        if t < 20:
            subtitle(
                im,
                t,
                16,
                20,
                "The agent placed 26 parts, including the",
                "STM32F042.",
                64,
            )
        elif t < 24:
            subtitle(im, t, 20, 24, "It connected them with", "copper traces.", 78)
        elif t < 28:
            subtitle(im, t, 24, 28, "Watch the I²C lines", "dive under the board.", 74)
        else:
            subtitle(
                im,
                t,
                28,
                32,
                "Each layer change needs a tiny hole",
                "called a via.",
                67,
            )
    elif t < 36:
        off = round(294 * smooth((t - 32) / 1.12))
        im = plate(src, "left", off)
        count = annotate_vias(im, t, off)
        header(im, t, "drc_run")
        up(im, t - 32.4, 78, 413, "0", 174, MINT, 3)
        up(im, t - 32.55, 84, 494, "design rule errors", 53)
        up(im, t - 33.35, 76, 702, str(count), 183, ORANGE, 3)
        up(im, t - 33.46, 84, 786, "vias", 62)
        up(im, t - 33.84, 84, 955, "I²C went underneath twice.", 61)
    elif t < 41:
        blend = smooth((t - 36) / 0.65)
        im = plate(src, "bottom", round(294 * (1 - blend)))
        if blend < 1:
            im.paste(INK, (0, 0, W, H), shade("left").point(lambda v: v * (1 - blend)))
        header(im, t, "routing_compare" if t < 38 else "routing_apply")
        if t < 38.5:
            subtitle(im, t, 36, 38.5, "The agent", "started over.", 87)
        else:
            subtitle(im, t, 38.5, 41, "17 vias", "→  9 vias", 103)
    elif t < 44:
        im = plate(src)
        header(im, t, "via_add")
        subtitle(im, t, 41, 44, "It added", "17 vias to link the ground layers.", 64)
    elif t < 46:
        im = plate(src)
        header(im, t, "reference_coverage")
        subtitle(im, t, 44, 46, "The design checks missed this.", size=83)
    elif t < 58:
        im = inspection(t)
    elif t < 72:
        im = plate(
            src,
            "bottom" if t < 61 else "none",
            fade_caption=smooth((t - 60.5) / 0.5) if t < 61 else 0,
        )
        if t < 61:
            header(im, t, "via_add" if t < 59.5 else "planes_rebuild")
            subtitle(
                im, t, 58, 61, "One more ground via brings the total to", "27.", 67
            )
        elif 69 <= t < 71:
            header(im, t, "BACK SIDE   /   1.0 mm header holes")
        elif t < 65:
            header(im, t, "board_assembly_review")
        else:
            header(im, t, "export_fabrication")
    elif t < 76:
        d = t - 72
        offset = round(272 * smooth(d / 0.95) - 126 * smooth((d - 3.75) / 1.75))
        im = plate(src, "left", offset)
        header(im, t, "ALL CONNECTIONS ROUTED")
        traces, holes = counts()[-1]
        for i, (num, kind) in enumerate(
            [
                (str(traces), "copper traces"),
                (str(holes), "vias"),
                ("0", "ERC and DRC errors"),
            ]
        ):
            up(im, d - 0.35 - i * 0.36, 80, 361 + 224 * i, num, 129, MINT, 3)
            up(im, d - 0.46 - i * 0.36, 84, 428 + 224 * i, kind, 49)
        dimensions(im, t)
    else:
        d = t - 76
        im = plate(
            src,
            "left",
            round(272 - 126 * smooth((d + 0.25) / 1.75) - 34 * smooth((d - 1.5) / 4.5)),
        )
        header(im, t, "TENDRIL   /   TWO SESSIONS   /   07 + 07B")
        up(im, d, 76, 417, "Spec in.", 133, PAPER, 3)
        up(im, d - 0.37, 73, 553, "Board out.", 133, MINT, 3)
        up(im, d - 0.87, 86, 720, "39 minutes", 58)
        up(im, d - 1.14, 86, 790, "344 tool calls", 58)
        up(im, d - 1.41, 86, 860, "No human edits", 58)
        up(im, d - 1.95, 86, 962, "github.com/okhsunrog/foilfern", 33, PALE, 2)
    for cut in [6, 16, 46, 58]:
        if abs(t - cut) < 0.23:
            x = round((t - cut) * W / 0.23)
            ImageDraw.Draw(im).rectangle((x, 0, x + W, H), fill=MINT)
    if t > 81.57 or t < 0.16:
        im = Image.blend(
            Image.new("RGB", SIZE, INK), im, smooth(min(t / 0.16, (82 - t) / 0.43))
        )
    return im


# (start, end, source start) in seconds, using half-open intervals.
CUTS = [(0, 6, 56.5), (16, 46, 0), (58, 82, 32)]
FPS = 30


def source_time(t):
    for start, end, offset in CUTS:
        if start <= t < end:
            return t - start + offset
    return None


def previews(times):
    for t in times:
        s = source_time(t)
        if s is None:
            src = None
        else:
            buf = sp.check_output(
                [
                    "ffmpeg",
                    "-loglevel",
                    "error",
                    "-ss",
                    str(s),
                    "-i",
                    str(R / "full.mp4"),
                    "-frames:v",
                    "1",
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "rgb24",
                    "-",
                ]
            )
            src = Image.frombytes("RGB", SIZE, buf)
        frame(t, src).resize((960, 540)).save(R / f"view-{t:05.1f}.png")


def render():
    readers = {
        start * FPS: ((end - start) * FPS, offset) for start, end, offset in CUTS
    }
    reader = None
    total = 82 * FPS
    for i in range(total):
        if i in readers:
            count, offset = readers[i]
            reader = sp.Popen(
                [
                    "ffmpeg",
                    "-v",
                    "error",
                    "-ss",
                    str(offset),
                    "-i",
                    str(R / "full.mp4"),
                    "-frames:v",
                    str(count),
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "rgb24",
                    "-",
                ],
                stdout=sp.PIPE,
            )
            stop = i + count
        src = None
        if reader is not None:
            src = Image.frombytes("RGB", SIZE, reader.stdout.read(W * H * 3))
            if i + 1 == stop:
                if reader.wait():
                    raise RuntimeError("Input decoding failed")
                reader = None
        sys.stdout.buffer.write(frame(i / FPS, src).tobytes())
        if i % 150 == 0:
            print(f"{i}/{total}", file=sys.stderr)


if __name__ == "__main__":
    if sys.argv[1:]:
        previews(map(float, sys.argv[1:]))
    else:
        render()
