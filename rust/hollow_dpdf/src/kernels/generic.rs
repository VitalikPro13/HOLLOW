//! Portable kernels; the SIMD versions follow the same formulas.

use super::Gemm;

#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
pub fn gemm(p: &Gemm, c: &mut [f32], ldc: usize) {
    for i in 0..p.m {
        let o = &mut c[i * ldc..i * ldc + p.n];
        if !p.accumulate {
            o.fill(0.0);
        }
        if let Some(b) = p.bias {
            for (v, &bb) in o.iter_mut().zip(b) {
                *v += bb;
            }
        }
        for kk in 0..p.k {
            let av = p.a[i * p.lda + kk];
            let wr = &p.b[kk * p.ldb..kk * p.ldb + p.n];
            for (v, &w) in o.iter_mut().zip(wr) {
                *v += av * w;
            }
        }
        if p.relu {
            for v in o.iter_mut() {
                *v = v.max(0.0);
            }
        }
    }
}

pub const LOG2E: f32 = std::f32::consts::LOG2_E;
pub const LN2_HI: f32 = 0.693_359_4;
pub const LN2_LO: f32 = -2.121_944_4e-4;
// Cephes coefficients kept exactly as published.
#[allow(clippy::excessive_precision)]
/// Cephes expf minimax coefficients for e^r on |r| <= ln2/2.
pub const EXP_P: [f32; 6] = [
    1.987_569_1e-4,
    1.398_199_9e-3,
    8.333_452e-3,
    4.166_579_6e-2,
    1.666_666_5e-1,
    5.000_000_1e-1,
];
#[allow(clippy::excessive_precision)]
/// Cephes tanhf odd polynomial for |x| < 0.625.
pub const TANH_P: [f32; 5] = [
    -5.704_988_7e-3,
    2.063_908_9e-2,
    -5.373_971_6e-2,
    1.333_144_2e-1,
    -3.333_328_2e-1,
];
pub const EXP_HI: f32 = 88.0;
pub const EXP_LO: f32 = -87.0;

#[inline(always)]
pub fn exp(x: f32) -> f32 {
    let x = x.clamp(EXP_LO, EXP_HI);
    let n = (x * LOG2E).round();
    let r = x - n * LN2_HI - n * LN2_LO;
    let mut p = EXP_P[0];
    for &c in &EXP_P[1..] {
        p = p * r + c;
    }
    let e = p * r * r + r + 1.0;
    e * f32::from_bits(((n as i32 + 127) as u32) << 23)
}

pub fn sigmoid(x: &mut [f32]) {
    for v in x {
        *v = 1.0 / (1.0 + exp(-*v));
    }
}

pub fn tanh(x: &mut [f32]) {
    for v in x {
        let a = v.abs();
        *v = if a < 0.625 {
            let z = *v * *v;
            let mut p = TANH_P[0];
            for &c in &TANH_P[1..] {
                p = p * z + c;
            }
            p * z * *v + *v
        } else {
            let t = 1.0 - 2.0 / (exp(2.0 * a) + 1.0);
            t.copysign(*v)
        };
    }
}

/// Round to the nearest f16 value (ties to even), keeping f32 range: fp16-math emulation.
#[inline(always)]
pub fn r16(x: f32) -> f32 {
    let b = x.to_bits();
    f32::from_bits(b.wrapping_add(0xfff + ((b >> 13) & 1)) & !0x1fff)
}

/// Largest |value| an emulated f16 accumulator reached (f16 overflows past 65504).
pub static HALF_MAX: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// GEMM as an fp16 FMLA kernel computes it: f16 operands, f16 accumulator from zero, then
/// widened and added to the f32 bias.
#[allow(dead_code)]
pub fn gemm_half(p: &Gemm, c: &mut [f32], ldc: usize) {
    let mut mx = 0f32;
    for i in 0..p.m {
        for j in 0..p.n {
            let mut acc = 0f32;
            for kk in 0..p.k {
                acc = r16(acc + r16(p.a[i * p.lda + kk]) * r16(p.b[kk * p.ldb + j]));
            }
            mx = mx.max(acc.abs());
            let o = &mut c[i * ldc + j];
            let mut v = acc + p.bias.map_or(0.0, |b| b[j]) + if p.accumulate { *o } else { 0.0 };
            if p.relu {
                v = v.max(0.0);
            }
            *o = v;
        }
    }
    HALF_MAX.fetch_max(mx.to_bits(), std::sync::atomic::Ordering::Relaxed);
}
