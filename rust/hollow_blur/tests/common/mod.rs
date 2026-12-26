//! Drawn pictures and what to look for in the filtered ones. `Scene` draws the same integers
//! as `tools/make_golden.py`.
#![allow(dead_code)]

use hollow_blur::{Answer, Blur, Finder, Format, Level, Picture, PictureMut, Shape, Shown};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;

type Rgb = [i64; 3];

/// (colour, x sign, x, y, half width, half height), thousandths of the figure's height.
#[rustfmt::skip]
const PARTS: [(Rgb, i64, i64, i64, i64, i64); 13] = [
    ([60, 40, 30], 1, 0, 300, 155, 200),
    ([40, 70, 140], 1, 0, 1050, 400, 420),
    ([190, 146, 119], 1, 0, 560, 65, 120),
    ([224, 172, 140], 1, 0, 350, 120, 165),
    ([245, 245, 245], 1, 48, 330, 22, 11),
    ([245, 245, 245], -1, 48, 330, 22, 11),
    ([50, 35, 25], 1, 48, 330, 10, 10),
    ([50, 35, 25], -1, 48, 330, 10, 10),
    ([60, 40, 30], 1, 48, 295, 30, 6),
    ([60, 40, 30], -1, 48, 295, 30, 6),
    ([197, 151, 123], 1, 0, 385, 13, 22),
    ([170, 80, 80], 1, 0, 440, 40, 11),
    ([60, 40, 30], 1, 0, 215, 125, 55),
];

/// The fine high-contrast pattern of the leak tests, in all three planes; not one of the
/// golden pictures'.
pub const FINE: i64 = 3;
/// The same squares in greys whose mean is as bright as the figure's shirt.
pub const LIKE_SHIRT: i64 = 4;

/// A figure in front of a pattern, upright.
#[derive(Clone, Copy)]
pub struct Scene {
    pub w: usize,
    pub h: usize,
    /// The figure's middle, thousandths of the width.
    pub centre: i64,
    /// Thousandths; 0 = nobody there.
    pub zoom: i64,
    pub pattern: i64,
    /// How many points the pattern lies to the left: a camera being turned.
    pub turned: i64,
    /// Of 256.
    pub bright: i64,
}

fn mix(x: i64, y: i64) -> i64 {
    let v = ((x * 73_856_093) ^ (y * 19_349_663)) & 0xffff_ffff;
    let v = v.wrapping_mul(2_654_435_761) & 0xffff_ffff;
    v ^ (v >> 15)
}

pub const FIGURES: [(i64, i64, i64, i64); 4] = [
    (500, 1000, 0, 256),
    (350, 900, 1, 256),
    (650, 1100, 2, 256),
    (500, 1000, 1, 60),
];

impl Scene {
    pub fn figure(w: usize, h: usize, k: usize) -> Scene {
        let (centre, zoom, pattern, bright) = FIGURES[k];
        Scene {
            w,
            h,
            centre,
            zoom,
            pattern,
            turned: 0,
            bright,
        }
    }

    /// The figure in front of the leak tests' pattern.
    pub fn fine(w: usize, h: usize) -> Scene {
        Scene {
            w,
            h,
            centre: 500,
            zoom: 1000,
            pattern: FINE,
            turned: 0,
            bright: 256,
        }
    }

    fn tall(&self) -> i64 {
        (self.h as i64).min(self.w as i64 * 6 / 5) * self.zoom / 1000
    }

    fn part(&self, x: i64, y: i64) -> Option<Rgb> {
        let s = self.tall();
        if s == 0 {
            return None;
        }
        let (w, h) = (self.w as i64, self.h as i64);
        PARTS
            .iter()
            .rev()
            .find(|&&(_, sign, px, py, a, b)| {
                let cx = w * self.centre / 1000 + sign * (s * px / 1000);
                let cy = h - s + s * py / 1000;
                let (a, b) = ((s * a / 1000).max(1), (s * b / 1000).max(1));
                let (dx, dy) = (x - cx, y - cy);
                dx * dx * b * b + dy * dy * a * a < a * a * b * b
            })
            .map(|p| p.0)
    }

    pub fn is_person(&self, x: usize, y: usize) -> bool {
        self.part(x as i64, y as i64).is_some()
    }

    pub fn rgb(&self, x: usize, y: usize) -> Rgb {
        let (x, y) = (x as i64, y as i64);
        // The pattern's scale follows a full-size figure, so nobody there changes nothing.
        let s = Scene {
            zoom: if self.zoom == 0 { 1000 } else { self.zoom },
            ..*self
        }
        .tall();
        let person = self.part(x, y);
        let x = x + self.turned;
        let c = person.unwrap_or_else(|| match self.pattern {
            0 => {
                let cell = (s / 16).max(1);
                if (x / cell + y / cell) % 2 == 1 {
                    [200, 196, 188]
                } else {
                    [150, 146, 140]
                }
            }
            FINE | LIKE_SHIRT => {
                let cell = (s / 180).max(2);
                match ((x / cell + y / cell) % 2 == 1, self.pattern) {
                    (true, FINE) => [255, 200, 75],
                    (false, FINE) => [20, 75, 200],
                    (true, _) => [129; 3],
                    (false, _) => [9; 3],
                }
            }
            k => {
                let cell = (s / 24).max(1);
                let v = if k == 1 {
                    mix(x / cell, y / (6 * cell))
                } else {
                    mix(x / cell, y / cell)
                };
                [
                    40 + (v & 127),
                    40 + ((v >> 7) & 127),
                    40 + ((v >> 14) & 127),
                ]
            }
        });
        c.map(|v| v * self.bright / 256)
    }

    /// The picture as a camera held at `rotation` delivers it.
    pub fn planes(&self, rotation: u32) -> Planes {
        let (w, h) = match rotation {
            90 | 270 => (self.h, self.w),
            _ => (self.w, self.h),
        };
        let at = |x: usize, y: usize| {
            let (x, y) = match rotation {
                90 => (h - 1 - y, x),
                180 => (w - 1 - x, h - 1 - y),
                270 => (y, w - 1 - x),
                _ => (x, y),
            };
            self.rgb(x, y)
        };
        let mut p = Planes::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let [r, g, b] = at(x, y);
                p.y[y * w + x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
            }
        }
        for y in 0..p.ch() {
            for x in 0..p.cw() {
                let [r, g, b] = at(2 * x, 2 * y);
                let i = y * p.cw() + x;
                p.u[i] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
                p.v[i] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
            }
        }
        p
    }
}

/// An I420 picture without padding.
#[derive(Clone, PartialEq)]
pub struct Planes {
    pub w: usize,
    pub h: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

impl Planes {
    pub fn new(w: usize, h: usize) -> Planes {
        let c = w.div_ceil(2) * h.div_ceil(2);
        Planes {
            w,
            h,
            y: vec![0; w * h],
            u: vec![0; c],
            v: vec![0; c],
        }
    }
    pub fn cw(&self) -> usize {
        self.w.div_ceil(2)
    }
    pub fn ch(&self) -> usize {
        self.h.div_ceil(2)
    }

    pub fn picture(&self, rotation: u32) -> Picture<'_> {
        Picture {
            format: Format::I420,
            width: self.w,
            height: self.h,
            rotation,
            full_range: false,
            y: &self.y,
            u: &self.u,
            v: &self.v,
            stride_y: self.w,
            stride_u: self.cw(),
            stride_v: self.cw(),
        }
    }

    pub fn picture_mut(&mut self) -> PictureMut<'_> {
        let cw = self.cw();
        PictureMut {
            width: self.w,
            height: self.h,
            y: &mut self.y,
            u: &mut self.u,
            v: &mut self.v,
            stride_y: self.w,
            stride_u: cw,
            stride_v: cw,
        }
    }
}

/// Runs one picture through; panics when nothing may be sent.
pub fn send(blur: &mut Blur, input: &Planes, rotation: u32) -> (Shown, Planes) {
    let (w, h) = blur.output_size(input.w, input.h);
    let mut out = Planes::new(w, h);
    match blur.process(&input.picture(rotation), &mut out.picture_mut()) {
        Answer::Send(shown) => (shown, out),
        Answer::Nothing(why) => panic!("nothing to send: {why:?}"),
    }
}

/// The product's filter, on a fixed level: tests on a busy machine must not slide down.
pub fn real(level: Level) -> Blur {
    pinned(Blur::new().unwrap(), level)
}

pub fn pinned(blur: Blur, level: Level) -> Blur {
    blur.control().pin_level(Some(level));
    blur
}

/// A finder that knows where the drawn figure is, and can be told to break.
#[derive(Clone)]
pub struct Truth {
    pub scene: Scene,
    pub centre: Arc<AtomicI64>,
    pub calls: Arc<AtomicUsize>,
    pub act: Act,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Act {
    Right,
    /// One point that is not a number.
    OneNan,
    Flat(f32),
    /// A small loose patch of "person" far from the figure.
    Island,
    /// Returns without writing anything.
    Silent,
    Panic,
}

impl Truth {
    pub fn new(scene: Scene) -> Truth {
        Truth {
            scene,
            centre: Arc::new(AtomicI64::new(scene.centre)),
            calls: Arc::default(),
            act: Act::Right,
        }
    }
    pub fn acting(scene: Scene, act: Act) -> Truth {
        Truth {
            act,
            ..Truth::new(scene)
        }
    }
    pub fn blur(&self, level: Level) -> Blur {
        pinned(Blur::with_finder(Box::new(self.clone())), level)
    }
}

impl Finder for Truth {
    fn find(&mut self, shape: Shape, _rgb: &[f32], mask: &mut [f32]) {
        self.calls.fetch_add(1, Relaxed);
        match self.act {
            Act::Silent => return,
            Act::Flat(v) => return mask.fill(v),
            Act::Panic => panic!("the finder breaks, as asked"),
            Act::Right | Act::OneNan | Act::Island => {}
        }
        let scene = Scene {
            centre: self.centre.load(Relaxed),
            ..self.scene
        };
        let (w, h) = shape.size();
        for (i, m) in mask.iter_mut().enumerate() {
            let x = (2 * (i % w) + 1) * scene.w / (2 * w);
            let y = (2 * (i / w) + 1) * scene.h / (2 * h);
            *m = scene.is_person(x, y) as u8 as f32;
        }
        if self.act == Act::Island {
            for y in 20..28 {
                mask[y * w + 20..y * w + 28].fill(1.0);
            }
        }
        if self.act == Act::OneNan {
            mask[w * h / 2 + 7] = f32::NAN;
        }
    }
}

/// What an 8x8 block of the pattern may still swing after the filter; the pattern itself
/// swings by 111 in Y, 126 in U and 66 in V.
pub const SWING: u8 = 12;
pub const BLOCK: usize = 8;

/// Blocks of all three planes further than `rim` luma points from the figure: how many there
/// are, and how many still show the pattern. `out` is upright and may be smaller than the
/// scene.
pub fn leaks(scene: &Scene, out: &Planes, rim: usize) -> (usize, usize) {
    let (cw, ch) = (out.cw(), out.ch());
    [
        plane_leaks(scene, &out.y, (out.w, out.h), rim),
        plane_leaks(scene, &out.u, (cw, ch), rim.div_ceil(2)),
        plane_leaks(scene, &out.v, (cw, ch), rim.div_ceil(2)),
    ]
    .into_iter()
    .fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
}

/// [`leaks`] of one plane, `rim` in its own points.
pub fn plane_leaks(
    scene: &Scene,
    plane: &[u8],
    (pw, ph): (usize, usize),
    rim: usize,
) -> (usize, usize) {
    let truth = |x: usize, y: usize| scene.is_person(x * scene.w / pw, y * scene.h / ph);
    // How many person points lie above and to the left.
    let w = pw + 1;
    let mut sum = vec![0u32; w * (ph + 1)];
    for y in 0..ph {
        for x in 0..pw {
            sum[(y + 1) * w + x + 1] =
                sum[y * w + x + 1] + sum[(y + 1) * w + x] - sum[y * w + x] + truth(x, y) as u32;
        }
    }
    let (mut all, mut bad) = (0, 0);
    for y in (0..=ph - BLOCK).step_by(BLOCK) {
        for x in (0..=pw - BLOCK).step_by(BLOCK) {
            let (x0, y0) = (x.saturating_sub(rim), y.saturating_sub(rim));
            let (x1, y1) = ((x + BLOCK + rim).min(pw), (y + BLOCK + rim).min(ph));
            let person = sum[y1 * w + x1] + sum[y0 * w + x0] - sum[y0 * w + x1] - sum[y1 * w + x0];
            if person > 0 {
                continue;
            }
            all += 1;
            bad += (swing(plane, pw, x, y) > SWING) as usize;
        }
    }
    (all, bad)
}

/// The biggest step between neighbours in the block at `x`, `y`: a smooth slope is no leak.
fn swing(plane: &[u8], w: usize, x: usize, y: usize) -> u8 {
    let mut most = 0;
    for yy in y..y + BLOCK {
        for xx in x..x + BLOCK {
            let v = plane[yy * w + xx];
            if xx + 1 < x + BLOCK {
                most = most.max(v.abs_diff(plane[yy * w + xx + 1]));
            }
            if yy + 1 < y + BLOCK {
                most = most.max(v.abs_diff(plane[(yy + 1) * w + xx]));
            }
        }
    }
    most
}

pub fn fnv(bytes: impl IntoIterator<Item = u8>) -> u32 {
    bytes
        .into_iter()
        .fold(0x811c_9dc5, |h, v| (h ^ v as u32).wrapping_mul(0x0100_0193))
}

/// TFLite's masks for the drawn pictures, against ours.
pub fn check_models() {
    for (shape, file) in [
        (Shape::Wide, &include_bytes!("../data/model_wide.bin")[..]),
        (
            Shape::Square,
            &include_bytes!("../data/model_square.bin")[..],
        ),
    ] {
        let mut model = hollow_blur::Model::load(shape).unwrap();
        let (w, h) = shape.size();
        for (k, want) in file.chunks_exact(4 + h * 85 * 2).enumerate() {
            let scene = Scene::figure(w, h, k);
            let rgb: Vec<u8> = (0..w * h)
                .flat_map(|i| scene.rgb(i % w, i / w).map(|v| v as u8))
                .collect();
            let hash = u32::from_le_bytes(want[..4].try_into().unwrap());
            assert_eq!(fnv(rgb.iter().copied()), hash, "{shape:?} {k}: the drawing");
            let x: Vec<f32> = rgb.iter().map(|&v| v as f32 / 255.0).collect();
            let mut mask = vec![0.0; w * h];
            model.run(&x, &mut mask);
            for (i, v) in want[4..].chunks_exact(2).enumerate() {
                let (y, i) = (i / 85, i % 85);
                let v = u16::from_le_bytes([v[0], v[1]]) as f32 / 65535.0;
                let got = mask[y * w + 3 * i + y % 3];
                assert!(
                    (got - v).abs() < 1e-3,
                    "{shape:?} {k}: at {},{y} {got}, TFLite {v}",
                    3 * i + y % 3
                );
            }
        }
    }
}

/// The approved method's pictures against ours.
pub fn check_look() {
    let mut file = &include_bytes!("../data/look.bin")[..];
    for (w, h, k) in [
        (1920, 1080, 0),
        (720, 1280, 1),
        (1280, 720, 3),
        (640, 480, 2),
    ] {
        let input = Scene::figure(w, h, k).planes(0);
        let hash = u32::from_le_bytes(file[..4].try_into().unwrap());
        file = &file[4..];
        let all = [&input.y, &input.u, &input.v];
        assert_eq!(fnv(all.into_iter().flatten().copied()), hash, "the drawing");
        let (shown, out) = send(&mut real(Level::Full), &input, 0);
        assert_eq!(shown, Shown::Person);
        for (name, plane, pw, ph) in [
            ("Y", &out.y, w, h),
            ("U", &out.u, w / 2, h / 2),
            ("V", &out.v, w / 2, h / 2),
        ] {
            let cols = (pw - 4).div_ceil(8);
            let rows = (ph - 4).div_ceil(8);
            let (mut sum, mut far) = (0u32, 0);
            for (i, &v) in file[..cols * rows].iter().enumerate() {
                let got = plane[(i / cols * 8 + 4) * pw + i % cols * 8 + 4];
                let off = got.abs_diff(v);
                sum += off as u32;
                far += (off > 6) as u32;
            }
            file = &file[cols * rows..];
            let n = (cols * rows) as f32;
            let (mean, far) = (sum as f32 / n, far as f32 / n);
            println!("{w}x{h} {name}: mean {mean:.3}, off by more than 6: {far:.5}");
            assert!(mean < 0.6 && far < 0.004, "{w}x{h} {name}: {mean} {far}");
        }
    }
    assert!(file.is_empty());
}
