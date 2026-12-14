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

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use hollow_dpdf::{Denoiser, Model, Precision, Weights};
use nnnoiseless::DenoiseState;

use crate::biquad::{Coef, State};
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
/// Live "cannot keep real time" (automatic mode only; a choice by name is never judged
/// on time): a window whose median frame takes half the 10 ms frame while its p99 is near
/// the frame. Preemption spikes move the p99 but not the median. A paced audio thread runs
/// at a lower clock than a busy one (an idle M4 takes about 5x its calibration time), so
/// the device pass's 2 to 3 ms frames are ordinary and sit at half of `LIVE_MEDIAN_MS`.
pub const LIVE_MEDIAN_MS: f32 = 5.0;
pub const LIVE_P99_MS: f32 = 8.0;
/// Calibration runs back to back, where the clock is at its highest, and judges the FAST
/// frames (10th percentile) because app start may load the machine. Fast frames over
/// half the frame time mean the device cannot keep up once paced (emulators: 70 to 170 ms);
/// anything subtler is left to the live verdict.
pub const CALIB_SLOW_MS: f32 = 5.0;
/// At or below this many logical CPU threads, automatic mode stays on RNNoise: a 2-core
/// sharer kept DPDFNet in real time yet lost about 18% of its screen share frame rate to
/// it (Dec 14 fleet A/B), which no timing verdict sees.
pub const FEW_CORES_MAX_THREADS: usize = 4;
/// A slow calibration is timed again after these waits (seconds from the verdict), in
/// case app start loaded the machine; the first fast re-time clears it for every chain.
const RETIME_AFTER_S: [u64; 4] = [20, 60, 180, 600];
/// A re-time that takes longer than this (warm-up included) keeps the slow verdict: the
/// device needs over 40 ms a frame.
const RETIME_BUDGET: Duration = Duration::from_secs(1);
const RETIME_WARM: usize = 3;
const RETIME_FRAMES: usize = 20;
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

/// Loud keep: the engines cut loud non-speech outright, and a laugh's breathy bursts or a
/// shout read as that (both engines' speech probes call them noise). A frame well above
/// the noise floor, within `LK_HANG_FRAMES` of speech, gets up to `keep_loud` of the
/// original back; a loud sound away from speech (typing, a door) stays suppressed. Opens
/// from `LK_LO_DB` above the floor, fully at `LK_HI_DB`.
const LK_LO_DB: f32 = 20.0;
const LK_HI_DB: f32 = 35.0;
/// Noise floor = the `LK_FLOOR_RANK`th quietest frame level (0 = the quietest) over this
/// many frames (1.5 s): a few odd frames (a gap's edge, a click of near silence) cannot
/// pull it down, and fewer counted frames than that leave it unknown.
const LK_FLOOR_FRAMES: usize = 150;
const LK_FLOOR_RANK: usize = 4;
/// Frames quieter than this never set the floor: digital silence (a capture gap, a
/// sanitized frame, start-up zeros, the delay line's zero fill) is no room, and one such
/// frame would make ordinary room noise read as loud for the next 1.5 s.
const LK_SILENT_DB: f32 = -100.0;
/// Frames after a speech frame the gate may open (1 s).
const LK_HANG_FRAMES: u32 = 100;
/// Gate time constants in frames (20 ms, 100 ms).
const LK_ATTACK_FRAMES: f32 = 2.0;
const LK_RELEASE_FRAMES: f32 = 10.0;
/// Level band: rumble and hum stay out of the floor and the frame level.
const LK_HP_HZ: f64 = 300.0;
/// Speech for the hang, all judged on the engine's output before any mix: the probe gives
/// it at least `LK_VAD`, it is voiced (`Voicing`), and the engine passed it about as it
/// came in (within `LK_KEPT_DB` of the aligned input either way). RNNoise's probe calls
/// broadband noise speech at any level and RNNoise then keeps some of it, but that noise
/// has no pitch; an output outweighing its input is a sound's tail smeared past its end.
const LK_VAD: f32 = 0.5;
const LK_KEPT_DB: f32 = 4.0;
/// Voicing: the best normalized correlation of this frame (decimated to 12 kHz) with its
/// own past at a pitch lag (60 to 400 Hz) reaches `VC_CORR`.
const VC_DECIM: usize = 4;
const VC_LEN: usize = FRAME / VC_DECIM;
const VC_MIN_LAG: usize = 30;
const VC_MAX_LAG: usize = 200;
const VC_CORR: f32 = 0.7;

/// Pitch check for the loud-keep gate's speech decision.
struct Voicing {
    /// 12 kHz history, newest last: the frame plus the longest lag.
    hist: [f32; VC_MAX_LAG + VC_LEN],
}

impl Voicing {
    fn new() -> Voicing {
        Voicing {
            hist: [0.0; VC_MAX_LAG + VC_LEN],
        }
    }

    /// Takes the next frame; returns its best pitch-lag correlation (0 for silence).
    fn next(&mut self, x: &[f32; FRAME]) -> f32 {
        let n = self.hist.len();
        self.hist.copy_within(VC_LEN.., 0);
        for (h, c) in self.hist[n - VC_LEN..]
            .iter_mut()
            .zip(x.as_chunks::<VC_DECIM>().0)
        {
            *h = c.iter().sum::<f32>() / VC_DECIM as f32;
        }
        let cur = &self.hist[n - VC_LEN..];
        let e0: f32 = cur.iter().map(|v| v * v).sum();
        // Also catches a non-finite frame.
        if e0.is_nan() || e0 <= 1e-12 {
            return 0.0;
        }
        let mut best = 0f32;
        for lag in VC_MIN_LAG..=VC_MAX_LAG {
            let past = &self.hist[n - VC_LEN - lag..n - lag];
            let (mut xy, mut e1) = (0f32, 0f32);
            for (a, b) in cur.iter().zip(past) {
                xy += a * b;
                e1 += b * b;
            }
            if e1 > 1e-12 {
                best = best.max(xy / (e0 * e1).sqrt());
            }
        }
        best
    }
}

/// The loud-keep gate: its dry share for each frame.
pub struct LoudKeep {
    hp: Coef,
    st: State,
    levels: [f32; LK_FLOOR_FRAMES],
    at: usize,
    since_speech: u32,
    att: f32,
    rel: f32,
    /// Current dry share, 0..keep.
    pub m: f32,
}

impl LoudKeep {
    pub fn new() -> LoudKeep {
        let mut k = LoudKeep {
            hp: Coef::highpass(LK_HP_HZ, std::f64::consts::FRAC_1_SQRT_2, 48000.0),
            st: State::default(),
            levels: [0.0; LK_FLOOR_FRAMES],
            at: 0,
            since_speech: u32::MAX,
            att: (-1.0 / LK_ATTACK_FRAMES).exp(),
            rel: (-1.0 / LK_RELEASE_FRAMES).exp(),
            m: 0.0,
        };
        k.reset();
        k
    }

    /// No floor is known until a counted frame, and the gate stays shut until then.
    pub fn reset(&mut self) {
        self.st = State::default();
        self.levels.fill(f32::MAX);
        self.at = 0;
        self.since_speech = u32::MAX;
        self.m = 0.0;
    }

    /// Takes the original frame (aligned with the engine's output) and whether the frame
    /// before was speech; returns this frame's dry share.
    pub fn next(&mut self, dry: &[f32], speech: bool, keep: f32) -> f32 {
        let mut e = 0f32;
        for &v in dry {
            let h = self.st.run(&self.hp, v);
            e += h * h;
        }
        self.st.flush();
        if !e.is_finite() {
            self.st = State::default();
        }
        // A silent frame (zeros, or DC only, as some muted devices send) or a non-finite one is
        // left out of the floor and never opens the gate. The high-pass's tail lets a gap's
        // first frame count; the floor's rank absorbs it.
        let level = 10.0 * (e / dry.len().max(1) as f32 + 1e-12).log10();
        let level = if level >= LK_SILENT_DB {
            level
        } else {
            f32::NEG_INFINITY
        };
        self.levels[self.at] = if level.is_finite() { level } else { f32::MAX };
        self.at = (self.at + 1) % LK_FLOOR_FRAMES;
        let mut sorted = self.levels;
        let floor = *sorted
            .select_nth_unstable_by(LK_FLOOR_RANK, |a, b| a.total_cmp(b))
            .1;
        self.since_speech = if speech {
            0
        } else {
            self.since_speech.saturating_add(1)
        };
        let t = ((level - floor - LK_LO_DB) / (LK_HI_DB - LK_LO_DB)).clamp(0.0, 1.0);
        let want = if self.since_speech <= LK_HANG_FRAMES && keep > 0.0 {
            keep * t * t * (3.0 - 2.0 * t)
        } else {
            0.0
        };
        let a = if want > self.m { self.att } else { self.rel };
        self.m = a * self.m + (1.0 - a) * want;
        if self.m < 1e-6 {
            self.m = 0.0;
        }
        self.m
    }
}

impl Default for LoudKeep {
    fn default() -> Self {
        Self::new()
    }
}

/// Engine in use, as the stats report it (seam 2 values).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Active {
    Off = 0,
    Dpdf = 1,
    Rnn = 2,
}

/// Why automatic mode is not on DPDFNet (seam 2 values). With DPDFNet chosen by name it
/// still runs, and `Slow` says this device cannot keep it in real time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    None = 0,
    Narrowband = 1,
    Slow = 2,
    Error = 3,
    /// A low-end device (`FEW_CORES_MAX_THREADS`): automatic mode never runs DPDFNet here.
    FewCores = 4,
}

/// The process-wide DPDFNet model and what its calibration found.
pub struct DpdfShared {
    pub model: Arc<Model>,
    pub precision: Precision,
    /// p99 and 10th percentile of the first calibration's frames, ms.
    pub calib_p99_ms: f32,
    pub calib_fast_ms: f32,
    /// The calibration verdict now: a later re-time may clear it, and every chain reads
    /// it each frame.
    pub slow: AtomicBool,
}

/// A device with `threads` logical CPU threads is low-end; an unknown count is not.
pub fn few_cores(threads: Option<usize>) -> bool {
    threads.is_some_and(|n| n <= FEW_CORES_MAX_THREADS)
}

/// This device's logical CPU threads, read once (None when the OS will not say). The
/// HARDWARE count: on Linux and Android `available_parallelism` reads the calling
/// thread's affinity and cgroup quota, and a phone answering a call from the background
/// sits in a small cpuset, which would mark an 8-core phone low-end for the process's
/// life. Windows (`GetSystemInfo`) and Apple (online cores) already count the hardware.
pub fn cpu_threads() -> Option<usize> {
    static THREADS: OnceLock<Option<usize>> = OnceLock::new();
    *THREADS.get_or_init(|| {
        let sys = |f: &str| {
            if cfg!(any(target_os = "linux", target_os = "android")) {
                std::fs::read_to_string(format!("/sys/devices/system/cpu/{f}")).ok()
            } else {
                None
            }
        };
        hardware_threads(
            sys("present").as_deref(),
            sys("possible").as_deref(),
            std::thread::available_parallelism().ok().map(|n| n.get()),
        )
    })
}

/// The kernel's `present` CPU list, else its `possible` list, else `fallback` (the
/// scheduler's count). `possible` can name hot-plug slots a VM never fills, so it is
/// only the second choice.
pub fn hardware_threads(
    present: Option<&str>,
    possible: Option<&str>,
    fallback: Option<usize>,
) -> Option<usize> {
    present
        .and_then(cpu_list_len)
        .or_else(|| possible.and_then(cpu_list_len))
        .or(fallback)
}

/// How many CPUs a sysfs CPU list ("0-7", "0,2-3") names; None for anything else.
pub fn cpu_list_len(list: &str) -> Option<usize> {
    let mut n = 0usize;
    for part in list.trim().split(',') {
        let (lo, hi) = match part.split_once('-') {
            Some((a, b)) => (a.parse::<usize>().ok()?, b.parse::<usize>().ok()?),
            None => {
                let c = part.parse::<usize>().ok()?;
                (c, c)
            }
        };
        n = n.checked_add(hi.checked_sub(lo)?.checked_add(1)?)?;
    }
    Some(n)
}

/// A slow calibration is re-timed only where automatic mode could use DPDFNet: on a
/// low-end device the timing runs would cost CPU during the very calls and shares the
/// few-cores rule protects.
pub fn retime_wanted(slow: bool, threads: Option<usize>) -> bool {
    slow && !few_cores(threads)
}

/// A slow calibration verdict says so (`CALIB_SLOW_MS`).
pub fn calib_says_slow(fast_ms: f32) -> bool {
    fast_ms > CALIB_SLOW_MS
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
            let slow = calib_says_slow(best.3);
            if retime_wanted(slow, cpu_threads()) {
                retime_later();
            }
            Ok(DpdfShared {
                model: best.0,
                precision: best.1,
                calib_p99_ms: best.2,
                calib_fast_ms: best.3,
                slow: AtomicBool::new(slow),
            })
        })
        .as_ref()
        .map_err(|e| e.clone())
}

/// Times the shared model again on a background thread after each `RETIME_AFTER_S` wait,
/// until one re-time is fast. Never blocks a chain; a chain on RNNoise picks DPDFNet up at
/// its next frame.
fn retime_later() {
    let spawned = std::thread::Builder::new()
        .name("hollow-dpdf-retime".into())
        .spawn(|| {
            let mut at = 0;
            for after in RETIME_AFTER_S {
                std::thread::sleep(Duration::from_secs(after - at));
                at = after;
                let Ok(s) = dpdf_shared() else { return };
                if rejudge(&s.slow, retime(&s.model, RETIME_BUDGET)) {
                    return;
                }
            }
        });
    // No thread: the first verdict stands, as before re-times existed.
    drop(spawned);
}

/// Applies a re-time's fast frames (None: over budget) to the verdict; true once the
/// verdict is fast.
pub fn rejudge(slow: &AtomicBool, fast_ms: Option<f32>) -> bool {
    if fast_ms.is_some_and(|f| !calib_says_slow(f)) {
        slow.store(false, Ordering::Release);
    }
    !slow.load(Ordering::Acquire)
}

/// The 10th percentile of a short timing run, or None once it overruns `budget`.
pub fn retime(m: &Arc<Model>, budget: Duration) -> Option<f32> {
    let start = Instant::now();
    let t = time_frames(m, RETIME_WARM, RETIME_FRAMES, || start.elapsed() > budget)?;
    Some(t[t.len() / 10])
}

/// (p99, 10th percentile, median) ms per frame over 60 frames of a test signal.
fn time_model(m: &Arc<Model>) -> (f32, f32, f32) {
    let t = time_frames(m, 10, 60, || false).unwrap_or_else(|| vec![0.0]);
    (t[t.len() * 99 / 100], t[t.len() / 10], t[t.len() / 2])
}

/// `count` sorted frame times after `warm` untimed frames, or None when `stop` says so
/// before a frame.
fn time_frames(
    m: &Arc<Model>,
    warm: usize,
    count: usize,
    stop: impl Fn() -> bool,
) -> Option<Vec<f32>> {
    let mut d = Denoiser::new(m.clone());
    let mut inp = [0f32; FRAME];
    let mut out = [0f32; FRAME];
    let mut t = Vec::with_capacity(count);
    for f in 0..warm + count {
        if stop() {
            return None;
        }
        for (i, s) in inp.iter_mut().enumerate() {
            let n = (f * FRAME + i) as f32 / 48000.0;
            *s = 0.1 * (2.0 * std::f32::consts::PI * 150.0 * n).sin()
                + 0.01 * (((f * FRAME + i) as f32 * 12.9898).sin() * 43758.547).fract();
        }
        let t0 = Instant::now();
        d.process_frame(&inp, &mut out);
        if f >= warm {
            t.push(t0.elapsed().as_secs_f32() * 1000.0);
        }
    }
    t.sort_by(|a, b| a.total_cmp(b));
    Some(t)
}

/// Live frame timing: EMA plus a median and p99 over the last `WINDOW` frames.
struct Timing {
    ema: f32,
    ring: [u8; WINDOW],
    hist: [u16; BINS],
    pos: usize,
    count: usize,
    p50: f32,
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
            p50: 0.0,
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
            let (half, most) = (n.div_ceil(2), n - n / 100);
            let mut seen = 0usize;
            let mut got_half = false;
            for (b, &c) in self.hist.iter().enumerate() {
                seen += c as usize;
                if !got_half && seen >= half {
                    self.p50 = (b as f32 + 1.0) / 10.0;
                    got_half = true;
                }
                if seen >= most {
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
    /// The process's calibration verdict, read every frame (a re-time may clear it).
    calib_slow: &'static AtomicBool,
    /// The settings ask for automatic choice: the only mode judged on time.
    auto: bool,
    /// A low-end device (`few_cores`): automatic mode keeps off DPDFNet for the handle's
    /// life, whatever a timing verdict or re-time says.
    few_cores: bool,
    /// Live verdict: DPDFNet stays out until this frame, then is tried again.
    slow_until: u64,
    retry_wait: u64,
    bad_windows: u32,
    clean_windows: u32,
    /// DPDFNet chosen by name and its last timing window was too slow: reported only, it
    /// never moves the engine nor counts for automatic mode.
    named_slow: bool,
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
    /// Settings' `keep_loud`: the most the loud-keep gate mixes back.
    pub keep_loud: f32,
    loud: LoudKeep,
    /// The mix share the last frame ended on.
    mix_prev: f32,
    /// The gate's speech probe called the last frame speech. It hears the engine output
    /// before the strength and loud-keep mix: never the gate's own share (which would hold
    /// the gate open on the noise it lets back) nor raw or leaked noise (RNNoise's own
    /// probability reads the raw input and calls loud broadband noise speech).
    gate_speech: bool,
    voicing: Voicing,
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
        static NOT_SLOW: AtomicBool = AtomicBool::new(false);
        let calib_slow = shared.as_ref().map(|s| &s.slow).unwrap_or(&NOT_SLOW);
        Ns {
            failed: dpdf.is_none(),
            dpdf,
            rnn: Rnn::new(),
            probe: Rnn::new(),
            dry: vec![0.0; DPDF_DELAY + FRAME],
            active: Active::Off,
            incoming: None,
            fallback: Fallback::None,
            calib_slow,
            auto: true,
            few_cores: few_cores(cpu_threads()),
            slow_until: 0,
            retry_wait: RETRY_FIRST,
            bad_windows: 0,
            clean_windows: 0,
            named_slow: false,
            offline: false,
            errors: 0,
            first_error_frame: 0,
            frames: 0,
            timing: Timing::new(),
            mix: [0.0; FRAME],
            strength: 1.0,
            keep_loud: 0.0,
            loud: LoudKeep::new(),
            mix_prev: 0.0,
            gate_speech: false,
            voicing: Voicing::new(),
            last_vad: -1.0,
            rnn_vad: 0.0,
            #[cfg(test)]
            test_ms: None,
            #[cfg(test)]
            test_nan: false,
        }
    }

    /// Picks the engine the settings and the circumstances call for. An engine chosen by
    /// name runs whatever its timing; only a failure takes DPDFNet away from it.
    pub fn want(&mut self, on: bool, engine: Engine, narrowband: bool) -> Active {
        let mut fb = Fallback::None;
        let auto = engine == Engine::Auto;
        if auto != self.auto {
            // Frames timed under a choice by name never count for or against automatic mode.
            self.auto = auto;
            self.timing.clear();
            self.bad_windows = 0;
            self.clean_windows = 0;
            self.named_slow = false;
        }
        let w = if !on {
            Active::Off
        } else {
            match engine {
                Engine::Rnnoise => Active::Rnn,
                Engine::Dpdfnet | Engine::Auto => {
                    // Before every timing verdict: no re-time or retry may undo it.
                    if self.auto && self.few_cores {
                        fb = Fallback::FewCores;
                        Active::Rnn
                    } else if self.failed {
                        fb = Fallback::Error;
                        Active::Rnn
                    } else if self.auto && self.slow() {
                        fb = Fallback::Slow;
                        Active::Rnn
                    } else if self.auto && narrowband {
                        fb = Fallback::Narrowband;
                        Active::Rnn
                    } else {
                        if !self.auto && (self.slow() || (self.named_slow && !self.offline)) {
                            fb = Fallback::Slow;
                        }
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

    /// A timing verdict (calibration or live) keeps automatic mode off DPDFNet now.
    fn slow(&self) -> bool {
        !self.offline && (self.calib_slow.load(Ordering::Relaxed) || self.frames < self.slow_until)
    }

    /// Judges this handle by `threads` logical CPU threads instead of the machine's.
    pub fn set_cpu_threads(&mut self, threads: Option<usize>) {
        self.few_cores = few_cores(threads);
    }

    /// Offline render: drops the slow verdict (calibration or live) and takes no new one.
    pub fn set_offline(&mut self, on: bool) {
        self.offline = on;
        if on {
            self.slow_until = 0;
        }
    }

    /// Strength without a ramp (a new chain).
    pub fn set_strength_now(&mut self, s: f32) {
        self.strength = s;
        self.mix_prev = share(s, self.loud.m);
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
        self.loud.reset();
        if let Some((a, _)) = self.incoming.take() {
            self.active = a;
        }
        self.frames = 0;
        self.gate_speech = false;
        self.last_vad = -1.0;
        self.rnn_vad = 0.0;
        self.timing.clear();
        self.slow_until = 0;
        self.retry_wait = RETRY_FIRST;
        self.bad_windows = 0;
        self.clean_windows = 0;
        self.named_slow = false;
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
        // The gate reads the original as it lines up with this frame's engine output.
        let d = delay_of(active);
        self.loud.next(
            &self.dry[n - FRAME - d..n - d],
            self.gate_speech,
            self.keep_loud,
        );
        let (mut vad, mut bad) = self.run_engine(active, &input, x);
        if bad {
            // Pass the frame through (delayed like the engine) rather than a hole.
            self.dry_into(active, x);
        }
        // The engine's output before the strength and loud-keep mix.
        let mut engine_out = *x;
        self.apply_strength(active, x);

        if let Some((next, left)) = self.incoming {
            let mut other = [0f32; FRAME];
            let (v2, bad2) = self.run_engine(next, &input, &mut other);
            if bad2 {
                self.dry_into(next, &mut other);
            }
            let other_out = other;
            self.apply_strength(next, &mut other);
            if left == 0 {
                for (i, (a, b)) in x.iter_mut().zip(other.iter()).enumerate() {
                    let t = (i + 1) as f32 / FRAME as f32;
                    *a = *a * (1.0 - t) + b * t;
                    engine_out[i] = engine_out[i] * (1.0 - t) + other_out[i] * t;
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

        // With the gate on, the probe hears the engine output (the leveler's probability on
        // DPDFNet then comes from it too); off, everything is as it was before the gate.
        let keep = self.keep_loud > 0.0;
        let mut gate_vad = 0.0;
        if (self.active != Active::Rnn || vad < 0.0) && !self.probe.broken {
            vad = self.probe_vad(if keep { &engine_out } else { x });
            gate_vad = vad;
        } else if keep && !self.probe.broken {
            gate_vad = self.probe_vad(&engine_out);
        }
        self.gate_speech = keep && self.gate_hears_speech(&engine_out, gate_vad, d, bad);
        self.mix_prev = share(self.strength, self.loud.m);
        self.frames += 1;
        self.judge(bad);
        self.last_vad = vad;
        NsOut {
            vad,
            engine_error: bad,
        }
    }

    /// Whether the engine's output `out` (before any mix) is speech for the loud-keep
    /// gate's hang; `d` aligns the input with it. A passed-through frame (engine error) is
    /// the raw input, never speech.
    fn gate_hears_speech(&mut self, out: &[f32; FRAME], vad: f32, d: usize, bad: bool) -> bool {
        let pitch = self.voicing.next(out);
        let e = |v: &[f32]| v.iter().map(|s| s * s).sum::<f32>();
        let n = self.dry.len();
        let (eo, ei) = (e(out), e(&self.dry[n - FRAME - d..n - d]));
        let k = 10f32.powf(LK_KEPT_DB / 10.0);
        !bad && vad >= LK_VAD && pitch >= VC_CORR && eo * k >= ei && eo <= ei * k
    }

    /// The probe's speech probability for `x`; 0 if it produced a non-finite value.
    fn probe_vad(&mut self, x: &[f32; FRAME]) -> f32 {
        let vad = self.probe.run(x).clamp(0.0, 1.0);
        if !vad.is_finite() || self.probe.out.iter().any(|v| !v.is_finite()) {
            self.probe.recover();
            return 0.0;
        }
        vad
    }

    fn dry_into(&self, engine: Active, out: &mut [f32; FRAME]) {
        let n = self.dry.len();
        let d = delay_of(engine);
        out.copy_from_slice(&self.dry[n - FRAME - d..n - d]);
    }

    /// Strength below 1 mixes the original back: noise is cut by at most 60 dB x strength,
    /// speech level stays (the engine's speech and the dry speech add to one).
    /// The loud-keep gate's share adds on top. The mix moves from the last frame's amount
    /// to this frame's across the frame.
    fn apply_strength(&mut self, engine: Active, out: &mut [f32; FRAME]) {
        let (m0, m1) = (self.mix_prev, share(self.strength, self.loud.m));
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

    /// Live verdicts: `BAD_WINDOWS` slow windows in a row (automatic mode only) put DPDFNet
    /// out for the retry wait; repeated non-finite output retires it for good.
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
        if !self.auto {
            self.named_slow = too_slow(&self.timing);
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

/// Dry share of the strength mix and the loud-keep gate together. With the gate shut it
/// is exactly the strength mix, so keep_loud 0 changes no sample.
fn share(strength: f32, loud: f32) -> f32 {
    if loud == 0.0 {
        return mix_of(strength);
    }
    1.0 - (1.0 - mix_of(strength)) * (1.0 - loud)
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
    t.p50 > LIVE_MEDIAN_MS && t.p99 > LIVE_P99_MS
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

    /// Only a device that cannot keep real time loses DPDFNet: a window whose typical
    /// frame takes half of the 10 ms frame while its p99 nears the frame. The device pass
    /// (Dec 13) timed DPDFNet at 2.1 to 2.4 ms a frame on an iPhone 13 mini and 2 to 3 ms
    /// on an M4's capture thread, with spikes past 4 ms: comfortably real time.
    #[test]
    fn slow_verdict_needs_a_slow_device() {
        assert!(!too_slow(&window(2.4, 6.5, 20)), "iPhone 13 mini");
        assert!(!too_slow(&window(3.0, 7.9, 25)), "M4 capture thread");
        assert!(
            !too_slow(&window(1.0, 9.9, 50)),
            "preemption spikes on a fast device"
        );
        assert!(!too_slow(&window(4.5, 9.5, 10)), "busy but keeping up");
        assert!(
            too_slow(&window(5.5, 9.0, 50)),
            "half the frame, p99 at the deadline"
        );
        assert!(
            too_slow(&window(8.5, 8.5, 1)),
            "every frame near the deadline"
        );
        assert!(
            !too_slow(&window(5.5, 7.0, 50)),
            "slow but steady, p99 well inside"
        );
    }

    /// White noise at `db` dBFS RMS, deterministic.
    fn noise(seed: &mut u32, db: f32) -> [f32; FRAME] {
        let amp = 10f32.powf(db / 20.0) * 3f32.sqrt();
        std::array::from_fn(|_| {
            *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            amp * ((*seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0)
        })
    }

    /// Runs `frames` frames of `db` noise through the gate; returns the last share.
    fn lk(
        k: &mut LoudKeep,
        seed: &mut u32,
        frames: usize,
        db: f32,
        speech: bool,
        keep: f32,
    ) -> f32 {
        let mut m = 0.0;
        for _ in 0..frames {
            m = k.next(&noise(seed, db), speech, keep);
        }
        m
    }

    #[test]
    fn loud_keep_opens_on_loud_frames_next_to_speech() {
        let (mut k, mut seed) = (LoudKeep::new(), 7u32);
        assert_eq!(
            lk(&mut k, &mut seed, 150, -70.0, false, 0.6),
            0.0,
            "floor alone"
        );
        lk(&mut k, &mut seed, 20, -30.0, true, 0.6);
        // A laugh burst right after speech, which the probe calls noise.
        let m = lk(&mut k, &mut seed, 30, -25.0, false, 0.6);
        assert!(m > 0.55 && m <= 0.6, "burst after speech: share {m}");
        // It fades out over the release (no click as the burst ends), then closes.
        let m = lk(&mut k, &mut seed, 3, -70.0, false, 0.6);
        assert!(m > 0.3, "3 frames after: share {m}");
        let m = lk(&mut k, &mut seed, 100, -70.0, false, 0.6);
        assert!(m < 0.01, "pause after: share {m}");
    }

    #[test]
    fn loud_keep_stays_shut_away_from_speech() {
        let (mut k, mut seed) = (LoudKeep::new(), 9u32);
        lk(&mut k, &mut seed, 150, -70.0, false, 0.6);
        assert_eq!(
            lk(&mut k, &mut seed, 50, -25.0, false, 0.6),
            0.0,
            "no speech ever"
        );
        lk(&mut k, &mut seed, 10, -30.0, true, 0.6);
        lk(
            &mut k,
            &mut seed,
            (LK_HANG_FRAMES + 5) as usize,
            -70.0,
            false,
            0.6,
        );
        let m = lk(&mut k, &mut seed, 30, -25.0, false, 0.6);
        assert!(m < 1e-3, "burst past the hang: share {m}");
    }

    #[test]
    fn loud_keep_stays_shut_near_the_floor_and_when_off() {
        let (mut k, mut seed) = (LoudKeep::new(), 11u32);
        lk(&mut k, &mut seed, 150, -50.0, false, 0.6);
        let m = lk(&mut k, &mut seed, 30, -38.0, true, 0.6);
        assert!(m < 0.01, "12 dB over the floor: share {m}");
        let (mut k, mut seed) = (LoudKeep::new(), 11u32);
        lk(&mut k, &mut seed, 150, -70.0, false, 0.0);
        lk(&mut k, &mut seed, 10, -30.0, true, 0.0);
        assert_eq!(lk(&mut k, &mut seed, 30, -25.0, false, 0.0), 0.0, "keep 0");
        // A fresh gate knows no floor: loud speech from the first frame never opens it.
        let (mut k, mut seed) = (LoudKeep::new(), 13u32);
        assert!(
            lk(&mut k, &mut seed, 30, -25.0, true, 0.6) < 0.01,
            "no floor yet"
        );
    }

    /// The floor counts only frames with sound in them: one digitally silent frame (a
    /// capture gap, a sanitized frame) or a non-finite one never makes the room "loud".
    #[test]
    fn loud_keep_floor_skips_silent_frames() {
        let share_after = |gap: Option<f32>| {
            let (mut k, mut seed) = (LoudKeep::new(), 15u32);
            for i in 0..150 {
                let f = match gap {
                    Some(v) if i == 140 => [v; FRAME],
                    _ => noise(&mut seed, -60.0),
                };
                k.next(&f, false, 0.6);
            }
            // Room noise while the probe hears speech (talking over the room).
            lk(&mut k, &mut seed, 30, -60.0, true, 0.6)
        };
        assert!(share_after(None) < 0.01, "steady room");
        for v in [0.0, 1e-7, 3e-5, f32::NAN] {
            let m = share_after(Some(v));
            assert!(m < 0.01, "one frame of {v} 0.1 s earlier: share {m}");
        }
        // A muted device's run of zeros or of DC (a quarter of the window).
        for v in [0.0, 3e-5] {
            let (mut k, mut seed) = (LoudKeep::new(), 15u32);
            for i in 0..150 {
                let f = if (100..140).contains(&i) {
                    [v; FRAME]
                } else {
                    noise(&mut seed, -60.0)
                };
                k.next(&f, false, 0.6);
            }
            let m = lk(&mut k, &mut seed, 30, -60.0, true, 0.6);
            assert!(m < 0.01, "40 frames of {v}: share {m}");
        }
        // Only silence so far: no floor, the gate stays shut.
        let (mut k, mut seed) = (LoudKeep::new(), 17u32);
        for _ in 0..50 {
            k.next(&[0.0; FRAME], true, 0.6);
        }
        assert_eq!(lk(&mut k, &mut seed, 30, -25.0, true, 0.6), 0.0, "no floor");
    }

    /// A new stream's delay line is zero-filled: those warm-up frames are no floor.
    #[test]
    fn loud_keep_floor_skips_the_warm_up() {
        for e in [Engine::Dpdfnet, Engine::Rnnoise] {
            let mut n = ns();
            let mut seed = 19u32;
            for _ in 0..20 {
                let w = n.want(true, e, false);
                n.select(w);
                n.process(&mut noise(&mut seed, -60.0));
            }
            let floor = n.loud.levels.iter().copied().fold(f32::MAX, f32::min);
            assert!(n.loud.levels.iter().filter(|l| **l < -80.0).count() == 0);
            assert!(floor > -62.0 && floor < -59.0, "{e:?}: floor {floor}");
        }
    }

    /// keep_loud 0 changes no sample at any strength: the mix is exactly the strength mix.
    #[test]
    fn a_shut_gate_is_exactly_the_strength_mix() {
        for i in 0..=1000 {
            let s = i as f32 / 1000.0;
            assert_eq!(share(s, 0.0).to_bits(), mix_of(s).to_bits(), "strength {s}");
        }
    }

    /// A frame of a 125 Hz pulse train (voiced) at about `db` dBFS.
    fn voiced(k: usize, db: f32) -> [f32; FRAME] {
        let amp = 10f32.powf(db / 20.0) * 6.0;
        std::array::from_fn(|i| {
            let n = k * FRAME + i;
            if n % 384 < 8 {
                amp
            } else {
                -amp * 8.0 / 376.0
            }
        })
    }

    /// The gate's speech needs all three: the probe's word, a pitch, and an engine that
    /// passed the frame about as it came in.
    #[test]
    fn gate_speech_needs_probe_pitch_and_a_kept_frame() {
        let mut n = ns();
        let d = 0;
        let hears = |n: &mut Ns, out: [f32; FRAME], dry: [f32; FRAME], vad: f32, bad: bool| {
            let len = n.dry.len();
            n.dry[len - FRAME..].copy_from_slice(&dry);
            n.gate_hears_speech(&out, vad, d, bad)
        };
        let mut seed = 23u32;
        let mut k = 0;
        let mut v = |db: f32| {
            k += 1;
            voiced(k, db)
        };
        for _ in 0..3 {
            let f = v(-30.0);
            hears(&mut n, f, f, 0.9, false);
        }
        let f = v(-30.0);
        assert!(hears(&mut n, f, f, 0.9, false), "voiced, kept, probe sure");
        let f = v(-30.0);
        assert!(!hears(&mut n, f, f, 0.3, false), "the probe says no");
        let f = v(-30.0);
        assert!(!hears(&mut n, f, f, 0.9, true), "a passed-through frame");
        let f = v(-30.0);
        let louder = f.map(|s| s * 3.2);
        assert!(
            !hears(&mut n, f, louder, 0.9, false),
            "the engine took 10 dB off"
        );
        let f = v(-30.0);
        let quieter = f.map(|s| s / 3.2);
        assert!(
            !hears(&mut n, f, quieter, 0.9, false),
            "a tail past its input"
        );
        let f = v(-30.0);
        assert!(hears(&mut n, f, f, 0.9, false), "voiced again");
        for _ in 0..3 {
            let f = noise(&mut seed, -30.0);
            hears(&mut n, f, f, 0.9, false);
        }
        let quiet = (0..50)
            .filter(|_| {
                let f = noise(&mut seed, -30.0);
                hears(&mut n, f, f, 0.9, false)
            })
            .count();
        assert_eq!(quiet, 0, "white noise the probe calls speech has no pitch");
    }

    /// In the engine: a loud burst with no speech before it (the probe hears DPDFNet's
    /// output, where the burst is gone) stays suppressed whatever `keep_loud` says.
    #[test]
    fn loud_keep_in_ns_waits_for_the_speech_probe() {
        let level = |keep: f32| {
            let mut n = ns();
            n.keep_loud = keep;
            let mut seed = 21u32;
            let mut e = 0f32;
            for i in 0..200 {
                let w = n.want(true, Engine::Dpdfnet, false);
                n.select(w);
                let mut x = noise(&mut seed, if i < 150 { -70.0 } else { -24.0 });
                n.process(&mut x);
                if i >= 170 {
                    e += x.iter().map(|v| v * v).sum::<f32>();
                }
            }
            10.0 * (e / (30 * FRAME) as f32).log10()
        };
        let (off, on) = (level(0.0), level(0.6));
        assert!(
            off < -40.0,
            "DPDFNet must cut the burst for this to mean anything: {off:.1}"
        );
        assert!(
            (on - off).abs() < 1.0,
            "burst without speech: {off:.1} -> {on:.1} dB"
        );
    }

    /// A chain on DPDFNet whatever this machine's calibration said.
    fn ns() -> Ns {
        let mut n = Ns::new();
        assert!(n.dpdf.is_some(), "DPDFNet model");
        n.calib_slow = Box::leak(Box::new(AtomicBool::new(false)));
        n.set_cpu_threads(Some(8));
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
        step_e(n, Engine::Auto)
    }

    fn step_e(n: &mut Ns, e: Engine) -> NsOut {
        let w = n.want(true, e, false);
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

    /// `count` frames with the settings asking for `e`; how many ran on DPDFNet.
    fn run_e(n: &mut Ns, e: Engine, count: u64) -> u64 {
        (0..count)
            .filter(|_| {
                step_e(n, e);
                n.active() == Active::Dpdf
            })
            .count() as u64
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
                assert_eq!(
                    got, p,
                    "frame {k}: the probability of the audio it returned"
                );
                if p != want {
                    moved += 1;
                }
            }
            prev = Some(want.clamp(0.0, 1.0));
        }
        assert!(
            moved > 50,
            "the probability barely moved ({moved}): the test proves nothing"
        );
    }

    /// One burst of slow frames (a compile, a game loading) spoils one timing window; that
    /// alone never takes DPDFNet away.
    #[test]
    fn one_slow_window_keeps_dpdfnet() {
        let mut n = ns();
        for _ in 0..3 {
            n.test_ms = Some(1.0);
            run(&mut n, WINDOW as u64 - 260);
            n.test_ms = Some(9.0);
            run(&mut n, 260);
            assert!(too_slow(&n.timing), "a bad window: {}", n.timing.p50);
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

    /// The device pass's frame times, held for minutes, keep automatic mode on DPDFNet.
    #[test]
    fn device_pass_timings_keep_dpdfnet() {
        let mut n = ns();
        n.test_ms = Some(4.9);
        let frames = 8 * WINDOW as u64;
        assert_eq!(run(&mut n, frames), frames);
        assert_eq!((next(&mut n), n.fallback), (Active::Dpdf, Fallback::None));
    }

    /// DPDFNet chosen by name stays DPDFNet however slow its frames, and the slow windows
    /// it ran are not held against automatic mode afterwards.
    #[test]
    fn explicit_dpdfnet_never_falls_back_for_time() {
        let mut n = ns();
        n.test_ms = Some(50.0);
        let frames = 6 * WINDOW as u64;
        assert_eq!(run_e(&mut n, Engine::Dpdfnet, frames), frames);
        assert_eq!(
            (n.want(true, Engine::Dpdfnet, false), n.fallback),
            (Active::Dpdf, Fallback::Slow),
            "it runs, and says the device cannot keep up"
        );
        assert_eq!(next(&mut n), Active::Dpdf, "automatic mode judges afresh");
        run(&mut n, 2 * WINDOW as u64);
        assert_eq!((next(&mut n), n.fallback), (Active::Rnn, Fallback::Slow));
        assert_eq!(
            (n.want(true, Engine::Dpdfnet, false), n.fallback),
            (Active::Dpdf, Fallback::Slow),
            "a choice by name overrides the automatic verdict"
        );
        assert_eq!(
            (n.want(true, Engine::Dpdfnet, true), n.fallback),
            (Active::Dpdf, Fallback::Slow),
            "narrowband too"
        );
    }

    /// DPDFNet chosen by name on a device that keeps up reports nothing; one that falls
    /// behind says so window by window, and the report never outlives the choice.
    #[test]
    fn explicit_dpdfnet_reports_a_slow_device() {
        let mut n = ns();
        n.test_ms = Some(1.0);
        run_e(&mut n, Engine::Dpdfnet, WINDOW as u64);
        assert_eq!(
            (n.want(true, Engine::Dpdfnet, false), n.fallback),
            (Active::Dpdf, Fallback::None)
        );
        n.test_ms = Some(9.0);
        run_e(&mut n, Engine::Dpdfnet, WINDOW as u64);
        assert_eq!(
            (n.want(true, Engine::Dpdfnet, false), n.fallback),
            (Active::Dpdf, Fallback::Slow)
        );
        n.test_ms = Some(1.0);
        run_e(&mut n, Engine::Dpdfnet, WINDOW as u64);
        assert_eq!(
            (n.want(true, Engine::Dpdfnet, false), n.fallback),
            (Active::Dpdf, Fallback::None),
            "a good window clears it"
        );
        n.test_ms = Some(9.0);
        run_e(&mut n, Engine::Dpdfnet, WINDOW as u64);
        assert_eq!(next(&mut n), Active::Dpdf, "automatic mode starts clean");
        assert_eq!(n.fallback, Fallback::None);
        assert_eq!(
            (n.want(true, Engine::Dpdfnet, false), n.fallback),
            (Active::Dpdf, Fallback::None),
            "back to the choice by name: no report from before"
        );
        run_e(&mut n, Engine::Dpdfnet, WINDOW as u64);
        assert_eq!(
            (n.want(true, Engine::Dpdfnet, false), n.fallback),
            (Active::Dpdf, Fallback::Slow)
        );
        n.set_offline(true);
        assert_eq!(
            (n.want(true, Engine::Dpdfnet, false), n.fallback),
            (Active::Dpdf, Fallback::None),
            "a file render is never slow"
        );
    }

    /// Windows timed while an engine was chosen by name never count for or against
    /// automatic mode: not as a bad window, not inside the window it shares with automatic
    /// frames, not as a clean one.
    #[test]
    fn a_choice_by_name_leaves_no_timing_behind() {
        let mut n = ns();
        n.test_ms = Some(9.0);
        run(&mut n, WINDOW as u64);
        assert_eq!(n.bad_windows, 1, "one bad automatic window");
        n.test_ms = Some(50.0);
        run_e(&mut n, Engine::Dpdfnet, WINDOW as u64 - 100);
        n.test_ms = Some(9.0);
        let on = run_until(&mut n, Active::Rnn, 3 * WINDOW as u64);
        assert!(
            on >= 2 * WINDOW as u64,
            "the verdict took {on} automatic frames, not two fresh windows"
        );

        // Clean windows before a choice by name do not join those after it.
        let mut n = ns();
        n.retry_wait = 2 * RETRY_FIRST;
        n.test_ms = Some(1.0);
        run(&mut n, (CLEAN_WINDOWS as u64 - 1) * WINDOW as u64);
        run_e(&mut n, Engine::Dpdfnet, 50);
        run(&mut n, WINDOW as u64);
        assert_eq!(n.retry_wait, 2 * RETRY_FIRST, "not a clean minute in a row");
    }

    /// DPDFNet chosen by name falls back only when it fails, and says so.
    #[test]
    fn explicit_dpdfnet_falls_back_only_on_errors() {
        let mut n = ns();
        n.test_ms = Some(1.0);
        run_e(&mut n, Engine::Dpdfnet, 10);
        for _ in 0..ERR_LIMIT {
            n.test_nan = true;
            step_e(&mut n, Engine::Dpdfnet);
            n.test_nan = false;
        }
        assert_eq!(
            (n.want(true, Engine::Dpdfnet, false), n.fallback),
            (Active::Rnn, Fallback::Error)
        );
        assert_eq!(
            (n.want(true, Engine::Rnnoise, false), n.fallback),
            (Active::Rnn, Fallback::None),
            "RNNoise chosen by name is no fallback"
        );
    }

    /// Calibration says slow only for a device that cannot do a frame in half the frame
    /// time at full clock: the emulators (70 to 170 ms), never an M4 (0.5 ms) or a phone.
    #[test]
    fn calibration_judges_against_the_frame() {
        for fast in [0.52, 2.4, 4.9, CALIB_SLOW_MS] {
            assert!(!calib_says_slow(fast), "{fast} ms");
        }
        for fast in [5.2, 71.0, 172.0] {
            assert!(calib_says_slow(fast), "{fast} ms");
        }
    }

    /// A re-time clears a slow verdict only when it was fast, and never sets one.
    #[test]
    fn rejudge_clears_only_on_a_fast_retime() {
        let slow = AtomicBool::new(true);
        assert!(!rejudge(&slow, None), "over budget");
        assert!(!rejudge(&slow, Some(71.0)), "still slow");
        assert!(slow.load(Ordering::Relaxed));
        assert!(rejudge(&slow, Some(0.6)));
        assert!(!slow.load(Ordering::Relaxed));
        assert!(
            rejudge(&slow, Some(71.0)),
            "a re-time never makes a verdict"
        );
        assert!(!slow.load(Ordering::Relaxed));
    }

    /// The re-time measures this (fast) machine within its budget, and gives up past it.
    #[test]
    fn retime_measures_within_its_budget() {
        let m = &dpdf_shared().unwrap().model;
        let fast = retime(m, RETIME_BUDGET).expect("within the budget");
        assert!(fast > 0.0 && !calib_says_slow(fast), "{fast} ms");
        assert_eq!(retime(m, Duration::ZERO), None);
    }

    /// Every frame reads the process's calibration verdict, so a re-time that clears it
    /// puts a running chain in automatic mode back on DPDFNet; a choice by name and an
    /// offline render never heed it.
    #[test]
    fn calibration_verdict_is_read_every_frame() {
        let mut n = ns();
        let verdict: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(true)));
        n.calib_slow = verdict;
        assert_eq!((next(&mut n), n.fallback), (Active::Rnn, Fallback::Slow));
        assert_eq!(
            (n.want(true, Engine::Dpdfnet, false), n.fallback),
            (Active::Dpdf, Fallback::Slow)
        );
        run(&mut n, 20);
        assert_eq!(n.active(), Active::Rnn);
        verdict.store(false, Ordering::Relaxed);
        assert_eq!((next(&mut n), n.fallback), (Active::Dpdf, Fallback::None));
        verdict.store(true, Ordering::Relaxed);
        n.set_offline(true);
        assert_eq!((next(&mut n), n.fallback), (Active::Dpdf, Fallback::None));
    }

    /// A low-end device stays off DPDFNet in automatic mode whatever the timing says: a
    /// re-time clearing the calibration verdict, a live retry coming due, an offline render.
    /// Chosen by name DPDFNet runs, and only its own failure moves it.
    #[test]
    fn few_cores_never_flip_automatic_back_to_dpdfnet() {
        let mut n = ns();
        let verdict: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(true)));
        n.calib_slow = verdict;
        n.test_ms = Some(1.0);
        n.set_cpu_threads(Some(4));
        assert_eq!(
            (next(&mut n), n.fallback),
            (Active::Rnn, Fallback::FewCores)
        );
        assert!(
            rejudge(verdict, Some(0.1)),
            "a fast re-time clears the verdict"
        );
        assert_eq!(run(&mut n, 3 * WINDOW as u64 + RETRY_FIRST), 0);
        assert_eq!(
            (next(&mut n), n.fallback),
            (Active::Rnn, Fallback::FewCores)
        );
        assert_eq!(
            (n.want(true, Engine::Auto, true), n.fallback),
            (Active::Rnn, Fallback::FewCores),
            "narrowband too: the device is the reason that lasts"
        );
        n.set_offline(true);
        assert_eq!(
            (next(&mut n), n.fallback),
            (Active::Rnn, Fallback::FewCores)
        );
        n.set_offline(false);

        assert!(
            run_e(&mut n, Engine::Dpdfnet, 50) > 0,
            "DPDFNet by name runs"
        );
        assert_eq!(n.fallback, Fallback::None);
        assert_eq!(
            (next(&mut n), n.fallback),
            (Active::Rnn, Fallback::FewCores)
        );
        n.failed = true;
        assert_eq!(
            (next(&mut n), n.fallback),
            (Active::Rnn, Fallback::FewCores)
        );
        assert_eq!(
            (n.want(true, Engine::Dpdfnet, false), n.fallback),
            (Active::Rnn, Fallback::Error)
        );

        n.failed = false;
        n.set_cpu_threads(Some(5));
        assert_eq!((next(&mut n), n.fallback), (Active::Dpdf, Fallback::None));
    }

    #[test]
    fn few_cores_means_four_threads_or_fewer() {
        for t in 1..=4 {
            assert!(few_cores(Some(t)), "{t}");
        }
        for t in [5, 6, 8, 64] {
            assert!(!few_cores(Some(t)), "{t}");
        }
        assert!(!few_cores(None), "an unknown count is not low-end");
    }

    /// A new chain judges this machine's own thread count.
    #[test]
    fn chains_read_this_machines_threads() {
        let t = cpu_threads();
        assert!(t.is_some_and(|n| n > 0), "every test machine says: {t:?}");
        if !cfg!(any(target_os = "linux", target_os = "android")) {
            let sched = std::thread::available_parallelism().ok().map(|n| n.get());
            assert_eq!(t, sched);
        } else if let Ok(present) = std::fs::read_to_string("/sys/devices/system/cpu/present") {
            assert_eq!(t, cpu_list_len(&present), "the kernel's list: {present:?}");
        }
        assert_eq!(Ns::new().few_cores, few_cores(t));
    }

    /// The hardware count comes from the kernel's CPU lists, never the cpuset a thread
    /// happens to sit in.
    #[test]
    fn hardware_threads_read_the_kernel_cpu_lists() {
        assert_eq!(cpu_list_len("0-7\n"), Some(8));
        assert_eq!(cpu_list_len("0"), Some(1));
        assert_eq!(cpu_list_len("0,2-3"), Some(3));
        assert_eq!(cpu_list_len("0-3,8-11"), Some(8));
        for bad in [
            "",
            "\n",
            "x",
            "3-1",
            "0-",
            "-1",
            "0,,1",
            "0-18446744073709551615",
        ] {
            assert_eq!(cpu_list_len(bad), None, "{bad:?}");
        }
        // A phone in a background cpuset: the scheduler sees 2, the kernel lists 8.
        assert_eq!(hardware_threads(Some("0-7"), Some("0-7"), Some(2)), Some(8));
        assert_eq!(
            hardware_threads(Some("0-3"), Some("0-63"), Some(4)),
            Some(4)
        );
        assert_eq!(hardware_threads(None, Some("0-5"), Some(2)), Some(6));
        assert_eq!(hardware_threads(Some("junk"), None, Some(2)), Some(2));
        assert_eq!(hardware_threads(None, None, None), None);
    }

    /// A low-end device never re-times a slow calibration; others do, an unknown count too.
    #[test]
    fn few_cores_skip_the_retime() {
        assert!(!retime_wanted(true, Some(4)));
        assert!(!retime_wanted(true, Some(2)));
        assert!(retime_wanted(true, Some(5)));
        assert!(retime_wanted(true, None));
        assert!(!retime_wanted(false, Some(8)));
    }

    /// A new chain reads the process's verdict, the one a re-time clears.
    #[test]
    fn chains_read_the_shared_verdict() {
        let shared = dpdf_shared().unwrap();
        assert!(std::ptr::eq(Ns::new().calib_slow, &shared.slow));
        assert_eq!(
            shared.slow.load(Ordering::Relaxed),
            calib_says_slow(shared.calib_fast_ms)
        );
    }
}
