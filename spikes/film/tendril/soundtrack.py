"""A 120 BPM score for the 74-second cut. Layer it with the board's event stem."""

import os
from pathlib import Path

import numpy as np
from scipy.io import wavfile
from scipy.signal import butter, fftconvolve, sosfilt

R = Path(os.environ["R"])
SR = 48000
rng = np.random.default_rng(421)
mix = np.zeros((SR * 74, 2))
keys = np.zeros_like(mix)
drums = np.zeros_like(mix)
duck = np.ones(len(mix))


def timeline(duration):
    return np.arange(round(SR * duration)) / SR


def add(track, at, wave, vol, pan=0):
    i = round(at * SR)
    n = min(len(wave), len(mix) - i)
    if n > 0:
        stereo = (
            wave[:n] if wave.ndim == 2 else wave[:n, None] * np.sqrt([1 - pan, 1 + pan])
        )
        track[i : i + n] += stereo * vol


def sine(cycles):
    return np.sin(2 * np.pi * cycles)


def hz(n):
    return 440 * 2 ** ((n - 69) / 12)


def noise(t, low, high):
    s = sosfilt(
        butter(2, [low, high], btype="bandpass", fs=SR, output="sos"),
        rng.normal(size=len(t)),
    )
    return s / s.std()


def fade(t, d):
    return np.minimum(np.clip(t / d, 0, 1), np.clip((t[-1] - t) / d, 0, 1))


def bell(at, n, vol, pan=0, length=1.7):
    t = timeline(length)
    f = hz(n)
    mod = 0.17 * np.exp(-t * 14) * sine(f * 2.002 * t)
    a = (
        sine(f * t + mod)
        + 0.38 * sine(f * 1.002 * t)
        + 0.22 * sine(f * 3 * t) * np.exp(-t * 7)
    )
    add(keys, at, a * np.exp(-t * 6 / length) * fade(t, 0.009), vol, pan)


def sweep(at, duration, vol, up):
    t = timeline(duration)
    env = np.sin(np.pi * t / duration) ** 2
    high = noise(t, 2300, 8500)
    low = noise(t, 130, 900)
    p = t / duration
    if not up:
        p = 1 - p
    a = (low * (1 - p) + 0.27 * high * p) * env
    add(mix, at, np.stack([a * (1.2 - p), np.roll(a, 374) * (0.2 + p)], axis=-1), vol)


def bass(at, n, dur, vol):
    t = timeline(dur)
    phase = t * hz(n)
    a = sine(phase) + 0.32 * sine(phase * 2) + 0.14 * sine(phase * 3)
    add(keys, at, np.tanh(1.2 * a) * np.exp(-t * 1.6) * fade(t, 0.017), vol)


def kick(at, gain):
    t = timeline(0.46)
    a = sine(53 * t + 2.76 * (1 - np.exp(-t * 59))) * np.exp(-t * 10)
    add(drums, at, a * fade(t, 0.002), gain)
    i = round(at * SR)
    duck[i : i + len(t)] *= 1 - 0.56 * np.exp(-t * 9) * fade(t, 0.002)


def rim(at, gain):
    t = timeline(0.23)
    a = (
        noise(t, 1200, 6900) * 0.54 + sine(t * 185) * 0.62 + sine(t * 381) * 0.32
    ) * np.exp(-t * 24)
    add(drums, at, a * fade(t, 0.002), gain, 0.09)
    for shift in [0.009, 0.018]:
        add(drums, at + shift, a * fade(t, 0.002), gain * 0.39, -0.26)


def tick(at, gain, pan, length=0.058):
    t = timeline(length)
    add(
        drums,
        at,
        noise(t, 5700, 13100) * np.exp(-t * 6 / length) * fade(t, 0.001),
        gain,
        pan,
    )


def swell(at, notes, level):
    t = timeline(2.69)
    env = np.minimum(1, t / 0.28) * np.minimum(1, (t[-1] - t) / 0.73)
    for k, n in enumerate(notes):
        f = hz(n)
        a = (
            sine(t * f + 0.032 * sine(t * 2.4))
            + 0.42 * sine(t * f * 1.004)
            + 0.23 * sine(t * f * 2)
        )
        add(keys, at, a * env, level, (-1) ** k * 0.63)


# Match the D minor, B flat, F, C cycle of the pitched trace events.
chords = [
    [50, 53, 57, 60, 64],
    [46, 53, 57, 60, 62],
    [41, 48, 53, 57, 60],
    [48, 55, 60, 62, 64],
]
for bar in range(37):
    at = 2 * bar
    harmony = chords[((bar - 6) if bar < 21 else (bar - 10)) % 4]
    if 42 <= at < 52:
        harmony = chords[(bar - 21) % 4]
    if at >= 68:
        harmony = [50, 54, 57, 62, 64]
    root = harmony[0] - 12
    if root < 32:
        root += 12
    lead = at < 12 or 32 <= at < 42 or 52 <= at < 72
    quiet = 20 <= at < 32 or 42 <= at < 52
    if at >= 72:
        continue
    swell(at, harmony[1:], 0.024 if quiet else 0.039)
    if not quiet and at < 68:
        for pos in [0, 0.75, 1.5] if bar % 2 == 0 else [0, 1, 1.625]:
            kick(at + pos, 0.39 if at >= 8 else 0.29)
            bass(
                at + pos,
                root + (12 if pos == 1.625 else 0),
                0.51 if pos == 0 else 0.31,
                0.23,
            )
        for pos in [0.5, 1.5]:
            if at >= 4:
                rim(at + pos, 0.127)
        for k in range(8):
            if at < 4 and not k % 2:
                continue
            tick(
                at + 0.25 * k + 0.013 * (k % 2),
                0.051 if k % 2 else 0.018,
                (-1) ** k * 0.48,
                0.12 if k % 4 == 3 else 0.048,
            )
        if bar in (5, 15, 17, 29):
            for i in range(3):
                tick(at + 1.625 + 0.125 * i, 0.04, 0.45 - i * 0.4)
    else:
        bass(at, root, 1.45, 0.18)
        if 20 <= at < 28 or 42 <= at < 52:
            kick(at, 0.19)
            tick(at + 0.51, 0.032, 0.31)
            tick(at + 1.51, 0.032, -0.31)
    if lead:
        for j, (pos, step) in enumerate(
            [(0, 2), (0.375, 4), (0.75, 3), (1.25, 1), (1.75, 2)]
        ):
            if (bar % 2 and j in (1, 3)) or (at >= 68 and j > 1):
                continue
            bell(
                at + pos,
                harmony[step] + 12,
                0.071 if j < 3 else 0.049,
                (-1) ** j * 0.44,
            )
    elif 42 <= at < 52:
        for j in range(4):
            bell(at + j * 0.5, harmony[1 + j % 3] + 12, 0.05, j * 0.25 - 0.35, 0.82)
    elif at in (28, 30):
        bell(at + 0.5, harmony[2] + 12, 0.12, -0.12)

# Keep the actual landing, via and fly-through sounds in sync across the inserts.
rate, fx = wavfile.read(R / "stems/effects.wav")
assert rate == SR
for start, end, offset in [(0, 30, 12), (30, 32, 48), (32, 54, 52)]:
    part = fx[start * SR : end * SR]
    add(mix, offset, part * fade(timeline(end - start), 0.055)[:, None], 0.75)

for cut in [4, 8, 12, 20, 28, 32, 37, 40, 42, 48.5, 52, 55, 58, 64, 68]:
    sweep(cut - 0.38, 0.65, 0.072, True)
    if cut in (4, 12, 42, 52, 68):
        sweep(cut - 0.04, 0.65, 0.07, False)
for i in range(9):
    tick(4.22 + i * 0.102, 0.083, -0.56 + 0.12 * i)
for i in range(12):
    tick(8 + i * 0.072, 0.054, 0.52 - i * 0.06)
for i in range(17):
    tick(29.35 + i * 0.059, 0.041, -0.13 + 0.05 * i, 0.032)
for i in range(3):
    bell(64.35 + i * 0.36, [69, 72, 76][i], 0.095, -0.36 + i * 0.24)
for i, n in enumerate([50, 57, 62, 66, 69, 76]):
    bell(68 + 0.069 * i, n, 0.097, -0.44 + i * 0.17, 3.6)
for i, n in enumerate([69, 66, 62]):
    bell(71 + i * 0.31, n, 0.085, -0.24 + i * 0.3, 2.3)
for sec in (45, 49):
    for i, n in enumerate([64, 57] if sec == 45 else [62, 69, 74]):
        bell(sec + i * 0.16, n, 0.105, -0.3 + i * 0.3)

for k in range(2):
    room = timeline(1.4)
    ir = rng.normal(size=len(room)) * np.exp(-room * 4.1) * fade(room, 0.033)
    ir /= np.linalg.norm(ir)
    mix[:, k] += fftconvolve(keys[:, k], ir)[: len(keys)] * 0.135
    mix[18000:, k] += keys[:-18000, 1 - k] * 0.105
mix += keys * duck[:, None] + drums
mix *= fade(timeline(74), 0.013)[:, None]
mix[-SR:] *= np.linspace(1, 0, SR)[:, None]
wavfile.write(R / "mix.wav", SR, (0.96 * np.tanh(1.46 * mix)).astype("float32"))
