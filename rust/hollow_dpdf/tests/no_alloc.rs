//! `Denoiser::process_frame` never touches the allocator, its first frame on a thread
//! included, in every precision this CPU runs: the audio thread may meet DPDFNet for the
//! first time mid-stream.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use hollow_dpdf::{Denoiser, Model, Precision, Weights, HOP};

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

#[test]
fn first_frames_on_a_new_thread_allocate_nothing() {
    let p = format!(
        "{}/weights/dpdfnet2_48khz_hr_f16.bin",
        env!("CARGO_MANIFEST_DIR")
    );
    let w = Weights::parse(&std::fs::read(&p).unwrap()).unwrap();
    let mut precisions = vec![Precision::F16];
    if Model::has_fp16_math() {
        precisions.push(Precision::F16Math);
    }
    for pr in precisions {
        // Built here, first run on a thread that never ran a model.
        let mut d = Denoiser::new(Model::with_precision(&w, pr).unwrap());
        let calls = std::thread::spawn(move || {
            let mut y = [0f32; HOP];
            for f in 0..5 {
                let x: [f32; HOP] =
                    std::array::from_fn(|i| 0.1 * ((f * HOP + i) as f32 * 0.03).sin());
                WATCH.with(|w| w.set(true));
                d.process_frame(&x, &mut y);
                WATCH.with(|w| w.set(false));
            }
            CALLS.with(|c| c.get())
        })
        .join()
        .unwrap();
        assert_eq!(calls, 0, "{pr:?}: allocator calls in process_frame");
    }
}
