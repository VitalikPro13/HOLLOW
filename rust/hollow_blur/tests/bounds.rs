//! Odd sizes, padded and short planes: refused or filtered, never a panic, and never a byte
//! outside the picture touched.

mod common;
use common::*;
use hollow_blur::{Answer, Format, Level, Picture, PictureMut, Shape, Why};

const PAD: u8 = 0xa5;

/// Filters a picture of this size with padded rows on both sides and checks the padding.
fn padded(w: usize, h: usize, rotation: u32, format: Format, extra: usize, level: Level) {
    let cw = w.div_ceil(2);
    let upright = match rotation {
        90 | 270 => Scene::fine(h, w),
        _ => Scene::fine(w, h),
    };
    let input = upright.planes(rotation);
    let pad = |src: &[u8], row: usize| -> (Vec<u8>, usize) {
        let mut v = Vec::new();
        for r in src.chunks_exact(row) {
            v.extend_from_slice(r);
            v.extend(std::iter::repeat_n(PAD, extra));
        }
        // The last row ends with the picture, as cameras hand it over.
        v.truncate(v.len() - extra);
        (v, row + extra)
    };
    let (y, stride_y) = pad(&input.y, w);
    let (u, stride_u) = match format {
        Format::I420 => pad(&input.u, cw),
        Format::Nv12 => {
            let both: Vec<u8> = input
                .u
                .iter()
                .zip(&input.v)
                .flat_map(|(&u, &v)| [u, v])
                .collect();
            pad(&both, 2 * cw)
        }
    };
    let (v, stride_v) = pad(&input.v, cw);
    let picture = Picture {
        format,
        width: w,
        height: h,
        rotation,
        full_range: false,
        y: &y,
        u: &u,
        v: if format == Format::I420 { &v } else { &[] },
        stride_y,
        stride_u,
        stride_v: if format == Format::I420 { stride_v } else { 0 },
    };
    let mut blur = Truth::new(upright).blur(level);
    let (ow, oh) = blur.output_size(w, h);
    let (ocw, och) = (ow.div_ceil(2), oh.div_ceil(2));
    let room = |row: usize, rows: usize| vec![PAD; (row + extra) * rows];
    let (mut oy, mut ou, mut ov) = (room(ow, oh), room(ocw, och), room(ocw, och));
    for _ in 0..3 {
        let mut out = PictureMut {
            width: ow,
            height: oh,
            y: &mut oy,
            u: &mut ou,
            v: &mut ov,
            stride_y: ow + extra,
            stride_u: ocw + extra,
            stride_v: ocw + extra,
        };
        let a = blur.process(&picture, &mut out);
        assert!(matches!(a, Answer::Send(_)), "{w}x{h} {rotation}: {a:?}");
    }
    for (p, row) in [(&oy, ow), (&ou, ocw), (&ov, ocw)] {
        for (n, r) in p.chunks_exact(row + extra).enumerate() {
            assert!(
                r[row..].iter().all(|&v| v == PAD),
                "{w}x{h}: wrote behind row {n}"
            );
        }
    }
    // Every row was written: a flat 0xa5 row would be the buffer's own.
    let last = &oy[(oh - 1) * (ow + extra)..][..ow];
    assert!(last.iter().any(|&v| v != PAD));
}

#[test]
fn odd_sizes_and_strides_work_everywhere() {
    for (w, h) in [
        (16, 16),
        (17, 33),
        (160, 121),
        (641, 481),
        (853, 480),
        (1279, 719),
        (720, 720),
    ] {
        for (i, rotation) in [0, 90, 180, 270].into_iter().enumerate() {
            let format = [Format::I420, Format::Nv12][i % 2];
            let level = [Level::Full, Level::Smaller, Level::Whole, Level::Full][i];
            padded(w, h, rotation, format, [0, 1, 13, 64][i], level);
        }
    }
    padded(4096, 16, 0, Format::I420, 0, Level::Full);
    padded(16, 4096, 90, Format::Nv12, 5, Level::Full);
    padded(2560, 1440, 0, Format::Nv12, 0, Level::Smaller);
}

/// One byte or one point short of what the size says, and nothing is read.
#[test]
fn a_short_or_senseless_picture_is_refused() {
    let input = Scene::fine(64, 48).planes(0);
    let mut out = Planes::new(64, 48);
    let mut blur = Truth::new(Scene::fine(64, 48)).blur(Level::Full);
    let good = input.picture(0);
    let mut ask = |p: &Picture| blur.process(p, &mut out.picture_mut());
    assert!(matches!(ask(&good), Answer::Send(_)));

    let short = |s: &'_ [u8]| s.len() - 1;
    let y = Picture {
        y: &good.y[..short(good.y)],
        ..good
    };
    let u = Picture {
        u: &good.u[..short(good.u)],
        ..good
    };
    let v = Picture {
        v: &good.v[..short(good.v)],
        ..good
    };
    let narrow = Picture {
        stride_y: 63,
        ..good
    };
    let narrow_u = Picture {
        stride_u: 31,
        ..good
    };
    let huge = Picture {
        stride_v: usize::MAX / 8,
        ..good
    };
    let nv12 = Picture {
        format: Format::Nv12,
        ..good
    };
    for (what, p) in [
        ("y", y),
        ("u", u),
        ("v", v),
        ("stride", narrow),
        ("stride u", narrow_u),
        ("stride v", huge),
        ("nv12 with half the colours", nv12),
    ] {
        assert_eq!(ask(&p), Answer::Nothing(Why::Short), "{what}");
    }
    for (width, height, rotation) in [
        (0, 48, 0),
        (64, 0, 0),
        (15, 48, 0),
        (4097, 48, 0),
        (64, usize::MAX, 0),
        (64, 48, 45),
        (64, 48, 360),
    ] {
        let p = Picture {
            width,
            height,
            rotation,
            ..good
        };
        assert_eq!(ask(&p), Answer::Nothing(Why::Size), "{width}x{height}");
    }

    // The output is checked as strictly.
    let mut o = Planes::new(64, 48);
    let mut pic = o.picture_mut();
    pic.height = 47;
    assert_eq!(
        blur.process(&good, &mut pic),
        Answer::Nothing(Why::OutputSize)
    );
    for plane in 0..3 {
        let mut o = Planes::new(64, 48);
        match plane {
            0 => o.y.pop(),
            1 => o.u.pop(),
            _ => o.v.pop(),
        };
        assert_eq!(
            blur.process(&good, &mut o.picture_mut()),
            Answer::Nothing(Why::Short)
        );
    }
}

/// Random shapes, strides and lengths: an answer, never a panic.
#[test]
fn anything_at_all_gets_an_answer() {
    let mut s = 0x1234_5678u32;
    let mut rnd = |n: u32| {
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        s % n
    };
    let data: Vec<u8> = (0..200_000).map(|_| rnd(256) as u8).collect();
    let mut blur = common::real(Level::Full);
    let (mut sent, mut refused) = (0, 0);
    for _ in 0..600 {
        let w = rnd(330) as usize;
        let h = rnd(330) as usize;
        let mut near = |v: usize| (v + rnd(20) as usize).saturating_sub(rnd(6) as usize);
        let (stride_y, stride_u, stride_v) = (near(w), near(w.div_ceil(2)), near(w.div_ceil(2)));
        let ch = h.div_ceil(2);
        let (ly, lu, lv) = (
            near(stride_y * h).min(data.len()),
            near(stride_u * ch).min(data.len()),
            near(stride_v * ch).min(data.len()),
        );
        let p = Picture {
            format: [Format::I420, Format::I420, Format::Nv12][rnd(3) as usize],
            width: w,
            height: h,
            rotation: [0, 90, 180, 270, 7][rnd(5) as usize],
            full_range: rnd(2) == 1,
            y: &data[..ly],
            u: &data[..lu],
            v: &data[..lv],
            stride_y,
            stride_u,
            stride_v,
        };
        let mut out = Planes::new(w, h);
        match blur.process(&p, &mut out.picture_mut()) {
            Answer::Send(_) => sent += 1,
            Answer::Nothing(_) => refused += 1,
        }
    }
    println!("sent {sent}, refused {refused}");
    assert!(sent > 30 && refused > 30);
}

#[test]
fn the_smaller_sizes_are_the_known_ones() {
    let blur = common::real(Level::Smaller);
    for ((w, h), want) in [
        ((1920, 1080), (1280, 720)),
        ((1080, 1920), (720, 1280)),
        ((1280, 720), (854, 480)),
        ((2560, 1440), (1920, 1080)),
        ((640, 480), (640, 480)),
        ((640, 360), (640, 360)),
    ] {
        assert_eq!(blur.output_size(w, h), want);
        assert_eq!(common::real(Level::Full).output_size(w, h), (w, h));
    }
    assert_eq!(Shape::of(720, 720), Shape::Square);
}
