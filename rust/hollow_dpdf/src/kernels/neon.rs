//! aarch64 NEON kernels (NEON is part of the aarch64 baseline, no runtime check needed).
//!
//! Callers guarantee every slice covers the shape (see `Gemm::run`); the functions here are
//! `unsafe` only because of raw-pointer loads and stores.

use super::generic::{EXP_HI, EXP_LO, EXP_P, LN2_HI, LN2_LO, LOG2E, TANH_P};
use super::{generic, Gemm};
use core::arch::aarch64::*;

#[inline(always)]
unsafe fn init(p: &Gemm, c: *const f32, j: usize) -> float32x4_t {
    let mut v = if p.accumulate {
        vld1q_f32(c)
    } else {
        vdupq_n_f32(0.0)
    };
    if let Some(b) = p.bias {
        v = vaddq_f32(v, vld1q_f32(b.as_ptr().add(j)));
    }
    v
}

#[inline(always)]
unsafe fn finish(p: &Gemm, c: *mut f32, v: float32x4_t) {
    let v = if p.relu {
        vmaxq_f32(v, vdupq_n_f32(0.0))
    } else {
        v
    };
    vst1q_f32(c, v);
}

/// Rows `i..i+4`, columns `j..j+16`.
#[inline(always)]
unsafe fn kernel_4x16(p: &Gemm, i: usize, j: usize, c: *mut f32, ldc: usize) {
    let mut acc = [[vdupq_n_f32(0.0); 4]; 4];
    for r in 0..4 {
        for q in 0..4 {
            acc[r][q] = init(p, c.add((i + r) * ldc + j + 4 * q), j + 4 * q);
        }
    }
    let a = [0, 1, 2, 3].map(|r| p.a.as_ptr().add((i + r) * p.lda));
    let b = p.b.as_ptr().add(j);
    let ldb = p.ldb;
    let mut kk = 0;
    macro_rules! step {
        ($av:expr, $l:literal) => {{
            let bp = b.add((kk + $l) * ldb);
            let bv = [
                vld1q_f32(bp),
                vld1q_f32(bp.add(4)),
                vld1q_f32(bp.add(8)),
                vld1q_f32(bp.add(12)),
            ];
            for r in 0..4 {
                for q in 0..4 {
                    acc[r][q] = vfmaq_laneq_f32::<$l>(acc[r][q], bv[q], $av[r]);
                }
            }
        }};
    }
    while kk + 4 <= p.k {
        let av = [
            vld1q_f32(a[0].add(kk)),
            vld1q_f32(a[1].add(kk)),
            vld1q_f32(a[2].add(kk)),
            vld1q_f32(a[3].add(kk)),
        ];
        step!(av, 0);
        step!(av, 1);
        step!(av, 2);
        step!(av, 3);
        kk += 4;
    }
    while kk < p.k {
        let bp = b.add(kk * ldb);
        let bv = [
            vld1q_f32(bp),
            vld1q_f32(bp.add(4)),
            vld1q_f32(bp.add(8)),
            vld1q_f32(bp.add(12)),
        ];
        for r in 0..4 {
            let s = *a[r].add(kk);
            for q in 0..4 {
                acc[r][q] = vfmaq_n_f32(acc[r][q], bv[q], s);
            }
        }
        kk += 1;
    }
    for r in 0..4 {
        for q in 0..4 {
            finish(p, c.add((i + r) * ldc + j + 4 * q), acc[r][q]);
        }
    }
}

/// Row `i`, columns `j0..n`.
#[inline(always)]
unsafe fn row(p: &Gemm, i: usize, j0: usize, c: *mut f32, ldc: usize) {
    let a = p.a.as_ptr().add(i * p.lda);
    let cr = c.add(i * ldc);
    let (n, k, ldb) = (p.n, p.k, p.ldb);
    let mut j = j0;
    while j + 64 <= n {
        let mut acc = [vdupq_n_f32(0.0); 16];
        for (q, v) in acc.iter_mut().enumerate() {
            *v = init(p, cr.add(j + 4 * q), j + 4 * q);
        }
        let b = p.b.as_ptr().add(j);
        for kk in 0..k {
            let s = vld1q_dup_f32(a.add(kk));
            let bp = b.add(kk * ldb);
            for (q, v) in acc.iter_mut().enumerate() {
                *v = vfmaq_f32(*v, vld1q_f32(bp.add(4 * q)), s);
            }
        }
        for (q, v) in acc.iter().enumerate() {
            finish(p, cr.add(j + 4 * q), *v);
        }
        j += 64;
    }
    // Narrow blocks: two accumulator sets over even and odd k to hide FMA latency.
    while j + 16 <= n {
        let mut e = [vdupq_n_f32(0.0); 4];
        let mut o = [vdupq_n_f32(0.0); 4];
        for (q, v) in e.iter_mut().enumerate() {
            *v = init(p, cr.add(j + 4 * q), j + 4 * q);
        }
        let b = p.b.as_ptr().add(j);
        let mut kk = 0;
        while kk + 2 <= k {
            let s0 = vld1q_dup_f32(a.add(kk));
            let s1 = vld1q_dup_f32(a.add(kk + 1));
            let b0 = b.add(kk * ldb);
            let b1 = b.add((kk + 1) * ldb);
            for q in 0..4 {
                e[q] = vfmaq_f32(e[q], vld1q_f32(b0.add(4 * q)), s0);
                o[q] = vfmaq_f32(o[q], vld1q_f32(b1.add(4 * q)), s1);
            }
            kk += 2;
        }
        if kk < k {
            let s0 = vld1q_dup_f32(a.add(kk));
            let b0 = b.add(kk * ldb);
            for q in 0..4 {
                e[q] = vfmaq_f32(e[q], vld1q_f32(b0.add(4 * q)), s0);
            }
        }
        for q in 0..4 {
            finish(p, cr.add(j + 4 * q), vaddq_f32(e[q], o[q]));
        }
        j += 16;
    }
    while j + 4 <= n {
        let mut v = init(p, cr.add(j), j);
        let b = p.b.as_ptr().add(j);
        for kk in 0..k {
            v = vfmaq_f32(v, vld1q_f32(b.add(kk * ldb)), vld1q_dup_f32(a.add(kk)));
        }
        finish(p, cr.add(j), v);
        j += 4;
    }
    while j < n {
        let mut s = if p.accumulate { *cr.add(j) } else { 0.0 };
        if let Some(b) = p.bias {
            s += b[j];
        }
        for kk in 0..k {
            s += *a.add(kk) * *p.b.as_ptr().add(kk * ldb + j);
        }
        *cr.add(j) = if p.relu { s.max(0.0) } else { s };
        j += 1;
    }
}

pub unsafe fn gemm(p: &Gemm, c: &mut [f32], ldc: usize) {
    let cp = c.as_mut_ptr();
    let n16 = p.n / 16 * 16;
    let mut i = 0;
    while i + 4 <= p.m {
        let mut j = 0;
        while j < n16 {
            kernel_4x16(p, i, j, cp, ldc);
            j += 16;
        }
        if n16 < p.n {
            for r in 0..4 {
                row(p, i + r, n16, cp, ldc);
            }
        }
        i += 4;
    }
    while i < p.m {
        row(p, i, 0, cp, ldc);
        i += 1;
    }
}

#[inline(always)]
unsafe fn exp4(x: float32x4_t) -> float32x4_t {
    let x = vminq_f32(vmaxq_f32(x, vdupq_n_f32(EXP_LO)), vdupq_n_f32(EXP_HI));
    let n = vrndnq_f32(vmulq_f32(x, vdupq_n_f32(LOG2E)));
    let r = vfmsq_f32(vfmsq_f32(x, n, vdupq_n_f32(LN2_HI)), n, vdupq_n_f32(LN2_LO));
    let mut poly = vdupq_n_f32(EXP_P[0]);
    for &cf in &EXP_P[1..] {
        poly = vfmaq_f32(vdupq_n_f32(cf), poly, r);
    }
    let e = vfmaq_f32(vaddq_f32(r, vdupq_n_f32(1.0)), poly, vmulq_f32(r, r));
    let scale = vreinterpretq_f32_s32(vshlq_n_s32::<23>(vaddq_s32(
        vcvtq_s32_f32(n),
        vdupq_n_s32(127),
    )));
    vmulq_f32(e, scale)
}

#[inline(always)]
unsafe fn sigmoid4(v: float32x4_t) -> float32x4_t {
    let one = vdupq_n_f32(1.0);
    vdivq_f32(one, vaddq_f32(one, exp4(vnegq_f32(v))))
}

#[inline(always)]
unsafe fn tanh4(v: float32x4_t) -> float32x4_t {
    let one = vdupq_n_f32(1.0);
    let two = vdupq_n_f32(2.0);
    let a = vabsq_f32(v);
    let z = vmulq_f32(v, v);
    let mut poly = vdupq_n_f32(TANH_P[0]);
    for &cf in &TANH_P[1..] {
        poly = vfmaq_f32(vdupq_n_f32(cf), poly, z);
    }
    let small = vfmaq_f32(v, vmulq_f32(poly, z), v);
    let t = vsubq_f32(one, vdivq_f32(two, vaddq_f32(exp4(vmulq_f32(two, a)), one)));
    let large = vbslq_f32(vdupq_n_u32(0x8000_0000), v, t);
    vbslq_f32(vcltq_f32(a, vdupq_n_f32(0.625)), small, large)
}

pub unsafe fn sigmoid(x: &mut [f32]) {
    let mut ch = x.chunks_exact_mut(4);
    for c in &mut ch {
        vst1q_f32(c.as_mut_ptr(), sigmoid4(vld1q_f32(c.as_ptr())));
    }
    generic::sigmoid(ch.into_remainder());
}

pub unsafe fn tanh(x: &mut [f32]) {
    let mut ch = x.chunks_exact_mut(4);
    for c in &mut ch {
        vst1q_f32(c.as_mut_ptr(), tanh4(vld1q_f32(c.as_ptr())));
    }
    generic::tanh(ch.into_remainder());
}

/// One 64-unit GRU step: `gi` (192) = x W_ih + b_ih, `w` = W_hh `[64][192]`, `b` = b_hh.
pub unsafe fn gru64_step(gi: *const f32, w: *const f32, b: *const f32, h: &mut [f32; 64]) {
    let mut gh = [vdupq_n_f32(0.0); 48];
    let hp = h.as_ptr();
    // 32 columns at a time with even and odd k in separate accumulators: chains of 32 FMAs
    // keep all four FMA pipes busy on this latency-bound recurrence.
    for blk in 0..6 {
        let mut e = [vdupq_n_f32(0.0); 8];
        let mut o = [vdupq_n_f32(0.0); 8];
        for (q, v) in e.iter_mut().enumerate() {
            *v = vld1q_f32(b.add(blk * 32 + 4 * q));
        }
        let wb = w.add(blk * 32);
        let mut k = 0;
        while k < 64 {
            let se = vld1q_dup_f32(hp.add(k));
            let so = vld1q_dup_f32(hp.add(k + 1));
            let we = wb.add(k * 192);
            let wo = wb.add((k + 1) * 192);
            for q in 0..8 {
                e[q] = vfmaq_f32(e[q], vld1q_f32(we.add(4 * q)), se);
                o[q] = vfmaq_f32(o[q], vld1q_f32(wo.add(4 * q)), so);
            }
            k += 2;
        }
        for q in 0..8 {
            gh[blk * 8 + q] = vaddq_f32(e[q], o[q]);
        }
    }
    gru64_gates(gi, &gh, h);
}

/// GRU gates for 64 units from `gi` (192 floats) and `gh` = h W_hh + b_hh (48 vectors).
#[inline(always)]
pub unsafe fn gru64_gates(gi: *const f32, gh: &[float32x4_t; 48], h: &mut [f32; 64]) {
    let hm = h.as_mut_ptr();
    for q in 0..16 {
        let r = sigmoid4(vaddq_f32(gh[q], vld1q_f32(gi.add(4 * q))));
        let z = sigmoid4(vaddq_f32(gh[16 + q], vld1q_f32(gi.add(64 + 4 * q))));
        let n = tanh4(vfmaq_f32(vld1q_f32(gi.add(128 + 4 * q)), gh[32 + q], r));
        let hv = vld1q_f32(hm.add(4 * q));
        vst1q_f32(hm.add(4 * q), vfmaq_f32(n, vsubq_f32(hv, n), z));
    }
}

/// Widens the low four halves to f32 (FCVTL is base ARMv8, no FP16 extension needed).
#[inline(always)]
unsafe fn cvt_lo(h: uint16x8_t) -> float32x4_t {
    let r: float32x4_t;
    // SAFETY: register-only conversion, no memory or flags touched.
    core::arch::asm!("fcvtl {r:v}.4s, {h:v}.4h", r = lateout(vreg) r, h = in(vreg) h, options(pure, nomem, nostack, preserves_flags));
    r
}

/// Widens the high four halves to f32.
#[inline(always)]
unsafe fn cvt_hi(h: uint16x8_t) -> float32x4_t {
    let r: float32x4_t;
    // SAFETY: register-only conversion, no memory or flags touched.
    core::arch::asm!("fcvtl2 {r:v}.4s, {h:v}.8h", r = lateout(vreg) r, h = in(vreg) h, options(pure, nomem, nostack, preserves_flags));
    r
}

/// `out[n] = bias[n] + sum_k x[k] * w[k][n]` with `w` stored as f16, f32 math; `n % 32 == 0`.
pub unsafe fn matvec_f16w(
    x: *const f32,
    w: *const u16,
    k: usize,
    n: usize,
    bias: *const f32,
    out: *mut f32,
) {
    let mut j = 0;
    while j < n {
        let mut acc = [vdupq_n_f32(0.0); 8];
        let mut acc2 = [vdupq_n_f32(0.0); 8];
        for (q, v) in acc.iter_mut().enumerate() {
            *v = vld1q_f32(bias.add(j + 4 * q));
        }
        let mut kk = 0;
        while kk + 2 <= k {
            let s0 = vld1q_dup_f32(x.add(kk));
            let s1 = vld1q_dup_f32(x.add(kk + 1));
            let w0 = w.add(kk * n + j);
            let w1 = w.add((kk + 1) * n + j);
            for q in 0..4 {
                let h0 = vld1q_u16(w0.add(8 * q));
                let h1 = vld1q_u16(w1.add(8 * q));
                acc[2 * q] = vfmaq_f32(acc[2 * q], cvt_lo(h0), s0);
                acc[2 * q + 1] = vfmaq_f32(acc[2 * q + 1], cvt_hi(h0), s0);
                acc2[2 * q] = vfmaq_f32(acc2[2 * q], cvt_lo(h1), s1);
                acc2[2 * q + 1] = vfmaq_f32(acc2[2 * q + 1], cvt_hi(h1), s1);
            }
            kk += 2;
        }
        if kk < k {
            let s0 = vld1q_dup_f32(x.add(kk));
            let w0 = w.add(kk * n + j);
            for q in 0..4 {
                let h0 = vld1q_u16(w0.add(8 * q));
                acc[2 * q] = vfmaq_f32(acc[2 * q], cvt_lo(h0), s0);
                acc[2 * q + 1] = vfmaq_f32(acc[2 * q + 1], cvt_hi(h0), s0);
            }
        }
        for q in 0..8 {
            vst1q_f32(out.add(j + 4 * q), vaddq_f32(acc[q], acc2[q]));
        }
        j += 32;
    }
}
