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


def header(im, t, title, light=False):
    mark = logo(light)
    im.paste(mark, (80, 58), mark)
    color = INK if light else PAPER
    text(im, 144, 97, "Foilfern", 44, color)
    text(im, 1840, 94, title, 29, color, 2, "r")
    # A small travelling playhead, clear of the bottom titles.
    x = 80 + 1760 * t / 74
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


def brief(t):
    im = Image.new("RGB", SIZE, PAPER)
    if t < 8:
        d = t - 4
        up(im, d, 84, 272, "It started with just a text brief.", 74, INK)
        up(im, d - 0.23, 74, 567, "USB-C", 208, INK, 3)
        # Draw an arrow between the two interfaces.
        p = ease((d - 0.48) / 0.5)
        if p:
            x = 762 + 225 * p
            rule(im, 762, 491, x, 491, GREEN, 17)
            for sign in [-1, 1]:
                rule(im, x - 72 * p, 491 + sign * 72 * p, x, 491, GREEN, 17)
        up(im, d - 0.68, 1050, 567, "I²C", 208, INK, 3)
        up(im, d - 0.85, 1370, 567, "(Qwiic)", 112, GREEN)
        rule(im, 84, 692, 84 + 1752 * ease((d - 0.84) / 0.65), 692, "#A2B7A9")
        for j, (a, b) in enumerate(
            [
                ("MAXIMUM SIZE", "45 × 30 mm"),
                ("ELECTRICAL CHECK  /  ERC", "0 errors"),
                ("DESIGN RULES  /  DRC", "0 errors"),
            ]
        ):
            x = (86, 710, 1360)[j]
            up(im, d - 1.02 - j * 0.13, x, 784, a, 30, GREEN, 2)
            up(im, d - 1.17 - j * 0.13, x, 891, b, 76, INK)
        header(im, t, "TENDRIL   /   THE BRIEF", True)
    else:
        d = t - 8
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
        up(im, d - 0.25, 86, 596, "read by the agent.", 58, INK)
        up(im, d - 1.6, 86, 800, "It picked parts", 56, GREEN)
        up(im, d - 1.74, 86, 868, "and drew the circuit.", 56, GREEN)
        header(im, t, "TENDRIL   /   CIRCUIT DESIGN", True)
    return im


def data_trace(state):
    traces = json.loads((R / f"{state}.json").read_text())["traces"]
    return sorted(
        (
            tr["width"],
            *(tuple(tr[k]["position"][i] for i in ("x", "y")) for k in ("from", "to")),
        )
        for tr in traces
        if tr["net"] == "USB_DP"
    )


@cache
def layers():
    # Use the same physical crop and viewing direction for both ground planes.
    before, after = "3-stitched", "4-final"
    traces = data_trace(before)
    assert traces and traces == data_trace(after)
    results = []
    for state in [before, after]:
        info = json.loads((R / f"{state}.img.json").read_text())["response"][
            "structuredContent"
        ]["result"]["images"][0]
        a, b, c, d, e, f = info["mm_to_px"]
        assert [a, b, c, d, e, f] == [175, 0, 0, -175, -875, 2800]
        img = Image.open(R / f"{state}.png").convert("RGB")
        _, green, blue = img.split()
        field = Image.new("RGB", img.size, INK)
        field.paste("#14554D", mask=blue.point(lambda v: min(255, v * 255 / 48)))
        field.paste(
            ORANGE, mask=blue.point(lambda v: max(0, min(255, (v - 48) * 255 / 72)))
        )
        field.paste(
            "#97C1AC",
            mask=ImageChops.subtract(green, blue).point(lambda v: min(v * 4, 255)),
        )
        results.append(field.resize((1920, 960), Image.Resampling.LANCZOS))
    wire = Image.new("L", img.size)
    pen = ImageDraw.Draw(wire)
    for width, p, q in traces:
        coords = [(a * x + c * y + e, b * x + d * y + f) for x, y in [p, q]]
        pen.line(coords, fill=255, width=round(width * a))
        for pt in coords:
            pen.circle(pt, width * a / 2, fill=255)
    return *results, wire.resize((1920, 960), Image.Resampling.LANCZOS)


def inspection(t):
    im = Image.new("RGB", SIZE, INK)
    before, after, wire = layers()
    cut = round(W * smooth((t - 48) / 1.12))
    img = before.copy()
    if cut:
        img.paste(after.crop((0, 0, cut, 960)))
    # Keep the signal fixed in registration while the bottom layer changes.
    start = round(W * ease((t - 42) / 1.45))
    if start:
        mask = wire.crop((0, 0, start, 960))
        img.paste(MINT, (0, 0, start, 960), mask)
    if 0 < cut < W:
        rule(img, cut, 0, cut, 960, PAPER, 5)
    im.paste(img, (0, 106))
    im.paste(INK, (0, 0, W, H), shade("bottom"))
    im.paste(INK, (0, 0, W, 174))
    im.paste(INK, (0, 812, W, H))
    header(im, t, "TENDRIL   /   X-RAY VIEW")
    for x, c, caption in [
        (80, MINT, "USB data (D+)"),
        (585, ORANGE, "5 V power (VBUS)"),
        (1190, "#389585", "Ground layer"),
    ]:
        rule(im, x, 150, x + 51, 150, c, 16)
        text(im, x + 70, 161, caption, 32, PAPER, 1)
    # Signal lies at y=598. Limit the emphasis to the overlapping run.
    if 43 < t < 48:
        p = smooth((t - 43) / 0.45) * smooth((48 - t) / 0.3)
        x0, x1 = 410, 882
        for x, side in ((x0, 1), (x1, -1)):
            for y, vert in ((530, 1), (678, -1)):
                rule(im, x, y, x + side * p * 38, y, PAPER, 4)
                rule(im, x, y, x, y + vert * p * 38, PAPER, 4)
    # A pulse follows the very same trace after the replacement.
    if 50 <= t < 51.9:
        x = round(1750 * (t - 50) / 1.9)
        flash = Image.new("L", wire.size)
        for i in range(136):
            rule(flash, x + i, 0, x + i, 960, round(244 * smooth(i / 136)))
        im.paste(PAPER, (0, 106, 1920, 1066), ImageChops.multiply(wire, flash))
    if t < 45:
        up(im, t - 42, 80, 930, "The 5 V line cut a gap in the ground layer.", 75)
    else:
        done = t >= 48.55
        start = 48.55 if done else 45
        up(
            im,
            t - start,
            76,
            958,
            "84%" if done else "55%",
            159,
            MINT if done else ORANGE,
            3,
        )
        up(im, t - 45, 488, 881, "of D+ had ground beneath it.", 55)
        msg = (
            "The agent moved the power line only."
            if done
            else "The gap was right under the USB signal."
        )
        up(im, t - start - 0.15, 488, 958, msg, 52, PALE, 1)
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
        age = t - 29.35 - i * 0.059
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
            radius *= smooth((31.95 - t) / 0.22)
            if radius > 2:
                ImageDraw.Draw(im).circle(
                    (x, y),
                    radius,
                    outline=MINT if v["net"].startswith("I2C") else ORANGE,
                    width=3,
                )
    return count


def dimensions(im, t):
    p = min(ease((t - 65) / 0.6), smooth((67.78 - t) / 0.3))
    if p <= 0:
        return
    for sign in [-1, 1]:
        x = 1232 + sign * 492
        y = 540 + sign * 292
        rule(im, x, 896, x, 896 + 34 * p, MINT, 3)
        rule(im, x, 913, x - sign * 344 * p, 913, MINT, 3)
        rule(im, 1765, y, 1765 + 30 * p, y, MINT, 3)
        rule(im, 1780, y, 1780, y - sign * 215 * p, MINT, 3)
    age = min(t - 65.12, 67.78 - t)
    up(im, age, 1232, 934, "42 mm", 57, PAPER, 0, "m")
    up(im, age, 1780, 542, "25", 54, PAPER, 0, "m")
    up(im, age, 1780, 589, "mm", 36, PAPER, 1, "m")


def frame(t, src):
    if 4 <= t < 12:
        im = brief(t)
    elif 42 <= t < 52:
        im = inspection(t)
    elif t < 4:
        im = plate(src, "hero")
        header(im, t, "TENDRIL   /   USB-C TO I²C")
        up(im, t + 0.08, 76, 813, "An AI agent designed", 125, PAPER, 3, speed=0.62)
        up(im, t - 0.30, 75, 949, "this circuit board.", 141, MINT, 3, speed=0.65)
    elif t < 28:
        im = plate(src)
        if t < 12.26:
            # Hide the engine counters while their opening fade completes.
            im.paste(INK, (0, 846, 575, 1010))
        header(
            im, t, "TENDRIL   /   PLACEMENT" if t < 16 else "TENDRIL   /   FIRST ROUTE"
        )
        if t < 16:
            subtitle(
                im,
                t,
                12,
                16,
                "The agent placed 26 parts, including the",
                "STM32F042.",
                64,
            )
        elif t < 20:
            subtitle(
                im, t, 16, 20, "Then it connected the parts with", "copper traces.", 69
            )
        elif t < 24:
            subtitle(im, t, 20, 24, "Watch the I²C lines", "dive under the board.", 74)
        else:
            subtitle(
                im,
                t,
                24,
                28,
                "Each layer change needs a tiny hole",
                "called a via.",
                67,
            )
    elif t < 32:
        # Move the overhead shot into the right two thirds.
        off = round(294 * smooth((t - 28) / 1.12))
        im = plate(src, "left", off)
        count = annotate_vias(im, t, off)
        header(im, t, "TENDRIL   /   FIRST ROUTE")
        up(im, t - 28.4, 78, 413, "0", 174, MINT, 3)
        up(im, t - 28.55, 84, 494, "design rule errors", 53)
        up(im, t - 29.35, 76, 702, str(count), 183, ORANGE, 3)
        up(im, t - 29.46, 84, 786, "vias", 62)
        up(im, t - 30.05, 84, 955, "I²C went underneath twice.", 61)
    elif t < 37:
        blend = smooth((t - 32) / 0.65)
        im = plate(src, "bottom", round(294 * (1 - blend)))
        if blend < 1:
            im.paste(INK, (0, 0, W, H), shade("left").point(lambda v: v * (1 - blend)))
        header(im, t, "TENDRIL   /   SECOND ROUTE")
        if t < 34.3:
            subtitle(im, t, 32, 34.3, "The agent", "started over.", 87)
        else:
            subtitle(im, t, 34.3, 37, "17 vias", "→  9 vias", 103)
    elif t < 40:
        im = plate(src)
        header(im, t, "TENDRIL   /   GROUND CONNECTIONS")
        subtitle(im, t, 37, 40, "It added", "17 vias to link the ground layers.", 64)
    elif t < 42:
        im = plate(src)
        header(im, t, "TENDRIL   /   USB SIGNAL")
        subtitle(im, t, 40, 42, "The design checks missed this.", size=83)
    elif t < 64:
        im = plate(
            src,
            "bottom",
            fade_caption=smooth((t - 54.5) / 0.5),
        )
        header(
            im,
            t,
            "TENDRIL   /   BACK SIDE"
            if 61.25 <= t < 63.5
            else "TENDRIL   /   FINAL BOARD",
        )
        if t < 55:
            subtitle(im, t, 52, 55, "All connections routed.", size=81)
    elif t < 68:
        d = t - 64
        offset = round(272 * smooth(d / 0.95) - 126 * smooth((d - 3.75) / 1.75))
        im = plate(src, "left", offset)
        header(im, t, "TENDRIL   /   FINAL CHECKS")
        for i, (num, kind) in enumerate(
            [("205", "copper traces"), ("26", "vias"), ("0", "ERC and DRC errors")]
        ):
            up(im, d - 0.35 - i * 0.36, 80, 361 + 224 * i, num, 129, MINT, 3)
            up(im, d - 0.46 - i * 0.36, 84, 428 + 224 * i, kind, 49)
        dimensions(im, t)
    else:
        d = t - 68
        im = plate(
            src,
            "left",
            round(272 - 126 * smooth((d + 0.25) / 1.75) - 34 * smooth((d - 1.5) / 4.5)),
        )
        header(im, t, "TENDRIL   /   USB-C TO I²C")
        up(im, d, 76, 417, "Spec in.", 133, PAPER, 3)
        up(im, d - 0.37, 73, 553, "Board out.", 133, MINT, 3)
        up(im, d - 0.87, 86, 720, "27 minutes", 58)
        up(im, d - 1.14, 86, 790, "193 tool calls", 58)
        up(im, d - 1.41, 86, 860, "No human edits", 58)
        up(im, d - 1.95, 86, 962, "github.com/okhsunrog/foilfern", 33, PALE, 2)
    # A flash of the brand colour links the high-key paper to dark footage.
    for cut in [4, 12, 42, 52]:
        if abs(t - cut) < 0.23:
            x = round((t - cut) * W / 0.23)
            ImageDraw.Draw(im).rectangle((x, 0, x + W, H), fill=MINT)

    if t > 73.57 or t < 0.16:
        im = Image.blend(
            Image.new("RGB", SIZE, INK), im, smooth(min(t / 0.16, (74 - t) / 0.43))
        )
    return im


def source_time(t):
    if t < 4:
        return t + 54.5
    if t < 12 or 42 <= t < 52:
        return None
    return t - 12 if t < 42 else t - 20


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
    previous = -1
    reader = None
    for i in range(2220):
        t = i / 30
        s = source_time(t)
        src = None
        if s is not None:
            if previous != i - 1 or reader is None:
                count = {0: 120, 360: 900, 1560: 660}[i]
                reader = sp.Popen(
                    [
                        "ffmpeg",
                        "-v",
                        "error",
                        "-ss",
                        str(s),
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
            src = Image.frombytes("RGB", SIZE, reader.stdout.read(W * H * 3))
            previous = i
            if i in (119, 1259, 2219) and reader.wait():
                raise RuntimeError("Input decoding failed")
        sys.stdout.buffer.write(frame(t, src).tobytes())
        if i % 150 == 0:
            print(f"{i}/2220", file=sys.stderr)


if __name__ == "__main__":
    if sys.argv[1:]:
        previews(map(float, sys.argv[1:]))
    else:
        render()
