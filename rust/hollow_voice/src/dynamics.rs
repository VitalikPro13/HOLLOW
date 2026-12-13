//! Stages 5 to 10 at 48 kHz on +-1.0 samples: de-esser, leveler, upward compressor,
//! compressor, true-peak limiter, tanh safety. Every gain moves smoothly per sample
//! (or per frame with a linear ramp), so a settings change never steps the output.

use crate::biquad::{Coef, State};
use crate::FS;

/// exp(-1/(t * fs)): one-pole coefficient for a time constant in ms.
pub fn alpha(ms: f32) -> f32 {
    let t = ms * 0.001 * FS as f32;
    if t <= 0.0 {
        0.0
    } else {
        (-1.0 / t).exp()
    }
}

#[inline(always)]
pub fn to_db(x: f32) -> f32 {
    20.0 * x.max(1e-10).log10()
}

#[inline(always)]
pub fn from_db(d: f32) -> f32 {
    // 10^(d/20) = exp(d * ln10/20)
    (d * 0.115_129_25).exp()
}

/// A stage's on/off blend: 0 = bypassed, 1 = fully on; moves linearly over one frame.
#[derive(Clone, Copy)]
pub struct Blend {
    pub v: f32,
    step: f32,
}

impl Blend {
    pub fn new(on: bool) -> Blend {
        Blend {
            v: if on { 1.0 } else { 0.0 },
            step: 0.0,
        }
    }

    /// Called at a frame boundary with the wanted state.
    pub fn target(&mut self, on: bool, frame: usize) {
        let t = if on { 1.0 } else { 0.0 };
        self.step = (t - self.v) / frame as f32;
    }

    #[inline(always)]
    pub fn tick(&mut self) -> f32 {
        if self.step != 0.0 {
            self.v += self.step;
            if self.v <= 0.0 || self.v >= 1.0 {
                self.v = self.v.clamp(0.0, 1.0);
                self.step = 0.0;
            }
        }
        self.v
    }

    pub fn idle(&self) -> bool {
        self.v == 0.0 && self.step == 0.0
    }
}

// ---------------------------------------------------------------------------
// De-esser: the 0.15 chain's design, ported verbatim (flutter_capture_gain_processor.cc).
// Split v = lp + hf at a fixed 4.8 kHz Butterworth lowpass (hf = v - lp, so zero cut
// reconstructs exactly) and duck only hf, keyed on the HF-to-fullband envelope ratio
// (two cascaded highpasses for the detector) times a level gate, so floor hiss never
// triggers it. Its levels were dBFS of int16-scale samples; here dBFS of +-1.0, the same.
// ---------------------------------------------------------------------------
const DE_SPLIT_HZ: f64 = 4800.0;
const DE_ENV_ATTACK_MS: f32 = 1.0;
const DE_ENV_RELEASE_MS: f32 = 40.0;
const DE_RATIO_ZERO_DB: f32 = -10.0;
const DE_RATIO_FULL_DB: f32 = -3.0;
const DE_LEVEL_FLOOR_DB: f32 = -40.0;
const DE_LEVEL_RAMP_DB: f32 = 6.0;
/// Most cut at amount 1.0; amount 0.5 = the 0.15 chain's 10 dB.
pub const DE_MAX_CUT_DB: f32 = 20.0;
const DE_CUT_ATTACK_MS: f32 = 2.0;
const DE_CUT_RELEASE_MS: f32 = 40.0;

pub struct Deesser {
    lp_k: Coef,
    hp_k: Coef,
    lp: State,
    hp1: State,
    hp2: State,
    env_hf: f32,
    env_fb: f32,
    cut_db: f32,
    env_a: f32,
    env_r: f32,
    cut_a: f32,
    cut_r: f32,
    pub max_cut_db: f32,
    pub blend: Blend,
}

impl Deesser {
    pub fn new() -> Deesser {
        let fs = FS as f64;
        Deesser {
            lp_k: Coef::lowpass(DE_SPLIT_HZ, std::f64::consts::FRAC_1_SQRT_2, fs),
            hp_k: Coef::highpass(DE_SPLIT_HZ, std::f64::consts::FRAC_1_SQRT_2, fs),
            lp: State::default(),
            hp1: State::default(),
            hp2: State::default(),
            env_hf: 0.0,
            env_fb: 0.0,
            cut_db: 0.0,
            env_a: alpha(DE_ENV_ATTACK_MS),
            env_r: alpha(DE_ENV_RELEASE_MS),
            cut_a: alpha(DE_CUT_ATTACK_MS),
            cut_r: alpha(DE_CUT_RELEASE_MS),
            max_cut_db: 0.5 * DE_MAX_CUT_DB,
            blend: Blend::new(true),
        }
    }

    pub fn reset(&mut self) {
        self.lp = State::default();
        self.hp1 = State::default();
        self.hp2 = State::default();
        self.env_hf = 0.0;
        self.env_fb = 0.0;
        self.cut_db = 0.0;
    }

    /// Returns the frame's largest cut in dB.
    pub fn run(&mut self, x: &mut [f32]) -> f32 {
        let mut most = 0f32;
        for v in x.iter_mut() {
            let e = self.blend.tick();
            let s = *v;
            let lp = self.lp.run(&self.lp_k, s);
            let hf = s - lp;
            let h1 = self.hp1.run(&self.hp_k, s);
            let hp = self.hp2.run(&self.hp_k, h1);
            let (ahf, afb) = (hp.abs(), s.abs());
            let ah = if ahf > self.env_hf {
                self.env_a
            } else {
                self.env_r
            };
            self.env_hf = ah * self.env_hf + (1.0 - ah) * ahf;
            let af = if afb > self.env_fb {
                self.env_a
            } else {
                self.env_r
            };
            self.env_fb = af * self.env_fb + (1.0 - af) * afb;
            let hf_db = to_db(self.env_hf);
            let fb_db = to_db(self.env_fb);
            let ra = ((hf_db - fb_db - DE_RATIO_ZERO_DB) / (DE_RATIO_FULL_DB - DE_RATIO_ZERO_DB))
                .clamp(0.0, 1.0);
            let lv = ((fb_db - DE_LEVEL_FLOOR_DB) / DE_LEVEL_RAMP_DB).clamp(0.0, 1.0);
            let ct = self.max_cut_db * ra * ra * (3.0 - 2.0 * ra) * lv * lv * (3.0 - 2.0 * lv);
            let ac = if ct > self.cut_db {
                self.cut_a
            } else {
                self.cut_r
            };
            self.cut_db = ac * self.cut_db + (1.0 - ac) * ct;
            let cut = self.cut_db * e;
            most = most.max(cut);
            *v = lp + hf * from_db(-cut);
        }
        self.lp.flush();
        self.hp1.flush();
        self.hp2.flush();
        if self.env_hf < 1e-20 {
            self.env_hf = 0.0;
        }
        if self.env_fb < 1e-20 {
            self.env_fb = 0.0;
        }
        most
    }
}

impl Default for Deesser {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Leveler: a slow speech-gated gain toward a speech RMS target. The meter and the gain
// move only on speech frames (voice probability) and never while muted or held, so a
// pause, a knock or speaker bleed during a mute never teaches it anything.
// ---------------------------------------------------------------------------
/// Speech probability a frame needs before the leveler learns from it.
pub const LEVEL_VAD: f32 = 0.5;
/// Quieter frames never count as speech, whatever the probe says.
const LEVEL_FLOOR_DB: f32 = -60.0;
/// Meter time constant.
const LEVEL_METER_S: f32 = 2.0;
/// Cuts move this much faster than boosts (a hot voice must come down quickly).
const LEVEL_CUT_SPEEDUP: f32 = 3.0;
/// The first seconds of speech after a start or reset move this much faster, so the first
/// words of a call land near the target instead of ramping up over several seconds.
pub const LEVEL_WARM_S: f32 = 2.0;
const LEVEL_WARM_SPEEDUP: f32 = 4.0;
/// Once warm, the gain stays put until the wanted gain is this far away: riding every
/// phrase is audible as pumping and costs the most on the eval set.
pub const LEVEL_DEADBAND_DB: f32 = 2.0;
/// Once it moves it keeps moving until it is this close (hysteresis), so it never parks at
/// the band's edge.
pub const LEVEL_SETTLE_DB: f32 = 0.5;

pub struct Leveler {
    /// Speech level estimate (mean square, dB) at the leveler input; None until speech.
    meter_db: Option<f32>,
    /// Speech frames learned since the start or the last reset (saturating).
    learned: u32,
    /// Outside the dead band and not yet settled.
    moving: bool,
    /// Target and limits the gain last settled for: a change (a preset switch) settles
    /// again without the dead band.
    aim: [f32; 3],
    pub gain_db: f32,
    applied_db: f32,
    pub target_db: f32,
    pub max_boost_db: f32,
    pub max_cut_db: f32,
    pub rate_db_s: f32,
    pub blend: Blend,
}

impl Leveler {
    pub fn new() -> Leveler {
        Leveler {
            meter_db: None,
            learned: 0,
            moving: false,
            aim: [-18.0, 12.0, 12.0],
            gain_db: 0.0,
            applied_db: 0.0,
            target_db: -18.0,
            max_boost_db: 12.0,
            max_cut_db: 12.0,
            rate_db_s: 2.0,
            blend: Blend::new(true),
        }
    }

    pub fn reset(&mut self) {
        self.meter_db = None;
        self.learned = 0;
        self.moving = false;
        self.gain_db = 0.0;
        self.applied_db = 0.0;
    }

    /// `learn` = this frame is speech and the leveler may move. Returns the gain applied
    /// at the frame's end, dB.
    pub fn run(&mut self, x: &mut [f32], vad: f32, frozen: bool) -> f32 {
        let ms = x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32;
        let level = 10.0 * ms.max(1e-12).log10();
        if !frozen && vad >= LEVEL_VAD && level > LEVEL_FLOOR_DB {
            let dt = x.len() as f32 / FS as f32;
            self.learned = self.learned.saturating_add(1);
            // Until the time constant has passed, the plain mean of the speech heard so far
            // (one frame alone would seed it with a syllable's level).
            let a = (-dt / LEVEL_METER_S)
                .exp()
                .min(1.0 - 1.0 / self.learned as f32);
            let m = match self.meter_db {
                // Mean-square average in the power domain, kept as dB.
                Some(m) => 10.0 * (a * 10f32.powf(m / 10.0) + (1.0 - a) * ms).log10(),
                None => level,
            };
            self.meter_db = Some(m);
            let want = (self.target_db - m).clamp(-self.max_cut_db, self.max_boost_db);
            let warm = (self.learned as f32 * dt) < LEVEL_WARM_S;
            let up = self.rate_db_s * dt * if warm { LEVEL_WARM_SPEEDUP } else { 1.0 };
            let down = up * LEVEL_CUT_SPEEDUP;
            let aim = [self.target_db, self.max_boost_db, self.max_cut_db];
            if aim != self.aim {
                self.aim = aim;
                self.moving = true;
            }
            let err = want - self.gain_db;
            if err.abs() > LEVEL_DEADBAND_DB {
                self.moving = true;
            }
            if warm || self.moving {
                self.gain_db += err.clamp(-down, up);
                if (want - self.gain_db).abs() < LEVEL_SETTLE_DB {
                    self.moving = false;
                }
            }
        }
        // A lowered limit pulls the gain inside it at the cut speed, frozen or not.
        let lim = self.rate_db_s * LEVEL_CUT_SPEEDUP * x.len() as f32 / FS as f32;
        if self.gain_db > self.max_boost_db {
            self.gain_db = (self.gain_db - lim).max(self.max_boost_db);
        } else if self.gain_db < -self.max_cut_db {
            self.gain_db = (self.gain_db + lim).min(-self.max_cut_db);
        }
        // Linear ramp in dB across the frame from what was applied to the new gain.
        let n = x.len() as f32;
        let start = self.applied_db;
        let mut end = start;
        for (i, v) in x.iter_mut().enumerate() {
            let e = self.blend.tick();
            let g = start + (self.gain_db * e - start) * ((i + 1) as f32 / n);
            end = g;
            *v *= from_db(g);
        }
        self.applied_db = end;
        end
    }
}

impl Default for Leveler {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Upward compressor: OBS's expander filter in upward mode (RMS detector with OBS's
// 2^(-100/fs) coefficient, soft knee), with the boost fading to zero under a floor
// (OBS: (threshold - 60) / 2, fading to nothing at 2 * floor - threshold = -60 dB).
// ---------------------------------------------------------------------------
pub struct Upward {
    /// Whether the current frame is speech: off-speech frames get no boost, so breaths,
    /// knocks and room tails between words are never lifted.
    pub speech: bool,
    ms: f32,
    boost_db: f32,
    rms_c: f32,
    att: f32,
    rel: f32,
    pub threshold_db: f32,
    pub slope: f32,
    pub knee_db: f32,
    pub floor_db: f32,
    pub blend: Blend,
}

impl Upward {
    pub fn new() -> Upward {
        Upward {
            speech: true,
            ms: 0.0,
            boost_db: 0.0,
            rms_c: 2f32.powf(-100.0 / FS as f32),
            att: alpha(10.0),
            rel: alpha(100.0),
            threshold_db: -29.0,
            slope: 0.3,
            knee_db: 10.0,
            floor_db: -44.5,
            blend: Blend::new(true),
        }
    }

    pub fn set_times(&mut self, attack_ms: f32, release_ms: f32) {
        self.att = alpha(attack_ms);
        self.rel = alpha(release_ms);
    }

    pub fn reset(&mut self) {
        self.ms = 0.0;
        self.boost_db = 0.0;
    }

    /// The static curve: boost in dB for an RMS envelope level.
    pub fn curve(&self, env_db: f32) -> f32 {
        let thr = self.threshold_db;
        let half = self.knee_db / 2.0;
        let mut diff = thr - env_db;
        if env_db <= self.floor_db {
            diff = (env_db - (2.0 * self.floor_db - thr)).max(0.0);
        }
        if env_db <= thr - half {
            self.slope * diff
        } else if env_db < thr + half && self.knee_db > 0.0 {
            self.slope * (diff + half).powi(2) / (2.0 * self.knee_db)
        } else {
            0.0
        }
    }

    /// Returns the boost at the frame's end, dB.
    pub fn run(&mut self, x: &mut [f32]) -> f32 {
        for v in x.iter_mut() {
            let e = self.blend.tick();
            self.ms = self.rms_c * self.ms + (1.0 - self.rms_c) * *v * *v;
            let env_db = 10.0 * self.ms.max(1e-20).log10();
            let g = if self.speech { self.curve(env_db) } else { 0.0 };
            let p = self.boost_db.max(0.0);
            let k = if g > p { self.att } else { self.rel };
            self.boost_db = k * p + (1.0 - k) * g;
            *v *= from_db(self.boost_db * e);
        }
        if self.ms < 1e-20 {
            self.ms = 0.0;
        }
        self.boost_db * self.blend.v
    }
}

impl Default for Upward {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Compressor: OBS's compressor (peak envelope with attack/release, hard knee).
// ---------------------------------------------------------------------------
pub struct Comp {
    env: f32,
    att: f32,
    rel: f32,
    pub threshold_db: f32,
    pub slope: f32,
    pub makeup_db: f32,
    pub blend: Blend,
}

impl Comp {
    pub fn new() -> Comp {
        Comp {
            env: 0.0,
            att: alpha(6.0),
            rel: alpha(120.0),
            threshold_db: -12.0,
            slope: 1.0 - 1.0 / 2.5,
            makeup_db: 0.0,
            blend: Blend::new(true),
        }
    }

    pub fn set_times(&mut self, attack_ms: f32, release_ms: f32) {
        self.att = alpha(attack_ms);
        self.rel = alpha(release_ms);
    }

    pub fn reset(&mut self) {
        self.env = 0.0;
    }

    /// Static gain reduction (>= 0 dB) for a peak level.
    pub fn curve(&self, env_db: f32) -> f32 {
        (self.slope * (env_db - self.threshold_db)).max(0.0)
    }

    /// Returns the frame's largest gain reduction, dB.
    pub fn run(&mut self, x: &mut [f32]) -> f32 {
        let mut most = 0f32;
        for v in x.iter_mut() {
            let e = self.blend.tick();
            let a = v.abs();
            let k = if self.env < a { self.att } else { self.rel };
            self.env = a + k * (self.env - a);
            let gr = self.curve(to_db(self.env));
            most = most.max(gr * e);
            *v *= from_db((self.makeup_db - gr) * e);
        }
        if self.env < 1e-20 {
            self.env = 0.0;
        }
        most
    }
}

impl Default for Comp {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Limiter: true-peak detector (4x oversampled, 12 taps per phase, as ITU-R BS.1770
// suggests), a 1 ms look-ahead with hold-then-average gain smoothing, so sample peaks
// never pass the ceiling and inter-sample peaks stay within the interpolator's error.
// The audio is delayed by the look-ahead plus the interpolator's centre.
// ---------------------------------------------------------------------------
const TP_PHASES: usize = 4;
const TP_TAPS: usize = 12;
/// Centre of the interpolator: its output describes the signal this many samples back.
const TP_CENTRE: usize = TP_TAPS / 2;
/// Look-ahead in samples (1 ms).
pub const LOOKAHEAD: usize = 48;
/// The limiter's whole delay in samples.
pub const LIM_DELAY: usize = LOOKAHEAD - 1 + TP_CENTRE;

pub struct Limiter {
    tp_k: [[f32; TP_TAPS]; TP_PHASES - 1],
    hist: [f32; TP_TAPS],
    hpos: usize,
    hold: [f32; LOOKAHEAD],
    box_: [f32; LOOKAHEAD],
    box_sum: f64,
    pos: usize,
    smooth: f32,
    delay: [f32; LIM_DELAY + 1],
    dpos: usize,
    rel: f32,
    pub ceiling: f32,
    pub blend: Blend,
}

impl Limiter {
    pub fn new() -> Limiter {
        let mut tp_k = [[0f32; TP_TAPS]; TP_PHASES - 1];
        for (p, row) in tp_k.iter_mut().enumerate() {
            let frac = (p + 1) as f64 / TP_PHASES as f64;
            let mut sum = 0f64;
            let mut tmp = [0f64; TP_TAPS];
            for (j, t) in tmp.iter_mut().enumerate() {
                // Interpolates between samples TP_CENTRE and TP_CENTRE-1 back from the newest.
                let d = j as f64 - (TP_CENTRE as f64 - frac);
                let x = std::f64::consts::PI * d;
                let sinc = if d.abs() < 1e-12 { 1.0 } else { x.sin() / x };
                let r = d / (TP_TAPS as f64 / 2.0);
                let w = if r.abs() < 1.0 {
                    0.5 + 0.5 * (std::f64::consts::PI * r).cos()
                } else {
                    0.0
                };
                *t = sinc * w;
                sum += *t;
            }
            for (j, t) in tmp.iter().enumerate() {
                row[j] = (*t / sum) as f32;
            }
        }
        Limiter {
            tp_k,
            hist: [0.0; TP_TAPS],
            hpos: 0,
            hold: [1.0; LOOKAHEAD],
            box_: [1.0; LOOKAHEAD],
            box_sum: LOOKAHEAD as f64,
            pos: 0,
            smooth: 1.0,
            delay: [0.0; LIM_DELAY + 1],
            dpos: 0,
            rel: alpha(60.0),
            ceiling: from_db(-1.0),
            blend: Blend::new(true),
        }
    }

    pub fn set_release(&mut self, ms: f32) {
        self.rel = alpha(ms);
    }

    pub fn reset(&mut self) {
        let (k, c, rel, b) = (self.tp_k, self.ceiling, self.rel, self.blend);
        *self = Limiter::new();
        self.tp_k = k;
        self.ceiling = c;
        self.rel = rel;
        self.blend = b;
    }

    /// Estimated true peak of the newest interval of the history ring.
    #[inline(always)]
    fn true_peak(&self) -> f32 {
        // hist[(hpos - 1 - j) mod TAPS] is the j-th newest sample (j = 0 newest).
        let mut pk = self.hist[(self.hpos + TP_TAPS - 1 - TP_CENTRE) % TP_TAPS].abs();
        for row in &self.tp_k {
            let mut acc = 0f32;
            for (j, c) in row.iter().enumerate() {
                acc += c * self.hist[(self.hpos + TP_TAPS - 1 - j) % TP_TAPS];
            }
            pk = pk.max(acc.abs());
        }
        pk
    }

    /// Returns the frame's largest gain reduction, dB.
    pub fn run(&mut self, x: &mut [f32]) -> f32 {
        let mut least = 1f32;
        for v in x.iter_mut() {
            let e = self.blend.tick();
            self.hist[self.hpos] = *v;
            self.hpos = (self.hpos + 1) % TP_TAPS;
            let tp = self.true_peak();
            let need = if tp > self.ceiling {
                self.ceiling / tp
            } else {
                1.0
            };
            // Hold: the smallest need over the look-ahead window.
            self.hold[self.pos] = need;
            let mut h = 1f32;
            for &n in &self.hold {
                h = h.min(n);
            }
            // Release: rise slowly, fall at once (the box below supplies the attack).
            self.smooth = if h < self.smooth {
                h
            } else {
                self.rel * self.smooth + (1.0 - self.rel) * h
            };
            self.box_sum += (self.smooth - self.box_[self.pos]) as f64;
            self.box_[self.pos] = self.smooth;
            self.pos = (self.pos + 1) % LOOKAHEAD;
            let g = (self.box_sum / LOOKAHEAD as f64) as f32;
            // Delay the audio to meet its gain.
            self.delay[self.dpos] = *v;
            self.dpos = (self.dpos + 1) % (LIM_DELAY + 1);
            let d = self.delay[self.dpos];
            let gain = 1.0 + (g.min(1.0) - 1.0) * e;
            least = least.min(gain);
            *v = d * gain;
        }
        // Re-sum now and then so float drift never accumulates.
        self.box_sum = self.box_.iter().map(|&b| b as f64).sum();
        (-to_db(least)).max(0.0)
    }
}

impl Default for Limiter {
    fn default() -> Self {
        Self::new()
    }
}

/// Stage 10: the 0.15 chain's tanh safety net, from 85% of the ceiling up to it.
#[inline(always)]
pub fn safety(x: f32, ceiling: f32) -> f32 {
    let knee = 0.85 * ceiling;
    let range = ceiling - knee;
    let ax = x.abs();
    if ax <= knee {
        return x;
    }
    let lim = knee + range * ((ax - knee) / range).tanh();
    if x < 0.0 {
        -lim
    } else {
        lim
    }
}
