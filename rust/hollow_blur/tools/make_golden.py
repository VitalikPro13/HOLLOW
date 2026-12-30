#!/usr/bin/env python3
"""Write the golden files `tests/golden.rs` compares with.

Usage:
    python make_golden.py <selfie_segmenter_landscape.tflite> <selfie_segmenter.tflite> <out_dir>

The pictures are drawn (a figure in front of a pattern), the same integers here and in
`tests/common/mod.rs`; each file carries a hash of them, so a drift shows as such.

model_wide.bin, model_square.bin: per picture u32 FNV-1a of its RGB bytes, then TFLite's mask
    at x = 3 * i + y % 3 of every row, as u16 = value * 65535.
look.bin: per picture u32 FNV-1a of its I420 bytes, then the approved method's Y at every
    eighth point (x, y = 8 * i + 4), then U and V at every eighth of theirs.
"""
import struct
import sys
from pathlib import Path

import numpy as np

from reference import Reference

# (centre, zoom, pattern, brightness): the first two in thousandths, the last of 256.
FIGURES = [(500, 1000, 0, 256), (350, 900, 1, 256), (650, 1100, 2, 256), (500, 1000, 1, 60)]
# (width, height, figure)
LOOKS = [(1920, 1080, 0), (720, 1280, 1), (1280, 720, 3), (640, 480, 2)]

# (colour, x sign, x, y, half width, half height), thousandths of the figure's height.
PARTS = [
    ((60, 40, 30), 1, 0, 300, 155, 200),
    ((40, 70, 140), 1, 0, 1050, 400, 420),
    ((190, 146, 119), 1, 0, 560, 65, 120),
    ((224, 172, 140), 1, 0, 350, 120, 165),
    ((245, 245, 245), 1, 48, 330, 22, 11),
    ((245, 245, 245), -1, 48, 330, 22, 11),
    ((50, 35, 25), 1, 48, 330, 10, 10),
    ((50, 35, 25), -1, 48, 330, 10, 10),
    ((60, 40, 30), 1, 48, 295, 30, 6),
    ((60, 40, 30), -1, 48, 295, 30, 6),
    ((197, 151, 123), 1, 0, 385, 13, 22),
    ((170, 80, 80), 1, 0, 440, 40, 11),
    ((60, 40, 30), 1, 0, 215, 125, 55),
]


def mix(x, y):
    v = ((x * 73856093) ^ (y * 19349663)) & 0xFFFFFFFF
    v = (v * 2654435761) & 0xFFFFFFFF
    return (v ^ (v >> 15)) & 0xFFFFFFFF


def pattern(kind, s, xx, yy):
    if kind == 0:
        cell = max(1, s // 16)
        on = (xx // cell + yy // cell) % 2
        return np.where(on[..., None] == 1, (200, 196, 188), (150, 146, 140))
    cell = max(1, s // 24)
    v = mix(xx // cell, yy // (6 * cell)) if kind == 1 else mix(xx // cell, yy // cell)
    return np.stack([40 + (v & 127), 40 + ((v >> 7) & 127), 40 + ((v >> 14) & 127)], -1)


def draw(w, h, figure):
    centre, zoom, kind, bright = FIGURES[figure]
    s = min(h, w * 6 // 5) * zoom // 1000
    yy, xx = np.mgrid[0:h, 0:w].astype(np.int64)
    im = pattern(kind, s, xx, yy).astype(np.int64)
    for colour, sign, px, py, a, b in PARTS:
        cx, cy = w * centre // 1000 + sign * (s * px // 1000), h - s + s * py // 1000
        a, b = max(1, s * a // 1000), max(1, s * b // 1000)
        dx, dy = xx - cx, yy - cy
        im[dx * dx * b * b + dy * dy * a * a < a * a * b * b] = colour
    return im * bright // 256


def i420(im):
    r, g, b = im[..., 0], im[..., 1], im[..., 2]
    y = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16
    r, g, b = r[::2, ::2], g[::2, ::2], b[::2, ::2]
    u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128
    v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128
    return [p.astype(np.uint8) for p in (y, u, v)]


def to_rgb(planes):
    y, u, v = [p.astype(np.float32) for p in planes]
    h, w = y.shape
    u, v = [p.repeat(2, 0).repeat(2, 1)[:h, :w] for p in (u, v)]
    y, u, v = (y - 16) / 219, (u - 128) / 224, (v - 128) / 224
    rgb = [y + 1.402 * v, y - 0.344136 * u - 0.714136 * v, y + 1.772 * u]
    return np.clip(np.stack(rgb, -1), 0, 1).astype(np.float32)


def to_yuv(rgb):
    y = rgb @ np.array([0.299, 0.587, 0.114])
    u, v = (rgb[..., 2] - y) / 1.772, (rgb[..., 0] - y) / 1.402
    h, w = y.shape

    def half(p):
        p = np.pad(p, ((0, h % 2), (0, w % 2)), mode="edge")
        return (p[::2, ::2] + p[1::2, ::2] + p[::2, 1::2] + p[1::2, 1::2]) / 4

    out = (y * 219 + 16, half(u) * 224 + 128, half(v) * 224 + 128)
    return [np.clip(p + 0.5, 0, 255).astype(np.uint8) for p in out]


def fnv(b):
    h = 0x811C9DC5
    for v in b:
        h = ((h ^ v) * 0x01000193) & 0xFFFFFFFF
    return h


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    ref, out = Reference(sys.argv[1], sys.argv[2]), Path(sys.argv[3])
    for kind, w, h in (("wide", 256, 144), ("square", 256, 256)):
        blob = b""
        for k in range(len(FIGURES)):
            im = draw(w, h, k).astype(np.uint8)
            m = ref.infer(kind, im.astype(np.float32) / 255)
            some = np.stack([m[y, y % 3:y % 3 + 253:3] for y in range(h)])
            assert some.shape == (h, 85)
            blob += struct.pack("<I", fnv(im.tobytes()))
            blob += np.round(some * 65535).astype("<u2").tobytes()
            print(kind, k, "person", round(float((m > 0.5).mean()), 3))
        (out / f"model_{kind}.bin").write_bytes(blob)
    blob = b""
    for w, h, k in LOOKS:
        planes = i420(draw(w, h, k))
        blob += struct.pack("<I", fnv(b"".join(p.tobytes() for p in planes)))
        for p in to_yuv(ref.run(to_rgb(planes))[0]):
            blob += p[4::8, 4::8].tobytes()
    (out / "look.bin").write_bytes(blob)


if __name__ == "__main__":
    main()
