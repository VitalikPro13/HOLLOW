//! The portable kernels give the same masks and pictures: what an old PC runs. Its own test
//! binary, because the switch is one for the whole process.

mod common;
use hollow_blur::{is_fast, set_plain, Blur, Level};

#[test]
fn the_plain_kernels_give_the_same_picture() {
    set_plain(true);
    assert!(!is_fast());
    common::check_models();
    common::check_look();
    // And such a machine starts one size down.
    let blur = Blur::new().unwrap();
    assert_eq!(blur.control().stats().level, Level::Smaller);
    assert_eq!(blur.output_size(1920, 1080), (1280, 720));
}
