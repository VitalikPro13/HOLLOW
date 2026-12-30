//! x86_64 AVX2 + FMA: the matrix product and the picture rows, used only after `available()`
//! says the CPU has both.
//!
//! `super` checks every shape first; the functions here are `unsafe` because of
//! raw-pointer loads and stores and the target features.

use super::{generic, Act, Gemm};
use crate::mask::{HI, LO};
use core::arch::x86_64::*;
use std::sync::OnceLock;

pub fn available() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma"))
}

#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn finish(act: Act, v: __m256) -> __m256 {
    let zero = _mm256_setzero_ps();
    match act {
        Act::None => v,
        Act::Relu => _mm256_max_ps(v, zero),
        Act::HardSwish => {
            let r = _mm256_add_ps(v, _mm256_set1_ps(3.0));
            let r = _mm256_min_ps(_mm256_max_ps(r, zero), _mm256_set1_ps(6.0));
            _mm256_mul_ps(_mm256_mul_ps(v, r), _mm256_set1_ps(1.0 / 6.0))
        }
    }
}

/// Rows `i..i + R`, columns `j..j + 8 * Q`.
#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn kernel<const R: usize, const Q: usize>(g: &Gemm, i: usize, j: usize, c: *mut f32) {
    let mut acc = [[_mm256_setzero_ps(); Q]; R];
    for q in 0..Q {
        let b = _mm256_loadu_ps(g.bias.as_ptr().add(j + 8 * q));
        for r in 0..R {
            acc[r][q] = b;
        }
    }
    let mut a = [g.a.as_ptr(); R];
    for r in 0..R {
        a[r] = a[r].add((i + r) * g.k);
    }
    let w = g.w.as_ptr().add(j);
    for kk in 0..g.k {
        let mut wv = [_mm256_setzero_ps(); Q];
        for q in 0..Q {
            wv[q] = _mm256_loadu_ps(w.add(kk * g.n + 8 * q));
        }
        for r in 0..R {
            let s = _mm256_broadcast_ss(&*a[r].add(kk));
            for q in 0..Q {
                acc[r][q] = _mm256_fmadd_ps(wv[q], s, acc[r][q]);
            }
        }
    }
    for r in 0..R {
        for q in 0..Q {
            _mm256_storeu_ps(c.add((i + r) * g.n + j + 8 * q), finish(g.act, acc[r][q]));
        }
    }
}

#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn rows<const R: usize>(g: &Gemm, i: usize, c: *mut f32) {
    let mut j = 0;
    while j + 16 <= g.n {
        kernel::<R, 2>(g, i, j, c);
        j += 16;
    }
    if j < g.n {
        kernel::<R, 1>(g, i, j, c);
    }
}

/// `c` holds `m * g.n` floats and `g.n % 8 == 0`.
#[target_feature(enable = "avx2,fma")]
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

/// Eight bytes as floats.
#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn bytes(p: *const u8) -> __m256 {
    _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(_mm_loadl_epi64(p.cast())))
}

/// Eight floats stored as `v as u8` does it: cut off, held in 0..=255, NaN = 0. The bound
/// comes first, because a number too big for `i32` converts to the smallest one, and it
/// keeps NaN (`min` gives its second operand then), which becomes that number too.
#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn store_bytes(v: __m256, out: *mut u8) {
    let v = _mm256_cvttps_epi32(_mm256_min_ps(_mm256_set1_ps(255.0), v));
    let v = _mm_packs_epi32(_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v));
    _mm_storel_epi64(out.cast(), _mm_packus_epi16(v, v));
}

/// All rows: every input holds at least `out.len()` points; what is left after the last
/// eight goes through the portable body.
#[target_feature(enable = "avx2,fma")]
pub unsafe fn blend(a: &[f32], b: &[f32], f: f32, out: &mut [f32]) {
    let whole = out.len() & !7;
    let ff = _mm256_set1_ps(f);
    for i in (0..whole).step_by(8) {
        let (a, b) = (
            _mm256_loadu_ps(a.as_ptr().add(i)),
            _mm256_loadu_ps(b.as_ptr().add(i)),
        );
        let v = _mm256_fmadd_ps(_mm256_sub_ps(b, a), ff, a);
        _mm256_storeu_ps(out.as_mut_ptr().add(i), v);
    }
    generic::blend::<true>(&a[whole..], &b[whole..], f, &mut out[whole..]);
}

#[target_feature(enable = "avx2,fma")]
pub unsafe fn blend_bytes(a: &[u8], b: &[u8], f: f32, out: &mut [f32]) {
    let whole = out.len() & !7;
    let ff = _mm256_set1_ps(f);
    for i in (0..whole).step_by(8) {
        let (a, b) = (bytes(a.as_ptr().add(i)), bytes(b.as_ptr().add(i)));
        let v = _mm256_fmadd_ps(_mm256_sub_ps(b, a), ff, a);
        _mm256_storeu_ps(out.as_mut_ptr().add(i), v);
    }
    generic::blend_bytes::<true>(&a[whole..], &b[whole..], f, &mut out[whole..]);
}

#[target_feature(enable = "avx2,fma")]
pub unsafe fn mix_row(sharp: &[u8], person: &[f32], back: &[f32], out: &mut [u8]) {
    let whole = out.len() & !7;
    let (lo, scale) = (_mm256_set1_ps(LO), _mm256_set1_ps(1.0 / (HI - LO)));
    let (zero, one) = (_mm256_setzero_ps(), _mm256_set1_ps(1.0));
    let (two, three, half) = (
        _mm256_set1_ps(2.0),
        _mm256_set1_ps(3.0),
        _mm256_set1_ps(0.5),
    );
    for i in (0..whole).step_by(8) {
        // `mask::ramp`; a NaN counts as background, the second operand of `max`.
        let t = _mm256_loadu_ps(person.as_ptr().add(i));
        let t = _mm256_mul_ps(_mm256_sub_ps(t, lo), scale);
        let t = _mm256_min_ps(_mm256_max_ps(t, zero), one);
        let a = _mm256_mul_ps(
            _mm256_mul_ps(t, t),
            _mm256_sub_ps(three, _mm256_mul_ps(two, t)),
        );
        let b = _mm256_loadu_ps(back.as_ptr().add(i));
        let s = bytes(sharp.as_ptr().add(i));
        let v = _mm256_fmadd_ps(_mm256_sub_ps(s, b), a, _mm256_add_ps(b, half));
        store_bytes(v, out.as_mut_ptr().add(i));
    }
    generic::mix_row::<true>(
        &sharp[whole..],
        &person[whole..],
        &back[whole..],
        &mut out[whole..],
    );
}

#[target_feature(enable = "avx2,fma")]
pub unsafe fn plain_row(back: &[f32], out: &mut [u8]) {
    let whole = out.len() & !7;
    let half = _mm256_set1_ps(0.5);
    for i in (0..whole).step_by(8) {
        let v = _mm256_add_ps(_mm256_loadu_ps(back.as_ptr().add(i)), half);
        store_bytes(v, out.as_mut_ptr().add(i));
    }
    generic::plain_row(&back[whole..], &mut out[whole..]);
}
