//! fp16 arithmetic kernels for aarch64 with FEAT_FP16 (FMLA on eight halves per instruction).
//!
//! Stable Rust has no fp16 NEON intrinsics, so each fp16 instruction is a one-line `asm!` on
//! `uint16x8_t` registers. Operands and accumulators are f16; results are widened to f32 and
//! the f32 bias is added there. Callers check `available()` and the shapes (see `mod.rs`).

use core::arch::aarch64::*;
use core::arch::asm;
use std::sync::OnceLock;

pub fn available() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| std::arch::is_aarch64_feature_detected!("fp16"))
}

/// acc += b * a[lane], all f16.
macro_rules! fmla_lane {
    ($acc:expr, $b:expr, $a:expr, $l:literal) => {
        // SAFETY: register-only arithmetic; the caller enabled FEAT_FP16.
        asm!("fmla {acc:v}.8h, {b:v}.8h, {a:v}.h[{l}]", acc = inout(vreg) $acc, b = in(vreg) $b, a = in(vreg_low16) $a,
             l = const $l, options(pure, nomem, nostack, preserves_flags))
    };
}

#[inline(always)]
unsafe fn widen_lo(h: uint16x8_t) -> float32x4_t {
    let r: float32x4_t;
    // SAFETY: register-only conversion.
    asm!("fcvtl {r:v}.4s, {h:v}.4h", r = lateout(vreg) r, h = in(vreg) h, options(pure, nomem, nostack, preserves_flags));
    r
}

#[inline(always)]
unsafe fn widen_hi(h: uint16x8_t) -> float32x4_t {
    let r: float32x4_t;
    // SAFETY: register-only conversion.
    asm!("fcvtl2 {r:v}.4s, {h:v}.8h", r = lateout(vreg) r, h = in(vreg) h, options(pure, nomem, nostack, preserves_flags));
    r
}

#[inline(always)]
unsafe fn narrow(lo: float32x4_t, hi: float32x4_t) -> uint16x8_t {
    let r: uint16x8_t;
    // SAFETY: register-only conversion (round to nearest, the FPCR default).
    asm!("fcvtn {r:v}.4h, {lo:v}.4s", "fcvtn2 {r:v}.8h, {hi:v}.4s", r = out(vreg) r, lo = in(vreg) lo, hi = in(vreg) hi,
         options(pure, nomem, nostack, preserves_flags));
    r
}

/// `dst[i] = f16(src[i])` for `n % 8 == 0`.
#[target_feature(enable = "fp16")]
pub unsafe fn to_f16(src: *const f32, dst: *mut u16, n: usize) {
    let mut i = 0;
    while i < n {
        vst1q_u16(
            dst.add(i),
            narrow(vld1q_f32(src.add(i)), vld1q_f32(src.add(i + 4))),
        );
        i += 8;
    }
}

pub struct HalfGemm<'a> {
    pub m: usize,
    pub n: usize,
    pub k: usize,
    pub a: *const u16,
    pub lda: usize,
    pub b: *const u16,
    pub ldb: usize,
    pub bias: Option<&'a [f32]>,
    pub relu: bool,
    pub accumulate: bool,
}

/// Widen one row of four f16 accumulators (32 columns) and store as f32 with the epilogue.
#[inline(always)]
unsafe fn store32(p: &HalfGemm, acc: &[uint16x8_t; 4], c: *mut f32, j: usize) {
    for (q, &v) in acc.iter().enumerate() {
        for (half, w) in [widen_lo(v), widen_hi(v)].into_iter().enumerate() {
            let col = j + 8 * q + 4 * half;
            let mut o = w;
            if let Some(b) = p.bias {
                o = vaddq_f32(o, vld1q_f32(b.as_ptr().add(col)));
            }
            if p.accumulate {
                o = vaddq_f32(o, vld1q_f32(c.add(col)));
            }
            if p.relu {
                o = vmaxq_f32(o, vdupq_n_f32(0.0));
            }
            vst1q_f32(c.add(col), o);
        }
    }
}

/// f16 GEMM into f32 `c`; needs `m % 4 == 0`, `k % 8 == 0`, `n % 32 == 0`.
#[target_feature(enable = "fp16")]
pub unsafe fn gemm(p: &HalfGemm, c: *mut f32, ldc: usize) {
    let mut i = 0;
    while i < p.m {
        let a = [0, 1, 2, 3].map(|r| p.a.add((i + r) * p.lda));
        let mut j = 0;
        while j < p.n {
            let mut acc = [[vdupq_n_u16(0); 4]; 4];
            let b = p.b.add(j);
            let mut kb = 0;
            while kb < p.k {
                let av = [
                    vld1q_u16(a[0].add(kb)),
                    vld1q_u16(a[1].add(kb)),
                    vld1q_u16(a[2].add(kb)),
                    vld1q_u16(a[3].add(kb)),
                ];
                macro_rules! step {
                    ($l:literal) => {{
                        let bp = b.add((kb + $l) * p.ldb);
                        let bv = [
                            vld1q_u16(bp),
                            vld1q_u16(bp.add(8)),
                            vld1q_u16(bp.add(16)),
                            vld1q_u16(bp.add(24)),
                        ];
                        for r in 0..4 {
                            for q in 0..4 {
                                fmla_lane!(acc[r][q], bv[q], av[r], $l);
                            }
                        }
                    }};
                }
                step!(0);
                step!(1);
                step!(2);
                step!(3);
                step!(4);
                step!(5);
                step!(6);
                step!(7);
                kb += 8;
            }
            for r in 0..4 {
                store32(p, &acc[r], c.add((i + r) * ldc), j);
            }
            j += 32;
        }
        i += 4;
    }
}

/// One 64-unit GRU step with the recurrent matvec in f16: `gi` (192, f32) = x W_ih + b_ih,
/// `w` = W_hh `[64][192]` as f16, `b` = b_hh (f32). Gates stay f32.
#[target_feature(enable = "fp16")]
pub unsafe fn gru64_step(gi: *const f32, w: *const u16, b: *const f32, h: &mut [f32; 64]) {
    let hp = h.as_ptr();
    let mut h16 = [vdupq_n_u16(0); 8];
    for (q, v) in h16.iter_mut().enumerate() {
        *v = narrow(vld1q_f32(hp.add(8 * q)), vld1q_f32(hp.add(8 * q + 4)));
    }
    // All 192 columns at once: 24 accumulators, one chain of 64 per column.
    let mut acc = [vdupq_n_u16(0); 24];
    for (kq, &hv) in h16.iter().enumerate() {
        macro_rules! step {
            ($l:literal) => {{
                let wp = w.add((8 * kq + $l) * 192);
                for (q, a) in acc.iter_mut().enumerate() {
                    let wv = vld1q_u16(wp.add(8 * q));
                    fmla_lane!(*a, wv, hv, $l);
                }
            }};
        }
        step!(0);
        step!(1);
        step!(2);
        step!(3);
        step!(4);
        step!(5);
        step!(6);
        step!(7);
    }
    let mut gh = [vdupq_n_f32(0.0); 48];
    for (q, &v) in acc.iter().enumerate() {
        gh[2 * q] = vaddq_f32(widen_lo(v), vld1q_f32(b.add(8 * q)));
        gh[2 * q + 1] = vaddq_f32(widen_hi(v), vld1q_f32(b.add(8 * q + 4)));
    }
    super::neon::gru64_gates(gi, &gh, h);
}
