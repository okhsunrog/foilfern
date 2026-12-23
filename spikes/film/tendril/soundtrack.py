"""A 120 BPM score for the 82-second cut. Layer it with the board's event stem."""

import os
from pathlib import Path

import numpy as np
from scipy.io import wavfile
from scipy.signal import butter, fftconvolve, sosfilt

R = Path(os.environ["R"])
SR = 48000
rng = np.random.default_rng(421)
mix = np.zeros((SR * 82, 2))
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
# A rising motif opens the film, drops away during the inspection, then returns
# over the finished board. Let the trace sounds carry the tune during routing.
theme = [
    [(0, 62), (0.75, 69), (1.25, 72), (1.75, 76)],
    [(0.25, 74), (1, 69), (1.5, 65)],
    [(0, 69), (0.5, 72), (1.25, 79), (1.75, 76)],
    [(0.25, 74), (1, 67), (1.75, 64)],
]
release = [
    [46, 53, 57, 60, 62],
    [48, 55, 60, 62, 64],
    [45, 52, 55, 61, 64],
    [50, 54, 57, 62, 64],
    [50, 57, 62, 66, 69],
]
for bar in range(40):
    at = 2 * bar
    degree = (bar if at < 46 else bar - 13) % 4
    harmony = chords[degree]
    if 46 <= at < 58:
        harmony = chords[(bar - 23) % 4]
    if at >= 70:
        harmony = release[bar - 35]
    root = harmony[0] - 12
    if root < 32:
        root += 12
    driving = 12 <= at < 24 or 36 <= at < 46 or 58 <= at < 66
    swell(at, harmony[1:], 0.023 if driving else 0.034)
    if driving:
        for pos in [0, 0.75, 1.5] if bar % 2 == 0 else [0, 1, 1.625]:
            kick(at + pos, 0.36)
            bass(
                at + pos,
                root + (12 if pos == 1.625 else 0),
                0.5 if pos == 0 else 0.29,
                0.21,
            )
        for pos in (0.5, 1.5):
            rim(at + pos, 0.115)
        for k in range(8):
            tick(
                at + 0.25 * k + 0.012 * (k % 2),
                0.043 if k % 2 else 0.016,
                (-1) ** k * 0.46,
                0.11 if k % 4 == 3 else 0.048,
            )
        if bar in (7, 18, 21, 29):
            for i in range(3):
                tick(at + 1.625 + 0.125 * i, 0.032, 0.46 - i * 0.4)
    else:
        bass(at, root, 1.62, 0.16)
        if at < 76:
            kick(at, 0.21 if at < 46 else 0.155)
            tick(at + 0.51, 0.027, 0.32)
            tick(at + 1.51, 0.025, -0.32)
    if at < 6 or 58 <= at < 70:
        for j, (pos, note) in enumerate(theme[degree]):
            bell(at + pos, note, 0.097 if not j else 0.079, (-1) ** j * 0.38, 2.8)
            if 62 <= at < 70:
                bell(at + pos + 0.012, note + 12, 0.027, (-1) ** (j + 1) * 0.5, 1.65)
    elif 6 <= at < 16 or 36 <= at < 46:
        for j, step in enumerate([1, 3, 4, 2] if bar % 2 == 0 else [2, 4, 3]):
            bell(at + j * 0.5, harmony[step] + 12, 0.059, (-1) ** j * 0.4)
    elif 46 <= at < 58:
        for j in range(2 if at < 52 else 4):
            bell(
                at + 0.5 * j,
                harmony[[1, 3, 4, 2][j]] + 12,
                0.061,
                -0.5 + 0.31 * j,
                1.35,
            )
    elif 70 <= at < 76:
        for j, n in enumerate(harmony[1:]):
            bell(at + 0.25 * j, n + 12, 0.062, -0.51 + 0.3 * j, 2.6)

# Use the same timing as the picture edit. The second cue is the VBUS wipe.
# The layer movements have less high-frequency energy than the two I2C dives.
rate, fx = wavfile.read(R / "stems/effects.wav")
rate_music, music = wavfile.read(R / "stems/music.wav")
assert rate == rate_music == SR
for start, end, offset, volume in [
    (0, 30, 16, 0.71),
    (30, 31, 52, 0.49),
    (31, 32, 57, 0.69),
    (32, 56, 58, 0.69),
]:
    part = fx[start * SR : end * SR]
    time = timeline(end - start)
    gain = fade(time, 0.055) * volume
    if offset == 58:
        gain *= np.interp(time, [0, 6, 7, 14, 16], [1, 1, 0.42, 0.42, 1])
    add(mix, offset, part * gain[:, None], 1)
    # Keep the renderer's harmonic and underwater response during the run.
    if offset == 16:
        add(keys, offset, music[: len(time)] * fade(time, 0.55)[:, None], 0.53)

for cut in (3, 6, 12, 16, 24, 32, 36, 41, 46, 52.5, 57, 61, 65, 72, 76):
    sweep(cut - 0.35, 0.62, 0.039, True)
    if cut in (6, 16, 46, 57, 76):
        sweep(cut - 0.02, 0.58, 0.038, False)
for i in range(4):
    tick(6.82 + 0.34 * i, 0.073, -0.44 + i * 0.24)
for i in range(12):
    tick(12 + i * 0.072, 0.048, 0.52 - i * 0.06)
for i in range(17):
    tick(33.35 + i * 0.059, 0.04, -0.13 + i * 0.05, 0.032)
for sec, notes in [
    (32.45, [65, 69]),
    (33.5, [65, 62]),
    (40, [69, 72, 76]),
    (49.3, [67, 62]),
    (53, [65, 69, 74]),
]:
    for i, note in enumerate(notes):
        bell(sec + 0.145 * i, note, 0.089, -0.3 + i * 0.3)
for i, note in enumerate([65, 67, 69]):
    bell(72.35 + i * 0.36, note, 0.091, -0.36 + i * 0.24)
# Resolve to D major on the closing shot. Answer the first three notes
# with a descending phrase and leave space for the reverb tail.
for at, notes in [
    (76, [50, 57, 62]),
    (76.5, [66, 69, 76]),
    (79.5, [50, 57, 62, 66, 74]),
]:
    for i, n in enumerate(notes):
        bell(at + 0.052 * i, n, 0.11, -0.37 + i * 0.18, 3.5)
for at, n in [(77, 78), (77.75, 76), (78.25, 74), (78.75, 69), (79.125, 66)]:
    bell(at, n, 0.109, 0.15, 2.4)
for k in range(2):
    room = timeline(1.65)
    ir = rng.normal(size=len(room)) * np.exp(-room * 3.7) * fade(room, 0.033)
    ir /= np.linalg.norm(ir)
    mix[:, k] += fftconvolve(keys[:, k], ir)[: len(keys)] * 0.155
    mix[18000:, k] += keys[:-18000, 1 - k] * 0.119
mix += keys * duck[:, None] + drums
mix *= fade(timeline(82), 0.013)[:, None]
mix[-SR:] *= np.linspace(1, 0, SR)[:, None]
for track in (keys, drums, fx, music, mix):
    assert np.isfinite(track).all() and np.mean(track**2) > 1e-10
wavfile.write(R / "mix.wav", SR, (0.96 * np.tanh(1.55 * mix)).astype("float32"))
