//! Per-stage and whole-chain behaviour of hollow_voice.

use std::f64::consts::PI;

use hollow_voice::biquad::Coef;
use hollow_voice::dynamics::{Comp, Leveler, Limiter, Upward};
use hollow_voice::settings::{Band, BandKind, Engine, Settings};
use hollow_voice::{Active, Voice, FRAME};

fn sine(rate: u32, hz: f64, amp: f64, n: usize, off: usize) -> Vec<f32> {
    (0..n)
        .map(|i| (amp * (2.0 * PI * hz * (i + off) as f64 / rate as f64).sin()) as f32)
        .collect()
}

fn rms(x: &[f32]) -> f64 {
    (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
}

fn db(v: f64) -> f64 {
    20.0 * v.max(1e-12).log10()
}

/// Every stage off: the chain is a pure delay (limiter look-ahead).
fn all_off() -> Settings {
    let mut s = Settings::default();
    s.ns.on = false;
    s.hpf.on = false;
    s.eq.on = false;
    s.deess.on = false;
    s.leveler.on = false;
    s.upward.on = false;
    s.comp.on = false;
    s.limiter.on = false;
    s
}

/// Runs `x` through `v` frame by frame at `rate`.
fn run(v: &mut Voice, x: &[f32], rate: u32) -> Vec<f32> {
    let n = rate as usize / 100;
    let mut y = Vec::with_capacity(x.len());
    for c in x.chunks(n) {
        let mut f = vec![0f32; n];
        f[..c.len()].copy_from_slice(c);
        v.process(&mut f, rate);
        y.extend_from_slice(&f[..c.len()]);
    }
    y
}

/// Steady-state gain in dB of the chain at `hz` (48 kHz, 1 s tone, last half measured).
fn gain_at(s: &Settings, hz: f64) -> f64 {
    let mut v = Voice::new(48000, s.clone()).unwrap();
    let x = sine(48000, hz, 0.1, 48000, 0);
    let y = run(&mut v, &x, 48000);
    db(rms(&y[24000..]) / rms(&x[24000..]))
}

#[test]
fn hpf_matches_a_fourth_order_butterworth() {
    let mut s = all_off();
    s.hpf.on = true;
    s.hpf.hz = 80.0;
    for hz in [40.0, 80.0, 160.0, 1000.0] {
        let g = gain_at(&s, hz);
        // Analog prototype: |H|^2 = 1 / (1 + (fc/f)^8); bilinear warping is tiny at 48 kHz.
        let analog = -10.0 * (1.0f64 + (80.0f64 / hz).powi(8)).log10();
        assert!(
            (g - analog).abs() < 0.15,
            "{hz} Hz: {g:.3} dB, want {analog:.3}"
        );
    }
    assert!((gain_at(&s, 80.0) + 3.01).abs() < 0.15);
}

#[test]
fn eq_bands_match_their_design() {
    let mut s = all_off();
    s.eq.on = true;
    s.eq.bands = vec![Band {
        kind: Some(BandKind::Peak),
        hz: 1000.0,
        gain_db: 6.0,
        q: 1.0,
    }];
    assert!((gain_at(&s, 1000.0) - 6.0).abs() < 0.05);
    assert!(gain_at(&s, 100.0).abs() < 0.2);
    // The Default curve: the simulated chain equals the product of its bands' responses.
    let mut st = all_off();
    st.eq.on = true;
    let fs = 48000.0;
    for hz in [60.0, 110.0, 291.0, 1000.0, 3000.0, 7005.0, 12000.0] {
        let want: f64 = Settings::default()
            .eq
            .bands
            .iter()
            .map(|b| {
                let k = match b.kind.unwrap() {
                    BandKind::LowShelf => {
                        Coef::low_shelf(b.hz as f64, b.gain_db as f64, b.q as f64, fs)
                    }
                    BandKind::HighShelf => {
                        Coef::high_shelf(b.hz as f64, b.gain_db as f64, b.q as f64, fs)
                    }
                    BandKind::Peak => Coef::peak(b.hz as f64, b.gain_db as f64, b.q as f64, fs),
                };
                k.response_db(hz, fs)
            })
            .sum();
        let g = gain_at(&st, hz);
        assert!(
            (g - want).abs() < 0.1,
            "{hz} Hz: {g:.3} vs design {want:.3}"
        );
    }
    // Cookbook identities: a peak is exactly its gain at its centre, a shelf at DC.
    assert!((Coef::peak(3000.0, 2.0, 1.5, fs).response_db(3000.0, fs) - 2.0).abs() < 1e-4);
    assert!(
        (Coef::low_shelf(110.0, 6.0, std::f64::consts::FRAC_1_SQRT_2, fs).response_db(1.0, fs)
            - 6.0)
            .abs()
            < 0.01
    );
    assert!(
        (Coef::high_shelf(8000.0, -4.0, std::f64::consts::FRAC_1_SQRT_2, fs)
            .response_db(23999.0, fs)
            + 4.0)
            .abs()
            < 0.05
    );
}

#[test]
fn compressor_follows_its_static_curve() {
    for (amp_db, makeup) in [(-30.0f64, 0.0f32), (-6.0, 0.0), (-6.0, 4.0), (-12.0, 0.0)] {
        let mut c = Comp::new();
        c.threshold_db = -16.0;
        c.slope = 2.0 / 3.0;
        c.makeup_db = makeup;
        let amp = 10f64.powf(amp_db / 20.0);
        let mut x = sine(48000, 1000.0, amp, 48000, 0);
        for f in x.chunks_mut(FRAME) {
            c.run(f);
        }
        let out_pk = x[36000..].iter().fold(0f32, |m, v| m.max(v.abs())) as f64;
        let gr = (2.0 / 3.0 * (amp_db + 16.0)).max(0.0);
        let want = amp_db - gr + makeup as f64;
        // The peak envelope ripples a little between peaks.
        assert!(
            (db(out_pk) - want).abs() < 0.6,
            "{amp_db} dB in: {:.2} out, want {want:.2}",
            db(out_pk)
        );
        assert!((c.curve(amp_db as f32) - gr as f32).abs() < 1e-4);
    }
}

#[test]
fn limiter_holds_the_ceiling_on_a_full_scale_sweep() {
    let mut l = Limiter::new();
    let ceiling = l.ceiling;
    let n = 48000 * 3;
    // +6 dBFS exponential sweep 20 Hz to 20 kHz.
    let (f0, f1, t1) = (20.0f64, 20000.0f64, 3.0f64);
    let k = (f1 / f0).ln();
    let mut x: Vec<f32> = (0..n)
        .map(|i| {
            let t = i as f64 / 48000.0;
            (2.0 * (2.0 * PI * f0 * t1 / k * ((t / t1 * k).exp() - 1.0)).sin()) as f32
        })
        .collect();
    let mut most_gr = 0f32;
    for f in x.chunks_mut(FRAME) {
        most_gr = most_gr.max(l.run(f));
    }
    let sample_pk = x.iter().fold(0f32, |m, v| m.max(v.abs()));
    assert!(
        sample_pk <= ceiling * 1.000_01,
        "sample peak {sample_pk} over {ceiling}"
    );
    assert!(most_gr > 6.0, "it did limit ({most_gr} dB)");
    // True peak by 8x windowed-sinc interpolation (64 taps a phase).
    let mut tp = 0f64;
    for i in 32..x.len() - 32 {
        for p in 1..8 {
            let frac = p as f64 / 8.0;
            let mut acc = 0f64;
            for j in -31i64..=32 {
                let d = j as f64 - frac;
                let w = 0.5 + 0.5 * (PI * d / 33.0).cos();
                acc += x[(i as i64 + j) as usize] as f64 * (PI * d).sin() / (PI * d) * w;
            }
            tp = tp.max(acc.abs());
        }
    }
    let over = db(tp) - db(ceiling as f64);
    assert!(over < 0.5, "true peak {over:.2} dB over the ceiling");
}

/// OBS's own upward numbers: threshold -28, ratio 0.7, floor -44, zero at -60.
fn obs_upward() -> Upward {
    let mut u = Upward::new();
    u.threshold_db = -28.0;
    u.slope = 0.3;
    u.knee_db = 10.0;
    u.floor_db = -44.0;
    u
}

/// A leveler steering to -18 dBFS at 3 dB/s (the round numbers these tests reason in).
fn leveler_18() -> Leveler {
    let mut l = Leveler::new();
    l.target_db = -18.0;
    l.rate_db_s = 3.0;
    l.max_boost_db = 12.0;
    l.max_cut_db = 12.0;
    l
}

#[test]
fn upward_never_lifts_below_its_floor() {
    let u = obs_upward();
    assert_eq!(u.curve(-61.0), 0.0);
    assert_eq!(u.curve(-90.0), 0.0);
    assert!((u.curve(-44.0) - 0.3 * 16.0).abs() < 1e-4);
    assert!((u.curve(-50.0) - 0.3 * 10.0).abs() < 1e-4);
    assert_eq!(u.curve(-20.0), 0.0);
    // A steady tone with RMS -70 dBFS passes untouched.
    let mut u = obs_upward();
    let amp = 10f64.powf(-67.0 / 20.0);
    let x0 = sine(48000, 300.0, amp, 48000, 0);
    let mut x = x0.clone();
    for f in x.chunks_mut(FRAME) {
        u.run(f);
    }
    assert!((db(rms(&x[24000..]) / rms(&x0[24000..]))).abs() < 0.01);
    // RMS -50 dBFS: lifted by 0.3 x (env + 60) = 3 dB.
    let mut u = obs_upward();
    let amp = 10f64.powf(-47.0 / 20.0);
    let x0 = sine(48000, 300.0, amp, 48000, 0);
    let mut x = x0.clone();
    for f in x.chunks_mut(FRAME) {
        u.run(f);
    }
    let g = db(rms(&x[24000..]) / rms(&x0[24000..]));
    assert!((g - 3.0).abs() < 0.2, "lift {g:.2}");
}

#[test]
fn leveler_moves_only_on_unfrozen_speech() {
    let mut l = leveler_18();
    let frame = |amp: f64| sine(48000, 200.0, amp, FRAME, 0);
    // Speech at -30 dBFS RMS from a cold start: the warm start reaches the +12 it wants
    // within a second (4x the 3 dB/s rate), not after four.
    let a = 10f64.powf(-27.0 / 20.0);
    for _ in 0..100 {
        l.run(&mut frame(a), 0.9, false);
    }
    let g1 = l.gain_db;
    assert!(g1 > 11.5, "one warm second moved {g1}");
    // Past the warm start; then a pause (no speech): nothing moves.
    for _ in 0..150 {
        l.run(&mut frame(a), 0.9, false);
    }
    let g1 = l.gain_db;
    for _ in 0..200 {
        // Loud enough to pass the level floor: only the speech probability stops it.
        l.run(&mut frame(a * 0.3), 0.1, false);
    }
    assert_eq!(l.gain_db, g1);
    // Muted or held (frozen): speech teaches nothing.
    for _ in 0..200 {
        l.run(&mut frame(a * 10.0), 0.95, true);
    }
    assert_eq!(l.gain_db, g1);
    // A hot voice brings it down three times as fast as a boost, and no faster.
    for _ in 0..100 {
        l.run(&mut frame(1.0), 0.95, false);
    }
    assert!(l.gain_db < g1 - 8.0, "cut {}", l.gain_db);
    assert!(
        l.gain_db > g1 - 9.2,
        "cut faster than 9 dB/s: {}",
        l.gain_db
    );
    assert!(l.gain_db >= -12.0);
}

#[test]
fn leveler_holds_inside_its_dead_band() {
    use hollow_voice::dynamics::{LEVEL_DEADBAND_DB, LEVEL_WARM_S};
    let mut l = leveler_18();
    let frame = |amp: f64| sine(48000, 200.0, amp, FRAME, 0);
    let warm = (LEVEL_WARM_S * 100.0) as usize + 20;
    // Warm up on speech at -30 dBFS RMS: the gain settles at the +12 it wants.
    let a = 10f64.powf(-27.0 / 20.0);
    for _ in 0..warm {
        l.run(&mut frame(a), 0.9, false);
    }
    let g = l.gain_db;
    assert!((g - 12.0).abs() < 0.05, "settled at {g}");
    // The voice rises 1.5 dB: the wanted gain moves inside the dead band, the gain stays.
    let b = a * 10f64.powf(1.5 / 20.0);
    for _ in 0..500 {
        l.run(&mut frame(b), 0.9, false);
    }
    assert_eq!(
        l.gain_db, g,
        "moved inside the {LEVEL_DEADBAND_DB} dB dead band"
    );
    // It rises 5 dB: outside the band, the gain follows. The meter creeps toward the new
    // level (2 s time constant), so the gain trails it by less than the band, never more.
    let c = a * 10f64.powf(5.0 / 20.0);
    for _ in 0..1500 {
        l.run(&mut frame(c), 0.9, false);
    }
    let want = -18.0 - (-25.0);
    assert!(
        l.gain_db < g - 3.0 && (l.gain_db - want).abs() < LEVEL_DEADBAND_DB,
        "gain {} for a wanted {want}",
        l.gain_db
    );
    // A reset starts warm again.
    l.reset();
    for _ in 0..100 {
        l.run(&mut frame(a), 0.9, false);
    }
    assert!(l.gain_db > 11.5, "warm start after reset: {}", l.gain_db);
}

#[test]
fn leveler_follows_a_target_change_after_warm() {
    // Warm at the Default target on a -30 dBFS voice (wants +6), then a preset switch
    // mid-call: a 3 dB and then a 1.5 dB target change both land, the second one although
    // it is inside the dead band.
    let mut l = Leveler::new();
    l.target_db = -24.0;
    let frame = |amp: f64| sine(48000, 200.0, amp, FRAME, 0);
    let a = 10f64.powf(-27.0 / 20.0);
    for _ in 0..300 {
        l.run(&mut frame(a), 0.9, false);
    }
    assert!((l.gain_db - 6.0).abs() < 0.1, "settled at {}", l.gain_db);
    l.target_db = -21.0;
    for _ in 0..1000 {
        l.run(&mut frame(a), 0.9, false);
    }
    assert!(
        (l.gain_db - 9.0).abs() < 0.5,
        "3 dB change landed at {}",
        l.gain_db
    );
    l.target_db = -22.5;
    for _ in 0..1000 {
        l.run(&mut frame(a), 0.9, false);
    }
    assert!(
        (l.gain_db - 7.5).abs() < 0.5,
        "1.5 dB change landed at {}",
        l.gain_db
    );
    // A lower max boost is a limit change too: the gain settles under it.
    l.max_boost_db = 6.5;
    for _ in 0..1000 {
        l.run(&mut frame(a), 0.9, false);
    }
    assert!(
        (l.gain_db - 6.5).abs() < 0.5,
        "limit change landed at {}",
        l.gain_db
    );
}

#[test]
fn leveler_meter_starts_from_the_mean_not_one_frame() {
    // One quiet syllable first, then a steady voice already at the target: the meter is the
    // mean of what it heard, so the gain stays near 0 instead of chasing the first frame.
    let mut l = Leveler::new();
    l.target_db = -30.0;
    let frame = |amp: f64| sine(48000, 200.0, amp, FRAME, 0);
    l.run(&mut frame(10f64.powf(-47.0 / 20.0)), 0.9, false);
    for _ in 0..100 {
        l.run(&mut frame(10f64.powf(-27.0 / 20.0)), 0.9, false);
    }
    assert!(
        l.gain_db.abs() < 0.5,
        "chased the first frame: {}",
        l.gain_db
    );
}

#[test]
fn upward_lifts_only_speech_frames() {
    // RMS -50 dBFS: lifted by 3 dB while it is speech, untouched while it is not.
    let amp = 10f64.powf(-47.0 / 20.0);
    let x0 = sine(48000, 300.0, amp, 48000, 0);
    for (speech, want) in [(true, 3.0), (false, 0.0)] {
        let mut u = obs_upward();
        u.speech = speech;
        let mut x = x0.clone();
        for f in x.chunks_mut(FRAME) {
            u.run(f);
        }
        let g = db(rms(&x[24000..]) / rms(&x0[24000..]));
        assert!((g - want).abs() < 0.2, "speech {speech}: lift {g:.2}");
    }
}

#[test]
fn upward_never_lifts_non_speech_in_the_chain() {
    // Steady noise at -50 dBFS RMS: inside the upward boost zone (+3 dB if it were speech),
    // but once the speech probe has settled (it may call the onset speech, and that boost
    // then releases) it calls it noise, so the chain passes it at its level.
    let mut s = all_off();
    s.upward.on = true;
    let mut v = Voice::new(48000, s).unwrap();
    let mut seed = 0x2545_f491u32;
    let amp = 10f32.powf(-50.0 / 20.0) * 3f32.sqrt();
    let x: Vec<f32> = (0..96000)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            amp * ((seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0)
        })
        .collect();
    let mut most = 0f32;
    let mut speechy = 0;
    let mut y = Vec::new();
    for c in x.chunks(FRAME) {
        let mut f = c.to_vec();
        v.process(&mut f, 48000);
        let st = v.last_stats();
        if st.frames > 100 {
            most = most.max(st.upward_db);
            speechy += (st.vad >= 0.5) as usize;
        }
        y.extend_from_slice(&f);
    }
    assert!(
        speechy < 3,
        "the probe called settled noise speech {speechy} times"
    );
    assert!(most < 0.3, "upward lifted non-speech by {most:.2} dB");
    let g = db(rms(&y[48000..]) / rms(&x[48000..]));
    assert!(g.abs() < 0.3, "noise level moved {g:.2} dB");
}

#[test]
fn upward_lifts_quiet_speech_in_the_chain() {
    // The other half of `upward_never_lifts_non_speech_in_the_chain`: a quiet voice that the
    // speech probe hears as speech gets the upward boost through the whole chain.
    let mut s = all_off();
    s.ns.on = true;
    s.ns.engine = Engine::Rnnoise;
    s.upward.on = true;
    let mut x = speechish(48000 * 6);
    let r = rms(&x);
    let k = (10f64.powf(-42.0 / 20.0) / r) as f32;
    for v in x.iter_mut() {
        *v *= k;
    }
    let mut v = Voice::new(48000, s).unwrap();
    let (mut most, mut speechy) = (0f32, 0usize);
    for c in x.chunks(FRAME) {
        let mut f = c.to_vec();
        v.process(&mut f, 48000);
        let st = v.last_stats();
        most = most.max(st.upward_db);
        speechy += (st.vad >= 0.5) as usize;
    }
    assert!(
        speechy > 50,
        "the probe called the quiet voice speech only {speechy} times"
    );
    assert!(
        most > 1.0,
        "upward never lifted quiet speech ({most:.2} dB)"
    );
}

/// Deterministic white noise source: `amp` is the peak.
fn white(seed: u32) -> impl FnMut(f32) -> f32 {
    let mut seed = seed;
    move |amp: f32| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        amp * ((seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0)
    }
}

/// Peak of white noise at `db` dBFS RMS.
fn white_amp(db: f32) -> f32 {
    10f32.powf(db / 20.0) * 3f32.sqrt()
}

/// Noise suppression alone on `engine`, with the loud-keep gate at `keep`.
fn ns_only(engine: Engine, keep: f32) -> Settings {
    let mut s = all_off();
    s.ns.on = true;
    s.ns.engine = engine;
    s.ns.keep_loud = keep;
    s
}

fn ns_delay(engine: Engine) -> usize {
    let ns = match engine {
        Engine::Rnnoise => hollow_voice::ns::RNN_DELAY,
        _ => hollow_voice::ns::DPDF_DELAY,
    };
    ns + hollow_voice::dynamics::LIM_DELAY
}

/// Output level minus input level over `from..to` of the input, in dB.
fn level_change(s: Settings, engine: Engine, x: &[f32], from: usize, to: usize) -> f64 {
    let mut v = Voice::new(48000, s).unwrap();
    let y = run(&mut v, x, 48000);
    let d = ns_delay(engine);
    db(rms(&y[from + d..to + d])) - db(rms(&x[from..to]))
}

#[test]
fn keep_loud_gives_back_a_loud_burst_next_to_speech() {
    // Speech, then a loud noise burst 0.2 s after it (a laugh's breath, which the engine
    // cuts): the gate gives the original back, aligned (no comb filter: the level comes
    // back toward the input's). The pause after it stays as suppressed as without the gate.
    let fs = 48000usize;
    let mut white = white(0x1234_5678);
    let voice = speechish(fs * 4);
    let a = (3.6 * fs as f64) as usize;
    let blen = fs / 5;
    let x: Vec<f32> = (0..fs * 7)
        .map(|i| {
            let v = if i < (3.4 * fs as f64) as usize {
                voice[i]
            } else {
                0.0
            };
            let loud = (a..a + blen).contains(&i);
            v + white(white_amp(if loud { -24.0 } else { -70.0 }))
        })
        .collect();
    // DPDFNet removes this synthetic voice outright, so only RNNoise can show it here.
    let engine = Engine::Rnnoise;
    let out = |keep: f32| {
        let s = || ns_only(engine, keep);
        (
            level_change(s(), engine, &x, a + fs / 50, a + blen),
            level_change(s(), engine, &x, 5 * fs, 6 * fs),
        )
    };
    let (a0, p0) = out(0.0);
    let (a1, p1) = out(0.6);
    assert!(
        a0 < -6.0,
        "{engine:?} must cut the burst for this test to mean anything: {a0:.1}"
    );
    // Share 0.6 of the original alone is -4.4 dB.
    assert!(
        a1 - a0 > 4.0 && a1 > -4.6,
        "{engine:?}, burst next to speech: {a0:.1} -> {a1:.1} dB"
    );
    assert!(
        (p1 - p0).abs() < 0.5,
        "{engine:?}, pause after: {p0:.1} -> {p1:.1} dB"
    );
}

/// A loud noise with no speech anywhere stays suppressed with the gate on. RNNoise's own
/// probability reads the raw input and calls loud broadband noise speech (and RNNoise then
/// keeps some of it), so the gate's speech is judged on the engine's output and needs a
/// pitch.
#[test]
fn keep_loud_never_opens_on_loud_noise_alone() {
    let fs = 48000usize;
    let mut white = white(0x0bad_5eed);
    // 3 s of a quiet room, then 1 s of loud noise.
    let a = 3 * fs;
    let x: Vec<f32> = (0..5 * fs)
        .map(|i| {
            white(white_amp(if (a..a + fs).contains(&i) {
                -24.0
            } else {
                -70.0
            }))
        })
        .collect();
    for engine in [Engine::Rnnoise, Engine::Dpdfnet] {
        let level = |keep: f32| level_change(ns_only(engine, keep), engine, &x, a + fs / 5, a + fs);
        let (off, on) = (level(0.0), level(0.6));
        assert!(off < -6.0, "{engine:?} must cut the noise: {off:.1}");
        assert!(
            (on - off).abs() < 1.0,
            "{engine:?}, loud noise with no speech came back: {off:.1} -> {on:.1} dB"
        );
    }
}

/// At a strength under 1 the leaked noise and the gate's own share never read as speech:
/// bursts with no speech (typing, a dog) stay suppressed however long they go on.
#[test]
fn keep_loud_noise_bursts_alone_never_open_the_gate() {
    let fs = 48000usize;
    let mut white = white(0x1357_9bdf);
    // Quiet room 2 s, then 150 ms bursts every 300 ms for 6 s.
    let a = 2 * fs;
    let x: Vec<f32> = (0..9 * fs)
        .map(|i| {
            let on = i >= a && i < a + 6 * fs && ((i - a) % (fs * 3 / 10)) < fs * 15 / 100;
            white(white_amp(if on { -24.0 } else { -70.0 }))
        })
        .collect();
    for engine in [Engine::Dpdfnet, Engine::Rnnoise] {
        let level = |keep: f32| {
            let mut s = ns_only(engine, keep);
            s.ns.strength = 0.7;
            level_change(s, engine, &x, a + 4 * fs, a + 6 * fs)
        };
        let (off, on) = (level(0.0), level(0.6));
        assert!(
            off < -6.0,
            "{engine:?} at strength 0.7 must cut the bursts: {off:.1}"
        );
        assert!(
            (on - off).abs() < 1.0,
            "{engine:?}, bursts 4-6 s into a run with no speech came back: {off:.1} -> {on:.1} dB"
        );
    }
}

/// A speech-like test signal: a glottal pulse train through two formant resonators,
/// syllable-rate amplitude, words and pauses.
fn speechish(n: usize) -> Vec<f32> {
    let fs = 48000.0;
    let f1 = Coef::peak(700.0, 18.0, 4.0, fs);
    let f2 = Coef::peak(1200.0, 15.0, 5.0, fs);
    let (mut s1, mut s2) = (
        hollow_voice::biquad::State::default(),
        hollow_voice::biquad::State::default(),
    );
    let mut ph = 0.0f64;
    (0..n)
        .map(|i| {
            let t = i as f64 / fs;
            let f0 = 120.0 + 20.0 * (2.0 * PI * 0.7 * t).sin();
            ph += f0 / fs;
            let pulse = if ph >= 1.0 {
                ph -= 1.0;
                1.0
            } else {
                0.0
            };
            let word = ((t % 2.0) < 1.4) as i32 as f64;
            let syl = 0.5 + 0.5 * (2.0 * PI * 4.0 * t).sin().abs();
            let v = s2.run(&f2, s1.run(&f1, (pulse * 0.05) as f32));
            (v as f64 * word * syl) as f32
        })
        .collect()
}

#[test]
fn mute_and_hold_freeze_the_leveler_in_the_chain() {
    // RNNoise hears the synthetic voice as speech; DPDFNet removes it as a buzz.
    let mut s = Settings::default();
    s.ns.engine = Engine::Rnnoise;
    let x = speechish(48000 * 6);
    let open = {
        let mut v = Voice::new(48000, s.clone()).unwrap();
        run(&mut v, &x, 48000);
        v.last_stats().leveler_db
    };
    assert!(open.abs() > 0.5, "the leveler moved on speech ({open} dB)");
    for hold in [false, true] {
        let mut v = Voice::new(48000, s.clone()).unwrap();
        let c = v.control();
        if hold {
            c.set_hold(true);
        } else {
            c.set_muted(true);
        }
        run(&mut v, &x, 48000);
        assert_eq!(v.last_stats().leveler_db, 0.0, "hold {hold}");
    }
}

#[test]
fn non_finite_input_never_poisons_the_chain() {
    // Strength 0.5 keeps some of the original, so a poisoned engine (NaN, then a
    // zeroed frame) would read as silence where a healthy one does not.
    let mut s = Settings::default();
    s.ns.engine = Engine::Dpdfnet;
    s.ns.strength = 0.5;
    let fresh = {
        let mut v = Voice::new(48000, s.clone()).unwrap();
        let y = run(&mut v, &speechish(48000 * 2), 48000);
        rms(&y[48000..])
    };
    let mut v = Voice::new(48000, s).unwrap();
    let x = speechish(48000 * 2);
    let mut poisoned = x.clone();
    for (i, s) in poisoned.iter_mut().enumerate() {
        match i % 997 {
            0 => *s = f32::NAN,
            1 => *s = f32::INFINITY,
            2 => *s = f32::NEG_INFINITY,
            3 => *s = 1e30,
            _ => {}
        }
    }
    // Sanitized input never reaches the engine as NaN: no frame fails, no fallback.
    let mut y = Vec::new();
    for c in poisoned.chunks(FRAME) {
        let mut f = c.to_vec();
        assert_eq!(v.process(&mut f, 48000), hollow_voice::Outcome::Processed);
        y.extend_from_slice(&f);
    }
    let st = v.last_stats();
    assert_eq!((st.engine, st.fallback), (Active::Dpdf as i32, 0));
    assert!(y.iter().all(|v| v.is_finite()));
    let y2 = run(&mut v, &x, 48000);
    assert!(y2.iter().all(|v| v.is_finite()));
    let after = rms(&y2[48000..]);
    // Levels differ (the leveler heard the spikes); silence would mean a poisoned engine.
    assert!(
        fresh > 1e-5 && after > fresh * 0.25,
        "after {after}, fresh {fresh}"
    );
}

#[test]
fn every_rate_passes_a_tone_at_its_level() {
    for rate in [8000u32, 16000, 24000, 32000, 44100, 48000] {
        let mut v = Voice::new(rate, all_off()).unwrap();
        let x = sine(rate, 1000.0, 0.3, rate as usize, 0);
        let y = run(&mut v, &x, rate);
        let h = rate as usize / 2;
        let g = db(rms(&y[h..]) / rms(&x[h..]));
        assert!(g.abs() < 0.05, "{rate}: {g:.3} dB");
    }
}

#[test]
fn automatic_mode_uses_rnnoise_on_narrowband_input() {
    let mut v = Voice::new(16000, Settings::default()).unwrap();
    v.set_cpu_threads(Some(8));
    let mut f = vec![0f32; 160];
    v.process(&mut f, 16000);
    let s = v.last_stats();
    assert_eq!(s.engine, Active::Rnn as i32);
    assert_eq!(s.fallback, 1);
    // An explicit DPDFNet choice is kept on narrowband input.
    let mut s2 = Settings::default();
    s2.ns.engine = Engine::Dpdfnet;
    let mut v = Voice::new(16000, s2).unwrap();
    v.process(&mut f, 16000);
    assert_eq!(v.last_stats().engine, Active::Dpdf as i32);
    // A device switch to 48 kHz moves automatic mode to DPDFNet.
    let mut v = Voice::new(16000, Settings::default()).unwrap();
    v.set_cpu_threads(Some(8));
    let x = speechish(4800);
    run(&mut v, &x[..1600], 16000);
    run(&mut v, &speechish(48000), 48000);
    let s = v.last_stats();
    assert_eq!((s.engine, s.fallback), (Active::Dpdf as i32, 0));
}

/// Automatic mode keeps a low-end device (4 or fewer logical CPU threads) on RNNoise at
/// full band; 5 or more threads, or a count the OS will not give, run DPDFNet.
#[test]
fn automatic_mode_uses_rnnoise_on_few_cores() {
    let x = speechish(4800);
    let rnn = (Active::Rnn as i32, 4);
    let dpdf = (Active::Dpdf as i32, 0);
    for (threads, want) in [
        (Some(1), rnn),
        (Some(2), rnn),
        (Some(4), rnn),
        (Some(5), dpdf),
        (Some(16), dpdf),
        (None, dpdf),
    ] {
        let mut v = Voice::new(48000, Settings::default()).unwrap();
        v.set_cpu_threads(threads);
        run(&mut v, &x, 48000);
        let s = v.last_stats();
        assert_eq!((s.engine, s.fallback), want, "{threads:?} threads");
    }
}

/// An engine chosen by name runs on a low-end device; turning Automatic back on moves the
/// same handle to RNNoise mid-stream.
#[test]
fn engine_chosen_by_name_ignores_the_core_count() {
    let x = speechish(4800);
    for (engine, active) in [
        (Engine::Dpdfnet, Active::Dpdf),
        (Engine::Rnnoise, Active::Rnn),
    ] {
        let mut s = Settings::default();
        s.ns.engine = engine;
        let mut v = Voice::new(48000, s.clone()).unwrap();
        v.set_cpu_threads(Some(2));
        run(&mut v, &x, 48000);
        let st = v.last_stats();
        assert_eq!((st.engine, st.fallback), (active as i32, 0), "{engine:?}");

        s.ns.engine = Engine::Auto;
        v.control().set_settings(s);
        run(&mut v, &x, 48000);
        let st = v.last_stats();
        assert_eq!(
            (st.engine, st.fallback),
            (Active::Rnn as i32, 4),
            "{engine:?} then Automatic"
        );
    }
}

/// Largest sample-to-sample step relative to what a sine of `hz` at the local peak
/// level can make: a gain or filter switch that jumps reads well above 1.
fn worst_slope(y: &[f32], hz: f64, from: usize) -> f64 {
    let max_slope = 2.0 * PI * hz / 48000.0;
    let win = (48000.0 / hz) as usize;
    let mut worst = 0f64;
    for n in from.max(win)..y.len() - win {
        let pk = y[n - win..n + win].iter().fold(0f32, |m, v| m.max(v.abs())) as f64;
        if pk > 1e-3 {
            worst = worst.max((y[n] - y[n - 1]).abs() as f64 / (pk * max_slope));
        }
    }
    worst
}

#[test]
fn settings_changes_never_step_the_output() {
    let mut base = all_off();
    base.limiter.on = true;
    let mut v = Voice::new(48000, base.clone()).unwrap();
    let c = v.control();
    // 440 Hz and frames 53/121: the switches land mid-cycle, never on a zero crossing.
    let x = sine(48000, 440.0, 0.05, 48000 * 2, 0);
    let mut y = Vec::new();
    for (i, f) in x.chunks(FRAME).enumerate() {
        let mut fr = f.to_vec();
        match i {
            53 => {
                let mut s = base.clone();
                s.eq.on = true;
                s.eq.bands = vec![Band {
                    kind: Some(BandKind::Peak),
                    hz: 440.0,
                    gain_db: 12.0,
                    q: 1.0,
                }];
                s.hpf.on = true;
                s.comp.on = true;
                s.upward.on = true;
                s.gain_db = 6.0;
                c.set_settings(s);
            }
            121 => c.set_settings(base.clone()),
            _ => {}
        }
        v.process(&mut fr, 48000);
        y.extend_from_slice(&fr);
    }
    let w = worst_slope(&y, 440.0, 10 * FRAME);
    assert!(w < 1.2, "worst slope {w:.2} x a clean sine's");
}

#[test]
fn strength_zero_is_the_original_delayed() {
    let mut s = all_off();
    s.ns.on = true;
    s.ns.engine = Engine::Dpdfnet;
    s.ns.strength = 0.0;
    let mut v = Voice::new(48000, s).unwrap();
    let x = speechish(48000);
    let mut y = Vec::new();
    for c in x.chunks(FRAME) {
        let mut f = c.to_vec();
        v.process(&mut f, 48000);
        y.extend_from_slice(&f);
    }
    let d = hollow_voice::ns::DPDF_DELAY + hollow_voice::dynamics::LIM_DELAY;
    let err = x[..x.len() - d]
        .iter()
        .zip(&y[d..])
        .fold(0f32, |m, (a, b)| m.max((a - b).abs()));
    assert!(err < 1e-6, "max error {err}");
    assert!((v.delay_ms() - d as f32 / 48.0).abs() < 1e-3);
}

#[test]
fn rnnoise_delay_is_one_hop() {
    use nnnoiseless::DenoiseState;
    let mut st = DenoiseState::new();
    let x: Vec<f32> = speechish(48000).iter().map(|v| v * 32768.0).collect();
    let mut y = Vec::new();
    let mut out = [0f32; FRAME];
    for c in x.chunks(FRAME) {
        st.process_frame(&mut out, c);
        y.extend_from_slice(&out);
    }
    let (mut best, mut lag) = (0f64, 0);
    for l in 0..1500 {
        let s: f64 = (l..x.len()).map(|n| x[n - l] as f64 * y[n] as f64).sum();
        if s > best {
            best = s;
            lag = l;
        }
    }
    assert_eq!(lag, hollow_voice::ns::RNN_DELAY);
}

#[test]
fn engine_changes_crossfade_and_report() {
    let mut s = Settings::default();
    s.ns.engine = Engine::Rnnoise;
    let mut v = Voice::new(48000, s.clone()).unwrap();
    let c = v.control();
    let x = speechish(48000 * 2);
    let mut engines = Vec::new();
    let mut y = Vec::new();
    for (i, f) in x.chunks(FRAME).enumerate() {
        if i == 50 {
            s.ns.engine = Engine::Dpdfnet;
            c.set_settings(s.clone());
        }
        if i == 120 {
            s.ns.on = false;
            c.set_settings(s.clone());
        }
        let mut fr = f.to_vec();
        v.process(&mut fr, 48000);
        engines.push(v.last_stats().engine);
        y.extend_from_slice(&fr);
    }
    assert!(y.iter().all(|v| v.is_finite()));
    assert_eq!(engines[49], 2);
    let first_dpdf = engines.iter().position(|&e| e == 1).unwrap();
    assert!(
        (51..=58).contains(&first_dpdf),
        "dpdf from frame {first_dpdf}"
    );
    assert_eq!(engines[121], 0, "off takes one frame");
}

#[test]
fn reset_clears_state_and_keeps_settings() {
    let mut s = Settings::default();
    s.ns.engine = Engine::Rnnoise;
    let mut v = Voice::new(48000, s).unwrap();
    let x = speechish(48000 * 4);
    run(&mut v, &x, 48000);
    assert!(v.last_stats().leveler_db != 0.0);
    v.control().request_reset();
    let mut f = vec![0f32; FRAME];
    v.process(&mut f, 48000);
    let st = v.last_stats();
    assert_eq!(st.leveler_db, 0.0);
    assert_eq!(st.engine, 2, "settings kept");
    assert_eq!(st.upward_db, 0.0);
}

#[test]
fn control_works_from_other_threads_while_audio_runs() {
    let mut v = Voice::new(48000, Settings::default()).unwrap();
    let c = v.control();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Audio starts only once both writers have made a round: on RNNoise (a low-end
    // host's automatic choice) the whole run can end before a writer is scheduled.
    let ready = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let writers: Vec<_> = (0..2)
        .map(|t| {
            let (c, stop, ready) = (c.clone(), stop.clone(), ready.clone());
            std::thread::spawn(move || {
                let mut k = 0u32;
                let mut last = 0u64;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let mut s = Settings {
                        gain_db: (k % 7) as f32 - 3.0,
                        ..Default::default()
                    };
                    s.ns.engine = if (k + t).is_multiple_of(3) {
                        Engine::Rnnoise
                    } else {
                        Engine::Dpdfnet
                    };
                    s.eq.bands.truncate((k % 6) as usize);
                    c.set_settings(s);
                    c.set_muted(k.is_multiple_of(2));
                    c.request_reset();
                    let st = c.stats();
                    assert!(st.frames >= last, "frames went back");
                    last = st.frames;
                    k += 1;
                    if k == 1 {
                        ready.fetch_add(1, std::sync::atomic::Ordering::Release);
                    }
                }
                k
            })
        })
        .collect();
    while ready.load(std::sync::atomic::Ordering::Acquire) < 2 {
        std::thread::yield_now();
    }
    let x = speechish(48000 * 2);
    let y = run(&mut v, &x, 48000);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for w in writers {
        assert!(w.join().unwrap() > 0);
    }
    assert!(y.iter().all(|v| v.is_finite()));
}

#[test]
fn limiter_catches_inter_sample_peaks() {
    // A quarter-rate sine at 45 degrees: every sample sits 3 dB under the true peak.
    let mut l = Limiter::new();
    let ceiling = l.ceiling as f64;
    let amp = 1.5f64;
    let mut x: Vec<f32> = (0..48000)
        .map(|i| (amp * (PI / 2.0 * i as f64 + PI / 4.0).sin()) as f32)
        .collect();
    for f in x.chunks_mut(FRAME) {
        l.run(f);
    }
    let sample_pk = x[24000..].iter().fold(0f32, |m, v| m.max(v.abs())) as f64;
    // The true peak of this steady sine is its sample peak x sqrt(2).
    let tp = sample_pk * std::f64::consts::SQRT_2;
    assert!(
        db(tp) - db(ceiling) < 0.2,
        "true peak {:.2} dB over",
        db(tp) - db(ceiling)
    );
}
