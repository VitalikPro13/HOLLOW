//! Portable kernels. Every body is `inline(always)` and generic over `FMA`, so `mod.rs` can
//! compile the same source once more for AVX2+FMA; on aarch64 NEON is the baseline.

use super::{Act, Gemm};
use crate::mask::{ramp, HI, LO};

/// `a * b + c`. Without the CPU instruction `mul_add` is a slow library call, hence the switch.
#[inline(always)]
pub fn madd<const FMA: bool>(a: f32, b: f32, c: f32) -> f32 {
    if FMA {
        a.mul_add(b, c)
    } else {
        a * b + c
    }
}

#[inline(always)]
pub fn act_one(act: Act, v: f32) -> f32 {
    match act {
        Act::None => v,
        Act::Relu => v.max(0.0),
        Act::HardSwish => v * (v + 3.0).max(0.0).min(6.0) * (1.0 / 6.0),
    }
}

#[inline(always)]
fn act_slice(act: Act, x: &mut [f32]) {
    match act {
        Act::None => {}
        Act::Relu => x.iter_mut().for_each(|v| *v = act_one(Act::Relu, *v)),
        Act::HardSwish => x.iter_mut().for_each(|v| *v = act_one(Act::HardSwish, *v)),
    }
}

pub fn gemm(g: &Gemm, c: &mut [f32]) {
    for (a, o) in g.a.chunks_exact(g.k).zip(c.chunks_exact_mut(g.n)) {
        o.copy_from_slice(&g.bias[..g.n]);
        for (&av, wr) in a.iter().zip(g.w.chunks_exact(g.n)) {
            for (v, &w) in o.iter_mut().zip(wr) {
                *v += av * w;
            }
        }
        act_slice(g.act, o);
    }
}

/// One depthwise layer: `x` is `[h][w][c]` followed by `c` zeros, which stand for the points
/// outside the picture (TFLite's SAME padding).
pub struct Depthwise<'a> {
    pub x: &'a [f32],
    pub h: usize,
    pub w: usize,
    pub c: usize,
    /// Kernel side, 3 or 5.
    pub side: usize,
    pub stride: usize,
    /// `[side * side][c]`.
    pub weights: &'a [f32],
    pub bias: &'a [f32],
    pub act: Act,
}

#[inline(always)]
fn dw_block<const FMA: bool, const N: usize>(
    d: &Depthwise,
    taps: &[usize],
    c0: usize,
    out: &mut [f32],
) {
    let mut acc: [f32; N] = d.bias[c0..c0 + N].try_into().unwrap();
    for (&at, w) in taps.iter().zip(d.weights.chunks_exact(d.c)) {
        let x: &[f32; N] = d.x[at + c0..at + c0 + N].try_into().unwrap();
        let w: &[f32; N] = w[c0..c0 + N].try_into().unwrap();
        for l in 0..N {
            acc[l] = madd::<FMA>(x[l], w[l], acc[l]);
        }
    }
    act_slice(d.act, &mut acc);
    out[c0..c0 + N].copy_from_slice(&acc);
}

#[inline(always)]
pub fn depthwise<const FMA: bool>(d: &Depthwise, out: &mut [f32]) {
    let (oh, ow) = (d.h.div_ceil(d.stride), d.w.div_ceil(d.stride));
    let pad = |n: usize, o: usize| ((o - 1) * d.stride + d.side).saturating_sub(n) / 2;
    let (py, px) = (pad(d.h, oh), pad(d.w, ow));
    let zeros = d.h * d.w * d.c;
    let count = d.side * d.side;
    let mut taps = [0usize; 25];
    for oy in 0..oh {
        for ox in 0..ow {
            for ky in 0..d.side {
                // A row or column above or left of the picture wraps to a huge index: outside.
                let y = (oy * d.stride + ky).wrapping_sub(py);
                for kx in 0..d.side {
                    let x = (ox * d.stride + kx).wrapping_sub(px);
                    taps[ky * d.side + kx] = if y < d.h && x < d.w {
                        (y * d.w + x) * d.c
                    } else {
                        zeros
                    };
                }
            }
            let o = &mut out[(oy * ow + ox) * d.c..][..d.c];
            let mut c0 = 0;
            while c0 + 16 <= d.c {
                dw_block::<FMA, 16>(d, &taps[..count], c0, o);
                c0 += 16;
            }
            while c0 < d.c {
                dw_block::<FMA, 8>(d, &taps[..count], c0, o);
                c0 += 8;
            }
        }
    }
}

/// Doubles `x` `[h][w][c]` in both directions, bilinear with half-pixel centres; `row` holds
/// one input row.
#[inline(always)]
pub fn double<const FMA: bool>(
    x: &[f32],
    h: usize,
    w: usize,
    c: usize,
    row: &mut [f32],
    out: &mut [f32],
) {
    let rl = w * c;
    let row = &mut row[..rl];
    for (oy, o) in out[..4 * h * rl].chunks_exact_mut(2 * rl).enumerate() {
        let near = oy / 2;
        let far = if oy % 2 == 0 {
            near.saturating_sub(1)
        } else {
            (near + 1).min(h - 1)
        };
        let (n, f) = (&x[near * rl..][..rl], &x[far * rl..][..rl]);
        for i in 0..rl {
            row[i] = madd::<FMA>(n[i], 0.75, f[i] * 0.25);
        }
        for ox in 0..2 * w {
            let near = ox / 2;
            let far = if ox % 2 == 0 {
                near.saturating_sub(1)
            } else {
                (near + 1).min(w - 1)
            };
            let (n, f) = (&row[near * c..][..c], &row[far * c..][..c]);
            for (v, (&n, &f)) in o[ox * c..][..c].iter_mut().zip(n.iter().zip(f)) {
                *v = madd::<FMA>(n, 0.75, f * 0.25);
            }
        }
    }
}

/// `out = a + (b - a) * f`.
#[inline(always)]
pub fn blend<const FMA: bool>(a: &[f32], b: &[f32], f: f32, out: &mut [f32]) {
    for ((o, &a), &b) in out.iter_mut().zip(a).zip(b) {
        *o = madd::<FMA>(b - a, f, a);
    }
}

/// The same between two rows of the camera's picture.
#[inline(always)]
pub fn blend_bytes<const FMA: bool>(a: &[u8], b: &[u8], f: f32, out: &mut [f32]) {
    for ((o, &a), &b) in out.iter_mut().zip(a).zip(b) {
        let (a, b) = (a as f32, b as f32);
        *o = madd::<FMA>(b - a, f, a);
    }
}

/// One output row: `person` is the stretched mask, `back` the stretched room.
#[inline(always)]
pub fn mix_row<const FMA: bool>(sharp: &[u8], person: &[f32], back: &[f32], out: &mut [u8]) {
    for (((o, &s), &m), &b) in out.iter_mut().zip(sharp).zip(person).zip(back) {
        let a = ramp(m, LO, HI);
        *o = madd::<FMA>(s as f32 - b, a, b + 0.5) as u8;
    }
}

/// One output row of the room alone.
#[inline(always)]
pub fn plain_row(back: &[f32], out: &mut [u8]) {
    for (o, &b) in out.iter_mut().zip(back) {
        *o = (b + 0.5) as u8;
    }
}

const LOG2E: f32 = std::f32::consts::LOG2_E;
const LN2_HI: f32 = 0.693_359_4;
const LN2_LO: f32 = -2.121_944_4e-4;
// Cephes expf minimax coefficients for e^r on |r| <= ln2/2, kept as published.
#[allow(clippy::excessive_precision)]
const EXP_P: [f32; 6] = [
    1.987_569_1e-4,
    1.398_199_9e-3,
    8.333_452e-3,
    4.166_579_6e-2,
    1.666_666_5e-1,
    5.000_000_1e-1,
];

#[inline(always)]
fn exp<const FMA: bool>(x: f32) -> f32 {
    // `clamp` keeps NaN; `max` and `min` would turn a broken point into "surely person".
    // Past 87 the result's inverse, a sigmoid, would be subnormal (see `no_dust`).
    let x = x.clamp(-87.0, 87.0);
    let n = (x * LOG2E).round_ties_even();
    let r = madd::<FMA>(n, -LN2_LO, madd::<FMA>(n, -LN2_HI, x));
    let mut p = EXP_P[0];
    for &c in &EXP_P[1..] {
        p = madd::<FMA>(p, r, c);
    }
    let e = madd::<FMA>(p * r, r, r + 1.0);
    e * f32::from_bits(((n as i32 + 127) as u32) << 23)
}

/// x <- 1 / (1 + exp(-x)).
#[inline(always)]
pub fn sigmoid<const FMA: bool>(x: &mut [f32]) {
    for v in x {
        *v = 1.0 / (1.0 + exp::<FMA>(-*v));
    }
}
