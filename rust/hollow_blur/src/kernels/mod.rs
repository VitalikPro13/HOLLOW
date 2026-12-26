//! Dense math kernels. Activations are row-major `[h][w][channels]`, channel counts are
//! multiples of 8.
//!
//! `gemm` has hand-written NEON and AVX2+FMA versions (from hollow_dpdf), and so have the
//! rows that touch every point of the picture for AVX2, so that their speed does not hang on
//! what the optimizer makes of a saturating cast. The rest is one portable body each,
//! compiled a second time for AVX2+FMA where the CPU has it.

#[cfg(target_arch = "x86_64")]
mod avx2;
mod generic;
#[cfg(target_arch = "aarch64")]
mod neon;

pub use generic::{madd, Depthwise};
use std::sync::atomic::{AtomicBool, Ordering};

/// The activation a layer ends with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    None,
    Relu,
    HardSwish,
}

/// `c[m][n] = act(a[m][k] * w[k][n] + bias)`, everything packed.
pub struct Gemm<'a> {
    pub a: &'a [f32],
    pub k: usize,
    pub w: &'a [f32],
    pub n: usize,
    pub bias: &'a [f32],
    pub act: Act,
}

static PLAIN: AtomicBool = AtomicBool::new(false);

/// Tests and the bench: run the portable kernels on this process from now on.
pub fn set_plain(on: bool) {
    PLAIN.store(on, Ordering::Relaxed);
}

/// True while the SIMD kernels run; false on a CPU without them (or after [`set_plain`]).
pub fn is_fast() -> bool {
    if PLAIN.load(Ordering::Relaxed) {
        return false;
    }
    #[cfg(target_arch = "aarch64")]
    return true;
    #[cfg(target_arch = "x86_64")]
    return avx2::available();
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    false
}

/// Which kernel family runs on this CPU.
pub fn simd_name() -> &'static str {
    match (is_fast(), cfg!(target_arch = "aarch64")) {
        (false, _) => "plain",
        (true, true) => "neon",
        (true, false) => "avx2+fma",
    }
}

/// Shows the unit tests what a stage hands on; nothing at all in a real build.
macro_rules! look {
    ($what:literal, $points:expr) => {
        #[cfg(test)]
        $crate::kernels::seen::count($what, $points);
    };
}
pub(crate) use look;

/// How many points each stage handed on in this thread, and how many were subnormal.
#[cfg(test)]
pub mod seen {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    type Counts = BTreeMap<&'static str, (usize, usize)>;
    thread_local!(static SEEN: RefCell<Counts> = RefCell::default());

    pub fn count(what: &'static str, points: &[f32]) {
        let bad = points.iter().filter(|v| v.is_subnormal()).count();
        SEEN.with_borrow_mut(|s| {
            let c = s.entry(what).or_default();
            *c = (c.0 + points.len(), c.1 + bad);
        });
    }

    pub fn take() -> Counts {
        SEEN.take()
    }
}

/// Defines `$name`, which runs `$body` compiled for the best instructions this CPU has.
///
/// The body must be `inline(always)`: compiled on its own it has no AVX2, and every
/// `mul_add` in it becomes a library call.
macro_rules! dispatch {
    ($(#[$doc:meta])* $vis:vis fn $name:ident($($a:ident: $t:ty),* $(,)?) => $($body:ident)::+) => {
        $(#[$doc])*
        #[allow(clippy::too_many_arguments)]
        $vis fn $name($($a: $t),*) {
            #[cfg(target_arch = "x86_64")]
            {
                #[target_feature(enable = "avx2,fma")]
                #[allow(clippy::too_many_arguments)]
                unsafe fn fast($($a: $t),*) {
                    $($body)::+::<true>($($a),*)
                }
                if $crate::kernels::is_fast() {
                    // SAFETY: the body is safe code; AVX2 and FMA were detected at run time.
                    return unsafe { fast($($a),*) };
                }
            }
            #[cfg(target_arch = "aarch64")]
            if $crate::kernels::is_fast() {
                return $($body)::+::<true>($($a),*);
            }
            $($body)::+::<false>($($a),*)
        }
    };
}
pub(crate) use dispatch;

dispatch! {
    /// Runs one depthwise layer into `out`.
    pub fn depthwise(d: &Depthwise, out: &mut [f32]) => generic::depthwise
}
dispatch! {
    /// Bilinear times two.
    pub fn double(x: &[f32], h: usize, w: usize, c: usize, row: &mut [f32], out: &mut [f32])
        => generic::double
}
dispatch! {
    /// x <- 1 / (1 + exp(-x)); NaN stays NaN.
    pub fn sigmoid(x: &mut [f32]) => generic::sigmoid
}

/// Runs into `c`, whose length sets the number of rows. Panics on slices that do not fit the
/// shape, which is what keeps the SIMD kernels' raw pointers in bounds.
pub fn gemm(g: &Gemm, c: &mut [f32]) {
    let (n, k) = (g.n, g.k);
    assert!(n > 0 && k > 0 && n.is_multiple_of(8), "gemm: shape");
    let m = c.len() / n;
    assert!(c.len() == m * n, "gemm: c is not whole rows");
    assert!(g.a.len() >= m * k, "gemm: a too short");
    assert!(
        g.w.len() >= k * n && g.bias.len() >= n,
        "gemm: weights too short"
    );
    #[cfg(target_arch = "aarch64")]
    if is_fast() {
        // SAFETY: shapes checked above; NEON is baseline on aarch64.
        return unsafe { neon::gemm(g, m, c.as_mut_ptr()) };
    }
    #[cfg(target_arch = "x86_64")]
    if is_fast() {
        // SAFETY: shapes checked above; AVX2 and FMA detected at run time.
        return unsafe { avx2::gemm(g, m, c.as_mut_ptr()) };
    }
    generic::gemm(g, c)
}

/// Defines `$name`, a row kernel over `out` that never leaves the shortest slice: by hand for
/// AVX2, else the portable `$body`.
macro_rules! row {
    ($(#[$doc:meta])* $name:ident($($a:ident: $t:ty),*; $($s:ident),*; $out:ident: $o:ty),
     $fast:expr, $plain:expr) => {
        $(#[$doc])*
        pub(crate) fn $name($($a: $t,)* $out: $o) {
            #[cfg(target_arch = "x86_64")]
            if is_fast() {
                let n = $out.len()$(.min($s.len()))*;
                // SAFETY: every slice holds `n` points; AVX2 and FMA detected at run time.
                return unsafe { avx2::$name($($a,)* &mut $out[..n]) };
            }
            #[cfg(target_arch = "aarch64")]
            if is_fast() {
                return $fast($($a,)* $out);
            }
            $plain($($a,)* $out)
        }
    };
}
row! {
    /// `out = a + (b - a) * f`.
    blend(a: &[f32], b: &[f32], f: f32; a, b; out: &mut [f32]),
    generic::blend::<true>, generic::blend::<false>
}
row! {
    /// The same between two rows of the camera's picture.
    blend_bytes(a: &[u8], b: &[u8], f: f32; a, b; out: &mut [f32]),
    generic::blend_bytes::<true>, generic::blend_bytes::<false>
}
row! {
    /// One output row: `person` is the stretched mask, `back` the stretched room.
    mix_row(sharp: &[u8], person: &[f32], back: &[f32]; sharp, person, back; out: &mut [u8]),
    generic::mix_row::<true>, generic::mix_row::<false>
}
row! {
    /// One output row of the room alone.
    plain_row(back: &[f32]; back; out: &mut [u8]),
    generic::plain_row, generic::plain_row
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rnd(n: usize, seed: u32) -> Vec<f32> {
        let mut s = seed.wrapping_mul(2_654_435_761) | 1;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((s >> 8) as f32 / 16_777_216.0 - 0.5) * 4.0
            })
            .collect()
    }

    fn close(a: &[f32], b: &[f32], tol: f32, what: &str) {
        assert_eq!(a.len(), b.len());
        for (i, (x, y)) in a.iter().zip(b).enumerate() {
            assert!((x - y).abs() <= tol, "{what}: [{i}] {x} vs {y}");
        }
    }

    /// Values on and beyond every border of a byte, and between.
    fn rough(n: usize, seed: u32) -> Vec<f32> {
        const EDGES: [f32; 20] = [
            f32::NAN,
            -f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            f32::MIN,
            2_147_483_648.0,
            -2_147_483_648.0,
            4_294_967_296.0,
            65_536.0,
            32_768.0,
            256.0,
            255.0,
            254.5,
            254.499_98,
            0.499_999_97,
            -0.0,
            -0.500_000_06,
            -1.0,
            1e-40,
        ];
        let odd = rnd(n, seed ^ 0xA5A5);
        rnd(n, seed)
            .iter()
            .zip(&odd)
            .enumerate()
            .map(|(i, (v, o))| match o {
                o if *o > 1.4 => EDGES[(i + seed as usize) % EDGES.len()],
                o if *o > 0.0 => v * 200.0,
                _ => v * 0.25 + 0.5,
            })
            .collect()
    }

    /// Runs `row` into the middle of a longer buffer and returns the points it was given.
    fn inside<T: Copy + PartialEq + std::fmt::Debug>(
        n: usize,
        rest: T,
        row: impl FnOnce(&mut [T]),
    ) -> Vec<T> {
        let mut all = vec![rest; n + 64];
        row(&mut all[32..32 + n]);
        assert!(
            all[..32].iter().chain(&all[32 + n..]).all(|v| *v == rest),
            "{n} points: written past the row"
        );
        all[32..32 + n].to_vec()
    }

    fn bits(v: Vec<f32>) -> Vec<u32> {
        // Which NaN comes out of two is the CPU's choice.
        v.iter()
            .map(|v| if v.is_nan() { 0x7FC0_0000 } else { v.to_bits() })
            .collect()
    }

    /// The hand-written rows give the portable body's very bytes, at every length.
    #[test]
    fn fast_rows_match_the_portable_body_bit_for_bit() {
        if !is_fast() {
            return;
        }
        for n in 0..=70usize {
            for round in 0..60u32 {
                let seed = round * 71 + n as u32;
                // Of the exact length, so a read past the end is one past the allocation.
                let (a, b) = (rough(n, seed), rough(n, seed + 9000));
                let near = |s| rnd(n, s).iter().map(|v| v * 0.3 + 0.5).collect::<Vec<_>>();
                let mask = if round % 2 == 0 {
                    near(seed)
                } else {
                    rough(n, seed + 1)
                };
                let byte = |s| {
                    rnd(n, s)
                        .iter()
                        .map(|v| (v * 64.0) as i32 as u8)
                        .collect::<Vec<_>>()
                };
                let (p, q) = (byte(seed + 2), byte(seed + 3));
                let f = [0.0, 0.25, 0.999_9, 1.0 / 3.0][round as usize % 4];

                let got = inside(n, 77u8, |o| mix_row(&p, &mask, &a, o));
                let want = inside(n, 77u8, |o| generic::mix_row::<true>(&p, &mask, &a, o));
                assert_eq!(got, want, "mix_row, {n} points, round {round}");
                let got = inside(n, 77u8, |o| plain_row(&a, o));
                let want = inside(n, 77u8, |o| generic::plain_row(&a, o));
                assert_eq!(got, want, "plain_row, {n} points, round {round}");
                let got = inside(n, 7.5f32, |o| blend(&a, &b, f, o));
                let want = inside(n, 7.5f32, |o| generic::blend::<true>(&a, &b, f, o));
                assert_eq!(bits(got), bits(want), "blend, {n} points, round {round}");
                let got = inside(n, 7.5f32, |o| blend_bytes(&p, &q, f, o));
                let want = inside(n, 7.5f32, |o| generic::blend_bytes::<true>(&p, &q, f, o));
                assert_eq!(
                    bits(got),
                    bits(want),
                    "blend_bytes, {n} points, round {round}"
                );
            }
        }
    }

    /// What a byte means, spelled out: the portable body is the reference above.
    #[test]
    fn a_broken_point_is_dark_room_and_never_the_camera() {
        let n = f32::NAN;
        let back = [
            100.4,
            100.5,
            -3.0,
            300.0,
            n,
            f32::INFINITY,
            f32::NEG_INFINITY,
            1e10,
            7.0,
        ];
        let mut out = [1u8; 9];
        plain_row(&back, &mut out);
        assert_eq!(out, [100, 101, 0, 255, 0, 255, 0, 255, 7]);
        // No mask, a broken one, or one under the border: the room, whatever the camera saw.
        let mask = [0.0, n, 0.35, f32::NEG_INFINITY, -1.0, 0.2, n, 0.0, n];
        let room = [50.0; 9];
        mix_row(&[200; 9], &mask, &room, &mut out);
        assert_eq!(out, [50; 9]);
        mix_row(
            &[200; 9],
            &[0.75, 1.0, 9.0, f32::INFINITY, 1.0, 1.0, 1.0, 1.0, 1.0],
            &room,
            &mut out,
        );
        assert_eq!(out, [200; 9]);
    }

    /// A row stops at its shortest slice.
    #[test]
    fn rows_of_different_lengths_stay_inside() {
        let mut out = [9u8; 40];
        mix_row(&[200; 40], &[1.0; 17], &[0.0; 33], &mut out);
        assert_eq!((out[16], &out[17..]), (200, &[9u8; 23][..]));
        let mut out = [9.0f32; 24];
        blend(&[1.0; 24], &[1.0; 11], 0.5, &mut out);
        assert_eq!((out[10], out[11]), (1.0, 9.0));
    }

    const ACTS: [Act; 3] = [Act::None, Act::Relu, Act::HardSwish];

    /// Every row and column remainder the layers meet, against the textbook loop.
    #[test]
    fn fast_gemm_matches_plain() {
        for (i, &n) in [8usize, 16, 24, 32, 72, 88, 96, 128].iter().enumerate() {
            for m in [1usize, 2, 3, 4, 5, 9] {
                for k in [1usize, 3, 16, 27, 32] {
                    let (a, w, b) = (rnd(m * k, 1), rnd(k * n, 2 + i as u32), rnd(n, 3));
                    let g = Gemm {
                        a: &a,
                        k,
                        w: &w,
                        n,
                        bias: &b,
                        act: ACTS[(m + k) % 3],
                    };
                    let (mut x, mut y) = (vec![0.0; m * n], vec![0.0; m * n]);
                    gemm(&g, &mut x);
                    generic::gemm(&g, &mut y);
                    close(&x, &y, 2e-3, "gemm");
                }
            }
        }
    }

    /// A depthwise layer written the slow way, straight from TFLite's definition of SAME.
    fn slow_depthwise(d: &Depthwise) -> Vec<f32> {
        let (oh, ow) = (d.h.div_ceil(d.stride), d.w.div_ceil(d.stride));
        let pad = |n: usize, o: usize| (((o - 1) * d.stride + d.side) as i64 - n as i64).max(0) / 2;
        let mut out = Vec::new();
        for oy in 0..oh {
            for ox in 0..ow {
                for c in 0..d.c {
                    let mut s = d.bias[c];
                    for ky in 0..d.side {
                        for kx in 0..d.side {
                            let y = (oy * d.stride + ky) as i64 - pad(d.h, oh);
                            let x = (ox * d.stride + kx) as i64 - pad(d.w, ow);
                            if y >= 0 && x >= 0 && y < d.h as i64 && x < d.w as i64 {
                                s += d.x[(y as usize * d.w + x as usize) * d.c + c]
                                    * d.weights[(ky * d.side + kx) * d.c + c];
                            }
                        }
                    }
                    out.push(generic::act_one(d.act, s));
                }
            }
        }
        out
    }

    #[test]
    fn depthwise_matches_the_definition_in_both_builds() {
        for side in [3usize, 5] {
            for stride in [1usize, 2] {
                for c in [8usize, 16, 24, 72] {
                    let (h, w) = (10, 14);
                    let mut x = rnd(h * w * c, 7);
                    x.extend(std::iter::repeat_n(0.0, c));
                    let (k, b) = (rnd(side * side * c, 8), rnd(c, 9));
                    let d = Depthwise {
                        x: &x,
                        h,
                        w,
                        c,
                        side,
                        stride,
                        weights: &k,
                        bias: &b,
                        act: ACTS[c / 8 % 3],
                    };
                    let want = slow_depthwise(&d);
                    let mut got = vec![0.0; want.len()];
                    depthwise(&d, &mut got);
                    close(&got, &want, 1e-3, "depthwise");
                    generic::depthwise::<false>(&d, &mut got);
                    close(&got, &want, 1e-3, "plain depthwise");
                }
            }
        }
    }

    #[test]
    fn doubling_is_bilinear_with_half_pixel_centres() {
        let (h, w, c) = (3usize, 5usize, 8usize);
        let x = rnd(h * w * c, 11);
        let mut out = vec![0.0; 4 * h * w * c];
        double(&x, h, w, c, &mut vec![0.0; w * c], &mut out);
        let at = |v: usize, n: usize| {
            let p = ((v as f32 + 0.5) / 2.0 - 0.5).clamp(0.0, (n - 1) as f32);
            let i = p as usize;
            (i, (i + 1).min(n - 1), p - i as f32)
        };
        for oy in 0..2 * h {
            for ox in 0..2 * w {
                for k in 0..c {
                    let ((y0, y1, fy), (x0, x1, fx)) = (at(oy, h), at(ox, w));
                    let v = |y: usize, xx: usize| x[(y * w + xx) * c + k];
                    let top = v(y0, x0) * (1.0 - fx) + v(y0, x1) * fx;
                    let low = v(y1, x0) * (1.0 - fx) + v(y1, x1) * fx;
                    let want = top * (1.0 - fy) + low * fy;
                    let got = out[(oy * 2 * w + ox) * c + k];
                    assert!((got - want).abs() < 1e-5, "{oy},{ox},{k}: {got} vs {want}");
                }
            }
        }
    }

    #[test]
    fn sigmoid_is_accurate_and_keeps_nan() {
        let xs: Vec<f32> = (-400..400).map(|i| i as f32 * 0.1).collect();
        let (mut a, mut b) = (xs.clone(), xs.clone());
        sigmoid(&mut a);
        generic::sigmoid::<false>(&mut b);
        for ((x, a), b) in xs.iter().zip(&a).zip(&b) {
            let want = (1.0 / (1.0 + (-(*x as f64)).exp())) as f32;
            assert!((a - want).abs() < 2e-7 && (b - want).abs() < 2e-7, "{x}");
        }
        let mut n = [f32::NAN; 9];
        sigmoid(&mut n);
        assert!(
            n.iter().all(|v| v.is_nan()),
            "a broken point must stay visible"
        );
        let mut n = [f32::NAN; 9];
        generic::sigmoid::<false>(&mut n);
        assert!(n.iter().all(|v| v.is_nan()));
    }
}
