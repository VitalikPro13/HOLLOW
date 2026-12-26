//! Held to TFLite's own masks and to the look the user approved (`tools/make_golden.py`).

mod common;
use common::*;
use hollow_blur::{Format, Level};

#[test]
fn the_models_give_tflites_masks() {
    check_models();
}

#[test]
fn the_picture_is_the_approved_one() {
    check_look();
}

/// A turned camera gives the upright picture, turned.
#[test]
fn a_turned_camera_changes_nothing_but_the_turn() {
    for (w, h) in [(1280, 720), (720, 1280)] {
        let scene = Scene::figure(w, h, 0);
        let (_, want) = send(&mut real(Level::Full), &scene.planes(0), 0);
        for rotation in [90, 180, 270] {
            let (_, got) = send(&mut real(Level::Full), &scene.planes(rotation), rotation);
            let (mut sum, mut far) = (0u64, 0);
            for y in 0..h {
                for x in 0..w {
                    let (cx, cy) = match rotation {
                        90 => (y, w - 1 - x),
                        180 => (w - 1 - x, h - 1 - y),
                        _ => (h - 1 - y, x),
                    };
                    let off = want.y[y * w + x].abs_diff(got.y[cy * got.w + cx]);
                    sum += off as u64;
                    far += (off > 10) as usize;
                }
            }
            let mean = sum as f64 / (w * h) as f64;
            assert!(
                mean < 0.5 && far < w * h / 200,
                "{w}x{h} turned {rotation}: mean {mean}, {far} far off"
            );
        }
    }
}

#[test]
fn nv12_and_i420_give_the_same_picture() {
    let input = Scene::figure(1280, 720, 1).planes(0);
    let (_, want) = send(&mut real(Level::Full), &input, 0);
    let both: Vec<u8> = input
        .u
        .iter()
        .zip(&input.v)
        .flat_map(|(&u, &v)| [u, v])
        .collect();
    let mut p = input.picture(0);
    p.format = Format::Nv12;
    (p.u, p.v, p.stride_u, p.stride_v) = (&both, &[], input.w, 0);
    let mut out = Planes::new(1280, 720);
    let answer = real(Level::Full).process(&p, &mut out.picture_mut());
    assert_eq!(
        answer,
        hollow_blur::Answer::Send(hollow_blur::Shown::Person)
    );
    assert!(out == want);
}
