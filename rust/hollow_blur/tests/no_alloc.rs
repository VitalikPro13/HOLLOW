//! `Blur::process` never touches the allocator once it has seen the picture's shape: it runs
//! on the camera thread, 60 times a second.

mod common;

use common::*;
use hollow_blur::{Answer, Format, Level};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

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
fn a_running_camera_allocates_nothing() {
    for (w, h) in [(1280, 720), (720, 1280)] {
        for level in [Level::Full, Level::Smaller, Level::Whole] {
            // Figure 3 is dark: the brightening runs too.
            for k in [1, 3] {
                let input = Scene::figure(w, h, k).planes(0);
                let mut blur = real(level);
                let (ow, oh) = blur.output_size(w, h);
                let mut out = Planes::new(ow, oh);
                // The colours twice over stand in for NV12's one plane.
                let both = [&input.u[..], &input.v[..]].concat();
                for format in [Format::I420, Format::Nv12] {
                    let mut p = input.picture(0);
                    if format == Format::Nv12 {
                        (p.format, p.u, p.stride_u) = (format, &both, w);
                    }
                    CALLS.with(|c| c.set(0));
                    for n in 0..13 {
                        WATCH.with(|w| w.set(n > 0));
                        let a = blur.process(&p, &mut out.picture_mut());
                        WATCH.with(|w| w.set(false));
                        assert!(matches!(a, Answer::Send(_)));
                    }
                    let calls = CALLS.with(|c| c.get());
                    assert_eq!(calls, 0, "{w}x{h} {level:?} {format:?}: allocator calls");
                }
            }
        }
    }
}
