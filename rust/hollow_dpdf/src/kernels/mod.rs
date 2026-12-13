//! Dense math kernels. Activations are row-major `[rows][channels]` (channels-last).
//!
//! `gemm` and the activations dispatch to NEON on aarch64 and to AVX2+FMA on x86_64 when the
//! CPU has it; `generic` is the portable fallback and the reference the SIMD paths are tested
//! against.

#[cfg(target_arch = "x86_64")]
mod avx2;
mod generic;
#[cfg(target_arch = "aarch64")]
mod half;
#[cfg(target_arch = "aarch64")]
mod neon;

/// `c = a * b (+ bias) (+ c if accumulate)`, then ReLU if asked. Row-major with leading dims.
#[derive(Clone, Copy)]
pub struct Gemm<'a> {
    pub m: usize,
    pub n: usize,
    pub k: usize,
    pub a: &'a [f32],
    pub lda: usize,
    pub b: &'a [f32],
    pub ldb: usize,
    pub bias: Option<&'a [f32]>,
    pub relu: bool,
    pub accumulate: bool,
    /// `b` as f16: when set (and the CPU has FEAT_FP16, and the shape fits), the product runs in
    /// fp16 arithmetic; otherwise `b` is used in f32.
    pub b16: Option<&'a [u16]>,
}

impl<'a> Gemm<'a> {
    /// Dense `[m][k] x [k][n]` with packed rows.
    pub fn new(a: &'a [f32], m: usize, k: usize, b: &'a [f32], n: usize) -> Self {
        Gemm {
            m,
            n,
            k,
            a,
            lda: k,
            b,
            ldb: n,
            bias: None,
            relu: false,
            accumulate: false,
            b16: None,
        }
    }
    pub fn bias(mut self, b: &'a [f32]) -> Self {
        self.bias = Some(b);
        self
    }
    pub fn relu(mut self, on: bool) -> Self {
        self.relu = on;
        self
    }
    pub fn half(mut self, b16: Option<&'a [u16]>) -> Self {
        self.b16 = b16;
        self
    }
    pub fn accumulate(mut self) -> Self {
        self.accumulate = true;
        self
    }
    #[allow(dead_code)]
    pub fn lda(mut self, lda: usize) -> Self {
        self.lda = lda;
        self
    }
    #[allow(dead_code)]
    pub fn ldb(mut self, ldb: usize) -> Self {
        self.ldb = ldb;
        self
    }

    /// Runs into `c` with row stride `ldc`, in f32 (no buffer for an fp16 copy of `a`).
    pub fn run(&self, c: &mut [f32], ldc: usize) {
        self.run_a16(c, ldc, &mut [])
    }

    /// [`Gemm::run`] that may take the fp16 path, converting `a` into `a16`, the caller's
    /// buffer: the audio thread must never allocate one. A buffer shorter than `m * k`
    /// keeps the product in f32. Panics on slices too short for the shape, which is what
    /// keeps the SIMD kernels' raw pointer reads in bounds.
    #[cfg_attr(not(target_arch = "aarch64"), allow(unused_variables))]
    pub fn run_a16(&self, c: &mut [f32], ldc: usize, a16: &mut [u16]) {
        let (m, n, k) = (self.m, self.n, self.k);
        if m == 0 || n == 0 {
            return;
        }
        assert!(
            k == 0 || self.a.len() >= (m - 1) * self.lda + k,
            "gemm: a too short"
        );
        assert!(
            k == 0 || self.b.len() >= (k - 1) * self.ldb + n,
            "gemm: b too short"
        );
        assert!(c.len() >= (m - 1) * ldc + n, "gemm: c too short");
        assert!(
            self.bias.is_none_or(|b| b.len() >= n),
            "gemm: bias too short"
        );
        assert!(
            self.lda >= k && self.ldb >= n && ldc >= n,
            "gemm: bad strides"
        );
        debug_assert!(
            self.b16.is_none() || a16.is_empty() || a16.len() >= m * k,
            "gemm: fp16 A buffer {} < {m}x{k}",
            a16.len()
        );
        #[cfg(target_arch = "aarch64")]
        if let Some(b16) = self.b16 {
            if half::available()
                && m % 4 == 0
                && k % 8 == 0
                && n % 32 == 0
                && self.ldb == n
                && b16.len() >= k * n
                && a16.len() >= m * k
            {
                for i in 0..m {
                    // SAFETY: row i of `a` holds k floats (checked above), a16 holds m*k.
                    unsafe {
                        half::to_f16(
                            self.a.as_ptr().add(i * self.lda),
                            a16.as_mut_ptr().add(i * k),
                            k,
                        )
                    };
                }
                let p = half::HalfGemm {
                    m,
                    n,
                    k,
                    a: a16.as_ptr(),
                    lda: k,
                    b: b16.as_ptr(),
                    ldb: n,
                    bias: self.bias,
                    relu: self.relu,
                    accumulate: self.accumulate,
                };
                // SAFETY: shapes checked above and in the asserts; FEAT_FP16 detected.
                unsafe { half::gemm(&p, c.as_mut_ptr(), ldc) };
                return;
            }
        }
        #[cfg(target_arch = "aarch64")]
        // SAFETY: shapes and strides checked above; NEON is baseline on aarch64.
        unsafe {
            neon::gemm(self, c, ldc)
        }
        #[cfg(target_arch = "x86_64")]
        {
            if avx2::available() {
                // SAFETY: shapes and strides checked above; AVX2 and FMA detected at runtime.
                unsafe { avx2::gemm(self, c, ldc) }
            } else {
                generic::gemm(self, c, ldc)
            }
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        generic::gemm(self, c, ldc)
    }
}

/// Largest |f16 accumulator| seen by the fp16 paths so far (overflow watch).
pub fn half_max() -> f32 {
    f32::from_bits(generic::HALF_MAX.load(std::sync::atomic::Ordering::Relaxed))
}

/// x <- 1 / (1 + exp(-x)).
pub fn sigmoid(x: &mut [f32]) {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the kernel only touches `x`'s own elements; NEON is baseline on aarch64.
    unsafe {
        neon::sigmoid(x)
    }
    #[cfg(target_arch = "x86_64")]
    {
        if avx2::available() {
            // SAFETY: only `x`'s own elements; AVX2 and FMA detected at runtime.
            unsafe { avx2::sigmoid(x) }
        } else {
            generic::sigmoid(x)
        }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    generic::sigmoid(x)
}

/// x <- tanh(x).
pub fn tanh(x: &mut [f32]) {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the kernel only touches `x`'s own elements; NEON is baseline on aarch64.
    unsafe {
        neon::tanh(x)
    }
    #[cfg(target_arch = "x86_64")]
    {
        if avx2::available() {
            // SAFETY: only `x`'s own elements; AVX2 and FMA detected at runtime.
            unsafe { avx2::tanh(x) }
        } else {
            generic::tanh(x)
        }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    generic::tanh(x)
}

/// Which kernel family runs on this CPU.
pub fn simd_name() -> &'static str {
    #[cfg(target_arch = "aarch64")]
    return if half::available() {
        "neon+fp16"
    } else {
        "neon"
    };
    #[cfg(target_arch = "x86_64")]
    return if avx2::available_f16c() {
        "avx2+fma+f16c"
    } else if avx2::available() {
        "avx2+fma"
    } else {
        "generic"
    };
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    "generic"
}

/// True when fp16 arithmetic kernels can run on this CPU.
pub fn has_fp16_math() -> bool {
    #[cfg(target_arch = "aarch64")]
    return half::available();
    #[cfg(not(target_arch = "aarch64"))]
    false
}

/// Packed `out[m][n] = bias + a[m][k] * w[k][n]`, optionally ReLU'd.
#[allow(clippy::too_many_arguments)]
pub fn gemm(
    a: &[f32],
    m: usize,
    k: usize,
    w: &[f32],
    n: usize,
    bias: Option<&[f32]>,
    out: &mut [f32],
    relu: bool,
) {
    gemm_h(a, m, k, w, n, bias, out, relu, None, &mut [])
}

/// [`gemm`] with optional f16 weights for the fp16 path, `a16` its buffer for `a` in fp16
/// (see [`Gemm::run_a16`]).
#[allow(clippy::too_many_arguments)]
pub fn gemm_h(
    a: &[f32],
    m: usize,
    k: usize,
    w: &[f32],
    n: usize,
    bias: Option<&[f32]>,
    out: &mut [f32],
    relu: bool,
    half: Option<&[u16]>,
    a16: &mut [u16],
) {
    let mut g = Gemm::new(a, m, k, w, n).relu(relu).half(half);
    if let Some(b) = bias {
        g = g.bias(b);
    }
    g.run_a16(out, n, a16);
}

/// `out = bias + x * w` for one row, `w` `[k][n]` stored as IEEE f16 bits; f32 arithmetic.
pub fn matvec_f16w(x: &[f32], w: &[u16], k: usize, n: usize, bias: &[f32], out: &mut [f32]) {
    assert!(x.len() >= k && w.len() >= k * n && bias.len() >= n && out.len() >= n);
    #[cfg(target_arch = "aarch64")]
    if n.is_multiple_of(32) {
        // SAFETY: lengths checked above, n is a multiple of the 32-column block.
        unsafe {
            neon::matvec_f16w(
                x.as_ptr(),
                w.as_ptr(),
                k,
                n,
                bias.as_ptr(),
                out.as_mut_ptr(),
            )
        };
        return;
    }
    #[cfg(target_arch = "x86_64")]
    if n.is_multiple_of(8) && avx2::available_f16c() {
        // SAFETY: lengths checked above; AVX2, FMA and F16C detected at runtime.
        unsafe {
            avx2::matvec_f16w(
                x.as_ptr(),
                w.as_ptr(),
                k,
                n,
                bias.as_ptr(),
                out.as_mut_ptr(),
            )
        };
        return;
    }
    out[..n].copy_from_slice(&bias[..n]);
    for kk in 0..k {
        let xv = x[kk];
        for (o, &h) in out[..n].iter_mut().zip(&w[kk * n..(kk + 1) * n]) {
            *o += xv * crate::weights::f16_to_f32(h);
        }
    }
}

/// One GRU step with 64 units: `gi` = x W_ih + b_ih (`[r | z | n]`, 192), `whh` `[64][192]`.
#[cfg_attr(not(target_arch = "aarch64"), allow(unused_variables))]
pub fn gru64_step(gi: &[f32], whh: &[f32], bhh: &[f32], h: &mut [f32; 64], half: Option<&[u16]>) {
    assert!(gi.len() >= 192 && whh.len() >= 64 * 192 && bhh.len() >= 192);
    #[cfg(target_arch = "aarch64")]
    if let Some(w16) = half {
        if half::available() && w16.len() >= 64 * 192 {
            // SAFETY: lengths checked above; FEAT_FP16 detected.
            unsafe { half::gru64_step(gi.as_ptr(), w16.as_ptr(), bhh.as_ptr(), h) };
            return;
        }
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: lengths checked above; NEON is baseline on aarch64.
    unsafe {
        neon::gru64_step(gi.as_ptr(), whh.as_ptr(), bhh.as_ptr(), h)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut gh = [0f32; 192];
        gemm(&h[..], 1, 64, whh, 192, Some(bhh), &mut gh, false);
        gru_gates(gi, &mut gh, h);
    }
}

/// Dot product with independent lane sums (vectorises; order differs from a serial sum).
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0f32; 16];
    let n = a.len().min(b.len());
    let (ac, bc) = (a[..n].chunks_exact(16), b[..n].chunks_exact(16));
    let (ar, br) = (ac.remainder(), bc.remainder());
    for (x, y) in ac.zip(bc) {
        for i in 0..16 {
            acc[i] += x[i] * y[i];
        }
    }
    let mut s = acc.iter().sum::<f32>();
    for (x, y) in ar.iter().zip(br) {
        s += x * y;
    }
    s
}

fn lane_sum(x: &[f32], f: impl Fn(f32) -> f32) -> f32 {
    let mut acc = [0f32; 16];
    let c = x.chunks_exact(16);
    let r = c.remainder();
    for v in c {
        for i in 0..16 {
            acc[i] += f(v[i]);
        }
    }
    acc.iter().sum::<f32>() + r.iter().map(|&v| f(v)).sum::<f32>()
}

/// Grouped linear layer: `out[g*O + o] = b[g*O + o] + sum_i x[g*I + i] * w[g][i][o]`.
#[allow(clippy::too_many_arguments)]
pub fn grouped_linear(
    x: &[f32],
    w: &[f32],
    b: &[f32],
    groups: usize,
    inp: usize,
    outp: usize,
    out: &mut [f32],
    relu: bool,
) {
    for g in 0..groups {
        Gemm::new(
            &x[g * inp..(g + 1) * inp],
            1,
            inp,
            &w[g * inp * outp..(g + 1) * inp * outp],
            outp,
        )
        .bias(&b[g * outp..(g + 1) * outp])
        .relu(relu)
        .run(&mut out[g * outp..(g + 1) * outp], outp);
    }
}

/// Depthwise 3-tap conv along rows, zero padding 1: `out[f*ostride][c] = sum_k taps[k][c] * x[f*stride + k - 1][c]`
/// (`ostride` in rows of `ch`).
#[allow(clippy::too_many_arguments)]
pub fn dw_conv3(
    x: &[f32],
    rows: usize,
    ch: usize,
    taps: &[f32],
    stride: usize,
    out: &mut [f32],
    ostride: usize,
) {
    let out_rows = (rows + 2 - 3) / stride + 1;
    let (t0, t1, t2) = (&taps[..ch], &taps[ch..2 * ch], &taps[2 * ch..3 * ch]);
    for f in 0..out_rows {
        let o = &mut out[f * ostride * ch..(f * ostride + 1) * ch];
        let mid = f * stride;
        let xm = &x[mid * ch..(mid + 1) * ch];
        for c in 0..ch {
            o[c] = t1[c] * xm[c];
        }
        if mid > 0 {
            let xl = &x[(mid - 1) * ch..mid * ch];
            for c in 0..ch {
                o[c] += t0[c] * xl[c];
            }
        }
        if mid + 1 < rows {
            let xr = &x[(mid + 1) * ch..(mid + 2) * ch];
            for c in 0..ch {
                o[c] += t2[c] * xr[c];
            }
        }
    }
}

pub fn layer_norm(x: &mut [f32], g: &[f32], b: &[f32]) {
    let n = x.len() as f32;
    let mean = lane_sum(x, |v| v) / n;
    let var = lane_sum(x, |v| (v - mean) * (v - mean)) / n;
    let inv = 1.0 / (var + 1e-5).sqrt();
    for ((v, &gg), &bb) in x.iter_mut().zip(g).zip(b) {
        *v = (*v - mean) * inv * gg + bb;
    }
}

/// GRU gates for `h.len()` units; `gi` = x W_ih + b_ih and `gh` = h W_hh + b_hh, both `[r | z | n]`.
/// `gh` is used as scratch. h' = (h - n) * z + n.
pub fn gru_gates(gi: &[f32], gh: &mut [f32], h: &mut [f32]) {
    let hs = h.len();
    let (rz, n) = gh.split_at_mut(2 * hs);
    for (v, &a) in rz.iter_mut().zip(&gi[..2 * hs]) {
        *v += a;
    }
    sigmoid(rz);
    let (r, z) = rz.split_at(hs);
    for ((v, &a), &rr) in n.iter_mut().zip(&gi[2 * hs..3 * hs]).zip(r) {
        *v = a + *v * rr;
    }
    tanh(n);
    for ((hv, &zz), &nn) in h.iter_mut().zip(z).zip(n.iter()) {
        *hv = (*hv - nn) * zz + nn;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rnd(n: usize, seed: u32) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                (s >> 8) as f32 / 16777216.0 * 2.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn gemm_matches_naive_for_every_edge_shape() {
        for &(m, n, k) in &[
            (1, 1, 1),
            (1, 16, 64),
            (1, 768, 256),
            (3, 17, 5),
            (4, 16, 4),
            (5, 33, 9),
            (40, 192, 64),
            (7, 10, 10),
            (9, 64, 3),
            (2, 70, 128),
        ] {
            for (relu, acc, bias) in [
                (false, false, false),
                (true, false, true),
                (false, true, true),
                (true, true, false),
            ] {
                let (lda, ldb, ldc) = (k + 3, n + 5, n + 2);
                let a = rnd(m * lda, 1);
                let b = rnd(k * ldb, 2);
                let bv = rnd(n, 3);
                let mut c = rnd(m * ldc, 4);
                let mut want = c.clone();
                for i in 0..m {
                    for j in 0..n {
                        let mut s = if bias { bv[j] } else { 0.0 }
                            + if acc { want[i * ldc + j] } else { 0.0 };
                        for kk in 0..k {
                            s += a[i * lda + kk] * b[kk * ldb + j];
                        }
                        want[i * ldc + j] = if relu { s.max(0.0) } else { s };
                    }
                }
                let mut g = Gemm::new(&a, m, k, &b, n).lda(lda).ldb(ldb).relu(relu);
                if bias {
                    g = g.bias(&bv);
                }
                if acc {
                    g = g.accumulate();
                }
                g.run(&mut c, ldc);
                for (i, (x, y)) in c.iter().zip(&want).enumerate() {
                    assert!(
                        (x - y).abs() <= 1e-4 * (1.0 + y.abs()),
                        "m{m} n{n} k{k} relu{relu} acc{acc} bias{bias} at {i}: {x} vs {y}"
                    );
                }
            }
        }
    }

    fn check_activations(sig: impl Fn(&mut [f32]), th: impl Fn(&mut [f32])) {
        let mut xs: Vec<f32> = (-4000..=4000).map(|i| i as f32 * 0.01).collect();
        xs.extend([
            -100.0,
            -88.0,
            -30.0,
            -1e-6,
            0.0,
            1e-6,
            30.0,
            88.0,
            100.0,
            f32::MIN_POSITIVE,
        ]);
        let mut s = xs.clone();
        let mut t = xs.clone();
        sig(&mut s);
        th(&mut t);
        for ((x, s), t) in xs.iter().zip(&s).zip(&t) {
            let ws = 1.0 / (1.0 + (-(*x as f64)).exp());
            let wt = (*x as f64).tanh();
            assert!(
                (*s as f64 - ws).abs() <= 3e-7 * ws + 1e-37,
                "sigmoid({x}) = {s} vs {ws}"
            );
            assert!(
                (*t as f64 - wt).abs() <= 3e-7 * wt.abs() + 1e-37,
                "tanh({x}) = {t} vs {wt}"
            );
        }
    }

    #[test]
    fn gru64_step_matches_the_composed_kernels() {
        let gi = rnd(192, 5);
        let w = rnd(64 * 192, 6);
        let b = rnd(192, 7);
        let h0: [f32; 64] = rnd(64, 8).try_into().unwrap();
        let mut h = h0;
        gru64_step(&gi, &w, &b, &mut h, None);
        let mut want = h0;
        let mut gh = [0f32; 192];
        generic::gemm(&Gemm::new(&h0, 1, 64, &w, 192).bias(&b), &mut gh, 192);
        let hs = 64;
        for j in 0..hs {
            let r = 1.0 / (1.0 + (-(gh[j] + gi[j]) as f64).exp());
            let z = 1.0 / (1.0 + (-(gh[hs + j] + gi[hs + j]) as f64).exp());
            let n = (gi[2 * hs + j] as f64 + gh[2 * hs + j] as f64 * r).tanh();
            want[j] = ((h0[j] as f64 - n) * z + n) as f32;
        }
        for (x, y) in h.iter().zip(&want) {
            assert!((x - y).abs() < 2e-5, "{x} vs {y}");
        }
    }

    #[test]
    fn f16_weight_matvec_matches_widened_weights() {
        for &(k, n) in &[(256, 768), (5, 64), (3, 40)] {
            let x = rnd(k, 11);
            let wf = rnd(k * n, 12);
            let w: Vec<u16> = wf.iter().map(|&v| crate::weights::f32_to_f16(v)).collect();
            let b = rnd(n, 13);
            let mut out = vec![0f32; n];
            matvec_f16w(&x, &w, k, n, &b, &mut out);
            for j in 0..n {
                let want: f32 = b[j]
                    + (0..k)
                        .map(|i| x[i] * crate::weights::f16_to_f32(w[i * n + j]))
                        .sum::<f32>();
                assert!(
                    (out[j] - want).abs() < 1e-4 * (1.0 + want.abs()),
                    "k{k} n{n} j{j}: {} vs {want}",
                    out[j]
                );
            }
        }
    }

    #[test]
    fn fp16_kernels_match_the_fp16_emulation() {
        if !has_fp16_math() {
            return;
        }
        for &(m, k, n) in &[(4, 8, 32), (40, 64, 384), (48, 128, 64), (8, 64, 64)] {
            let a = rnd(m * k, 21);
            let w: Vec<f32> = rnd(k * n, 22).iter().map(|&v| generic::r16(v)).collect();
            let w16: Vec<u16> = w.iter().map(|&v| crate::weights::f32_to_f16(v)).collect();
            let b = rnd(n, 23);
            let mut got = rnd(m * n, 24);
            let mut want = got.clone();
            Gemm::new(&a, m, k, &w, n)
                .bias(&b)
                .relu(true)
                .accumulate()
                .half(Some(&w16))
                .run_a16(&mut got, n, &mut vec![0u16; m * k]);
            generic::gemm_half(
                &Gemm::new(&a, m, k, &w, n).bias(&b).relu(true).accumulate(),
                &mut want,
                n,
            );
            for (x, y) in got.iter().zip(&want) {
                // A few f16 ulps: FMLA rounds once, the emulation may round twice.
                assert!(
                    (x - y).abs() <= 4e-3 * (1.0 + y.abs()),
                    "m{m} k{k} n{n}: {x} vs {y}"
                );
            }
        }
        let gi = rnd(192, 25);
        let w: Vec<f32> = rnd(64 * 192, 26).iter().map(|&v| generic::r16(v)).collect();
        let w16: Vec<u16> = w.iter().map(|&v| crate::weights::f32_to_f16(v)).collect();
        let b = rnd(192, 27);
        let h0: [f32; 64] = rnd(64, 28).try_into().unwrap();
        let mut h = h0;
        gru64_step(&gi, &w, &b, &mut h, Some(&w16));
        let mut want = h0;
        let mut gh = [0f32; 192];
        generic::gemm_half(&Gemm::new(&h0, 1, 64, &w, 192).bias(&b), &mut gh, 192);
        gru_gates(&gi, &mut gh, &mut want);
        for (x, y) in h.iter().zip(&want) {
            assert!((x - y).abs() < 4e-3, "{x} vs {y}");
        }
    }

    #[test]
    fn activations_are_accurate() {
        check_activations(sigmoid, tanh);
        check_activations(generic::sigmoid, generic::tanh);
    }
}
