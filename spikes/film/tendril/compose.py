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
FORMAT = os.environ.get("FORMAT", "wide")
LANGUAGE = os.environ.get("LANGUAGE", "en")
if FORMAT not in ("wide", "tall") or LANGUAGE not in ("en", "ru"):
    raise ValueError("Expected wide/tall and en/ru")
TALL = FORMAT == "tall"
W, H = SIZE = (1080, 1920) if TALL else (1920, 1080)
SOURCE = R / f"{FORMAT}.mp4"


def tr(en, ru):
    return ru if LANGUAGE == "ru" else en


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


@cache
def fit(string, size, width, face=0):
    while size > 12 and font(size, face).getlength(string) > width:
        size -= 1
    return size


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


# Run 7 through batch 020, then the two review sessions.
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
    (50, 1885),
    (52, 2330),
    (57, 2760),
    (59, 2830),
    (72, 2899),
]


@cache
def counts():
    return json.loads((R / "counts.json").read_text())


def header(im, t, title, light=False):
    mark = logo(light)
    x = 60 if TALL else 80
    y = 123 if TALL else 97
    im.paste(mark, (x, y - 39), mark)
    color = INK if light else PAPER
    accent = GREEN if light else MINT
    text(im, x + 64, y, "Foilfern", 44, color)
    if 12 <= t < 76:
        sec = round(np.interp(t, *zip(*CLOCK)))
        run = "07C" if t >= 52 else "07B" if t >= 46 else "07"
        tool_y = 207 if TALL else 94
        text(im, 60 if TALL else 370, tool_y, run, 33, accent, 2)
        text(
            im,
            138 if TALL else 454,
            tool_y,
            "/  " + title,
            fit(title, 32, 790, 2),
            color,
            2,
        )
        text(im, W - x, y, f"{sec // 60:02d}:{sec % 60:02d}", 42, accent, 2, "r")
        text(im, W - x - 159, y - 3, tr("ELAPSED", "ВРЕМЯ"), 27, color, 2, "r")
        if 20 <= t < 46 and not 32 <= t < 36:
            n, v = counts()[round((t - 16) * 30)]
            readout = tr(f"{n} traces   {v} vias", f"дорожки {n}   переходы {v}")
            text(
                im,
                60 if TALL else 1460,
                271 if TALL else 94,
                readout,
                32,
                color,
                2,
                "l" if TALL else "r",
            )
    else:
        text(im, W - x, y - 3, title, fit(title, 30, W - x - 350, 2), color, 2, "r")
    bottom = 1776 if TALL else 1022
    rule(im, x, bottom, W - x, bottom, "#C3CDC1" if light else "#38504A", 2)
    rule(im, x, bottom, x + (W - 2 * x) * t / 82, bottom, accent, 4)


@cache
def shade(side):
    y, x = np.ogrid[:H, :W]

    def ramp(v):
        s = v.clip(0, 1)
        return s * s * (3 - 2 * s)

    if TALL:
        a = ramp((464 - y) / 210)
        end = ramp((y - 1190) / 350) if side != "none" else ramp((y - 1450) / 325)
        return Image.fromarray((255 * np.maximum(a, end)).astype("uint8")).resize(SIZE)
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
        base.paste(im, (0, offset) if TALL else (offset, 0))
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
    src = (R / "sheet.svg").read_text()
    if LANGUAGE == "ru":
        # Localise the presentation copy of the sheet, preserving pin names and geometry.
        for original, translation in [
            ("SWD debug (ST Nucleo CN4 order)", "Отладка SWD (ST Nucleo CN4)"),
            ("I2C connector (Qwiic / STEMMA QT)", "Разъём I2C (Qwiic / STEMMA QT)"),
            ("Hold BOOT, tap RESET: USB DFU.", "USB DFU — зажать BOOT и нажать RESET."),
            (
                "USB 2.0 FS device. 5.1k Rd on each CC pin: sink, default current.",
                "USB 2.0 FS. На CC по 5,1 кОм. Питание от USB.",
            ),
            (
                "600 mA LDO. EN tied to VBUS, always on.",
                "LDO 600 мА. EN на VBUS, всегда включён.",
            ),
            ("Tendril: USB to I2C adapter", "Tendril — адаптер USB–I2C"),
            ("BOOT0 / user button", "Кнопка BOOT0"),
            ("NRST has an internal pull-up.", "У NRST есть внутренняя подтяжка."),
            ("USB clock: internal HSI48, trimmed", "Частота USB от HSI48,"),
            ("by CRS from USB SOF. No crystal.", "коррекция по SOF без кварца."),
            ("D+ pull-up and series termination", "Подтяжка D+ и резисторы"),
            ("are inside the MCU.", "встроены в МК."),
            ("USB-C input and ESD protection", "Вход USB-C и защита от статики"),
            ("3.3 V regulator and power LED", "Стабилизатор 3,3 В и индикатор"),
            ("5 and 6 are shell tabs.", "5 и 6 — корпус."),
            (
                "D+ and D- run through U2: 1-6 and 3-4 are joined inside. C10: at U2 pin 5.",
                "D+ и D− идут через U2. Пары 1–6 и 3–4 соединены внутри. C10 у вывода 5.",
            ),
            (
                "Later PB8 reads the button (active high).",
                "Затем PB8 читает кнопку (активная 1).",
            ),
            ("Microcontroller", "Микроконтроллер"),
            ("Reset", "Сброс"),
        ]:
            src = src.replace(original, translation)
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
def requirements():
    # Time in the six-second shot, literal text, and a short persistent label.
    return [
        (
            0.53,
            tr("Power and data from USB-C", "Питание и данные от USB-C"),
            tr("USB-C power + data", "Питание и данные USB-C"),
        ),
        (
            1.43,
            tr("Microcontroller with hardware USB", "Микроконтроллер с аппаратным USB"),
            tr("MCU with USB", "МК с USB"),
        ),
        (
            2.52,
            tr("I2C connector in Qwiic", "Разъём I2C в формате Qwiic"),
            "I²C / Qwiic",
        ),
        (
            3.53,
            tr(
                "Two layers, no larger than 45 × 30 mm",
                "Два слоя, не больше 45 × 30 мм",
            ),
            tr("2 layers · 45 × 30 mm max", "2 слоя · до 45 × 30 мм"),
        ),
        (
            4.7,
            tr("ERC and DRC without errors", "ERC и DRC без ошибок"),
            tr("ERC + DRC · 0 errors", "0 ошибок ERC и DRC"),
        ),
    ]


def paragraphs(source):
    """Join Markdown soft line breaks, preserving every heading and list item."""
    blocks = []
    continuation = False
    for raw in source.splitlines():
        line = raw.strip()
        if not line:
            continuation = False
        elif line.startswith(("# ", "## ", "- ")) or not continuation:
            blocks.append(line)
            continuation = True
        else:
            blocks[-1] += " " + line
    return blocks


@cache
def spec_page(width, height):
    source = (R / f"spec-{LANGUAGE}.md").read_text()
    rows = []
    markers = [[] for _ in requirements()]
    y = 14
    for block in paragraphs(source):
        tag, _, body = block.partition(" ")
        if tag not in ("#", "##", "-"):
            tag, body = "", block
        size = {"#": 44, "##": 39}.get(tag, 37 if TALL else 31)
        face = 3 if tag.startswith("#") else 1
        left = 46 if tag == "-" else 14
        style = font(size, face)
        line_height = round(size * 1.36)
        y += 22 if tag.startswith("#") else 11
        words = body.split()
        lines = []
        for word in words:
            if not lines or style.getlength(lines[-1] + " " + word) > width - left - 20:
                lines.append(word)
            else:
                lines[-1] += " " + word
        offset = 0
        for line in lines:
            y += line_height
            rows.append((left, y, line, size, face, tag == "-" and offset == 0))
            for i, (_, phrase, _) in enumerate(requirements()):
                start = body.find(phrase)
                if start < 0:
                    continue
                lo = max(0, start - offset)
                hi = min(len(line), start + len(phrase) - offset)
                if lo < hi:
                    x0 = left + style.getlength(line[:lo])
                    x1 = left + style.getlength(line[:hi])
                    markers[i].append((round(x0 - 5), y - size, round(x1 + 5), y + 9))
            offset += len(line) + 1
        y += 5
    if not all(markers):
        raise ValueError("A highlighted requirement is missing from SPEC.md")
    # Draw the lettering once so the highlights grow behind the original words.
    ink = Image.new("L", (width, max(y + 58, height)), 0)
    for x, base, line, size, face, bullet in rows:
        text(ink, x, base, line, size, 255 if face == 3 else 203, face)
        if bullet:
            ImageDraw.Draw(ink).circle((19, base - size * 0.34), 5, fill=210)
    return ink, markers


def spec_scroll(im, d):
    left, top, w, h = (60, 286, 934, 831) if TALL else (80, 231, 1062, 737)
    page, marks = spec_page(w, h)
    # Each stop holds the passage still as the marker passes over it.
    limit = page.height - h
    scroll = 0.0
    for i, ((at, _, _), rects) in enumerate(zip(requirements(), marks)):
        centre = (rects[0][1] + rects[-1][3]) / 2
        target = min(limit, max(0, centre - h * 0.53))
        if i == 0:
            target = 0
        if i == len(marks) - 1:
            target = limit
        scroll += (target - scroll) * smooth((d - at + 0.54) / 0.54)
    scroll = round(scroll)
    panel = Image.new("RGB", (w, h), PAPER)
    for (at, _, _), rects in zip(requirements(), marks):
        phase = clamp((d - at) / 0.39)
        for j, (x0, y0, x1, y1) in enumerate(rects):
            u = ease(phase * len(rects) - j)
            if u > 0:
                panel.paste(
                    MINT, (x0, y0 - scroll, round(x0 + (x1 - x0) * u), y1 - scroll)
                )
    panel.paste(INK, (0, 0, w, h), page.crop((0, scroll, w, scroll + h)))
    # Fade clipped lines into the page at both edges.
    ramp = np.arange(h)
    alpha = np.minimum(
        ramp / (min(scroll, 45) + 1), (h - ramp) / (min(limit - scroll, 54) + 1)
    )
    mask = Image.fromarray((255 * alpha.clip(0, 1)).astype("uint8")[:, None]).resize(
        (w, h)
    )
    im.paste(panel, (left, top), mask)
    # Folded page icon, filename and scroll thumb.
    x, y = left + 10, top - 58
    pen = ImageDraw.Draw(im)
    pen.line(
        [(x, y), (x, y - 43), (x + 21, y - 43), (x + 34, y - 30), (x + 34, y), (x, y)],
        fill=GREEN,
        width=4,
    )
    pen.line(
        [(x + 20, y - 42), (x + 20, y - 29), (x + 33, y - 29)], fill=GREEN, width=3
    )
    text(im, x + 58, y, "SPEC.md", 47, GREEN, 2)
    rule(im, left, top - 24, left + w, top - 24, "#B9C9BE", 2)
    rule(im, left + w + 10, top, left + w + 10, top + h, "#D3DBD0", 5)
    thumb = round(h * h / page.height)
    pos = top + round(h * scroll / page.height)
    rule(im, left + w + 10, pos, left + w + 10, pos + thumb, GREEN, 7)

    x, base, width = (62, 1213, 950) if TALL else (1228, 255, 612)
    text(im, x, base, tr("Requirements", "Требования"), 60 if TALL else 65, INK, 3)
    pitch = 96 if TALL else 134
    size = min(
        fit(label, 51 if TALL else 50, width - 88) for _, _, label in requirements()
    )
    for i, (at, _, label) in enumerate(requirements()):
        age = d - at - 0.1
        y = base + pitch * (i + 1)
        rule(im, x, y - pitch * 0.65, x + width, y - pitch * 0.65, "#C3CEC3")
        text(im, x, y, f"{i + 1:02}", 32, GREEN if age > 0 else "#90A59A", 2)
        up(im, age, x + 80, y, label, size, GREEN if i != 4 else INK)
        if 0 < age < 0.7:
            rule(
                im, x, y + 12, x + 40 * math.sin(math.pi * age / 0.7), y + 12, GREEN, 4
            )


def brief(t):
    im = Image.new("RGB", SIZE, PAPER)
    if t < 12:
        header(im, t, tr("TENDRIL   /   THE BRIEF", "TENDRIL   /   ЗАДАНИЕ"), True)
        spec_scroll(im, t - 6)
    else:
        d = t - 12
        header(im, t, "parts_acquire" if d < 2 else "schematic_compose", True)
        art = schematic()
        zoom = 1 - smooth((d - 0.12) / 2.7)
        width = (1010 if TALL else 1150) * (1 + 1.14 * zoom + 0.05 * (4 - d))
        k = art.width / width
        x, y, w, h = (36, 610, 1008, 806) if TALL else (706, 135, 1144, 838)
        cx = art.width * (0.5 + 0.24 * zoom)
        cy = art.height * (0.5 - 0.19 * zoom)
        crop = art.transform(
            (w, h),
            Image.Transform.AFFINE,
            (k, 0, cx - w * k / 2, 0, k, cy - h * k / 2),
            Image.Resampling.BILINEAR,
            fillcolor=PAPER,
        )
        shown = round(w * ease(d / 0.68))
        if shown:
            im.paste(crop.crop((w - shown, 0, w, h)), (x + w - shown, y))
        n = str(round(143 * ease(d / 0.96)))
        if TALL:
            up(im, d, 54, 498, n, 181, GREEN, 3)
            up(im, d - 0.14, 440, 413, tr("datasheet pages", "страницы"), 55, INK)
            up(im, d - 0.25, 440, 484, tr("processed", "документации"), 55, INK)
            up(
                im,
                d - 1.4,
                58,
                1530,
                tr("The agent chose parts", "Агент выбрал детали"),
                72,
                GREEN,
            )
            up(
                im,
                d - 1.56,
                58,
                1620,
                tr("and drew the circuit.", "и начертил схему."),
                72,
                GREEN,
            )
        else:
            up(im, d, 78, 435, n, 222, GREEN, 3)
            up(im, d - 0.16, 86, 528, tr("datasheet pages", "страницы"), 58, INK)
            up(im, d - 0.25, 86, 596, tr("processed.", "документации"), 58, INK)
            up(
                im,
                d - 1.6,
                86,
                800,
                tr("It picked parts", "Агент выбрал детали"),
                54,
                GREEN,
            )
            up(
                im,
                d - 1.74,
                86,
                868,
                tr("and drew the circuit.", "и начертил схему."),
                54,
                GREEN,
            )
    return im


@cache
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


BEFORE = "3-stitched"
FINAL = "7-usb"
SIGNALS = ("USB_DP", "USB_DM")
CYAN = "#90EBED"


def nets(state, net):
    if state == BEFORE:
        return [net]
    return [net, net.replace("USB_", "USB_CONN_")]


@cache
def coverage(state):
    info = json.loads((R / f"{state}.coverage.json").read_text())
    data = info["response"]["structuredContent"]["result"]["coverage"]["nets"]
    values = {n["net"]: n for n in data}

    def share(net):
        pieces = [values[name] for name in nets(state, net)]
        total = sum(n["checked_mm"] for n in pieces)
        covered = sum(n["checked_mm"] * n["covered_fraction"] for n in pieces)
        return f"{covered / total:.0%}"

    return tuple(map(share, SIGNALS))


def oriented(img):
    # In portrait the USB connector is at the top, the MCU at the bottom.
    if TALL:
        img = img.crop((432, 0, 2896, 1552)).transpose(Image.Transpose.ROTATE_270)
        size = (680, 1080)
    else:
        size = (1800, 900)
    return img.resize(size, Image.Resampling.LANCZOS)


@cache
def layers(state):
    info = json.loads((R / f"{state}.img.json").read_text())["response"][
        "structuredContent"
    ]["result"]["images"][0]
    matrix = info["mm_to_px"]
    if matrix != [160, 0, 0, -160, -320, 2720] or info["mirrored"]:
        raise ValueError("Unexpected bottom copper crop")
    img = Image.open(R / f"{state}.png").convert("RGB")
    _, green, blue = img.split()
    field = Image.new("RGB", img.size, INK)
    field.paste("#14554D", mask=blue.point(lambda v: min(255, v * 255 / 48)))
    conductor = blue.point(lambda v: max(0, min(255, (v - 48) * 255 / 72)))
    field.paste("#4C6666", mask=conductor)
    power = trace_mask(data_trace(state, "VBUS", "bot_cu"), img.size, matrix)
    field.paste(ORANGE, mask=ImageChops.multiply(conductor, power))
    field.paste(
        "#97C1AC",
        mask=ImageChops.subtract(green, blue).point(lambda v: min(v * 4, 255)),
    )
    if state == FINAL:
        # The new feed runs on top, in the space freed between U2's pins.
        field.paste(
            ORANGE, mask=trace_mask(data_trace(state, "VBUS"), img.size, matrix)
        )
    signals = []
    for net in SIGNALS:
        paths = [
            segment for name in nets(state, net) for segment in data_trace(state, name)
        ]
        signals.append(trace_mask(paths, img.size, matrix))
    if state == FINAL:
        # The dashed links represent the internal connections in DS4260 fig. 17.
        board = json.loads((R / f"{state}.json").read_text())
        pads = next(d["pads"] for d in board["devices"] if d["designator"] == "U2")
        a, _, _, d, e, f = matrix
        for net, mask in zip(SIGNALS, signals):
            pts = [
                (a * p["position"]["x"] + e, d * p["position"]["y"] + f)
                for p in pads
                if p["net"] in nets(state, net)
            ]
            (x, y), (x2, y2) = sorted(pts)
            pen = ImageDraw.Draw(mask)
            for u, v in pts:
                pen.circle((u, v), 27, fill=255)
            for i in range(1, 8):
                start, stop = (i - 0.22) / 8, (i + 0.22) / 8
                pen.line(
                    (
                        x + (x2 - x) * start,
                        y + (y2 - y) * start,
                        x + (x2 - x) * stop,
                        y + (y2 - y) * stop,
                    ),
                    fill=255,
                    width=19,
                )
    return [oriented(im) for im in (field, *signals)]


def xray_art(t):
    before, after = layers(BEFORE), layers(FINAL)
    w, h = before[0].size
    cut = round((h if TALL else w) * smooth((t - 51.4) / 1.25))

    def region(n):
        return (0, 0, w, n) if TALL else (0, 0, n, h)

    def transition(i):
        im = before[i].copy()
        if cut:
            im.paste(after[i].crop(region(cut)))
        return im

    out = transition(0)
    length = h if TALL else w
    for i, c in enumerate((MINT, CYAN), 1):
        mask = transition(i)
        end = round(length * ease((t - 46 - (i - 1) * 0.22) / 1.35))
        if end:
            box = region(end)
            out.paste(c, box, mask.crop(box))
        if 53 < t < 56.8:
            fade = Image.new("L", out.size)
            pos = round(length * (t - 53) / 3.8)
            for j in range(92):
                v = round(245 * smooth(j / 92))
                if TALL:
                    rule(fade, 0, pos + j, w, pos + j, v)
                else:
                    rule(fade, pos + j, 0, pos + j, h, v)
            out.paste(PAPER, mask=ImageChops.multiply(mask, fade))
    if 0 < cut < length:
        if TALL:
            rule(out, 0, cut, w, cut, PAPER, 5)
        else:
            rule(out, cut, 0, cut, h, PAPER, 5)
    # Bracket the original D+ gap, then the two internal chip links.
    if 47 < t < 51.4 or 52.7 < t < 56.9:
        begin, end, box = (
            (47, 51.4, (7.55, 11.05, 13.18, 12.36))
            if t < 51.4
            else (52.7, 56.9, (11.25, 11.05, 14.58, 13.95))
        )
        p = smooth((t - begin) / 0.38) * smooth((end - t) / 0.3)
        x0, y0, x1, y1 = box
        if TALL:
            x0, y0, x1, y1 = (
                (y0 - 7.3) * 680 / 9.7,
                (x0 - 4.7) * 1080 / 15.4,
                (y1 - 7.3) * 680 / 9.7,
                (x1 - 4.7) * 1080 / 15.4,
            )
        else:
            x0, y0, x1, y1 = (
                (x0 - 2) * 90,
                (17 - y1) * 90,
                (x1 - 2) * 90,
                (17 - y0) * 90,
            )
        for x, dx in [(x0, 1), (x1, -1)]:
            for y, dy in [(y0, 1), (y1, -1)]:
                rule(out, x, y, x + dx * p * 26, y, PAPER, 4)
                rule(out, x, y, x, y + dy * p * 26, PAPER, 4)
    return out


def inspection(t):
    im = Image.new("RGB", SIZE, INK)
    art = xray_art(t)
    if TALL:
        im.paste(art, (200, 343))
    else:
        im.paste(art.crop((0, 53, 1800, 691)), (60, 168))
    tool = (
        "reference_coverage"
        if t < 51.4
        else "docs_query"
        if t < 54.3
        else "routing_apply"
    )
    header(im, t, tool)
    for i, (color, label) in enumerate(
        [
            (MINT, "USB D+"),
            (CYAN, "USB D−"),
            (ORANGE, tr("5 V power", "Питание 5 В")),
            ("#389884", tr("Ground layer", "Земля")),
        ]
    ):
        x = [60, 284, 517, 824][i] if TALL else [80, 451, 850, 1375][i]
        y = 276 if TALL else 137
        rule(im, x, y, x + (36 if TALL else 51), y, color, 14)
        text(im, x + (47 if TALL else 70), y + 10, label, 29 if TALL else 33, PAPER, 1)
    if t < 49.2:
        lines = tr(
            (
                "USB needs a nearby path for current to return.",
                "The ground layer provides that path.",
            ),
            (
                "Току USB нужен короткий обратный путь.",
                "Он проходит по слою земли под дорожками.",
            ),
        )
        if TALL:
            lines = tr(
                ("USB needs a return path.", "The ground layer provides it."),
                ("Обратный ток USB идёт", "по земле под дорожками."),
            )
        for i, line in enumerate(lines):
            up(
                im,
                t - 46 - i * 0.2,
                60 if TALL else 80,
                (1541 if TALL else 894) + i * (84 if TALL else 74),
                line,
                fit(line, 68 if not i else 54, W - 140),
                PALE if i else PAPER,
            )
    else:
        done = t >= 52.08
        age = t - (52.08 if done else 49.2)
        plus, minus = coverage(FINAL if done else BEFORE)
        if TALL:
            for i, (net, value, color) in enumerate(
                [("D+", plus, MINT if done else ORANGE), ("D−", minus, CYAN)]
            ):
                x = 63 if not i else 580
                up(im, age, x, 1550, net, 53, color)
                up(im, age, x + 102, 1550, value, 98, color, 3)
            msg = tr("Ground under each USB line", "Земля под линиями USB")
            up(im, t - 49.2, 60, 1628, msg, 52)
        else:
            up(
                im,
                age,
                72,
                959,
                plus,
                fit(plus, 143, 355, 3),
                MINT if done else ORANGE,
                3,
            )
            up(
                im,
                t - 49.2,
                460,
                883,
                tr("of D+ had ground beneath it.", "длины D+ над слоем земли"),
                54,
            )
            up(im, age, 1835, 875, "D−", 44, CYAN, 0, "r")
            up(im, age, 1835, 957, minus, 72, CYAN, 3, "r")
        if t < 52.08:
            msg = tr(
                "The 5 V line cut through the ground.",
                "Дорожка 5 В разрезала слой земли.",
            )
        elif t < 54.45:
            msg = tr(
                "USB runs through the protection chip.",
                "Линии USB идут через микросхему защиты.",
            )
        else:
            msg = tr(
                "The 5 V trace now fits between its pins.",
                "Дорожка 5 В проходит между выводами.",
            )
            age = t - 54.45
        up(
            im,
            age - 0.05,
            60 if TALL else 460,
            1706 if TALL else 955,
            msg,
            fit(msg, 48, 945 if TALL else 1060, 1),
            PALE,
            1,
        )
    return im


def subtitle(im, t, at, until, words, accent="", size=74):
    p = min(t - at, until - t) * 1.35
    if TALL:
        for i, line in enumerate([words, accent]):
            if not line:
                continue
            sz = fit(line, min(size + 4, 96), 930)
            up(
                im,
                p - i * 0.11,
                W / 2,
                1490 + (i * 101 if accent else 55),
                line,
                sz,
                MINT if i else PAPER,
                0,
                "m",
            )
        return
    gap = 25 if accent else 0
    size = fit(words + ("  " + accent if accent else ""), size, 1730)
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
    focal = (H / 2) / math.tan(math.radians(16))
    count = 0
    for i, v in enumerate(vias()):
        age = t - 33.35 - i * 0.059
        if age < 0:
            continue
        count += 1
        pos = v["position"]
        dy = pos["y"] - 12.5
        distance = 42 * (3.5 * 1.06 if TALL else 1.5 * 1.26)
        k = focal / (distance + dy * math.cos(pitch) - 0.85 * math.sin(pitch))
        x = W / 2 + (0 if TALL else offset) + (pos["x"] - 21) * k
        y = (
            H / 2
            + (offset if TALL else 0)
            - (dy * math.sin(pitch) + 0.85 * math.cos(pitch)) * k
        )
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
    if TALL:
        # Top-down projection in the portrait take, board centre at y=780.
        for sign in [-1, 1]:
            x = 540 + sign * 444
            rule(im, x, 1100, x, 1100 + 32 * p, MINT, 3)
            rule(im, x, 1116, x - sign * 248 * p, 1116, MINT, 3)
        up(
            im,
            min(t - 73.12, 75.78 - t),
            540,
            1134,
            tr("42 × 25 mm", "42 × 25 мм"),
            53,
            PAPER,
            0,
            "m",
        )
        return
    for sign in [-1, 1]:
        x = 1232 + sign * 492
        y = 540 + sign * 292
        rule(im, x, 896, x, 896 + 34 * p, MINT, 3)
        rule(im, x, 913, x - sign * 344 * p, 913, MINT, 3)
        rule(im, 1765, y, 1765 + 30 * p, y, MINT, 3)
        rule(im, 1780, y, 1780, y - sign * 215 * p, MINT, 3)
    age = min(t - 73.12, 75.78 - t)
    up(im, age, 1232, 934, tr("42 mm", "42 мм"), 57, PAPER, 0, "m")
    up(im, age, 1780, 542, "25", 54, PAPER, 0, "m")
    up(im, age, 1780, 589, tr("mm", "мм"), 36, PAPER, 1, "m")


def intro(im, t):
    header(im, t, tr("TENDRIL   /   AGENT RUN 07", "TENDRIL   /   ЗАПУСК 07"))
    if t < 3:
        first, second = tr(
            ("An AI agent designed", "this circuit board."),
            ("Эту плату разработал", "ИИ-агент."),
        )
        x = 60 if TALL else 76
        up(
            im,
            t + 0.08,
            x,
            1442 if TALL else 808,
            first,
            fit(first, 125, W - 2 * x, 3),
            PAPER,
            3,
            speed=0.56,
        )
        up(
            im,
            t - 0.24,
            x,
            1585 if TALL else 949,
            second,
            fit(second, 139, W - 2 * x, 3),
            MINT,
            3,
            speed=0.58,
        )
    else:
        line = tr("It used Foilfern’s tools.", "Он работал в Foilfern.")
        x = 60 if TALL else 76
        up(
            im,
            t - 3,
            x,
            1420 if TALL else 824,
            line,
            fit(line, 126, W - 2 * x, 3),
            MINT,
            3,
        )
        lines = tr(
            ["An open-source PCB editor", "built in Rust."],
            ["Редактор печатных плат на Rust", "с открытым кодом."],
        )
        if not TALL:
            lines = [" ".join(lines)]
        for i, phrase in enumerate(lines):
            up(
                im,
                t - 3.18 - i * 0.08,
                x,
                1525 + 74 * i if TALL else 942,
                phrase,
                fit(phrase, 73, W - 2 * x),
            )


def results(im, t):
    d = t - 72
    header(im, t, tr("ALL CONNECTIONS ROUTED", "ВСЕ СОЕДИНЕНИЯ РАЗВЕДЕНЫ"))
    traces, holes = counts()[-1]
    items = [
        (str(traces), tr("copper traces", "дорожек")),
        (str(holes), tr("vias", "переходов")),
        ("0", tr("ERC and DRC errors", "ошибок ERC и DRC")),
    ]
    for i, (num, kind) in enumerate(items):
        if TALL:
            up(im, d - 0.35 - i * 0.36, 80, 1332 + 126 * i, num, 104, MINT, 3)
            up(im, d - 0.46 - i * 0.36, 334, 1321 + 126 * i, kind, fit(kind, 55, 660))
        else:
            up(im, d - 0.35 - i * 0.36, 80, 361 + 224 * i, num, 129, MINT, 3)
            up(im, d - 0.46 - i * 0.36, 84, 428 + 224 * i, kind, fit(kind, 49, 575))
    dimensions(im, t)


def close(im, t):
    d = t - 76
    header(im, t, tr("TENDRIL   /   THREE SESSIONS", "TENDRIL   /   ТРИ СЕССИИ"))
    a, b = tr(("Spec in.", "Board out."), ("ТЗ на входе.", "Плата на выходе."))
    sz = fit(b, 119 if TALL else 133, 952 if TALL else 660, 3)
    x = 62 if TALL else 76
    up(im, d, x, 315 if TALL else 417, a, sz, PAPER, 3)
    up(im, d - 0.37, x, 438 if TALL else 553, b, sz, MINT, 3)
    lines = tr(
        ["48 minutes", "451 tool calls", "No manual PCB edits"],
        ["48 минут", "451 вызов инструментов", "Без ручных правок платы"],
    )
    size = fit(lines[-1], 64 if TALL else 58, 936 if TALL else 655)
    for i, line in enumerate(lines):
        up(
            im,
            d - 0.87 - 0.27 * i,
            x,
            1350 + 91 * i if TALL else 715 + 75 * i,
            line,
            size,
        )
    up(
        im,
        d - 1.95,
        x,
        1680 if TALL else 962,
        "github.com/okhsunrog/foilfern",
        40 if TALL else 33,
        PALE,
        2,
    )


def frame(t, src):
    if t < 6:
        im = plate(src, "hero", -130 if TALL else 0)
        intro(im, t)
    elif t < 16:
        im = brief(t)
    elif t < 32:
        im = plate(src)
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
                *tr(
                    ("The agent placed 26 parts,", "including the STM32F042."),
                    ("Агент разместил 26 деталей,", "включая STM32F042."),
                ),
                64,
            )
        elif t < 24:
            subtitle(
                im,
                t,
                20,
                24,
                *tr(
                    ("It connected them with", "copper traces."),
                    ("Затем соединил их", "медными дорожками."),
                ),
                76,
            )
        elif t < 28:
            subtitle(
                im,
                t,
                24,
                28,
                *tr(
                    ("The I²C lines", "dive under the board."),
                    ("Линии I²C уходят", "на обратную сторону."),
                ),
                74,
            )
        else:
            subtitle(
                im,
                t,
                28,
                32,
                *tr(
                    ("Each layer change needs", "a tiny hole called a via."),
                    ("Слои соединяются через", "переходные отверстия."),
                ),
                69,
            )
    elif t < 36:
        off = round((-86 if TALL else 294) * smooth((t - 32) / 1.12))
        im = plate(src, "left", off)
        count = annotate_vias(im, t, off)
        header(im, t, "drc_run")
        if TALL:
            for i, (value, caption, c) in enumerate(
                [
                    ("0", tr("design rule errors", "ошибок DRC"), MINT),
                    (str(count), tr("vias", "переходов"), ORANGE),
                ]
            ):
                x = 66 + i * 513
                up(im, t - 32.4 - i * 0.95, x, 477, value, 140, c, 3)
                up(im, t - 32.5 - i * 0.95, x, 542, caption, fit(caption, 49, 460))
            a, b = tr(
                ("I²C went underneath", "twice."),
                ("Обе линии I²C", "уходили на нижний слой."),
            )
            subtitle(im, t, 33.6, 36, a, b, 72)
        else:
            up(im, t - 32.4, 78, 413, "0", 174, MINT, 3)
            up(im, t - 32.55, 84, 494, tr("design rule errors", "ошибок DRC"), 53)
            up(im, t - 33.35, 76, 702, str(count), 183, ORANGE, 3)
            up(im, t - 33.46, 84, 786, tr("vias", "переходов"), 62)
            up(
                im,
                t - 33.84,
                84,
                955,
                tr(
                    "I²C went underneath twice.",
                    "Обе линии I²C уходили на нижний слой.",
                ),
                61,
            )
    elif t < 41:
        blend = smooth((t - 36) / 0.65)
        im = plate(src, "bottom", round((-86 if TALL else 294) * (1 - blend)))
        if blend < 1 and not TALL:
            im.paste(INK, (0, 0, W, H), shade("left").point(lambda v: v * (1 - blend)))
        header(im, t, "routing_compare" if t < 38 else "routing_apply")
        if t < 38.5:
            subtitle(
                im,
                t,
                36,
                38.5,
                *tr(
                    ("The agent", "started over."),
                    ("Агент начал", "трассировку заново."),
                ),
                85,
            )
        elif TALL:
            subtitle(
                im, t, 38.5, 41, tr("Fewer vias", "Меньше переходов"), "17  →  9", 94
            )
        else:
            subtitle(
                im,
                t,
                38.5,
                41,
                *tr(("17 vias", "→  9 vias"), ("17 переходов", "→  9")),
                100,
            )
    elif t < 44:
        im = plate(src)
        header(im, t, "via_add")
        subtitle(
            im,
            t,
            41,
            44,
            *tr(
                ("17 more vias", "tie the ground layers together."),
                ("Ещё 17 переходов", "соединили слои земли."),
            ),
            65,
        )
    elif t < 46:
        im = plate(src)
        header(im, t, "reference_coverage")
        subtitle(
            im,
            t,
            44,
            46,
            *tr(
                ("The design checks", "missed this."),
                ("Проверка правил", "этого не заметила."),
            ),
            80,
        )
    elif t < 57:
        im = inspection(t)
    elif t < 72:
        im = plate(
            src,
            "bottom" if t < 61 else "none",
            fade_caption=smooth((t - 60.5) / 0.5) if t < 61 else 0,
        )
        if t < 61:
            header(im, t, "device_place" if t < 59.5 else "planes_rebuild")
            subtitle(
                im,
                t,
                57,
                61,
                *tr(
                    ("The agent added", "a 100 nF capacitor at pin 5."),
                    ("У вывода 5 появился", "конденсатор на 100 нФ."),
                ),
                68,
            )
        elif 69 <= t < 71:
            header(
                im,
                t,
                tr(
                    "BACK SIDE   /   1.0 mm header holes",
                    "ОБОРОТ   /   Отверстия разъёма 1,0 мм",
                ),
            )
        elif t < 65:
            header(im, t, "board_assembly_review")
        else:
            header(im, t, "export_fabrication")
    elif t < 76:
        d = t - 72
        offset = (
            round(-180 * smooth(d / 0.85) + 90 * smooth((d - 3.75) / 1.75))
            if TALL
            else round(272 * smooth(d / 0.95) - 126 * smooth((d - 3.75) / 1.75))
        )
        im = plate(src, "left", offset)
        results(im, t)
    else:
        d = t - 76
        move = smooth((d + 0.25) / 1.75)
        offset = (
            round(-180 + 90 * move)
            if TALL
            else round(272 - 126 * move - 34 * smooth((d - 1.5) / 4.5))
        )
        im = plate(src, "left", offset)
        close(im, t)
    for cut in [6, 16, 46, 57]:
        if abs(t - cut) < 0.23:
            x = round((t - cut) * W / 0.23)
            ImageDraw.Draw(im).rectangle((x, 0, x + W, H), fill=MINT)
    if t > 81.57 or t < 0.16:
        im = Image.blend(
            Image.new("RGB", SIZE, INK), im, smooth(min(t / 0.16, (82 - t) / 0.43))
        )
    return im


# (start, end, source start) in seconds, using half-open intervals.
CUTS = [(0, 6, 56.5), (16, 46, 0), (57, 82, 31)]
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
                    "-threads",
                    "2",
                    "-filter_threads",
                    "1",
                    "-loglevel",
                    "error",
                    "-ss",
                    str(s),
                    "-i",
                    str(SOURCE),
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
        frame(t, src).resize((540, 960) if TALL else (960, 540)).save(
            R / f"{FORMAT}-{LANGUAGE}-{t:05.1f}.png"
        )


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
                    "-threads",
                    "2",
                    "-filter_threads",
                    "1",
                    "-v",
                    "error",
                    "-ss",
                    str(offset),
                    "-i",
                    str(SOURCE),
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
