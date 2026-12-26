//! aarch64 NEON matrix product (NEON is part of the aarch64 baseline, no runtime check needed).
//!
//! `super::gemm` checks every shape first; the functions here are `unsafe` only because of
//! raw-pointer loads and stores.

use super::{Act, Gemm};
use core::arch::aarch64::*;

#[inline(always)]
unsafe fn finish(act: Act, v: float32x4_t) -> float32x4_t {
    let zero = vdupq_n_f32(0.0);
    match act {
        Act::None => v,
        Act::Relu => vmaxq_f32(v, zero),
        Act::HardSwish => {
            let r = vaddq_f32(v, vdupq_n_f32(3.0));
            let r = vminq_f32(vmaxq_f32(r, zero), vdupq_n_f32(6.0));
            vmulq_n_f32(vmulq_f32(v, r), 1.0 / 6.0)
        }
    }
}

/// Rows `i..i + R`, columns `j..j + 4 * Q`.
#[inline(always)]
unsafe fn kernel<const R: usize, const Q: usize>(g: &Gemm, i: usize, j: usize, c: *mut f32) {
    let mut acc = [[vdupq_n_f32(0.0); Q]; R];
    for q in 0..Q {
        let b = vld1q_f32(g.bias.as_ptr().add(j + 4 * q));
        for r in 0..R {
            acc[r][q] = b;
        }
    }
    let mut a = [g.a.as_ptr(); R];
    for r in 0..R {
        a[r] = a[r].add((i + r) * g.k);
    }
    let w = g.w.as_ptr().add(j);
    let mut kk = 0;
    macro_rules! step {
        ($av:expr, $l:literal) => {{
            let wp = w.add((kk + $l) * g.n);
            for q in 0..Q {
                let wv = vld1q_f32(wp.add(4 * q));
                for r in 0..R {
                    acc[r][q] = vfmaq_laneq_f32::<$l>(acc[r][q], wv, $av[r]);
                }
            }
        }};
    }
    while kk + 4 <= g.k {
        let mut av = [vdupq_n_f32(0.0); R];
        for r in 0..R {
            av[r] = vld1q_f32(a[r].add(kk));
        }
        step!(av, 0);
        step!(av, 1);
        step!(av, 2);
        step!(av, 3);
        kk += 4;
    }
    while kk < g.k {
        let wp = w.add(kk * g.n);
        for q in 0..Q {
            let wv = vld1q_f32(wp.add(4 * q));
            for r in 0..R {
                acc[r][q] = vfmaq_n_f32(acc[r][q], wv, *a[r].add(kk));
            }
        }
        kk += 1;
    }
    for r in 0..R {
        for q in 0..Q {
            vst1q_f32(c.add((i + r) * g.n + j + 4 * q), finish(g.act, acc[r][q]));
        }
    }
}

#[inline(always)]
unsafe fn rows<const R: usize>(g: &Gemm, i: usize, c: *mut f32) {
    let mut j = 0;
    while j + 16 <= g.n {
        kernel::<R, 4>(g, i, j, c);
        j += 16;
    }
    if j < g.n {
        kernel::<R, 2>(g, i, j, c);
    }
}

/// `c` holds `m * g.n` floats and `g.n % 8 == 0`.
pub unsafe fn gemm(g: &Gemm, m: usize, c: *mut f32) {
    let mut i = 0;
    while i + 4 <= m {
        rows::<4>(g, i, c);
        i += 4;
    }
    while i < m {
        rows::<1>(g, i, c);
        i += 1;
    }
}
