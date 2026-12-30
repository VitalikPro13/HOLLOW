"""The background blur as it was approved by eye (issue 31, Dec 25 2026), in numpy.

This is the yardstick for the Rust code, not something that ships. `tools/make_golden.py`
turns it into the golden files. Needs numpy, scipy, pillow and ai-edge-litert, and the two
.tflite files named in convert_weights.py.
"""
import numpy as np
from ai_edge_litert.interpreter import Interpreter
from PIL import Image
from scipy import ndimage as nd

LO, HI = 0.35, 0.75
SIGMA = 0.04
SMALL = 480
DARK, DARK_END = 0.25, 0.35


def light(a):
    return a @ np.array([0.299, 0.587, 0.114], np.float32)


def resize(a, wh, how=Image.BILINEAR):
    if a.ndim == 2:
        return np.asarray(Image.fromarray(a.astype(np.float32)).resize(wh, how))
    return np.stack([resize(a[..., k], wh, how) for k in range(a.shape[2])], -1)


def brighten(x):
    """Only the model sees this. Under a mean of 0.25 it is the approved method to the letter;
    the approved one stopped there at once, this one eases out until 0.35."""
    l = light(x)
    share = float(np.clip((DARK_END - l.mean()) / (DARK_END - DARK), 0, 1))
    if share == 0:
        return x
    haze = float(np.percentile(l, 1)) * 0.9 * share
    x = np.clip((x - haze) / (1 - haze), 0, 1)
    mean = float(light(x).mean())
    gamma = np.clip(np.log(0.35) / np.log(max(mean, 1e-3)), 0.35, 1.0)
    return x ** (1 + share * (gamma - 1))


def box(a, r):
    size = (2 * r + 1, 2 * r + 1) + (1,) * (a.ndim - 2)
    return nd.uniform_filter(a, size=size, mode="nearest")


def islands(m):
    lab, n = nd.label(m > 0.4)
    if n < 2:
        return m
    area = nd.sum_labels(np.ones_like(m), lab, range(1, n + 1))
    keep = area >= 0.01 * m.size
    if not keep.any():
        keep = area == area.max()
    stays = np.isin(lab, 1 + np.nonzero(keep)[0])
    goes = nd.binary_dilation(np.isin(lab, 1 + np.nonzero(~keep)[0]), iterations=2)
    return np.where(goes & ~stays, 0, m)


def guided(i, p, r=3, eps=1e-3):
    mi, mp = box(i, r), box(p, r)
    a = (box(i * p, r) - mi * mp) / (box(i * i, r) - mi * mi + eps)
    b = mp - a * mi
    return np.clip(box(a, r) * i + box(b, r), 0, 1)


def ramp(m, lo, hi):
    t = np.clip((m - lo) / (hi - lo), 0, 1)
    return t * t * (3 - 2 * t)


class Reference:
    def __init__(self, wide, square):
        self.models = {}
        for kind, path in (("wide", wide), ("square", square)):
            self.models[kind] = Interpreter(str(path), num_threads=1)
            self.models[kind].allocate_tensors()

    def infer(self, kind, x):
        i = self.models[kind]
        i.set_tensor(i.get_input_details()[0]["index"], x[None].astype(np.float32))
        i.invoke()
        return i.get_tensor(i.get_output_details()[0]["index"])[0, ..., 0].copy()

    def mask(self, img):
        """The mask with its edge pulled onto the outline, and before that."""
        h, w = img.shape[:2]
        kind, wh = ("wide", (256, 144)) if w > h else ("square", (256, 256))
        x = resize(img, wh, Image.BOX)
        m = islands(self.infer(kind, brighten(x)))
        return guided(light(x), m), m

    def room(self, img, m):
        h, w = img.shape[:2]
        bw = SMALL if w > h else round(SMALL * w / h)
        bh = round(bw * h / w)
        c = resize(img, (bw, bh), Image.BOX)
        # Anything that may be person gives no colour to the blur.
        wt = 1 - ramp(nd.grey_dilation(resize(m, (bw, bh)), size=(5, 5)), 0.05, 0.4)
        wt = wt.astype(np.float32) + 1e-4
        sigma = SIGMA * bh
        r = max(1, round((np.sqrt(4 * sigma * sigma + 1) - 1) / 2))
        n, d = c * wt[..., None], wt
        for _ in range(3):
            n, d = box(n, r), box(d, r)
        return resize(n / d[..., None], (w, h))

    def run(self, img):
        """One still, RGB in 0..1, to the blurred picture and the share of person per point."""
        h, w = img.shape[:2]
        q, m = self.mask(img)
        a = ramp(resize(q, (w, h)), LO, HI)[..., None]
        return a * img + (1 - a) * self.room(img, m), a[..., 0]
