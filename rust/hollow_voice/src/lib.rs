//! Hollow's capture voice chain (CALL_AUDIO_CHAIN_V2.md section 3), one implementation
//! for every platform. Each 10 ms mono frame at the capture rate is adapted to 48 kHz,
//! runs stages 0 and 2 to 10, and is adapted back:
//!
//! 0 sanitize, trim (`gain_db`), 2 noise suppression (+ strength), 3 high-pass,
//! 4 EQ, 5 de-esser, 6 leveler, 7 upward compressor, 8 compressor, 9 true-peak
//! limiter, 10 tanh safety. Stage 1 (the #160 input gate) stays in the native ports.
//!
//! Threads: [`Voice`] lives on the audio thread; [`Control`] is shared with every other
//! thread (settings, mute, hold, reset, stats). [`Voice::process`] never allocates,
//! locks or makes a syscall: settings arrive through a triple buffer taken at frame
//! boundaries, stats leave through a sequence-checked snapshot. One exception: the first
//! frame on a new thread lets RNNoise (nnnoiseless, through easyfft) build its
//! thread-local FFT plan, once per thread (`tests/no_alloc.rs`).

pub mod biquad;
pub mod dynamics;
pub mod ns;
pub mod resample;
pub mod settings;

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use biquad::{Coef, State};
use dynamics::{from_db, Comp, Deesser, Leveler, Limiter, Upward, DE_MAX_CUT_DB};
use ns::Ns;
pub use ns::{Active, Fallback};
use settings::{BandKind, Settings, MAX_EQ_BANDS};

/// The chain's internal rate.
pub const FS: u32 = 48000;
/// Samples in one internal frame (10 ms).
pub const FRAME: usize = 480;
/// Largest sample magnitude the chain accepts (+12 dBFS); anything beyond is clamped.
const INPUT_CLAMP: f32 = 4.0;
/// Stats input/output levels never read below this.
const FLOOR_DB: f32 = -100.0;

/// What [`Voice::process`] did with a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Processed,
    /// The noise suppressor failed this frame; it passed through and the engine falls back.
    EngineError,
    /// Rate or length not supported: the frame is untouched.
    Unsupported,
}

/// A snapshot of the chain (seam 2 `HollowVoiceStats`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub engine: i32,
    pub fallback: i32,
    pub ns_ms_ema: f32,
    pub ns_ms_p99: f32,
    pub vad: f32,
    pub input_db: f32,
    pub output_db: f32,
    pub leveler_db: f32,
    pub upward_db: f32,
    pub comp_gr_db: f32,
    pub limiter_gr_db: f32,
    pub deess_gr_db: f32,
    pub delay_ms: f32,
    pub frames: u64,
}

const STAT_F32: usize = 13;

/// Seqlock of atomics: the audio thread writes, any thread reads a consistent copy.
struct StatsCell {
    seq: AtomicU64,
    v: [AtomicU32; STAT_F32],
    frames: AtomicU64,
}

impl StatsCell {
    fn new() -> StatsCell {
        StatsCell {
            seq: AtomicU64::new(0),
            v: std::array::from_fn(|_| AtomicU32::new(0)),
            frames: AtomicU64::new(0),
        }
    }

    fn write(&self, s: &Stats) {
        let vals = [
            s.engine as u32,
            s.fallback as u32,
            s.ns_ms_ema.to_bits(),
            s.ns_ms_p99.to_bits(),
            s.vad.to_bits(),
            s.input_db.to_bits(),
            s.output_db.to_bits(),
            s.leveler_db.to_bits(),
            s.upward_db.to_bits(),
            s.comp_gr_db.to_bits(),
            s.limiter_gr_db.to_bits(),
            s.deess_gr_db.to_bits(),
            s.delay_ms.to_bits(),
        ];
        let q = self.seq.load(Ordering::Relaxed);
        self.seq.store(q + 1, Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Release);
        for (a, v) in self.v.iter().zip(vals) {
            a.store(v, Ordering::Relaxed);
        }
        self.frames.store(s.frames, Ordering::Relaxed);
        self.seq.store(q + 2, Ordering::Release);
    }

    fn read(&self) -> Stats {
        let mut out = Stats::default();
        for _ in 0..64 {
            let a = self.seq.load(Ordering::Acquire);
            let v: [u32; STAT_F32] = std::array::from_fn(|i| self.v[i].load(Ordering::Relaxed));
            let frames = self.frames.load(Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Acquire);
            let b = self.seq.load(Ordering::Relaxed);
            out = Stats {
                engine: v[0] as i32,
                fallback: v[1] as i32,
                ns_ms_ema: f32::from_bits(v[2]),
                ns_ms_p99: f32::from_bits(v[3]),
                vad: f32::from_bits(v[4]),
                input_db: f32::from_bits(v[5]),
                output_db: f32::from_bits(v[6]),
                leveler_db: f32::from_bits(v[7]),
                upward_db: f32::from_bits(v[8]),
                comp_gr_db: f32::from_bits(v[9]),
                limiter_gr_db: f32::from_bits(v[10]),
                deess_gr_db: f32::from_bits(v[11]),
                delay_ms: f32::from_bits(v[12]),
                frames,
            };
            if a == b && a.is_multiple_of(2) {
                break;
            }
            std::hint::spin_loop();
        }
        out
    }
}

const DIRTY: u8 = 4;

/// The thread-safe side of a chain.
pub struct Control {
    /// Triple buffer: the writer owns `back`, the audio thread owns its front index,
    /// `state` holds the middle index and whether it is newer than the front.
    slots: [UnsafeCell<Settings>; 3],
    state: AtomicU8,
    back: Mutex<u8>,
    muted: AtomicBool,
    hold: AtomicBool,
    reset: AtomicBool,
    stats: StatsCell,
}

// SAFETY: each `slots` entry is touched only by its current owner in the triple-buffer
// protocol (writer: `back`, under the mutex; reader: its front index); the indices move
// between them only through `state`'s atomic swap, which orders the accesses.
unsafe impl Sync for Control {}
unsafe impl Send for Control {}

impl Control {
    fn new(s: Settings) -> Control {
        Control {
            slots: [
                UnsafeCell::new(s.clone()),
                UnsafeCell::new(s.clone()),
                UnsafeCell::new(s),
            ],
            state: AtomicU8::new(1),
            back: Mutex::new(2),
            muted: AtomicBool::new(false),
            hold: AtomicBool::new(false),
            reset: AtomicBool::new(false),
            stats: StatsCell::new(),
        }
    }

    /// Stages settings; the audio thread takes the newest at its next frame boundary.
    pub fn set_settings(&self, s: Settings) {
        let s = s.clamped();
        let mut back = self.back.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: `back` is the writer's slot while this lock is held (see `Sync` above).
        unsafe { *self.slots[*back as usize].get() = s };
        let prev = self.state.swap(*back | DIRTY, Ordering::AcqRel);
        *back = prev & 3;
    }

    /// Parses seam-1 JSON and stages it; a parse error changes nothing.
    pub fn set_settings_json(&self, json: &str) -> Result<(), String> {
        self.set_settings(Settings::from_json(json)?);
        Ok(())
    }

    /// Muted: the leveler freezes (the mic still runs under a WebRTC mute).
    pub fn set_muted(&self, on: bool) {
        self.muted.store(on, Ordering::Release);
    }

    /// Held (share audio playing or sent): the leveler freezes.
    pub fn set_hold(&self, on: bool) {
        self.hold.store(on, Ordering::Release);
    }

    /// Stream restart: state cleared at the next frame, settings kept.
    pub fn request_reset(&self) {
        self.reset.store(true, Ordering::Release);
    }

    pub fn stats(&self) -> Stats {
        self.stats.read()
    }
}

/// HPF (two biquads) + EQ bands, coefficients and state.
#[derive(Clone, Copy)]
struct Bank {
    k: [Coef; 2 + MAX_EQ_BANDS],
    st: [State; 2 + MAX_EQ_BANDS],
}

impl Bank {
    fn identity() -> Bank {
        Bank {
            k: [Coef::IDENTITY; 2 + MAX_EQ_BANDS],
            st: [State::default(); 2 + MAX_EQ_BANDS],
        }
    }

    fn design(s: &Settings) -> [Coef; 2 + MAX_EQ_BANDS] {
        let fs = FS as f64;
        let mut k = [Coef::IDENTITY; 2 + MAX_EQ_BANDS];
        if s.hpf.on {
            // 24 dB/oct Butterworth: two biquads with the 4th-order Qs.
            k[0] = Coef::highpass(s.hpf.hz as f64, 0.541_196_100_146_197, fs);
            k[1] = Coef::highpass(s.hpf.hz as f64, 1.306_562_964_876_376_6, fs);
        }
        if s.eq.on {
            for (i, b) in s.eq.bands.iter().take(MAX_EQ_BANDS).enumerate() {
                let (f, g, q) = (b.hz as f64, b.gain_db as f64, b.q as f64);
                k[2 + i] = match b.kind {
                    Some(BandKind::LowShelf) => Coef::low_shelf(f, g, q, fs),
                    Some(BandKind::HighShelf) => Coef::high_shelf(f, g, q, fs),
                    Some(BandKind::Peak) => Coef::peak(f, g, q, fs),
                    None => Coef::IDENTITY,
                };
            }
        }
        k
    }

    #[inline(always)]
    fn run(&mut self, v: f32) -> f32 {
        let mut x = v;
        for (st, k) in self.st.iter_mut().zip(self.k.iter()) {
            if *k != Coef::IDENTITY {
                x = st.run(k, x);
            }
        }
        x
    }

    fn flush(&mut self) {
        for s in &mut self.st {
            s.flush();
        }
    }
}

/// One capture stream's chain. Audio thread only.
pub struct Voice {
    ctl: Arc<Control>,
    front: u8,
    s_on_ns: bool,
    s_engine: settings::Engine,
    rate: u32,
    up: resample::Stream,
    down: resample::Stream,
    frame: [f32; FRAME],
    other: [f32; FRAME],
    ns: Ns,
    banks: [Bank; 2],
    cur: usize,
    xfade: bool,
    deess: Deesser,
    leveler: Leveler,
    upward: Upward,
    comp: Comp,
    limiter: Limiter,
    trim_target: f32,
    trim: f32,
    strength_target: f32,
    frames: u64,
    stats: Stats,
}

impl Voice {
    /// Builds a chain for `rate` (a [`resample::RATES`] value). Loads and times DPDFNet
    /// the first time in a process: call it off the audio thread.
    pub fn new(rate: u32, settings: Settings) -> Result<Voice, String> {
        if !resample::RATES.contains(&rate) {
            return Err(format!("unsupported rate {rate}"));
        }
        let settings = settings.clamped();
        let ctl = Arc::new(Control::new(settings));
        let mut v = Voice {
            ctl,
            front: 0,
            s_on_ns: true,
            s_engine: settings::Engine::Auto,
            rate,
            up: resample::Stream::new(),
            down: resample::Stream::new(),
            frame: [0.0; FRAME],
            other: [0.0; FRAME],
            ns: Ns::new(),
            banks: [Bank::identity(), Bank::identity()],
            cur: 0,
            xfade: false,
            deess: Deesser::new(),
            leveler: Leveler::new(),
            upward: Upward::new(),
            comp: Comp::new(),
            limiter: Limiter::new(),
            trim_target: 1.0,
            trim: 1.0,
            strength_target: 1.0,
            frames: 0,
            stats: Stats::default(),
        };
        v.apply_front(true);
        v.choose_engine();
        v.publish_idle();
        Ok(v)
    }

    /// Offline render (files, the mic test): no frame-time verdicts, since a render on a
    /// busy machine is not a call that cannot keep up (the calibration verdict too).
    pub fn set_offline(&mut self, on: bool) {
        self.ns.set_offline(on);
    }

    /// Judges the engine choice by `threads` logical CPU threads instead of this machine's
    /// (tests; the app always uses the machine's).
    #[doc(hidden)]
    pub fn set_cpu_threads(&mut self, threads: Option<usize>) {
        self.ns.set_cpu_threads(threads);
        self.choose_engine();
    }

    pub fn control(&self) -> Arc<Control> {
        self.ctl.clone()
    }

    /// The chain's own delay right now in ms, at the capture rate of the last frame.
    pub fn delay_ms(&self) -> f32 {
        let mut ms = (self.ns.delay() + dynamics::LIM_DELAY) as f32 * 1000.0 / FS as f32;
        if let Some(p) = resample::pair(self.rate) {
            ms += p.delay_ms();
        }
        ms
    }

    /// Takes the front settings slot into the stages; `first` applies without ramps.
    fn apply_front(&mut self, first: bool) {
        // SAFETY: the front slot belongs to this (audio) thread in the triple-buffer
        // protocol until the next swap below in `take_settings`.
        let s: &Settings = unsafe { &*self.ctl.slots[self.front as usize].get() };
        self.s_on_ns = s.ns.on;
        self.s_engine = s.ns.engine;
        self.trim_target = from_db(s.gain_db);
        self.strength_target = s.ns.strength;
        self.ns.keep_loud = s.ns.keep_loud;
        let k = Bank::design(s);
        if first {
            self.banks[self.cur].k = k;
            self.trim = self.trim_target;
            self.ns.set_strength_now(s.ns.strength);
        } else if k != self.banks[self.cur].k {
            let o = 1 - self.cur;
            self.banks[o].k = k;
            self.banks[o].st = self.banks[self.cur].st;
            self.xfade = true;
        }
        let frame = if first { 1 } else { FRAME };
        self.deess.max_cut_db = s.deess.amount * DE_MAX_CUT_DB;
        self.deess.blend.target(s.deess.on, frame);
        let l = &mut self.leveler;
        l.target_db = s.leveler.target_db;
        l.max_boost_db = s.leveler.max_boost_db;
        l.max_cut_db = s.leveler.max_cut_db;
        l.rate_db_s = s.leveler.rate_db_s;
        l.blend.target(s.leveler.on, frame);
        let u = &mut self.upward;
        u.threshold_db = s.upward.threshold_db;
        u.slope = 1.0 - s.upward.ratio;
        u.knee_db = s.upward.knee_db;
        u.floor_db = s.upward_floor_db();
        u.set_times(s.upward.attack_ms, s.upward.release_ms);
        u.blend.target(s.upward.on, frame);
        let c = &mut self.comp;
        c.threshold_db = s.comp.threshold_db;
        c.slope = 1.0 - 1.0 / s.comp.ratio;
        c.makeup_db = s.comp_makeup_db();
        c.set_times(s.comp.attack_ms, s.comp.release_ms);
        c.blend.target(s.comp.on, frame);
        self.limiter.ceiling = from_db(s.limiter.ceiling_db);
        self.limiter.set_release(s.limiter.release_ms);
        self.limiter.blend.target(s.limiter.on, frame);
        if first {
            for b in [
                &mut self.deess.blend,
                &mut self.leveler.blend,
                &mut self.upward.blend,
                &mut self.comp.blend,
                &mut self.limiter.blend,
            ] {
                b.tick();
            }
        }
    }

    fn take_settings(&mut self) {
        if self.ctl.state.load(Ordering::Acquire) & DIRTY != 0 {
            let prev = self.ctl.state.swap(self.front, Ordering::AcqRel);
            self.front = prev & 3;
            self.apply_front(false);
        }
    }

    fn choose_engine(&mut self) {
        let w = self
            .ns
            .want(self.s_on_ns, self.s_engine, self.rate <= 16000);
        self.ns.select(w);
    }

    fn reset_state(&mut self) {
        self.up.reset();
        self.down.reset();
        self.ns.reset();
        for b in &mut self.banks {
            b.st = [State::default(); 2 + MAX_EQ_BANDS];
        }
        if self.xfade {
            self.cur = 1 - self.cur;
            self.xfade = false;
        }
        self.deess.reset();
        self.leveler.reset();
        self.upward.reset();
        self.comp.reset();
        self.limiter.reset();
        self.trim = self.trim_target;
    }

    fn publish_idle(&mut self) {
        self.stats.engine = self.ns.active() as i32;
        self.stats.fallback = self.ns.fallback as i32;
        self.stats.vad = -1.0;
        self.stats.input_db = FLOOR_DB;
        self.stats.output_db = FLOOR_DB;
        self.stats.delay_ms = self.delay_ms();
        self.ctl.stats.write(&self.stats);
    }

    /// One 10 ms mono frame in place, +-1.0 scale: `buf.len() == rate / 100`.
    pub fn process(&mut self, buf: &mut [f32], rate: u32) -> Outcome {
        let Some(len) = frame_len(rate) else {
            return Outcome::Unsupported;
        };
        if buf.len() != len {
            return Outcome::Unsupported;
        }
        if self.ctl.reset.swap(false, Ordering::AcqRel) {
            self.reset_state();
        }
        if rate != self.rate {
            self.rate = rate;
            self.up.reset();
            self.down.reset();
        }
        self.take_settings();
        // Cheap; also catches a live verdict (too slow, failed) since the last frame.
        self.choose_engine();

        // Stage 0: sanitize at the capture rate, then adapt to 48 kHz.
        for v in buf.iter_mut() {
            *v = if v.is_finite() {
                v.clamp(-INPUT_CLAMP, INPUT_CLAMP)
            } else {
                0.0
            };
        }
        let input_db = rms_db(buf);
        match resample::pair(rate) {
            Some(p) => self.up.run(&p.up, buf, &mut self.frame),
            None => self.frame.copy_from_slice(buf),
        }

        // Trim, ramped across the frame.
        let (t0, t1) = (self.trim, self.trim_target);
        for (i, v) in self.frame.iter_mut().enumerate() {
            *v *= t0 + (t1 - t0) * ((i + 1) as f32 / FRAME as f32);
        }
        self.trim = t1;

        // Stage 2.
        self.ns.strength = self.strength_target;
        let ns_out = self.ns.process(&mut self.frame);

        // Stages 3 and 4, crossfading to a new design when the settings moved.
        if self.xfade {
            let o = 1 - self.cur;
            for (i, v) in self.frame.iter_mut().enumerate() {
                let a = self.banks[self.cur].run(*v);
                let b = self.banks[o].run(*v);
                let t = (i + 1) as f32 / FRAME as f32;
                *v = a * (1.0 - t) + b * t;
            }
            self.banks[self.cur].st = self.banks[o].st;
            self.cur = o;
            self.xfade = false;
        } else {
            let bank = &mut self.banks[self.cur];
            for v in self.frame.iter_mut() {
                *v = bank.run(*v);
            }
        }
        self.banks[self.cur].flush();

        // Stages 5 to 9.
        let deess_db = self.deess.run(&mut self.frame);
        let frozen = self.ctl.muted.load(Ordering::Acquire)
            || self.ctl.hold.load(Ordering::Acquire)
            || self.leveler.blend.v == 0.0;
        let leveler_db = self.leveler.run(&mut self.frame, ns_out.vad, frozen);
        self.upward.speech = ns_out.vad >= dynamics::LEVEL_VAD;
        let upward_db = self.upward.run(&mut self.frame);
        let comp_db = self.comp.run(&mut self.frame);
        let lim_db = self.limiter.run(&mut self.frame);

        // Stage 10, then a last guard: nothing non-finite ever leaves.
        let ceiling = self.limiter.ceiling;
        let mut bad = false;
        for v in self.frame.iter_mut() {
            *v = dynamics::safety(*v, ceiling);
            if !v.is_finite() {
                bad = true;
            }
        }
        if bad {
            self.frame.fill(0.0);
            self.reset_state();
        }

        match resample::pair(rate) {
            Some(p) => {
                self.other[..p.down.out_len].fill(0.0);
                self.down
                    .run(&p.down, &self.frame, &mut self.other[..p.down.out_len]);
                for (o, v) in buf.iter_mut().zip(self.other.iter()) {
                    *o = safety_clip(*v, ceiling);
                }
            }
            None => buf.copy_from_slice(&self.frame),
        }

        self.frames += 1;
        let (ema, p99) = self.ns.timing();
        self.stats = Stats {
            engine: self.ns.active() as i32,
            fallback: self.ns.fallback as i32,
            ns_ms_ema: ema,
            ns_ms_p99: p99,
            vad: ns_out.vad,
            input_db,
            output_db: rms_db(buf),
            leveler_db,
            upward_db,
            comp_gr_db: comp_db,
            limiter_gr_db: lim_db,
            deess_gr_db: deess_db,
            delay_ms: self.delay_ms(),
            frames: self.frames,
        };
        self.ctl.stats.write(&self.stats);
        if ns_out.engine_error || bad {
            Outcome::EngineError
        } else {
            Outcome::Processed
        }
    }

    /// The last frame's stats without the snapshot round trip (offline render).
    pub fn last_stats(&self) -> Stats {
        self.stats
    }
}

/// The resampler's filter can overshoot the safety ceiling by a hair at low rates.
#[inline(always)]
fn safety_clip(v: f32, ceiling: f32) -> f32 {
    v.clamp(-ceiling, ceiling)
}

/// Samples in one 10 ms frame at a supported rate.
pub fn frame_len(rate: u32) -> Option<usize> {
    resample::RATES
        .contains(&rate)
        .then_some(rate as usize / 100)
}

fn rms_db(x: &[f32]) -> f32 {
    let ms = x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32;
    (10.0 * ms.max(1e-10).log10()).max(FLOOR_DB)
}
