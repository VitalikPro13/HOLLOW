//! RBJ Audio EQ Cookbook biquads (designed in f64, run in f32, Direct Form I).
//! Direct Form I keeps input and output history, which stays valid when the
//! coefficients change, so a filter bank can hand its state to a new design.

use std::f64::consts::PI;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Coef {
    pub b0: f32,
    pub b1: f32,
    pub b2: f32,
    pub a1: f32,
    pub a2: f32,
}

impl Coef {
    pub const IDENTITY: Coef = Coef {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    fn norm(b: [f64; 3], a: [f64; 3]) -> Coef {
        Coef {
            b0: (b[0] / a[0]) as f32,
            b1: (b[1] / a[0]) as f32,
            b2: (b[2] / a[0]) as f32,
            a1: (a[1] / a[0]) as f32,
            a2: (a[2] / a[0]) as f32,
        }
    }

    /// A band too close to Nyquist collapses to identity, as the 0.15 chain did.
    fn usable(fc: f64, fs: f64) -> bool {
        fc > 0.0 && fc < 0.45 * fs
    }

    pub fn highpass(fc: f64, q: f64, fs: f64) -> Coef {
        if !Self::usable(fc, fs) {
            return Self::IDENTITY;
        }
        let w0 = 2.0 * PI * fc / fs;
        let (cw, al) = (w0.cos(), w0.sin() / (2.0 * q));
        Self::norm(
            [(1.0 + cw) / 2.0, -(1.0 + cw), (1.0 + cw) / 2.0],
            [1.0 + al, -2.0 * cw, 1.0 - al],
        )
    }

    pub fn lowpass(fc: f64, q: f64, fs: f64) -> Coef {
        if !Self::usable(fc, fs) {
            return Self::IDENTITY;
        }
        let w0 = 2.0 * PI * fc / fs;
        let (cw, al) = (w0.cos(), w0.sin() / (2.0 * q));
        Self::norm(
            [(1.0 - cw) / 2.0, 1.0 - cw, (1.0 - cw) / 2.0],
            [1.0 + al, -2.0 * cw, 1.0 - al],
        )
    }

    pub fn peak(fc: f64, gain_db: f64, q: f64, fs: f64) -> Coef {
        if !Self::usable(fc, fs) {
            return Self::IDENTITY;
        }
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * fc / fs;
        let (cw, al) = (w0.cos(), w0.sin() / (2.0 * q));
        Self::norm(
            [1.0 + al * a, -2.0 * cw, 1.0 - al * a],
            [1.0 + al / a, -2.0 * cw, 1.0 - al / a],
        )
    }

    /// Shelves take the cookbook's Q form; Q = 1/sqrt(2) is shelf slope S = 1.
    pub fn low_shelf(fc: f64, gain_db: f64, q: f64, fs: f64) -> Coef {
        if !Self::usable(fc, fs) {
            return Self::IDENTITY;
        }
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * fc / fs;
        let (cw, al) = (w0.cos(), w0.sin() / (2.0 * q));
        let s = 2.0 * a.sqrt() * al;
        Self::norm(
            [
                a * ((a + 1.0) - (a - 1.0) * cw + s),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cw),
                a * ((a + 1.0) - (a - 1.0) * cw - s),
            ],
            [
                (a + 1.0) + (a - 1.0) * cw + s,
                -2.0 * ((a - 1.0) + (a + 1.0) * cw),
                (a + 1.0) + (a - 1.0) * cw - s,
            ],
        )
    }

    pub fn high_shelf(fc: f64, gain_db: f64, q: f64, fs: f64) -> Coef {
        if !Self::usable(fc, fs) {
            return Self::IDENTITY;
        }
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * fc / fs;
        let (cw, al) = (w0.cos(), w0.sin() / (2.0 * q));
        let s = 2.0 * a.sqrt() * al;
        Self::norm(
            [
                a * ((a + 1.0) + (a - 1.0) * cw + s),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cw),
                a * ((a + 1.0) + (a - 1.0) * cw - s),
            ],
            [
                (a + 1.0) - (a - 1.0) * cw + s,
                2.0 * ((a - 1.0) - (a + 1.0) * cw),
                (a + 1.0) - (a - 1.0) * cw - s,
            ],
        )
    }

    /// Magnitude response in dB at `f` Hz (tests and the UI's curve preview).
    pub fn response_db(&self, f: f64, fs: f64) -> f64 {
        let w = 2.0 * PI * f / fs;
        let (c1, s1, c2, s2) = (w.cos(), w.sin(), (2.0 * w).cos(), (2.0 * w).sin());
        let (b0, b1, b2) = (self.b0 as f64, self.b1 as f64, self.b2 as f64);
        let (a1, a2) = (self.a1 as f64, self.a2 as f64);
        let nr = b0 + b1 * c1 + b2 * c2;
        let ni = -(b1 * s1 + b2 * s2);
        let dr = 1.0 + a1 * c1 + a2 * c2;
        let di = -(a1 * s1 + a2 * s2);
        10.0 * ((nr * nr + ni * ni) / (dr * dr + di * di)).log10()
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct State {
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl State {
    #[inline(always)]
    pub fn run(&mut self, k: &Coef, x: f32) -> f32 {
        let y = k.b0 * x + k.b1 * self.x1 + k.b2 * self.x2 - k.a1 * self.y1 - k.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }

    /// Flushes values that would decay into denormals; called once per frame.
    pub fn flush(&mut self) {
        for v in [&mut self.x1, &mut self.x2, &mut self.y1, &mut self.y2] {
            if v.abs() < 1e-20 {
                *v = 0.0;
            }
        }
    }
}
