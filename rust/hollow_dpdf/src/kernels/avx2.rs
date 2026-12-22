//! x86_64 AVX2 + FMA kernels, used only after `available()` says the CPU has both.
//!
//! Callers guarantee every slice covers the shape (see `Gemm::run`); the functions here are
//! `unsafe` because of raw-pointer loads and stores and the target features.

use super::generic::{EXP_HI, EXP_LO, EXP_P, LN2_HI, LN2_LO, LOG2E, TANH_P};
use super::{generic, Gemm};
use core::arch::x86_64::*;
use std::sync::OnceLock;

pub fn available() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma"))
}

pub fn available_f16c() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| available() && is_x86_feature_detected!("f16c"))
}

/// `out[n] = bias[n] + sum_k x[k] * w[k][n]`, `w` stored as f16; `n % 8 == 0`.
#[target_feature(enable = "avx2,fma,f16c")]
pub unsafe fn matvec_f16w(
    x: *const f32,
    w: *const u16,
    k: usize,
    n: usize,
    bias: *const f32,
    out: *mut f32,
) {
    let mut j = 0;
    while j + 64 <= n {
        let mut acc = [_mm256_setzero_ps(); 8];
        for (q, v) in acc.iter_mut().enumerate() {
            *v = _mm256_loadu_ps(bias.add(j + 8 * q));
        }
        for kk in 0..k {
            let s = _mm256_broadcast_ss(&*x.add(kk));
            let wp = w.add(kk * n + j);
            for (q, v) in acc.iter_mut().enumerate() {
                let h = _mm_loadu_si128(wp.add(8 * q) as *const __m128i);
                *v = _mm256_fmadd_ps(_mm256_cvtph_ps(h), s, *v);
            }
        }
        for (q, v) in acc.iter().enumerate() {
            _mm256_storeu_ps(out.add(j + 8 * q), *v);
        }
        j += 64;
    }
    while j < n {
        let mut v = _mm256_loadu_ps(bias.add(j));
        for kk in 0..k {
            let h = _mm_loadu_si128(w.add(kk * n + j) as *const __m128i);
            v = _mm256_fmadd_ps(_mm256_cvtph_ps(h), _mm256_broadcast_ss(&*x.add(kk)), v);
        }
        _mm256_storeu_ps(out.add(j), v);
        j += 8;
    }
}

#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn init(p: &Gemm, c: *const f32, j: usize) -> __m256 {
    let mut v = if p.accumulate {
        _mm256_loadu_ps(c)
    } else {
        _mm256_setzero_ps()
    };
    if let Some(b) = p.bias {
        v = _mm256_add_ps(v, _mm256_loadu_ps(b.as_ptr().add(j)));
    }
    v
}

#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn finish(p: &Gemm, c: *mut f32, v: __m256) {
    let v = if p.relu {
        _mm256_max_ps(v, _mm256_setzero_ps())
    } else {
        v
    };
    _mm256_storeu_ps(c, v);
}

/// Rows `i..i+4`, columns `j..j+16`.
#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn kernel_4x16(p: &Gemm, i: usize, j: usize, c: *mut f32, ldc: usize) {
    let mut acc = [[_mm256_setzero_ps(); 2]; 4];
    for r in 0..4 {
        for q in 0..2 {
            acc[r][q] = init(p, c.add((i + r) * ldc + j + 8 * q), j + 8 * q);
        }
    }
    let a = [0, 1, 2, 3].map(|r| p.a.as_ptr().add((i + r) * p.lda));
    let b = p.b.as_ptr().add(j);
    for kk in 0..p.k {
        let bp = b.add(kk * p.ldb);
        let b0 = _mm256_loadu_ps(bp);
        let b1 = _mm256_loadu_ps(bp.add(8));
        for r in 0..4 {
            let s = _mm256_broadcast_ss(&*a[r].add(kk));
            acc[r][0] = _mm256_fmadd_ps(b0, s, acc[r][0]);
            acc[r][1] = _mm256_fmadd_ps(b1, s, acc[r][1]);
        }
    }
    for r in 0..4 {
        for q in 0..2 {
            finish(p, c.add((i + r) * ldc + j + 8 * q), acc[r][q]);
        }
    }
}

/// Row `i`, columns `j0..n`.
#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn row(p: &Gemm, i: usize, j0: usize, c: *mut f32, ldc: usize) {
    let a = p.a.as_ptr().add(i * p.lda);
    let cr = c.add(i * ldc);
    let (n, k, ldb) = (p.n, p.k, p.ldb);
    let mut j = j0;
    while j + 64 <= n {
        let mut acc = [_mm256_setzero_ps(); 8];
        for (q, v) in acc.iter_mut().enumerate() {
            *v = init(p, cr.add(j + 8 * q), j + 8 * q);
        }
        let b = p.b.as_ptr().add(j);
        for kk in 0..k {
            let s = _mm256_broadcast_ss(&*a.add(kk));
            let bp = b.add(kk * ldb);
            for (q, v) in acc.iter_mut().enumerate() {
                *v = _mm256_fmadd_ps(_mm256_loadu_ps(bp.add(8 * q)), s, *v);
            }
        }
        for (q, v) in acc.iter().enumerate() {
            finish(p, cr.add(j + 8 * q), *v);
        }
        j += 64;
    }
    while j + 8 <= n {
        let mut e = init(p, cr.add(j), j);
        let mut o = _mm256_setzero_ps();
        let b = p.b.as_ptr().add(j);
        let mut kk = 0;
        while kk + 2 <= k {
            e = _mm256_fmadd_ps(
                _mm256_loadu_ps(b.add(kk * ldb)),
                _mm256_broadcast_ss(&*a.add(kk)),
                e,
            );
            o = _mm256_fmadd_ps(
                _mm256_loadu_ps(b.add((kk + 1) * ldb)),
                _mm256_broadcast_ss(&*a.add(kk + 1)),
                o,
            );
            kk += 2;
        }
        if kk < k {
            e = _mm256_fmadd_ps(
                _mm256_loadu_ps(b.add(kk * ldb)),
                _mm256_broadcast_ss(&*a.add(kk)),
                e,
            );
        }
        finish(p, cr.add(j), _mm256_add_ps(e, o));
        j += 8;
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

#[target_feature(enable = "avx2,fma")]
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

#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn exp8(x: __m256) -> __m256 {
    let x = _mm256_min_ps(
        _mm256_max_ps(x, _mm256_set1_ps(EXP_LO)),
        _mm256_set1_ps(EXP_HI),
    );
    let n = _mm256_round_ps::<{ _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC }>(_mm256_mul_ps(
        x,
        _mm256_set1_ps(LOG2E),
    ));
    let r = _mm256_fnmadd_ps(
        n,
        _mm256_set1_ps(LN2_LO),
        _mm256_fnmadd_ps(n, _mm256_set1_ps(LN2_HI), x),
    );
    let mut poly = _mm256_set1_ps(EXP_P[0]);
    for &cf in &EXP_P[1..] {
        poly = _mm256_fmadd_ps(poly, r, _mm256_set1_ps(cf));
    }
    let e = _mm256_fmadd_ps(
        poly,
        _mm256_mul_ps(r, r),
        _mm256_add_ps(r, _mm256_set1_ps(1.0)),
    );
    let scale = _mm256_castsi256_ps(_mm256_slli_epi32::<23>(_mm256_add_epi32(
        _mm256_cvtps_epi32(n),
        _mm256_set1_epi32(127),
    )));
    _mm256_mul_ps(e, scale)
}

#[target_feature(enable = "avx2,fma")]
pub unsafe fn sigmoid(x: &mut [f32]) {
    let one = _mm256_set1_ps(1.0);
    let neg = _mm256_set1_ps(-0.0);
    let mut ch = x.chunks_exact_mut(8);
    for c in &mut ch {
        let v = _mm256_loadu_ps(c.as_ptr());
        let e = exp8(_mm256_xor_ps(v, neg));
        _mm256_storeu_ps(c.as_mut_ptr(), _mm256_div_ps(one, _mm256_add_ps(one, e)));
    }
    generic::sigmoid(ch.into_remainder());
}

#[target_feature(enable = "avx2,fma")]
pub unsafe fn tanh(x: &mut [f32]) {
    let one = _mm256_set1_ps(1.0);
    let two = _mm256_set1_ps(2.0);
    let sign = _mm256_set1_ps(-0.0);
    let mut ch = x.chunks_exact_mut(8);
    for c in &mut ch {
        let v = _mm256_loadu_ps(c.as_ptr());
        let a = _mm256_andnot_ps(sign, v);
        let z = _mm256_mul_ps(v, v);
        let mut poly = _mm256_set1_ps(TANH_P[0]);
        for &cf in &TANH_P[1..] {
            poly = _mm256_fmadd_ps(poly, z, _mm256_set1_ps(cf));
        }
        let small = _mm256_fmadd_ps(_mm256_mul_ps(poly, z), v, v);
        let t = _mm256_sub_ps(
            one,
            _mm256_div_ps(two, _mm256_add_ps(exp8(_mm256_mul_ps(two, a)), one)),
        );
        let large = _mm256_or_ps(t, _mm256_and_ps(v, sign));
        let is_small = _mm256_cmp_ps::<_CMP_LT_OQ>(a, _mm256_set1_ps(0.625));
        _mm256_storeu_ps(c.as_mut_ptr(), _mm256_blendv_ps(large, small, is_small));
    }
    generic::tanh(ch.into_remainder());
}
