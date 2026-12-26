//! The blurred room: a small copy of the picture in which the person gives no colour, blurred
//! by three box passes (close to a Gaussian, the cost does not grow with the strength).

use crate::kernels::{blend, dispatch, look};
use crate::mask;
use crate::picture::Plane;
use crate::scale::{Axis, Rows, Shrink};

/// The small copy's long side: the approved one, and the one of a slow device, which costs a
/// quarter and looks almost the same.
pub(crate) const LONG_SIDE: usize = 480;
pub(crate) const LONG_SIDE_SLOW: usize = 240;
/// Blur strength (sigma) as a share of the upright picture's height.
const SIGMA: f32 = 0.04;
/// The same when the whole picture is blurred: the person must not be readable either.
const SIGMA_WHOLE: f32 = 0.08;

/// Y, U, V times the weight, and the weight.
type Point = [f32; 4];

pub(crate) struct Room {
    width: usize,
    upright_height: usize,
    shrink_luma: Shrink,
    shrink_chroma: Shrink,
    colour: [Vec<f32>; 3],
    weight: Vec<f32>,
    mask_x: Axis,
    mask_y: Axis,
    mask_rows: Rows,
    a: Vec<Point>,
    b: Vec<Point>,
    sums: Vec<Point>,
}

/// The box radius whose three passes give `sigma`.
fn radius(sigma: f32) -> usize {
    (((4.0 * sigma * sigma + 1.0).sqrt() - 1.0) / 2.0)
        .round_ties_even()
        .max(1.0) as usize
}

/// The small copy's size for a picture of this size.
pub(crate) fn size_for(frame: (usize, usize), long_side: usize) -> (usize, usize) {
    let long = frame.0.max(frame.1);
    let small = |n: usize| {
        if long <= long_side {
            n
        } else {
            ((n * long_side) as f32 / long as f32).round().max(1.0) as usize
        }
    };
    (small(frame.0), small(frame.1))
}

#[inline(always)]
fn gather_body<const FMA: bool>(
    y: &[f32],
    u: &[f32],
    v: &[f32],
    weight: &[f32],
    out: &mut [Point],
) {
    for (i, o) in out.iter_mut().enumerate() {
        let w = weight[i];
        *o = [y[i] * w, u[i] * w, v[i] * w, w];
    }
}
dispatch! {
    fn gather(y: &[f32], u: &[f32], v: &[f32], weight: &[f32], out: &mut [Point]) => gather_body
}

#[inline(always)]
fn shift(s: &mut Point, add: &Point, drop: &Point) {
    for l in 0..4 {
        s[l] += add[l] - drop[l];
    }
}

/// Mean over `2 * r + 1` points along one row, the edge points repeated.
#[inline(always)]
fn box_row(src: &[Point], r: usize, scale: f32, out: &mut [Point]) {
    let last = src.len() - 1;
    let mut s = [0f32; 4];
    for k in 0..=2 * r {
        let p = &src[k.saturating_sub(r).min(last)];
        for l in 0..4 {
            s[l] += p[l];
        }
    }
    for (x, o) in out[..=last].iter_mut().enumerate() {
        for l in 0..4 {
            o[l] = s[l] * scale;
        }
        shift(
            &mut s,
            &src[(x + r + 1).min(last)],
            &src[x.saturating_sub(r)],
        );
    }
}

/// Three passes along every row of `a`, in place.
#[inline(always)]
fn blur_rows_body<const FMA: bool>(a: &mut [Point], w: usize, r: usize, row: &mut [Point]) {
    let scale = 1.0 / (2 * r + 1) as f32;
    let row = &mut row[..w];
    for line in a.chunks_exact_mut(w) {
        box_row(line, r, scale, row);
        box_row(row, r, scale, line);
        box_row(line, r, scale, row);
        line.copy_from_slice(row);
    }
}
dispatch! {
    fn blur_rows(a: &mut [Point], w: usize, r: usize, row: &mut [Point]) => blur_rows_body
}

/// One pass down every column.
#[inline(always)]
fn box_columns_body<const FMA: bool>(
    src: &[Point],
    w: usize,
    r: usize,
    out: &mut [Point],
    sums: &mut [Point],
) {
    let last = src.len() / w - 1;
    let scale = 1.0 / (2 * r + 1) as f32;
    let line = |y: usize| &src[y * w..][..w];
    let sums = &mut sums[..w];
    sums.fill([0.0; 4]);
    for k in 0..=2 * r {
        for (s, p) in sums.iter_mut().zip(line(k.saturating_sub(r).min(last))) {
            for l in 0..4 {
                s[l] += p[l];
            }
        }
    }
    for (y, o) in out.chunks_exact_mut(w).enumerate() {
        let (add, drop) = (line((y + r + 1).min(last)), line(y.saturating_sub(r)));
        for x in 0..w {
            for l in 0..4 {
                o[x][l] = sums[x][l] * scale;
            }
            shift(&mut sums[x], &add[x], &drop[x]);
        }
    }
}
dispatch! {
    fn box_columns(src: &[Point], w: usize, r: usize, out: &mut [Point], sums: &mut [Point])
        => box_columns_body
}

impl Room {
    /// `frame`: the picture's size, `mask` the mask's, `size` the small copy's (from
    /// [`size_for`]), all as the camera holds them.
    pub fn new(
        frame: (usize, usize),
        mask: (usize, usize),
        size: (usize, usize),
        turned: bool,
    ) -> Self {
        let (width, height) = size;
        let chroma = (frame.0.div_ceil(2), frame.1.div_ceil(2));
        let n = width * height;
        Room {
            width,
            upright_height: if turned { width } else { height },
            shrink_luma: Shrink::new(frame, (width, height)),
            shrink_chroma: Shrink::new(chroma, (width, height)),
            colour: [vec![0.0; n], vec![0.0; n], vec![0.0; n]],
            weight: vec![0.0; n],
            mask_x: Axis::new(mask.0, width),
            mask_y: Axis::new(mask.1, height),
            mask_rows: Rows::new(mask.0, width),
            a: vec![[0.0; 4]; n],
            b: vec![[0.0; 4]; n],
            sums: vec![[0.0; 4]; width],
        }
    }

    /// Y, U and V of the blurred room, 0..255.
    pub fn colour(&self) -> &[Vec<f32>; 3] {
        &self.colour
    }

    /// Blurs the room behind `person`, or the whole picture without a mask.
    pub fn run(&mut self, planes: [Plane; 3], person: Option<&[f32]>) {
        let [y, u, v] = &mut self.colour;
        self.shrink_luma.run(planes[0], y, 0, 1);
        self.shrink_chroma.run(planes[1], u, 0, 1);
        self.shrink_chroma.run(planes[2], v, 0, 1);

        look!("room: small Y", y);
        look!("room: small U", u);
        look!("room: small V", v);

        let w = self.width;
        let sigma = match person {
            None => {
                self.weight.fill(1.0);
                SIGMA_WHOLE
            }
            Some(m) => {
                self.mask_rows.restart();
                for (row, o) in self.weight.chunks_exact_mut(w).enumerate() {
                    let (a, b, f) = self.mask_rows.get(m, &self.mask_x, &self.mask_y, row);
                    blend(a, b, f, o);
                }
                look!("room: small mask", &self.weight);
                mask::dilate(&mut self.weight, w, self.b.as_flattened_mut());
                // Anything that may be person gives no colour, else fingers glow. The tiny
                // rest keeps the division sound where nothing else is near.
                for p in self.weight.iter_mut() {
                    *p = 1.0 - mask::ramp(*p, 0.05, 0.4) + 1e-4;
                }
                SIGMA
            }
        };
        let r = radius(sigma * self.upright_height as f32);
        gather(y, u, v, &self.weight, &mut self.a);
        look!("room: weighted", self.a.as_flattened());
        blur_rows(&mut self.a, w, r, &mut self.b);
        look!("room: blurred along", self.a.as_flattened());
        let sums = &mut self.sums;
        box_columns(&self.a, w, r, &mut self.b, sums);
        look!("room: down once", self.b.as_flattened());
        box_columns(&self.b, w, r, &mut self.a, sums);
        look!("room: down twice", self.a.as_flattened());
        box_columns(&self.a, w, r, &mut self.b, sums);
        look!("room: down three times", self.b.as_flattened());
        for (i, p) in self.b.iter().enumerate() {
            // Deep inside the person hardly any weight is left and rounding shows: the bounds
            // keep every value one that mixes to a colour.
            let d = 1.0 / p[3].max(1e-5);
            y[i] = (p[0] * d).clamp(0.0, 255.0);
            u[i] = (p[1] * d).clamp(0.0, 255.0);
            v[i] = (p[2] * d).clamp(0.0, 255.0);
        }
        look!("room: Y", y);
        look!("room: U", u);
        look!("room: V", v);
    }
}
