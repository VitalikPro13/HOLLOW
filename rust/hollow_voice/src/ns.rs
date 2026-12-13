//! Stage 2: noise suppression. DPDFNet-2 (hollow_dpdf) by default, RNNoise
//! (nnnoiseless) as the light engine, or off; plus the strength mix and the speech
//! probability the leveler gates on.
//!
//! Speech probability: RNNoise's own voice output when RNNoise is the engine; with
//! DPDFNet or no engine, a second RNNoise instance (the "probe", about 0.05 ms a
//! frame) reads the suppressed signal, so the probability lines up in time with the
//! audio the later stages see and judges speech without the noise around it.
//!
//! An engine change (settings, automatic fallback) never steps the output: the new
//! engine runs alongside the old until its look-ahead is filled, then one frame
//! crossfades. The engines' delays differ, so the change skips or repeats that much
//! audio once, under the crossfade.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use hollow_dpdf::{Denoiser, Model, Precision, Weights};
use nnnoiseless::DenoiseState;

use crate::settings::Engine;
use crate::FRAME;

/// RNNoise speaks int16-scale floats.
const I16: f32 = 32768.0;
/// DPDFNet's output lags its input by this much (window framing + the model's look-ahead).
pub const DPDF_DELAY: usize = hollow_dpdf::LATENCY_SAMPLES;
/// RNNoise's output lag (one hop of overlap-add), measured by `rnnoise_delay_is_one_hop`.
pub const RNN_DELAY: usize = 480;
/// Frames an engine runs before its output is trusted (its delay line filled).
const DPDF_WARM: u32 = (DPDF_DELAY / FRAME) as u32 + 1;
const RNN_WARM: u32 = 2;
/// DPDFNet frame-time budget: a timing window whose p99 is above it, while the typical
/// frame (EMA) also takes half of it, is a bad window; so is one whose p99 is over twice
/// the budget alone. Preemption spikes on a busy machine move the p99 but not the EMA, and
/// only frames near the 10 ms deadline actually cost audio.
pub const BUDGET_MS: f32 = 4.0;
/// Calibration runs once per process on an ordinary thread, often while the app starts
/// and the machine is busy, so it judges the FAST frames (10th percentile): what the CPU
/// can do when it runs. A device whose fast frames already take half the budget cannot
/// hold the p99 under it; anything subtler is left to the live verdict.
pub const CALIB_FAST_MS: f32 = BUDGET_MS / 2.0;
/// Live timing window (frames): DPDFNet's timing is judged once per window it ran.
const WINDOW: usize = 500;
/// Bad windows in a row that make the live "too slow" verdict: one CPU burst (a compile, a
/// game loading, a share encoder starting) rarely spoils two in a row.
const BAD_WINDOWS: u32 = 2;
/// The live verdict is never final: DPDFNet is tried again after this wait (30 s), which
/// doubles on every verdict up to `RETRY_MAX` (8 min) and drops back to the first after
/// `CLEAN_WINDOWS` good windows in a row (1 min), or on a new stream.
const RETRY_FIRST: u64 = 3000;
const RETRY_MAX: u64 = 48_000;
const CLEAN_WINDOWS: u32 = 12;
/// Histogram bins of 0.1 ms; the last bin holds everything slower.
const BINS: usize = 256;
/// Non-finite engine outputs within `ERR_WINDOW` frames that retire DPDFNet.
const ERR_LIMIT: u32 = 3;
const ERR_WINDOW: u64 = 500;
/// Attenuation limit at strength s < 1: 60 dB x s.
const STRENGTH_RANGE_DB: f32 = 60.0;

/// Engine in use, as the stats report it (seam 2 values).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Active {
    Off = 0,
    Dpdf = 1,
    Rnn = 2,
}

/// Why automatic mode is not on DPDFNet (seam 2 values).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    None = 0,
    Narrowband = 1,
    Slow = 2,
    Error = 3,
}

/// The process-wide DPDFNet model and what its calibration found.
pub struct DpdfShared {
    pub model: Arc<Model>,
    pub precision: Precision,
    /// p99 and 10th percentile of the calibration frames, ms.
    pub calib_p99_ms: f32,
    pub calib_fast_ms: f32,
}

/// Loads the embedded weights once and times the network on this CPU; picks the
/// faster precision where fp16 arithmetic exists. Blocks (tens to hundreds of ms).
pub fn dpdf_shared() -> Result<&'static DpdfShared, String> {
    static SHARED: OnceLock<Result<DpdfShared, String>> = OnceLock::new();
    SHARED
        .get_or_init(|| {
            static BLOB: &[u8] =
                include_bytes!("../../hollow_dpdf/weights/dpdfnet2_48khz_hr_f16.bin");
            let w = Weights::parse(BLOB).map_err(|e| e.to_string())?;
            let f16 = Model::with_precision(&w, Precision::F16).map_err(|e| e.to_string())?;
            // (model, precision, p99, fast, median); the faster median wins.
            let (p, fast, med) = time_model(&f16);
            let mut best = (f16, Precision::F16, p, fast, med);
            if Model::has_fp16_math() {
                let h = Model::with_precision(&w, Precision::F16Math).map_err(|e| e.to_string())?;
                let (p, fast, med) = time_model(&h);
                if med < best.4 {
                    best = (h, Precision::F16Math, p, fast, med);
                }
            }
            Ok(DpdfShared {
                model: best.0,
                precision: best.1,
                calib_p99_ms: best.2,
                calib_fast_ms: best.3,
            })
        })
        .as_ref()
        .map_err(|e| e.clone())
}

/// (p99, 10th percentile, median) ms per frame over 60 frames of a test signal.
fn time_model(m: &Arc<Model>) -> (f32, f32, f32) {
    let mut d = Denoiser::new(m.clone());
    let mut inp = [0f32; FRAME];
    let mut out = [0f32; FRAME];
    let mut t = Vec::with_capacity(60);
    for f in 0..70 {
        for (i, s) in inp.iter_mut().enumerate() {
            let n = (f * FRAME + i) as f32 / 48000.0;
            *s = 0.1 * (2.0 * std::f32::consts::PI * 150.0 * n).sin()
                + 0.01 * (((f * FRAME + i) as f32 * 12.9898).sin() * 43758.547).fract();
        }
        let t0 = Instant::now();
        d.process_frame(&inp, &mut out);
        if f >= 10 {
            t.push(t0.elapsed().as_secs_f32() * 1000.0);
        }
    }
    t.sort_by(|a, b| a.total_cmp(b));
    (t[t.len() * 99 / 100], t[t.len() / 10], t[t.len() / 2])
}

/// Live frame timing: EMA plus a p99 over the last `WINDOW` frames.
struct Timing {
    ema: f32,
    ring: [u8; WINDOW],
    hist: [u16; BINS],
    pos: usize,
    count: usize,
    p99: f32,
}

impl Timing {
    fn new() -> Timing {
        Timing {
            ema: 0.0,
            ring: [0; WINDOW],
            hist: [0; BINS],
            pos: 0,
            count: 0,
            p99: 0.0,
        }
    }

    fn clear(&mut self) {
        *self = Timing::new();
    }

    fn add(&mut self, ms: f32) {
        self.ema = if self.count == 0 {
            ms
        } else {
            0.95 * self.ema + 0.05 * ms
        };
        let bin = ((ms * 10.0) as usize).min(BINS - 1) as u8;
        if self.count >= WINDOW {
            self.hist[self.ring[self.pos] as usize] -= 1;
        }
        self.ring[self.pos] = bin;
        self.hist[bin as usize] += 1;
        self.pos = (self.pos + 1) % WINDOW;
        self.count += 1;
        if self.count.is_multiple_of(10) {
            let n = self.count.min(WINDOW);
            let want = n - n / 100;
            let mut seen = 0usize;
            for (b, &c) in self.hist.iter().enumerate() {
                seen += c as usize;
                if seen >= want {
                    self.p99 = (b as f32 + 1.0) / 10.0;
                    break;
                }
            }
        }
    }

    /// True on the frame that completes a window (the p99 is fresh then).
    fn window_done(&self) -> bool {
        self.count > 0 && self.count.is_multiple_of(WINDOW)
    }
}

struct Dpdf {
    den: Box<Denoiser>,
    inp: [f32; FRAME],
    out: [f32; FRAME],
}

struct Rnn {
    st: Box<DenoiseState<'static>>,
    /// A fresh state to swap in after a non-finite output; nnnoiseless has no reset and
    /// a new state is a heap allocation, which the audio thread never makes.
    spare: Box<DenoiseState<'static>>,
    spare_fresh: bool,
    /// Poisoned with no fresh spare left: the engine is unusable for this stream.
    pub broken: bool,
    inp: [f32; FRAME],
    out: [f32; FRAME],
}

impl Rnn {
    fn new() -> Rnn {
        Rnn {
            st: DenoiseState::new(),
            spare: DenoiseState::new(),
            spare_fresh: true,
            broken: false,
            inp: [0.0; FRAME],
            out: [0.0; FRAME],
        }
    }

    /// Runs one +-1.0 frame into `self.out` (+-1.0), returns the voice probability.
    fn run(&mut self, x: &[f32; FRAME]) -> f32 {
        for (d, s) in self.inp.iter_mut().zip(x) {
            *d = s * I16;
        }
        let vad = self.st.process_frame(&mut self.out, &self.inp);
        for v in self.out.iter_mut() {
            *v /= I16;
        }
        vad
    }

    /// Replaces a poisoned state with the fresh spare (the poisoned one is kept, never
    /// freed here).
    fn recover(&mut self) {
        if self.spare_fresh {
            std::mem::swap(&mut self.st, &mut self.spare);
            self.spare_fresh = false;
        } else {
            self.broken = true;
        }
    }
}

/// What one frame of noise suppression produced besides the audio.
pub struct NsOut {
    pub vad: f32,
    /// A non-finite engine output was replaced this frame.
    pub engine_error: bool,
}

pub struct Ns {
    dpdf: Option<Dpdf>,
    rnn: Rnn,
    probe: Rnn,
    /// Dry input history for the strength mix, newest last.
    dry: Vec<f32>,
    active: Active,
    /// The engine being brought in and the frames it still needs before the crossfade.
    incoming: Option<(Active, u32)>,
    pub fallback: Fallback,
    /// Calibration found this CPU too slow (once per process, kept for the handle's life).
    slow_calib: bool,
    /// Live verdict: DPDFNet stays out until this frame, then is tried again.
    slow_until: u64,
    retry_wait: u64,
    bad_windows: u32,
    clean_windows: u32,
    /// DPDFNet kept producing non-finite output (kept for the handle's life).
    failed: bool,
    /// Offline render: frame times say nothing about keeping up, so no slow verdict.
    offline: bool,
    errors: u32,
    first_error_frame: u64,
    frames: u64,
    timing: Timing,
    mix: [f32; FRAME],
    pub strength: f32,
    /// The mix share the last frame ended on.
    mix_prev: f32,
    last_vad: f32,
    /// RNNoise's probability for the frame it just read (reported with the next frame).
    rnn_vad: f32,
    /// Test faults: DPDFNet's measured frame time replaced, its output made non-finite.
    #[cfg(test)]
    test_ms: Option<f32>,
    #[cfg(test)]
    test_nan: bool,
}

impl Ns {
    /// Builds both engines (DPDFNet only if its model loads); never on the audio thread.
    pub fn new() -> Ns {
        let shared = dpdf_shared();
        let dpdf = shared.as_ref().ok().map(|s| Dpdf {
            den: Box::new(Denoiser::new(s.model.clone())),
            inp: [0.0; FRAME],
            out: [0.0; FRAME],
        });
        let slow_calib = shared
            .as_ref()
            .map(|s| s.calib_fast_ms > CALIB_FAST_MS)
            .unwrap_or(false);
        Ns {
            failed: dpdf.is_none(),
            dpdf,
            rnn: Rnn::new(),
            probe: Rnn::new(),
            dry: vec![0.0; DPDF_DELAY + FRAME],
            active: Active::Off,
            incoming: None,
            fallback: Fallback::None,
            slow_calib,
            slow_until: 0,
            retry_wait: RETRY_FIRST,
            bad_windows: 0,
            clean_windows: 0,
            offline: false,
            errors: 0,
            first_error_frame: 0,
            frames: 0,
            timing: Timing::new(),
            mix: [0.0; FRAME],
            strength: 1.0,
            mix_prev: 0.0,
            last_vad: -1.0,
            rnn_vad: 0.0,
            #[cfg(test)]
            test_ms: None,
            #[cfg(test)]
            test_nan: false,
        }
    }

    /// Picks the engine the settings and the circumstances call for.
    pub fn want(&mut self, on: bool, engine: Engine, narrowband: bool) -> Active {
        let mut fb = Fallback::None;
        let w = if !on {
            Active::Off
        } else {
            match engine {
                Engine::Rnnoise => Active::Rnn,
                Engine::Dpdfnet | Engine::Auto => {
                    if self.failed {
                        fb = Fallback::Error;
                        Active::Rnn
                    } else if self.slow_calib || self.frames < self.slow_until {
                        fb = Fallback::Slow;
                        Active::Rnn
                    } else if engine == Engine::Auto && narrowband {
                        fb = Fallback::Narrowband;
                        Active::Rnn
                    } else {
                        Active::Dpdf
                    }
                }
            }
        };
        if w == Active::Rnn && self.rnn.broken {
            self.fallback = Fallback::Error;
            return Active::Off;
        }
        self.fallback = fb;
        w
    }

    /// Starts bringing `want` in at the next frame (no-op when it already runs).
    pub fn select(&mut self, want: Active) {
        if self.frames == 0 {
            // Nothing heard yet: take it at once, no crossfade.
            self.active = want;
            self.incoming = None;
            return;
        }
        match self.incoming {
            Some((a, _)) if a == want => {}
            _ if self.active == want => self.incoming = None,
            _ => {
                let warm = match want {
                    Active::Dpdf => DPDF_WARM,
                    Active::Rnn => RNN_WARM,
                    Active::Off => 0,
                };
                self.incoming = Some((want, warm));
                if want == Active::Dpdf {
                    if let Some(d) = &mut self.dpdf {
                        d.den.reset();
                    }
                }
            }
        }
    }

    /// Offline render: drops the slow verdict (calibration or live) and takes no new one.
    pub fn set_offline(&mut self, on: bool) {
        self.offline = on;
        if on {
            self.slow_calib = false;
            self.slow_until = 0;
        }
    }

    /// Strength without a ramp (a new chain).
    pub fn set_strength_now(&mut self, s: f32) {
        self.strength = s;
        self.mix_prev = mix_of(s);
    }

    pub fn active(&self) -> Active {
        self.active
    }

    pub fn delay(&self) -> usize {
        delay_of(self.active)
    }

    pub fn timing(&self) -> (f32, f32) {
        (self.timing.ema, self.timing.p99)
    }

    pub fn last_vad(&self) -> f32 {
        self.last_vad
    }

    /// Stream restart: engines, delay line, crossfade and the live verdicts (timing and the
    /// error count) cleared; the calibration and failure verdicts (the device and the model
    /// did not change) and the engine choice stay.
    pub fn reset(&mut self) {
        if let Some(d) = &mut self.dpdf {
            d.den.reset();
        }
        // RNNoise keeps its state: it settles within a few frames, and a fresh one would
        // allocate on the audio thread.
        self.dry.fill(0.0);
        if let Some((a, _)) = self.incoming.take() {
            self.active = a;
        }
        self.frames = 0;
        self.last_vad = -1.0;
        self.rnn_vad = 0.0;
        self.timing.clear();
        self.slow_until = 0;
        self.retry_wait = RETRY_FIRST;
        self.bad_windows = 0;
        self.clean_windows = 0;
        self.errors = 0;
        self.first_error_frame = 0;
    }

    /// Runs `engine` on `x` into `out`; returns (vad or -1, non-finite output).
    fn run_engine(
        &mut self,
        engine: Active,
        x: &[f32; FRAME],
        out: &mut [f32; FRAME],
    ) -> (f32, bool) {
        match engine {
            Active::Off => {
                out.copy_from_slice(x);
                (-1.0, false)
            }
            Active::Rnn if self.rnn.broken => {
                out.copy_from_slice(x);
                (-1.0, true)
            }
            Active::Rnn => {
                let t0 = Instant::now();
                // RNNoise's audio comes out one frame late: report the probability of the
                // frame that audio is, the one before this.
                let vad = std::mem::replace(&mut self.rnn_vad, self.rnn.run(x));
                let ms = t0.elapsed().as_secs_f32() * 1000.0;
                if self.active == Active::Rnn {
                    self.timing.add(ms);
                }
                out.copy_from_slice(&self.rnn.out);
                let bad = out.iter().any(|v| !v.is_finite());
                if bad {
                    self.rnn.recover();
                }
                (vad.clamp(0.0, 1.0), bad)
            }
            Active::Dpdf => {
                let Some(d) = &mut self.dpdf else {
                    out.copy_from_slice(x);
                    return (-1.0, true);
                };
                d.inp.copy_from_slice(x);
                let t0 = Instant::now();
                d.den.process_frame(&d.inp, &mut d.out);
                let ms = t0.elapsed().as_secs_f32() * 1000.0;
                #[cfg(test)]
                let ms = self.test_ms.unwrap_or(ms);
                #[cfg(test)]
                if self.test_nan {
                    d.out[7] = f32::NAN;
                }
                if self.active == Active::Dpdf {
                    self.timing.add(ms);
                }
                out.copy_from_slice(&d.out);
                let bad = out.iter().any(|v| !v.is_finite());
                if bad {
                    // A non-finite value would live on in the recurrent state for good.
                    d.den.reset();
                }
                (-1.0, bad)
            }
        }
    }

    /// Denoises one 48 kHz +-1.0 frame in place.
    pub fn process(&mut self, x: &mut [f32; FRAME]) -> NsOut {
        // Dry history for the strength mix.
        self.dry.copy_within(FRAME.., 0);
        let n = self.dry.len();
        self.dry[n - FRAME..].copy_from_slice(x);

        let input = *x;
        let active = self.active;
        let (mut vad, mut bad) = self.run_engine(active, &input, x);
        if bad {
            // Pass the frame through (delayed like the engine) rather than a hole.
            self.dry_into(active, x);
        }
        self.apply_strength(active, x);

        if let Some((next, left)) = self.incoming {
            let mut other = [0f32; FRAME];
            let (v2, bad2) = self.run_engine(next, &input, &mut other);
            if bad2 {
                self.dry_into(next, &mut other);
            }
            self.apply_strength(next, &mut other);
            if left == 0 {
                for (i, (a, b)) in x.iter_mut().zip(other.iter()).enumerate() {
                    let t = (i + 1) as f32 / FRAME as f32;
                    *a = *a * (1.0 - t) + b * t;
                }
                self.active = next;
                self.incoming = None;
                self.timing.clear();
                vad = v2;
                bad |= bad2;
            } else {
                self.incoming = Some((next, left - 1));
            }
        }

        if (self.active != Active::Rnn || vad < 0.0) && !self.probe.broken {
            vad = self.probe.run(x).clamp(0.0, 1.0);
            if !vad.is_finite() || self.probe.out.iter().any(|v| !v.is_finite()) {
                self.probe.recover();
                vad = 0.0;
            }
        }
        self.mix_prev = mix_of(self.strength);
        self.frames += 1;
        self.judge(bad);
        self.last_vad = vad;
        NsOut {
            vad,
            engine_error: bad,
        }
    }

    fn dry_into(&self, engine: Active, out: &mut [f32; FRAME]) {
        let n = self.dry.len();
        let d = delay_of(engine);
        out.copy_from_slice(&self.dry[n - FRAME - d..n - d]);
    }

    /// Strength below 1 mixes the original back: noise is cut by at most 60 dB x strength,
    /// speech level stays (the engine's speech and the dry speech add to one).
    /// The mix moves from the last frame's amount to this frame's across the frame.
    fn apply_strength(&mut self, engine: Active, out: &mut [f32; FRAME]) {
        let (m0, m1) = (self.mix_prev, mix_of(self.strength));
        if engine == Active::Off || (m0 == 0.0 && m1 == 0.0) {
            return;
        }
        let n = self.dry.len();
        let d = delay_of(engine);
        self.mix.copy_from_slice(&self.dry[n - FRAME - d..n - d]);
        for (i, (o, dry)) in out.iter_mut().zip(self.mix.iter()).enumerate() {
            let m = m0 + (m1 - m0) * ((i + 1) as f32 / FRAME as f32);
            *o = *o * (1.0 - m) + dry * m;
        }
    }

    /// Live verdicts: `BAD_WINDOWS` slow windows in a row put DPDFNet out for the retry
    /// wait; repeated non-finite output retires it for good.
    fn judge(&mut self, bad: bool) {
        if bad && self.active == Active::Dpdf {
            if self.frames.saturating_sub(self.first_error_frame) > ERR_WINDOW {
                self.errors = 0;
                self.first_error_frame = self.frames;
            }
            self.errors += 1;
            if self.errors >= ERR_LIMIT {
                self.failed = true;
            }
        }
        if self.active != Active::Dpdf || self.offline || !self.timing.window_done() {
            return;
        }
        if too_slow(&self.timing) {
            self.clean_windows = 0;
            self.bad_windows += 1;
            if self.bad_windows >= BAD_WINDOWS {
                self.bad_windows = 0;
                self.slow_until = self.frames + self.retry_wait;
                self.retry_wait = (self.retry_wait * 2).min(RETRY_MAX);
            }
        } else {
            self.bad_windows = 0;
            self.clean_windows += 1;
            if self.clean_windows >= CLEAN_WINDOWS {
                self.retry_wait = RETRY_FIRST;
            }
        }
    }
}

impl Default for Ns {
    fn default() -> Self {
        Self::new()
    }
}

/// Share of the original mixed back at `strength`: 0 at full strength.
fn mix_of(strength: f32) -> f32 {
    if strength >= 1.0 {
        0.0
    } else {
        10f32.powf(-STRENGTH_RANGE_DB * strength / 20.0)
    }
}

fn too_slow(t: &Timing) -> bool {
    (t.p99 > BUDGET_MS && t.ema > BUDGET_MS / 2.0) || t.p99 > 2.0 * BUDGET_MS
}

pub fn delay_of(a: Active) -> usize {
    match a {
        Active::Off => 0,
        Active::Rnn => RNN_DELAY,
        Active::Dpdf => DPDF_DELAY,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(typical: f32, spike: f32, every: usize) -> Timing {
        let mut t = Timing::new();
        for i in 0..WINDOW {
            t.add(if i % every == 0 { spike } else { typical });
        }
        t
    }

    /// Preemption spikes alone never retire DPDFNet; a slow typical frame with a high
    /// p99, or a p99 near the deadline, does.
    #[test]
    fn slow_verdict_needs_a_slow_device() {
        assert!(!too_slow(&window(1.0, 6.0, 50)), "spikes on a fast device");
        assert!(too_slow(&window(2.5, 5.0, 50)), "slow device over budget");
        assert!(
            !too_slow(&window(2.5, 3.5, 50)),
            "slow device inside budget"
        );
        assert!(too_slow(&window(1.0, 9.0, 40)), "p99 near the deadline");
    }

    /// A chain on DPDFNet whatever this machine's calibration said.
    fn ns() -> Ns {
        let mut n = Ns::new();
        assert!(n.dpdf.is_some(), "DPDFNet model");
        n.slow_calib = false;
        n
    }

    fn frame(k: u64) -> [f32; FRAME] {
        std::array::from_fn(|i| {
            let t = (k as usize * FRAME + i) as f32 / 48000.0;
            0.2 * (2.0 * std::f32::consts::PI * 180.0 * t).sin()
                + 0.02 * ((k as usize * FRAME + i) as f32 * 12.9898).sin().fract()
        })
    }

    /// One frame as `Voice::process` runs it: the engine is chosen, then the frame runs.
    fn step(n: &mut Ns) -> NsOut {
        let w = n.want(true, Engine::Auto, false);
        n.select(w);
        let mut x = frame(n.frames);
        let o = n.process(&mut x);
        assert!(x.iter().all(|v| v.is_finite()));
        o
    }

    /// `count` frames; returns how many ran on DPDFNet.
    fn run(n: &mut Ns, count: u64) -> u64 {
        (0..count)
            .filter(|_| {
                step(n);
                n.active() == Active::Dpdf
            })
            .count() as u64
    }

    /// What the next frame would run (and why, in `fallback`).
    fn next(n: &mut Ns) -> Active {
        n.want(true, Engine::Auto, false)
    }

    /// Frames until the next frame would run `want` (at most `max`).
    fn run_until(n: &mut Ns, want: Active, max: u64) -> u64 {
        let mut k = 0;
        while next(n) != want {
            assert!(k < max, "no {want:?} within {max} frames");
            step(n);
            k += 1;
        }
        k
    }

    /// RNNoise's audio comes out one frame late, so the voice probability it reports with
    /// that audio must be the previous frame's (the leveler and the upward stage gate the
    /// audio they are handed, not the frame RNNoise just read).
    #[test]
    fn rnnoise_vad_lines_up_with_its_audio() {
        let mut n = Ns::new();
        n.select(Active::Rnn);
        let mut reference = Rnn::new();
        let mut prev = None;
        let mut moved = 0;
        for k in 0..300u64 {
            let mut x = frame(k);
            if k % 20 >= 10 {
                x.iter_mut().for_each(|v| *v *= 0.001);
            }
            let want = reference.run(&x);
            let got = n.process(&mut x).vad;
            if let Some(p) = prev {
                assert_eq!(got, p, "frame {k}: the probability of the audio it returned");
                if p != want {
                    moved += 1;
                }
            }
            prev = Some(want.clamp(0.0, 1.0));
        }
        assert!(moved > 50, "the probability barely moved ({moved}): the test proves nothing");
    }

    /// One burst of slow frames (a compile, a game loading) spoils one timing window; that
    /// alone never takes DPDFNet away.
    #[test]
    fn one_slow_window_keeps_dpdfnet() {
        let mut n = ns();
        for _ in 0..3 {
            n.test_ms = Some(1.0);
            run(&mut n, WINDOW as u64 - 10);
            n.test_ms = Some(9.0);
            run(&mut n, 10);
            assert!(
                n.timing.p99 > 2.0 * BUDGET_MS,
                "a bad window: {}",
                n.timing.p99
            );
            n.test_ms = Some(1.0);
            assert_eq!(run(&mut n, WINDOW as u64), WINDOW as u64);
            assert_eq!((next(&mut n), n.fallback), (Active::Dpdf, Fallback::None));
        }
    }

    /// Two slow windows in a row fall back to RNNoise; DPDFNet is tried again after the
    /// wait, a retry that is still slow waits twice as long, and a clean minute on DPDFNet
    /// brings the first wait back.
    #[test]
    fn slow_verdict_retries_with_backoff() {
        let mut n = ns();
        n.test_ms = Some(9.0);
        assert_eq!(run(&mut n, WINDOW as u64), WINDOW as u64);
        assert_eq!(
            next(&mut n),
            Active::Dpdf,
            "one bad window is not a verdict"
        );
        run(&mut n, WINDOW as u64);
        assert_eq!((next(&mut n), n.fallback), (Active::Rnn, Fallback::Slow));
        let verdict = n.frames;

        run(&mut n, RETRY_FIRST - 1);
        assert_eq!(n.active(), Active::Rnn);
        assert_eq!(next(&mut n), Active::Rnn, "still waiting");
        run(&mut n, 1);
        assert_eq!(n.frames, verdict + RETRY_FIRST);
        assert_eq!((next(&mut n), n.fallback), (Active::Dpdf, Fallback::None));

        // The retry is judged afresh and is still slow: out again, for twice as long.
        let on = run_until(&mut n, Active::Rnn, 3 * WINDOW as u64);
        assert!(
            on >= 2 * WINDOW as u64 && on <= 2 * WINDOW as u64 + DPDF_WARM as u64 + 1,
            "retry judged over two fresh windows: {on}"
        );
        let verdict = n.frames;
        run(&mut n, 2 * RETRY_FIRST - 1);
        assert_eq!(n.frames, verdict + 2 * RETRY_FIRST - 1);
        assert_eq!(next(&mut n), Active::Rnn, "the second wait is doubled");
        run(&mut n, 1);
        assert_eq!(next(&mut n), Active::Dpdf);

        // A device that keeps up again stays on DPDFNet, and its wait shrinks back.
        n.test_ms = Some(1.0);
        run_until(&mut n, Active::Dpdf, 1);
        let warm = DPDF_WARM as u64 + 1;
        let clean = CLEAN_WINDOWS as u64 * WINDOW as u64;
        assert!(run(&mut n, warm + clean) >= clean);
        assert_eq!(n.active(), Active::Dpdf);
        assert_eq!(n.retry_wait, RETRY_FIRST);
    }

    #[test]
    fn retry_wait_is_capped() {
        let mut n = ns();
        n.retry_wait = RETRY_MAX;
        n.test_ms = Some(9.0);
        run(&mut n, 2 * WINDOW as u64);
        assert_eq!(n.slow_until, n.frames + RETRY_MAX);
        assert_eq!(n.retry_wait, RETRY_MAX);
    }

    /// A new stream (the next call) starts on DPDFNet again with a clean slate.
    #[test]
    fn reset_clears_the_live_verdicts() {
        let mut n = ns();
        n.test_ms = Some(9.0);
        run(&mut n, 2 * WINDOW as u64);
        run_until(&mut n, Active::Rnn, 0);
        run(&mut n, 5);
        assert_eq!(n.active(), Active::Rnn);
        n.reset();
        assert_eq!((next(&mut n), n.fallback), (Active::Dpdf, Fallback::None));
        assert_eq!(n.retry_wait, RETRY_FIRST);
        assert_eq!(n.timing(), (0.0, 0.0), "the new stream is timed afresh");
        // One bad window before the reset and one after are not two in a row.
        run(&mut n, WINDOW as u64);
        n.reset();
        assert_eq!(run(&mut n, WINDOW as u64 + 1), WINDOW as u64 + 1);
        assert_eq!(next(&mut n), Active::Dpdf);
    }

    /// A file render never keeps a timing verdict, nor takes one.
    #[test]
    fn offline_drops_the_live_verdict() {
        let mut n = ns();
        n.test_ms = Some(9.0);
        run(&mut n, 2 * WINDOW as u64);
        assert_eq!(next(&mut n), Active::Rnn);
        n.set_offline(true);
        assert_eq!((next(&mut n), n.fallback), (Active::Dpdf, Fallback::None));
        run_until(&mut n, Active::Dpdf, 0);
        assert_eq!(run(&mut n, 3 * WINDOW as u64), 3 * WINDOW as u64);
    }

    /// A non-finite DPDFNet output passes the frame through and resets the network, whose
    /// recurrent state would otherwise carry the NaN for good.
    #[test]
    fn nan_output_resets_dpdfnet() {
        let mut n = ns();
        run(&mut n, 30);
        let state = |n: &Ns| {
            let mut s: Box<[f32; hollow_dpdf::STATE_LEN]> =
                vec![0f32; hollow_dpdf::STATE_LEN].try_into().unwrap();
            n.dpdf.as_ref().unwrap().den.export_state(&mut s);
            s
        };
        let fresh = {
            let mut s: Box<[f32; hollow_dpdf::STATE_LEN]> =
                vec![0f32; hollow_dpdf::STATE_LEN].try_into().unwrap();
            Denoiser::new(dpdf_shared().unwrap().model.clone()).export_state(&mut s);
            s
        };
        assert_ne!(state(&n), fresh, "30 frames moved the state");
        n.test_nan = true;
        assert!(step(&mut n).engine_error);
        n.test_nan = false;
        assert_eq!(state(&n), fresh, "reset after the non-finite output");
        assert_eq!(next(&mut n), Active::Dpdf, "one error is not a verdict");
    }

    fn nan_step(n: &mut Ns) {
        n.test_nan = true;
        step(n);
        n.test_nan = false;
    }

    /// Three non-finite outputs within 500 frames retire DPDFNet; spread wider, they do not.
    #[test]
    fn three_errors_in_a_window_retire_dpdfnet() {
        for (gap, retired) in [(ERR_WINDOW, true), (ERR_WINDOW + 1, false)] {
            let mut n = ns();
            n.test_ms = Some(1.0);
            run(&mut n, 2 * ERR_WINDOW);
            nan_step(&mut n);
            let first = n.first_error_frame;
            assert_eq!((n.errors, first), (1, n.frames));
            run(&mut n, gap / 2 - 1);
            nan_step(&mut n);
            let left = gap - (n.frames - first) - 1;
            run(&mut n, left);
            nan_step(&mut n);
            assert_eq!(n.frames - first, gap);
            let want = if retired {
                (Active::Rnn, Fallback::Error)
            } else {
                (Active::Dpdf, Fallback::None)
            };
            assert_eq!((next(&mut n), n.fallback), want, "gap {gap}");
        }
    }

    /// The error window restarts with the stream (the frame count does too).
    #[test]
    fn reset_restarts_the_error_window() {
        let mut n = ns();
        run(&mut n, ERR_WINDOW + 100);
        nan_step(&mut n);
        assert!(n.first_error_frame > ERR_WINDOW);
        n.reset();
        assert_eq!((n.errors, n.first_error_frame), (0, 0));
        run(&mut n, 1);
        nan_step(&mut n);
        assert_eq!((n.errors, n.first_error_frame), (1, 0));
    }
}
