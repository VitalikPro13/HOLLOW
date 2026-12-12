//! Real FFT of 960 points (numpy `rfft`/`irfft` conventions) on a 480-point complex Stockham FFT.

use std::f64::consts::PI;

pub const N: usize = 960;
pub const BINS: usize = N / 2 + 1;
const M: usize = N / 2;
const RADICES: [usize; 5] = [4, 4, 2, 3, 5];

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct C {
    pub re: f32,
    pub im: f32,
}

impl C {
    #[inline(always)]
    fn add(self, o: C) -> C {
        C {
            re: self.re + o.re,
            im: self.im + o.im,
        }
    }
    #[inline(always)]
    fn sub(self, o: C) -> C {
        C {
            re: self.re - o.re,
            im: self.im - o.im,
        }
    }
    #[inline(always)]
    fn mul(self, o: C) -> C {
        C {
            re: self.re * o.re - self.im * o.im,
            im: self.re * o.im + self.im * o.re,
        }
    }
    #[inline(always)]
    fn scale(self, s: f32) -> C {
        C {
            re: self.re * s,
            im: self.im * s,
        }
    }
    #[inline(always)]
    fn conj(self) -> C {
        C {
            re: self.re,
            im: -self.im,
        }
    }
    /// Multiply by -i.
    #[inline(always)]
    fn mul_neg_i(self) -> C {
        C {
            re: self.im,
            im: -self.re,
        }
    }
}

fn cis(turns: f64) -> C {
    let a = -2.0 * PI * turns;
    C {
        re: a.cos() as f32,
        im: a.sin() as f32,
    }
}

/// Precomputed tables for the forward and inverse transforms; one per denoiser.
pub struct Fft {
    /// Per stage: twiddles W_n^(j*p) laid out [p][j-1].
    stage_tw: Vec<Vec<C>>,
    /// W_960^k for the real-FFT split, k in 0..=480.
    split_tw: Vec<C>,
    c3: C,
    c5: [C; 2],
    work_a: Vec<C>,
    work_b: Vec<C>,
}

impl Default for Fft {
    fn default() -> Self {
        Self::new()
    }
}

impl Fft {
    pub fn new() -> Self {
        let mut stage_tw = Vec::new();
        let mut n = M;
        for &r in &RADICES {
            let m = n / r;
            let mut t = Vec::with_capacity(m * (r - 1));
            for p in 0..m {
                for j in 1..r {
                    t.push(cis((j * p) as f64 / n as f64));
                }
            }
            stage_tw.push(t);
            n = m;
        }
        Fft {
            stage_tw,
            split_tw: (0..=M).map(|k| cis(k as f64 / N as f64)).collect(),
            c3: cis(1.0 / 3.0),
            c5: [cis(1.0 / 5.0), cis(2.0 / 5.0)],
            work_a: vec![C::default(); M],
            work_b: vec![C::default(); M],
        }
    }

    /// Forward complex FFT of `work_a` (480 points); the result lands in `work_a`.
    fn cfft(&mut self) {
        let (mut x, mut y) = (
            std::mem::take(&mut self.work_a),
            std::mem::take(&mut self.work_b),
        );
        let mut n = M;
        let mut s = 1;
        for (stage, &r) in RADICES.iter().enumerate() {
            let m = n / r;
            let tw = &self.stage_tw[stage];
            for p in 0..m {
                let w = &tw[p * (r - 1)..(p + 1) * (r - 1)];
                for q in 0..s {
                    let a = |k: usize| x[q + s * (p + k * m)];
                    let out = |j: usize| q + s * (r * p + j);
                    match r {
                        2 => {
                            let (a0, a1) = (a(0), a(1));
                            y[out(0)] = a0.add(a1);
                            y[out(1)] = a0.sub(a1).mul(w[0]);
                        }
                        3 => {
                            let (a0, a1, a2) = (a(0), a(1), a(2));
                            let c = self.c3;
                            let s12 = a1.add(a2);
                            let d12 = a1.sub(a2);
                            let b0 = a0.add(s12);
                            let t = a0.add(s12.scale(c.re));
                            let u = C {
                                re: -d12.im * c.im,
                                im: d12.re * c.im,
                            };
                            y[out(0)] = b0;
                            y[out(1)] = t.add(u).mul(w[0]);
                            y[out(2)] = t.sub(u).mul(w[1]);
                        }
                        4 => {
                            let (a0, a1, a2, a3) = (a(0), a(1), a(2), a(3));
                            let s02 = a0.add(a2);
                            let d02 = a0.sub(a2);
                            let s13 = a1.add(a3);
                            let d13 = a1.sub(a3).mul_neg_i();
                            y[out(0)] = s02.add(s13);
                            y[out(1)] = d02.add(d13).mul(w[0]);
                            y[out(2)] = s02.sub(s13).mul(w[1]);
                            y[out(3)] = d02.sub(d13).mul(w[2]);
                        }
                        5 => {
                            let (a0, a1, a2, a3, a4) = (a(0), a(1), a(2), a(3), a(4));
                            let [c1, c2] = self.c5;
                            let s14 = a1.add(a4);
                            let d14 = a1.sub(a4);
                            let s23 = a2.add(a3);
                            let d23 = a2.sub(a3);
                            let t1 = a0.add(s14.scale(c1.re)).add(s23.scale(c2.re));
                            let t2 = a0.add(s14.scale(c2.re)).add(s23.scale(c1.re));
                            // i * (sin terms); c.im carries the forward sign.
                            let u1 = d14.scale(c1.im).add(d23.scale(c2.im));
                            let u2 = d14.scale(c2.im).sub(d23.scale(c1.im));
                            let iu1 = C {
                                re: -u1.im,
                                im: u1.re,
                            };
                            let iu2 = C {
                                re: -u2.im,
                                im: u2.re,
                            };
                            y[out(0)] = a0.add(s14).add(s23);
                            y[out(1)] = t1.add(iu1).mul(w[0]);
                            y[out(2)] = t2.add(iu2).mul(w[1]);
                            y[out(3)] = t2.sub(iu2).mul(w[2]);
                            y[out(4)] = t1.sub(iu1).mul(w[3]);
                        }
                        _ => unreachable!(),
                    }
                }
            }
            std::mem::swap(&mut x, &mut y);
            n = m;
            s *= r;
        }
        self.work_a = x;
        self.work_b = y;
    }

    /// `out` = rfft(`input`) without scaling, like `numpy.fft.rfft`.
    pub fn rfft(&mut self, input: &[f32; N], out: &mut [C; BINS]) {
        for n in 0..M {
            self.work_a[n] = C {
                re: input[2 * n],
                im: input[2 * n + 1],
            };
        }
        self.cfft();
        let z = &self.work_a;
        for k in 0..=M {
            let zk = z[k % M];
            let zm = z[(M - k) % M].conj();
            let e = zk.add(zm).scale(0.5);
            let o = zk.sub(zm).scale(0.5).mul_neg_i();
            out[k] = e.add(self.split_tw[k].mul(o));
        }
    }

    /// `out` = irfft(`spec`) with numpy's 1/N scaling; the imaginary parts of DC and Nyquist are ignored.
    pub fn irfft(&mut self, spec: &[C; BINS], out: &mut [f32; N]) {
        let mut x0 = spec[0];
        let mut xm = spec[M];
        x0.im = 0.0;
        xm.im = 0.0;
        for k in 0..M {
            let xk = if k == 0 { x0 } else { spec[k] };
            let xmk = if k == 0 { xm } else { spec[M - k] }.conj();
            let e = xk.add(xmk);
            // (X[k] - conj X[M-k]) / W^k, times i; the 1/2 is folded into the final scale.
            let o = xk.sub(xmk).mul(self.split_tw[k].conj());
            let z = C {
                re: e.re - o.im,
                im: e.im + o.re,
            };
            // Inverse via the forward transform of the conjugate.
            self.work_a[k] = z.conj();
        }
        self.cfft();
        let scale = 0.5 / M as f32;
        for n in 0..M {
            let z = self.work_a[n].conj().scale(scale);
            out[2 * n] = z.re;
            out[2 * n + 1] = z.im;
        }
    }
}

/// The Vorbis power-complementary window DPDFNet was trained with (f64 math, f32 result).
pub fn vorbis_window() -> [f32; N] {
    let mut w = [0f32; N];
    let h = (N / 2) as f64;
    for (i, v) in w.iter_mut().enumerate() {
        let s = (0.5 * PI * (i as f64 + 0.5) / h).sin();
        *v = (0.5 * PI * s * s).sin() as f32;
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    fn naive_rfft(x: &[f32; N]) -> Vec<(f64, f64)> {
        (0..BINS)
            .map(|k| {
                let mut re = 0.0;
                let mut im = 0.0;
                for (n, &v) in x.iter().enumerate() {
                    let a = -2.0 * PI * ((k * n) % N) as f64 / N as f64;
                    re += v as f64 * a.cos();
                    im += v as f64 * a.sin();
                }
                (re, im)
            })
            .collect()
    }

    fn signal(seed: u32) -> [f32; N] {
        let mut s = seed;
        let mut x = [0f32; N];
        for v in x.iter_mut() {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            *v = (s >> 8) as f32 / 16777216.0 - 0.5;
        }
        x
    }

    #[test]
    fn rfft_matches_a_naive_dft() {
        let mut f = Fft::new();
        for seed in 1..4 {
            let x = signal(seed);
            let mut out = [C::default(); BINS];
            f.rfft(&x, &mut out);
            let want = naive_rfft(&x);
            let mut err = 0.0;
            let mut pow = 0.0;
            for (o, w) in out.iter().zip(want) {
                err += (o.re as f64 - w.0).powi(2) + (o.im as f64 - w.1).powi(2);
                pow += w.0 * w.0 + w.1 * w.1;
            }
            let snr = 10.0 * (pow / err).log10();
            assert!(snr > 120.0, "rfft snr {snr:.1} dB");
        }
    }

    #[test]
    fn irfft_inverts_rfft() {
        let mut f = Fft::new();
        let x = signal(9);
        let mut spec = [C::default(); BINS];
        f.rfft(&x, &mut spec);
        let mut y = [0f32; N];
        f.irfft(&spec, &mut y);
        let err: f64 = x
            .iter()
            .zip(&y)
            .map(|(a, b)| ((a - b) as f64).powi(2))
            .sum();
        let pow: f64 = x.iter().map(|a| (*a as f64).powi(2)).sum();
        assert!(10.0 * (pow / err).log10() > 120.0);
    }

    #[test]
    fn irfft_ignores_dc_and_nyquist_imaginary_parts() {
        let mut f = Fft::new();
        let mut spec = [C::default(); BINS];
        spec[0] = C { re: 3.0, im: 7.0 };
        spec[M] = C { re: -1.0, im: 5.0 };
        let mut y = [0f32; N];
        f.irfft(&spec, &mut y);
        for (n, v) in y.iter().enumerate() {
            let want = (3.0 + if n % 2 == 0 { -1.0 } else { 1.0 }) / N as f32;
            assert!((v - want).abs() < 1e-6, "n {n}: {v} vs {want}");
        }
    }
}
