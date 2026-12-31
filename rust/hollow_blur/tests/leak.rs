//! The promise: with the filter on, the room never comes out sharp. The background carries a
//! fine high-contrast pattern, and no block outside the figure may keep it.

mod common;
use common::*;
use hollow_blur::{Answer, Level, Shown, Trouble};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;

const LEVELS: [Level; 3] = [Level::Full, Level::Smaller, Level::Whole];

/// The rim the approved look has: 8 points at 1080 lines.
fn rim(out: &Planes) -> usize {
    (8 * out.w.min(out.h)).div_ceil(1080).max(3)
}

#[track_caller]
fn no_room(scene: &Scene, out: &Planes, what: &str) {
    let (all, bad) = leaks(scene, out, rim(out));
    assert!(all > 100, "{what}: only {all} blocks looked at");
    assert_eq!(bad, 0, "{what}: {bad} of {all} blocks show the room");
}

/// Everything, the figure included, is blurred.
#[track_caller]
fn nothing_sharp(out: &Planes, what: &str) {
    let nobody = Scene {
        zoom: 0,
        ..Scene::fine(out.w, out.h)
    };
    no_room(&nobody, out, what);
}

/// The tests can see a leak at all.
#[test]
fn an_unfiltered_picture_fails_the_check() {
    let scene = Scene::fine(1280, 720);
    let clear = scene.planes(0);
    let (all, bad) = leaks(&scene, &clear, 8);
    assert!(all > 7000 && bad == all, "{bad} of {all}");
    // One clear plane is enough, whichever it is.
    let half = (clear.cw(), clear.ch());
    for (name, plane, size) in [
        ("Y", &clear.y, (clear.w, clear.h)),
        ("U", &clear.u, half),
        ("V", &clear.v, half),
    ] {
        let (all, bad) = plane_leaks(&scene, plane, size, 4);
        assert!(all > 1200 && bad == all, "{name}: {bad} of {all}");
    }
}

/// The real model, first picture on: small gaps (between hair and shoulder) are allowed,
/// one block in 2000, and nothing more.
#[test]
fn the_first_picture_is_already_filtered() {
    for (w, h) in [(1920, 1080), (1280, 720), (720, 1280), (640, 480)] {
        for level in LEVELS {
            let scene = Scene::fine(w, h);
            let (shown, out) = send(&mut real(level), &scene.planes(0), 0);
            let (all, bad) = leaks(&scene, &out, rim(&out));
            println!("{w}x{h} {level:?}: {bad} of {all}");
            assert!(
                all > 500 && bad * 2000 <= all,
                "{w}x{h} {level:?}: {bad} of {all}"
            );
            let whole = level == Level::Whole;
            assert_eq!(shown == Shown::Whole, whole);
        }
    }
}

#[test]
fn every_level_and_turn_hides_the_room() {
    for level in LEVELS {
        for rotation in [0, 90, 180, 270] {
            let scene = Scene::fine(1280, 720);
            let mut blur = Truth::new(scene).blur(level);
            for picture in 0..3 {
                let (_, out) = send(&mut blur, &scene.planes(rotation), rotation);
                let up = turn_up(&out, rotation);
                no_room(&scene, &up, &format!("{level:?} {rotation} #{picture}"));
            }
        }
    }
}

fn turn_up(p: &Planes, rotation: u32) -> Planes {
    let (w, h) = match rotation {
        90 | 270 => (p.h, p.w),
        _ => (p.w, p.h),
    };
    let turn = |plane: &[u8], from: usize, (w, h): (usize, usize)| -> Vec<u8> {
        (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let (cx, cy) = match rotation {
                    90 => (y, w - 1 - x),
                    180 => (w - 1 - x, h - 1 - y),
                    270 => (h - 1 - y, x),
                    _ => (x, y),
                };
                plane[cy * from + cx]
            })
            .collect()
    };
    let half = (w.div_ceil(2), h.div_ceil(2));
    Planes {
        w,
        h,
        y: turn(&p.y, p.w, (w, h)),
        u: turn(&p.u, p.cw(), half),
        v: turn(&p.v, p.cw(), half),
    }
}

/// Something in the room the model takes for a bit of a person.
#[test]
fn a_small_patch_of_room_does_not_come_out_sharp() {
    let scene = Scene::fine(1280, 720);
    let mut blur = Truth::acting(scene, Act::Island).blur(Level::Full);
    let (shown, out) = send(&mut blur, &scene.planes(0), 0);
    assert_eq!(shown, Shown::Person);
    no_room(&scene, &out, "island");
}

/// A model that needs 30 ms a picture: the filter notices by itself, asks for a smaller
/// output, refuses the old size, and when that does not help blurs everything.
#[test]
fn a_slow_device_gets_a_smaller_picture_by_itself() {
    struct Slow(Truth);
    impl hollow_blur::Finder for Slow {
        fn find(&mut self, s: hollow_blur::Shape, rgb: &[f32], mask: &mut [f32]) {
            std::thread::sleep(std::time::Duration::from_millis(30));
            self.0.find(s, rgb, mask);
        }
    }
    let scene = Scene::fine(1280, 720);
    let input = scene.planes(0);
    let mut blur = hollow_blur::Blur::with_finder(Box::new(Slow(Truth::new(scene))));
    assert_eq!(blur.output_size(1280, 720), (1280, 720));
    let start = std::time::Instant::now();
    while blur.output_size(1280, 720) == (1280, 720) {
        assert!(start.elapsed().as_secs() < 20, "it never noticed");
        let _ = send(&mut blur, &input, 0);
    }
    let mut old = Planes::new(1280, 720);
    let answer = blur.process(&input.picture(0), &mut old.picture_mut());
    assert_eq!(answer, Answer::Nothing(hollow_blur::Why::OutputSize));
    let (_, out) = send(&mut blur, &input, 0);
    assert_eq!((out.w, out.h), (854, 480));
    no_room(&scene, &out, "smaller");
    let s = blur.control().stats();
    assert_eq!(s.level, Level::Smaller);
    assert!(s.ms_avg > 29.0 && s.ms_p95 >= s.ms_stage[1] && s.ms_stage[1] > 29.0);

    while blur.control().stats().level == Level::Smaller {
        assert!(
            start.elapsed().as_secs() < 40,
            "still too slow, and it stays"
        );
        let _ = send(&mut blur, &input, 0);
    }
    let (shown, out) = send(&mut blur, &input, 0);
    let s = blur.control().stats();
    assert_eq!((shown, s.level), (Shown::Whole, Level::Whole));
    assert_eq!(s.trouble, Trouble::TooSlow, "and the person is told");
    assert_eq!((out.w, out.h), (854, 480));
    nothing_sharp(&out, "too slow for a mask");
}

/// A mask that cannot be trusted blurs everything, and the person is told after 30 of them.
#[test]
fn a_broken_model_blurs_everything() {
    let scene = Scene::fine(1280, 720);
    let input = scene.planes(0);
    let acts = [
        Act::OneNan,
        Act::Flat(1.0),
        Act::Flat(0.6),
        Act::Flat(f32::NAN),
        Act::Silent,
    ];
    for (act, level) in acts
        .iter()
        .flat_map(|&a| [(a, Level::Full), (a, Level::Smaller)])
    {
        let mut blur = Truth::acting(scene, act).blur(level);
        let ctl = blur.control();
        for n in 1..=31 {
            let (shown, out) = send(&mut blur, &input, 0);
            assert_eq!(shown, Shown::Whole, "{act:?} {level:?} #{n}");
            if n <= 2 {
                nothing_sharp(&out, &format!("{act:?} {level:?} #{n}"));
            }
            let told = ctl.stats().trouble == Trouble::NoMask;
            assert_eq!(told, n >= 30, "{act:?} after {n}");
        }
        let s = ctl.stats();
        assert_eq!((s.sent, s.whole), (31, 31));
    }
}

/// With everything blurred the person is in it, so it is blurred harder than a room.
#[test]
fn everything_blurred_is_blurred_twice_as_hard() {
    // One sharp edge down the middle; how wide is it afterwards?
    let mut input = Planes::new(1280, 720);
    input.u.fill(128);
    input.v.fill(128);
    for (i, v) in input.y.iter_mut().enumerate() {
        *v = if i % 1280 < 640 { 40 } else { 200 };
    }
    let nobody = Scene {
        zoom: 0,
        ..Scene::fine(1280, 720)
    };
    let width = |level: Level| {
        let (_, out) = send(&mut Truth::new(nobody).blur(level), &input, 0);
        let row = &out.y[360 * out.w..][..out.w];
        let at = |v: u8| row.iter().position(|&x| x > v).unwrap() * 1280 / out.w;
        // 16 % to 84 % of a Gaussian edge is two sigma.
        (at(174) - at(66)) as f32 / 2.0 / 720.0
    };
    let (room, whole) = (width(Level::Full), width(Level::Whole));
    println!("sigma: room {room:.3}, whole {whole:.3} of the height");
    assert!((0.036..0.044).contains(&room), "{room}");
    assert!((0.072..0.088).contains(&whole), "{whole}");
}

/// One good mask in between and the count starts again.
#[test]
fn the_person_is_told_only_about_a_row_of_failures() {
    struct Sometimes(Truth, usize);
    impl hollow_blur::Finder for Sometimes {
        fn find(&mut self, s: hollow_blur::Shape, rgb: &[f32], mask: &mut [f32]) {
            self.1 += 1;
            if self.1.is_multiple_of(20) {
                self.0.find(s, rgb, mask);
            }
        }
    }
    let scene = Scene::fine(640, 480);
    let input = scene.planes(0);
    let finder = Box::new(Sometimes(Truth::new(scene), 0));
    let mut blur = pinned(hollow_blur::Blur::with_finder(finder), Level::Full);
    for n in 1..=60 {
        let (shown, _) = send(&mut blur, &input, 0);
        assert_eq!(shown == Shown::Person, n % 20 == 0);
        assert_eq!(blur.control().stats().trouble, Trouble::None);
    }
}

#[test]
fn the_slowest_level_blurs_everything_and_says_so() {
    let scene = Scene::fine(1280, 720);
    let truth = Truth::new(scene);
    let mut blur = truth.blur(Level::Whole);
    let (shown, out) = send(&mut blur, &scene.planes(0), 0);
    assert_eq!(shown, Shown::Whole);
    nothing_sharp(&out, "whole");
    assert_eq!(blur.control().stats().trouble, Trouble::TooSlow);
    assert_eq!(truth.calls.load(Relaxed), 0, "no mask, no cost");
}

/// Works until it is told to break.
struct Fails(Truth, Arc<AtomicBool>);
impl hollow_blur::Finder for Fails {
    fn find(&mut self, s: hollow_blur::Shape, rgb: &[f32], mask: &mut [f32]) {
        if !self.1.load(Relaxed) {
            self.0.find(s, rgb, mask);
        }
    }
}

/// Another lens, a pause, a turn or a mask that was refused: the next picture is the one a
/// new filter would give, so nothing of the old scene is in it.
#[test]
fn an_old_mask_never_meets_a_new_scene() {
    let left = Scene {
        centre: 480,
        ..Scene::fine(1280, 720)
    };
    let right = Scene {
        centre: 500,
        ..left
    };
    for level in [Level::Full, Level::Smaller] {
        for what in ["nothing", "reset", "pause", "refused", "turned"] {
            let rotation = if what == "turned" { 180 } else { 0 };
            let input = right.planes(rotation);
            let (_, fresh) = send(&mut Truth::new(right).blur(level), &input, rotation);

            let truth = Truth::new(left);
            let broken = Arc::new(AtomicBool::new(false));
            let finder = Box::new(Fails(truth.clone(), broken.clone()));
            let mut blur = pinned(hollow_blur::Blur::with_finder(finder), level);
            for _ in 0..3 {
                let _ = send(&mut blur, &left.planes(0), 0);
            }
            match what {
                "reset" => blur.control().request_reset(),
                "pause" => std::thread::sleep(std::time::Duration::from_millis(600)),
                "refused" => {
                    broken.store(true, Relaxed);
                    let (shown, _) = send(&mut blur, &left.planes(0), 0);
                    assert_eq!(shown, Shown::Whole);
                    broken.store(false, Relaxed);
                }
                _ => {}
            }
            truth.centre.store(right.centre, Relaxed);
            let (_, out) = send(&mut blur, &input, rotation);
            no_room(&right, &turn_up(&out, rotation), what);
            // Without any of them the mask is eased, which shows that this test can tell.
            assert_eq!(out == fresh, what != "nothing", "{level:?} {what}");
        }
    }
}

/// A mask one picture late shows the room beside whoever moved.
#[test]
fn every_picture_gets_a_mask_of_its_own() {
    let scene = Scene::fine(640, 480);
    for level in [Level::Full, Level::Smaller] {
        let truth = Truth::new(scene);
        let mut blur = truth.blur(level);
        let input = scene.planes(0);
        for _ in 0..10 {
            let _ = send(&mut blur, &input, 0);
        }
        assert_eq!(truth.calls.load(Relaxed), 10, "{level:?}");
    }
}

/// How the picture changes from one to the next.
struct Move {
    what: &'static str,
    /// The figure, thousandths of the width.
    step: i64,
    /// The room behind it, points: the camera is being turned.
    turn: i64,
    wait_ms: u64,
}

const MOVES: [Move; 4] = [
    Move {
        what: "someone moving",
        step: 24,
        turn: 0,
        wait_ms: 0,
    },
    Move {
        what: "a turning camera",
        step: 24,
        turn: -77,
        wait_ms: 0,
    },
    Move {
        what: "15 pictures a second",
        step: 48,
        turn: 0,
        wait_ms: 67,
    },
    Move {
        what: "a camera that hangs",
        step: 90,
        turn: 31,
        wait_ms: 400,
    },
];

/// The figure slides over the pattern. The strip it leaves is blurred in the same picture, at
/// every level that shows the figure, and the figure itself does not lose pieces.
#[test]
fn someone_moving_uncovers_nothing() {
    for level in [Level::Full, Level::Smaller] {
        for m in MOVES {
            slide(level, FINE, m);
        }
        let [first, ..] = MOVES;
        slide(level, LIKE_SHIRT, first);
    }
}

fn slide(level: Level, pattern: i64, m: Move) {
    let mut scene = Scene {
        centre: 300,
        pattern,
        turned: 1000,
        ..Scene::fine(1920, 1080)
    };
    let truth = Truth::new(scene);
    let mut blur = truth.blur(level);
    // Drawn first and looked at last: in between the pictures follow each other as fast as a
    // camera's, so a filter that keeps something for a few milliseconds is caught too.
    let film: Vec<(Scene, Planes)> = (0..6)
        .map(|_| {
            let picture = (scene, scene.planes(0));
            scene.centre += m.step;
            scene.turned += m.turn;
            picture
        })
        .collect();
    let mut outs = Vec::new();
    for (scene, input) in &film {
        std::thread::sleep(std::time::Duration::from_millis(m.wait_ms));
        truth.centre.store(scene.centre, Relaxed);
        let (shown, out) = send(&mut blur, input, 0);
        assert_eq!(shown, Shown::Person);
        outs.push(out);
    }
    let mut still = None;
    for (n, ((scene, input), out)) in film.iter().zip(&outs).enumerate() {
        // A strip left sharp would be a hundred blocks and more; one or two lie in the
        // corner between hair and shoulder, where the mask has no point of its own.
        let (all, bad) = leaks(scene, out, rim(out));
        let what = format!("{level:?} {pattern} {} #{n}", m.what);
        println!("{what}: {bad} of {all}");
        assert!(bad * 2000 <= all, "{what}: {bad} of {all} show the room");
        if level == Level::Full {
            let (mut all, mut lost) = (0, 0);
            for (i, (a, b)) in input.y.iter().zip(&out.y).enumerate() {
                if scene.is_person(i % 1920, i / 1920) {
                    all += 1;
                    lost += (a.abs_diff(*b) > 8) as usize;
                }
            }
            println!("{what}: {lost} of {all} person points lost");
            // The first picture knows no movement: the rest may lose no more than a
            // soft edge does anyway.
            let still = *still.get_or_insert(lost);
            assert!(
                lost * 10 < still * 12 && lost * 50 < all,
                "{what}: {lost}, {still}"
            );
        }
    }
}

/// Inside the figure the picture is the camera's, untouched.
#[test]
fn the_person_stays_as_sharp_as_the_camera() {
    let scene = Scene::fine(1280, 720);
    let input = scene.planes(0);
    let (_, out) = send(&mut Truth::new(scene).blur(Level::Full), &input, 0);
    let at = |p: &Planes, x: usize, y: usize| p.y[y * 1280 + x];
    // From one eye to the other, over the nose.
    for y in 200..300 {
        for x in 590..690 {
            assert_eq!(at(&input, x, y), at(&out, x, y), "{x},{y}");
        }
    }
}

/// A refusal leaves nothing to send, and says so.
#[test]
fn a_refused_picture_is_counted_and_never_sent() {
    let scene = Scene::fine(640, 480);
    let input = scene.planes(0);
    let mut blur = Truth::new(scene).blur(Level::Full);
    let mut out = Planes::new(320, 240);
    let answer = blur.process(&input.picture(0), &mut out.picture_mut());
    assert!(matches!(answer, Answer::Nothing(_)));
    assert!(out.y.iter().all(|&v| v == 0), "nothing was written");
    let s = blur.control().stats();
    assert_eq!((s.refused, s.sent), (1, 0));
}
