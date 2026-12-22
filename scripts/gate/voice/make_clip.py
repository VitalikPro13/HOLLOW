"""Makes the G4 reference clip: 25 s of synthetic speech, ours alone (no recording, no dataset).

usage: make_clip.py <out.wav> [--seconds 25] [--seed 205]

A source-filter talker: harmonics of a gliding pitch shaped by moving vowel formants,
with fricative and plosive noise, in phrases with pauses, so noise suppression keeps
it as speech. The same seed gives the same file. Output: 48 kHz float32, two identical
channels (the cable carries it into a stereo mic), active speech near -20 dBFS RMS.
"""
import argparse
import sys
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import wavio  # noqa: E402

FS = 48000
CTRL = 120  # control rate: one formant/amplitude frame per 2.5 ms
VOWELS = {  # F1..F4 in Hz (Peterson-Barney style, adult)
    'a': (730, 1090, 2440, 3400), 'e': (530, 1840, 2480, 3500), 'i': (300, 2250, 3000, 3700),
    'o': (570, 840, 2410, 3400), 'u': (320, 900, 2240, 3400), 'ae': (660, 1720, 2410, 3450),
    'er': (490, 1350, 1690, 3300), 'uh': (620, 1200, 2550, 3500),
}
BW = (80, 100, 140, 200)


def resonance(f, fc, bw):
    """Magnitude of a second-order resonator with unit gain at DC."""
    r = f / fc
    return 1.0 / np.sqrt((1 - r * r) ** 2 + (f * bw / (fc * fc)) ** 2)


def band_noise(rng, n, lo, hi):
    x = rng.standard_normal(n + 512)
    spec = np.fft.rfft(x)
    fr = np.fft.rfftfreq(len(x), 1 / FS)
    shape = np.clip((fr - lo * 0.7) / (lo * 0.3), 0, 1) * np.clip((hi * 1.3 - fr) / (hi * 0.3), 0, 1)
    y = np.fft.irfft(spec * shape, len(x))[256:256 + n]
    return y / (np.sqrt(np.mean(y * y)) + 1e-12)


def ramp(n, a, r):
    e = np.ones(n)
    a, r = min(a, n // 2), min(r, n // 2)
    if a:
        e[:a] = 0.5 - 0.5 * np.cos(np.linspace(0, np.pi, a))
    if r:
        e[-r:] = 0.5 + 0.5 * np.cos(np.linspace(0, np.pi, r))
    return e


def make(seconds, seed):
    rng = np.random.default_rng(seed)
    n = int(seconds * FS)
    f0 = np.zeros(n)          # 0 = unvoiced
    vamp = np.zeros(n)        # voiced amplitude envelope
    noise = np.zeros(n)       # consonant noise, already shaped and scaled
    fmt = np.zeros((n // CTRL + 2, 4))
    t = int(0.6 * FS)
    prev = VOWELS['uh']
    while t < n - int(1.0 * FS):
        base = rng.uniform(110, 175)
        syl = int(rng.integers(5, 12))
        for k in range(syl):
            if t >= n - int(0.8 * FS):
                break
            stress = rng.uniform(0.6, 1.0)
            # Consonant onset.
            c = rng.random()
            if c < 0.35:
                d = int(rng.uniform(0.05, 0.11) * FS)
                lo, hi = [(3500, 9000), (1800, 6000), (800, 7000)][int(rng.integers(0, 3))]
                noise[t:t + d] += 0.22 * stress * band_noise(rng, d, lo, hi) * ramp(d, 240, 480)
                t += d
            elif c < 0.6:
                t += int(rng.uniform(0.02, 0.05) * FS)  # closure
                d = int(0.03 * FS)
                noise[t:t + d] += 0.35 * stress * band_noise(rng, d, 500, 6000) * np.exp(-np.arange(d) / (0.008 * FS))
                t += d // 2
            # Vowel nucleus.
            d = int(rng.uniform(0.12, 0.28) * FS)
            if t + d >= n:
                break
            prog = (k + np.arange(d) / d) / syl
            pitch = base * (1.12 - 0.25 * prog) * (1 + 0.015 * np.sin(2 * np.pi * 5.2 * np.arange(d) / FS + rng.uniform(0, 6)))
            f0[t:t + d] = pitch
            vamp[t:t + d] = stress * ramp(d, int(0.025 * FS), int(0.05 * FS))
            tgt = VOWELS[list(VOWELS)[int(rng.integers(0, len(VOWELS)))]]
            i0, i1 = t // CTRL, (t + d) // CTRL + 1
            m = np.clip(np.linspace(0, 1, i1 - i0) / 0.4, 0, 1)[:, None]
            fmt[i0:i1] = (1 - m) * np.array(prev) + m * np.array(tgt)
            prev = tgt
            t += d
            if rng.random() < 0.15:
                t += int(rng.uniform(0.03, 0.08) * FS)  # a short break inside the phrase
        t += int(rng.uniform(0.35, 0.8) * FS)  # pause between phrases
    # Fill formant frames outside vowels with the last value so interpolation never hits 0.
    for i in range(1, len(fmt)):
        if not fmt[i].any():
            fmt[i] = fmt[i - 1]
    fmt[~fmt.any(axis=1)] = VOWELS['uh']

    # Slow random drift of pitch and level (jitter and shimmer at the syllable scale).
    drift = np.interp(np.arange(n), np.arange(0, n + FS // 50, FS // 50),
                      rng.standard_normal(n // (FS // 50) + 2)[:len(np.arange(0, n + FS // 50, FS // 50))])
    f0 = f0 * (1 + 0.008 * drift)
    voiced = f0 > 0
    phase = 2 * np.pi * np.cumsum(np.where(voiced, f0, 0)) / FS
    out = np.zeros(n)
    idx = np.nonzero(voiced)[0]
    # Chunked additive synthesis over voiced samples.
    for s in range(0, len(idx), 48000):
        ii = idx[s:s + 48000]
        p, ff = phase[ii], f0[ii]
        fr = fmt[ii // CTRL]
        acc = np.zeros(len(ii))
        kmax = int(9500 / ff.min())
        for k in range(1, kmax + 1):
            fk = k * ff
            env = np.ones(len(ii))
            for j in range(4):
                env *= resonance(fk, fr[:, j], BW[j])
            amp = env / k * (fk < 9500)
            acc += amp * np.sin(k * p)
        out[ii] = acc
    out *= vamp * (1 + 0.05 * drift)
    # Level: voiced and noise parts to a fixed ratio, then active RMS to -20 dBFS.
    vr = np.sqrt(np.mean(out[voiced] ** 2)) if voiced.any() else 1.0
    out = out / vr + noise
    frame = FS // 100
    e = np.sqrt(np.mean(out[:n // frame * frame].reshape(-1, frame) ** 2, axis=1))
    act = e > e.max() * 10 ** (-35 / 20)
    rms = np.sqrt(np.mean(e[act] ** 2))
    out *= 10 ** (-20 / 20) / rms
    peak = np.max(np.abs(out))
    if peak > 10 ** (-1 / 20):
        out *= 10 ** (-1 / 20) / peak
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('out')
    ap.add_argument('--seconds', type=float, default=25.0)
    ap.add_argument('--seed', type=int, default=205)
    a = ap.parse_args()
    x = make(a.seconds, a.seed)
    wavio.write_float(a.out, np.stack([x, x], axis=1), FS)
    print(f'wrote {a.out}: {len(x) / FS:.1f} s, peak {20 * np.log10(np.max(np.abs(x))):.1f} dBFS')


if __name__ == '__main__':
    main()
