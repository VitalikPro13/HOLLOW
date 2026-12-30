//! Resizing: averages on the way down, bilinear on the way up. Positions follow Pillow's
//! BOX and BILINEAR, which the look was approved with.

use crate::kernels::dispatch;
use crate::picture::Plane;

/// Which input points each output point averages.
pub(crate) fn spans(from: usize, to: usize) -> Vec<(u32, u32)> {
    let scale = from as f64 / to as f64;
    let half = 0.5 * scale.max(1.0);
    (0..to)
        .map(|i| {
            let centre = (i as f64 + 0.5) * scale;
            let a = ((centre - half + 0.5).max(0.0) as usize).min(from - 1);
            let b = ((centre + half + 0.5) as usize).clamp(a + 1, from);
            (a as u32, b as u32)
        })
        .collect()
}

/// An average-down from one size to another.
pub(crate) struct Shrink {
    xs: Vec<(u32, u32)>,
    ys: Vec<(u32, u32)>,
    sums: Vec<u16>,
}

#[inline(always)]
fn add_row_body<const FMA: bool>(row: &[u8], sums: &mut [u16]) {
    for (s, &v) in sums.iter_mut().zip(row) {
        *s += v as u16;
    }
}
dispatch! { fn add_row(row: &[u8], sums: &mut [u16]) => add_row_body }

impl Shrink {
    pub fn new(from: (usize, usize), to: (usize, usize)) -> Self {
        Shrink {
            xs: spans(from.0, to.0),
            ys: spans(from.1, to.1),
            sums: vec![0; from.0],
        }
    }

    /// Writes the averages (0..255) to every `step`th float of `out`, from `first` on.
    pub fn run(&mut self, p: Plane, out: &mut [f32], first: usize, step: usize) {
        let width = self.xs.len();
        for (&(y0, y1), out) in self.ys.iter().zip(out.chunks_exact_mut(width * step)) {
            self.sums.fill(0);
            for y in y0..y1 {
                add_row(p.row(y as usize), &mut self.sums);
            }
            let rows = (y1 - y0) as f32;
            for (&(x0, x1), o) in self.xs.iter().zip(out[first..].iter_mut().step_by(step)) {
                let mut s = 0u32;
                for &v in &self.sums[x0 as usize..x1 as usize] {
                    s += v as u32;
                }
                *o = s as f32 / (rows * (x1 - x0) as f32);
            }
        }
    }
}

/// For each output point the input point before it and how far it lies towards the next one.
pub(crate) struct Axis {
    at: Vec<(u32, u32, f32)>,
}

impl Axis {
    pub fn new(from: usize, to: usize) -> Self {
        let scale = from as f64 / to as f64;
        let at = (0..to)
            .map(|i| {
                let p = ((i as f64 + 0.5) * scale - 0.5).clamp(0.0, (from - 1) as f64);
                let a = p as usize;
                (
                    a as u32,
                    (a + 1).min(from - 1) as u32,
                    (p - a as f64) as f32,
                )
            })
            .collect();
        Axis { at }
    }

    /// The points around output point `i`, and how far it lies towards the second.
    pub fn at(&self, i: usize) -> (usize, usize, f32) {
        let (a, b, f) = self.at[i];
        (a as usize, b as usize, f)
    }

    pub fn stretch(&self, src: &[f32], out: &mut [f32]) {
        for (&(a, b, f), o) in self.at.iter().zip(out) {
            let (a, b) = (src[a as usize], src[b as usize]);
            *o = a + (b - a) * f;
        }
    }
}

/// Walks down a stretched picture row by row, keeping the two input rows it lies between
/// already stretched sideways.
pub(crate) struct Rows {
    from: usize,
    rows: [Vec<f32>; 2],
    at: Option<u32>,
}

impl Rows {
    /// From rows of `from` points to rows of `to`.
    pub fn new(from: usize, to: usize) -> Self {
        Rows {
            from,
            rows: [vec![0.0; to], vec![0.0; to]],
            at: None,
        }
    }

    /// Call before the first row of every picture: the rows kept are the last picture's.
    pub fn restart(&mut self) {
        self.at = None;
    }

    /// The two rows around output row `y`, and how far it lies towards the second.
    pub fn get(&mut self, src: &[f32], x: &Axis, y: &Axis, row: usize) -> (&[f32], &[f32], f32) {
        let (a, b, f) = y.at[row];
        if self.at != Some(a) {
            let from = self.from;
            let line = |i: u32| &src[i as usize * from..][..from];
            if self.at.is_some_and(|k| k + 1 == a) {
                self.rows.swap(0, 1);
            } else {
                x.stretch(line(a), &mut self.rows[0]);
            }
            x.stretch(line(b), &mut self.rows[1]);
            self.at = Some(a);
        }
        (&self.rows[0], &self.rows[1], f)
    }
}
