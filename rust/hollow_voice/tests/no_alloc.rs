//! `Voice::process` never touches the allocator after its first frame on a thread: a
//! counting global allocator watches the audio thread through settings swaps, engine
//! changes, rate changes, resets and NaN input, and through DPDFNet's first frame coming
//! mid-stream on a thread that started on RNNoise. The first frame on a new thread sets up
//! RNNoise's thread-local FFT plan (nnnoiseless through easyfft), once per thread.
//!
//! Every chain here is offline (`set_offline`), so a busy machine's calibration cannot
//! keep DPDFNet out and leave its frames unwatched.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use hollow_voice::settings::{Engine, Settings};
use hollow_voice::Voice;

struct Counting;

thread_local! {
    static WATCH: Cell<bool> = const { Cell::new(false) };
    static CALLS: Cell<usize> = const { Cell::new(0) };
}

fn note() {
    if WATCH.with(|w| w.get()) {
        CALLS.with(|c| c.set(c.get() + 1));
    }
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        note();
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        note();
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        note();
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static A: Counting = Counting;

fn watched<R>(f: impl FnOnce() -> R) -> R {
    WATCH.with(|w| w.set(true));
    let r = f();
    WATCH.with(|w| w.set(false));
    r
}

/// Allocator calls this thread's watched sections made.
fn calls() -> usize {
    CALLS.with(|c| c.get())
}

fn fill(f: &mut [f32], k: usize) {
    for (i, x) in f.iter_mut().enumerate() {
        *x = 0.1 * ((k * 480 + i) as f32 * 0.05).sin();
    }
}

fn chain(rate: u32, s: Settings) -> Voice {
    let mut v = Voice::new(rate, s).unwrap();
    v.set_offline(true);
    v
}

#[test]
fn process_never_allocates() {
    let mut v = chain(48000, Settings::default());
    let c = v.control();
    let mut s = Settings::default();
    let mut f48 = vec![0f32; 480];
    let mut f16 = vec![0f32; 160];
    let mut f441 = vec![0f32; 441];
    // The one-time thread setup (RNNoise's FFT plan), unwatched.
    v.process(&mut f48, 48000);
    let mut engines = Vec::new();
    for k in 0..400 {
        // Control calls happen on other threads in the app; here they run unwatched.
        match k {
            50 => {
                s.ns.engine = Engine::Rnnoise;
                s.eq.bands[0].gain_db = -6.0;
                c.set_settings(s.clone());
            }
            100 => c.set_muted(true),
            120 => c.request_reset(),
            150 => {
                s.ns.engine = Engine::Dpdfnet;
                s.comp.on = false;
                s.ns.strength = 0.5;
                c.set_settings(s.clone());
            }
            _ => {}
        }
        watched(|| match k {
            200..=249 => {
                fill(&mut f16, k);
                v.process(&mut f16, 16000)
            }
            250..=299 => {
                fill(&mut f441, k);
                v.process(&mut f441, 44100)
            }
            _ => {
                fill(&mut f48, k);
                if k % 7 == 0 {
                    f48[3] = f32::NAN;
                    f48[9] = f32::INFINITY;
                }
                v.process(&mut f48, 48000)
            }
        });
        engines.push(v.last_stats().engine);
    }
    assert!(engines.contains(&1), "DPDFNet never ran: {engines:?}");
    assert!(engines.contains(&2), "RNNoise never ran: {engines:?}");
    assert_eq!(calls(), 0, "allocator calls on the audio thread");
    assert!(v.last_stats().frames >= 400);
}

/// Automatic mode starts on RNNoise at 16 kHz; the device then moves to 48 kHz and
/// DPDFNet runs its FIRST frame on this thread mid-stream (its fp16 scratch included).
#[test]
fn dpdfnet_first_frame_after_rnnoise_allocates_nothing() {
    // Calibration runs DPDFNet on the first caller's thread: keep it off this test's.
    hollow_voice::ns::dpdf_shared().unwrap();
    std::thread::spawn(|| {
        let mut v = chain(16000, Settings::default());
        v.set_cpu_threads(Some(8));
        let mut f16 = vec![0f32; 160];
        let mut f48 = vec![0f32; 480];
        fill(&mut f16, 0);
        v.process(&mut f16, 16000);
        let mut engines = Vec::new();
        for k in 1..60 {
            watched(|| {
                if k < 20 {
                    fill(&mut f16, k);
                    v.process(&mut f16, 16000)
                } else {
                    fill(&mut f48, k);
                    v.process(&mut f48, 48000)
                }
            });
            engines.push(v.last_stats().engine);
        }
        assert_eq!(engines[0], 2, "started on RNNoise: {engines:?}");
        assert!(engines.contains(&1), "DPDFNet never ran: {engines:?}");
        assert_eq!(
            calls(),
            0,
            "allocator calls when DPDFNet first ran mid-stream"
        );
    })
    .join()
    .unwrap();
}

/// The same, with DPDFNet chosen in the settings while the chain runs RNNoise.
#[test]
fn dpdfnet_chosen_mid_stream_allocates_nothing() {
    // Calibration runs DPDFNet on the first caller's thread: keep it off this test's.
    hollow_voice::ns::dpdf_shared().unwrap();
    std::thread::spawn(|| {
        let mut s = Settings::default();
        s.ns.engine = Engine::Rnnoise;
        let mut v = chain(48000, s.clone());
        let c = v.control();
        let mut f = vec![0f32; 480];
        fill(&mut f, 0);
        v.process(&mut f, 48000);
        s.ns.engine = Engine::Dpdfnet;
        c.set_settings(s);
        let mut engines = Vec::new();
        for k in 1..40 {
            fill(&mut f, k);
            watched(|| v.process(&mut f, 48000));
            engines.push(v.last_stats().engine);
        }
        assert_eq!(engines[0], 2, "started on RNNoise: {engines:?}");
        assert!(engines.contains(&1), "DPDFNet never ran: {engines:?}");
        assert_eq!(
            calls(),
            0,
            "allocator calls when DPDFNet was chosen mid-stream"
        );
    })
    .join()
    .unwrap();
}
