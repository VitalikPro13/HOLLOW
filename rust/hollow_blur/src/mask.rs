//! From the model's raw answer to a mask fit to mix with. Everything here works at the mask's
//! own size and leans to privacy: a doubtful point is background.

use crate::kernels::{dispatch, look, madd};
use crate::model::Shape;

/// Below `LO` a point is background, above `HI` person, smooth in between. Leaning harder
/// makes wavy steps on hands (the trial, `rim.py`).
pub const LO: f32 = 0.35;
pub const HI: f32 = 0.75;

/// Smoothstep from `lo` to `hi`; NaN counts as `lo`.
#[inline(always)]
pub fn ramp(v: f32, lo: f32, hi: f32) -> f32 {
    let t = ((v - lo) * (1.0 / (hi - lo))).max(0.0).min(1.0);
    t * t * (3.0 - 2.0 * t)
}

/// True when the model's answer cannot be trusted at all: a point that is not a number, or
/// the same answer everywhere that would show something.
pub fn is_broken(mask: &[f32]) -> bool {
    let (mut lo, mut hi, mut sum) = (f32::INFINITY, f32::NEG_INFINITY, 0.0f32);
    for &v in mask {
        lo = lo.min(v);
        hi = hi.max(v);
        // min and max skip NaN, a sum does not.
        sum += v;
    }
    !sum.is_finite() || (hi > LO && hi - lo < 0.05)
}

/// Mean brightness under which the model's copy is brightened: fully, then easing out.
const DARK: f32 = 0.25;
const DARK_END: f32 = 0.35;

fn luma(p: &[f32]) -> f32 {
    p[0] * 0.299 + p[1] * 0.587 + p[2] * 0.114
}

const CURVE: usize = 4096;

/// Helps the model in a dim room: takes the grey haze off ITS copy of the picture and
/// brightens it. Nobody ever sees that copy.
pub struct Brighten {
    curve: Vec<f32>,
    sort: Vec<f32>,
}

impl Brighten {
    pub fn new() -> Self {
        Brighten {
            curve: vec![0.0; CURVE + 1],
            sort: vec![0.0; 256 * 256],
        }
    }

    /// `rgb` in 0..1 in place; `light` is its brightness, point by point.
    pub fn run(&mut self, rgb: &mut [f32], light: &[f32]) {
        let mean = light.iter().sum::<f32>() / light.len() as f32;
        let share = ((DARK_END - mean) / (DARK_END - DARK)).clamp(0.0, 1.0);
        if share == 0.0 {
            return;
        }
        // The haze: the brightness 1 % of the points stay under.
        let sort = &mut self.sort[..light.len()];
        sort.copy_from_slice(light);
        let at = 0.01 * (sort.len() - 1) as f32;
        let (_, &mut low, above) = sort.select_nth_unstable_by(at as usize, f32::total_cmp);
        let next = above.iter().copied().fold(f32::INFINITY, f32::min);
        let haze = (low + (next - low) * at.fract()) * 0.9 * share;
        let gain = 1.0 / (1.0 - haze);
        let clear = |v: f32| ((v - haze) * gain).clamp(0.0, 1.0);

        let mean = rgb
            .chunks_exact(3)
            .map(|p| luma(&[clear(p[0]), clear(p[1]), clear(p[2])]))
            .sum::<f32>()
            / light.len() as f32;
        let gamma = (0.35f32.ln() / mean.max(1e-3).ln()).clamp(0.35, 1.0);
        let gamma = 1.0 + share * (gamma - 1.0);
        for (i, c) in self.curve.iter_mut().enumerate() {
            *c = clear(i as f32 / CURVE as f32).powf(gamma);
        }
        for v in rgb {
            let p = v.clamp(0.0, 1.0) * CURVE as f32;
            let i = (p as usize).min(CURVE - 1);
            let (a, b) = (self.curve[i], self.curve[i + 1]);
            *v = a + (b - a) * (p - i as f32);
        }
    }
}

/// Fills `light` from `rgb`.
pub fn brightness(rgb: &[f32], light: &mut [f32]) {
    for (l, p) in light.iter_mut().zip(rgb.chunks_exact(3)) {
        *l = luma(p);
    }
}

/// Removes small loose islands of "person" (under 1 % of the picture).
pub struct Islands {
    label: Vec<u32>,
    parent: Vec<u32>,
    area: Vec<u32>,
}

impl Islands {
    pub fn new(points: usize) -> Self {
        Islands {
            label: vec![0; points],
            parent: vec![0; points / 2 + 2],
            area: vec![0; points / 2 + 2],
        }
    }

    fn root(parent: &mut [u32], mut i: u32) -> u32 {
        while parent[i as usize] != i {
            parent[i as usize] = parent[parent[i as usize] as usize];
            i = parent[i as usize];
        }
        i
    }

    pub fn run(&mut self, m: &mut [f32], w: usize) {
        let Islands {
            label,
            parent,
            area,
        } = self;
        let h = m.len() / w;
        let mut next = 1u32;
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                if m[i] <= 0.4 {
                    label[i] = 0;
                    continue;
                }
                let up = if y > 0 { label[i - w] } else { 0 };
                let left = if x > 0 { label[i - 1] } else { 0 };
                label[i] = match (up, left) {
                    (0, 0) => {
                        parent[next as usize] = next;
                        area[next as usize] = 0;
                        next += 1;
                        next - 1
                    }
                    (0, l) | (l, 0) => l,
                    (u, l) => {
                        let (u, l) = (Self::root(parent, u), Self::root(parent, l));
                        parent[u.max(l) as usize] = u.min(l);
                        u.min(l)
                    }
                };
            }
        }
        for l in label.iter_mut().filter(|l| **l != 0) {
            *l = Self::root(parent, *l);
            area[*l as usize] += 1;
        }
        let biggest = area[..next as usize]
            .iter()
            .skip(1)
            .copied()
            .max()
            .unwrap_or(0);
        // With nothing big enough, only the biggest stays.
        let keep = biggest.min(m.len().div_ceil(100) as u32);
        if biggest == 0 {
            return;
        }
        for y in 0..h {
            for x in 0..w {
                let l = label[y * w + x];
                if l == 0 || area[l as usize] >= keep {
                    continue;
                }
                // The island and its soft rim, two points wide.
                for yy in y.saturating_sub(2)..(y + 3).min(h) {
                    let reach = 2 - yy.abs_diff(y);
                    for xx in x.saturating_sub(reach)..(x + reach + 1).min(w) {
                        let l = label[yy * w + xx];
                        if l == 0 || area[l as usize] < keep {
                            m[yy * w + xx] = 0.0;
                        }
                    }
                }
            }
        }
    }
}

/// Mean over 7 points along each row, the edge point repeated.
fn box_rows_body<const FMA: bool>(src: &[f32], w: usize, out: &mut [f32]) {
    for (s, o) in src.chunks_exact(w).zip(out.chunks_exact_mut(w)) {
        for x in (0..3).chain(w - 3..w) {
            let mut v = 0.0;
            for k in 0..7 {
                v += s[(x + k).saturating_sub(3).min(w - 1)];
            }
            o[x] = v * (1.0 / 7.0);
        }
        for (o, s) in o[3..w - 3].iter_mut().zip(s.windows(7)) {
            *o = (s[0] + s[1] + s[2] + s[3] + s[4] + s[5] + s[6]) * (1.0 / 7.0);
        }
    }
}
dispatch! { fn box_rows(src: &[f32], w: usize, out: &mut [f32]) => box_rows_body }

/// Mean over 7 points down each column, the edge point repeated.
fn box_columns_body<const FMA: bool>(src: &[f32], w: usize, out: &mut [f32]) {
    let h = src.len() / w;
    for (y, o) in out.chunks_exact_mut(w).enumerate() {
        o.fill(0.0);
        for k in 0..7 {
            let yy = (y + k).saturating_sub(3).min(h - 1);
            for (o, s) in o.iter_mut().zip(&src[yy * w..][..w]) {
                *o += s;
            }
        }
        for o in o.iter_mut() {
            *o *= 1.0 / 7.0;
        }
    }
}
dispatch! { fn box_columns(src: &[f32], w: usize, out: &mut [f32]) => box_columns_body }

/// Pulls the mask's edge onto the outline the brightness shows (He's guided filter).
pub struct Guided {
    mean_i: Vec<f32>,
    mean_p: Vec<f32>,
    mean_ip: Vec<f32>,
    mean_ii: Vec<f32>,
    tmp: Vec<f32>,
}

const EPS: f32 = 1e-3;

fn product_body<const FMA: bool>(a: &[f32], b: &[f32], out: &mut [f32]) {
    for ((o, a), b) in out.iter_mut().zip(a).zip(b) {
        *o = a * b;
    }
}
dispatch! { fn product(a: &[f32], b: &[f32], out: &mut [f32]) => product_body }

/// Turns the four means into the line `p = a * i + b` around each point: `a` lands in
/// `ip`, `b` in `ii`.
fn fit_body<const FMA: bool>(i: &[f32], p: &[f32], ip: &mut [f32], ii: &mut [f32]) {
    for (((&i, &p), ip), ii) in i.iter().zip(p).zip(ip.iter_mut()).zip(ii.iter_mut()) {
        let a = (*ip - i * p) / (*ii - i * i + EPS);
        *ip = a;
        *ii = p - a * i;
    }
}
dispatch! { fn fit(i: &[f32], p: &[f32], ip: &mut [f32], ii: &mut [f32]) => fit_body }

fn apply_body<const FMA: bool>(light: &[f32], a: &[f32], b: &[f32], out: &mut [f32]) {
    for (((o, &l), &a), &b) in out.iter_mut().zip(light).zip(a).zip(b) {
        *o = madd::<FMA>(a, l, b).max(0.0).min(1.0);
    }
}
dispatch! { fn apply(light: &[f32], a: &[f32], b: &[f32], out: &mut [f32]) => apply_body }

impl Guided {
    pub fn new(points: usize) -> Self {
        let v = || vec![0.0; points];
        Guided {
            mean_i: v(),
            mean_p: v(),
            mean_ip: v(),
            mean_ii: v(),
            tmp: v(),
        }
    }

    pub fn run(&mut self, light: &[f32], m: &[f32], w: usize, out: &mut [f32]) {
        let Guided {
            mean_i,
            mean_p,
            mean_ip,
            mean_ii,
            tmp,
        } = self;
        box_rows(light, w, tmp);
        box_columns(tmp, w, mean_i);
        box_rows(m, w, tmp);
        box_columns(tmp, w, mean_p);
        product(light, m, out);
        look!("edge: mask by light", out);
        box_rows(out, w, tmp);
        box_columns(tmp, w, mean_ip);
        product(light, light, out);
        look!("edge: light by light", out);
        box_rows(out, w, tmp);
        box_columns(tmp, w, mean_ii);
        look!("edge: mean light", mean_i);
        look!("edge: mean mask", mean_p);
        look!("edge: mean product", mean_ip);
        look!("edge: mean square", mean_ii);
        fit(mean_i, mean_p, mean_ip, mean_ii);
        look!("edge: slope", mean_ip);
        look!("edge: offset", mean_ii);
        box_rows(mean_ip, w, tmp);
        box_columns(tmp, w, mean_i);
        box_rows(mean_ii, w, tmp);
        box_columns(tmp, w, mean_p);
        look!("edge: mean slope", mean_i);
        look!("edge: mean offset", mean_p);
        apply(light, mean_i, mean_p, out);
    }
}

/// Carries the mask from picture to picture. The result is never above `fresh`: background
/// is followed at once, only the way back to person is eased, so an old mask can hide
/// something but never show it.
pub fn smooth(kept: &mut [f32], fresh: &[f32]) {
    for (k, &q) in kept.iter_mut().zip(fresh) {
        let up = q - *k;
        // Easing even a clear jump to person cuts pieces off someone who leans over quickly.
        *k = if !(0.0..=0.5).contains(&up) {
            q
        } else if up < 0.08 {
            *k
        } else {
            *k + up * 0.5
        };
    }
}

/// Pushes the person's edge out by two points: the most of the 5 points around each one along
/// the rows, then down the columns.
pub fn dilate(m: &mut [f32], w: usize, tmp: &mut [f32]) {
    let h = m.len() / w;
    for (s, o) in m.chunks_exact(w).zip(tmp.chunks_exact_mut(w)) {
        o.copy_from_slice(s);
        for by in 1..3 {
            for (o, &s) in o[..w - by].iter_mut().zip(&s[by..]) {
                *o = o.max(s);
            }
            for (o, &s) in o[by..].iter_mut().zip(&s[..w - by]) {
                *o = o.max(s);
            }
        }
    }
    for (y, o) in m.chunks_exact_mut(w).enumerate() {
        o.copy_from_slice(&tmp[y * w..][..w]);
        for yy in y.saturating_sub(2)..(y + 3).min(h) {
            for (o, &s) in o.iter_mut().zip(&tmp[yy * w..][..w]) {
                *o = o.max(s);
            }
        }
    }
}

/// Turns between the camera's picture and the upright one the model needs: calls `each` with
/// the index in the upright picture and in the camera's.
pub fn upright(shape: Shape, rotation: u32, mut each: impl FnMut(usize, usize)) {
    let (uw, uh) = shape.size();
    // The camera picture's own width, at this size.
    let w = if rotation.is_multiple_of(180) { uw } else { uh };
    let h = uw * uh / w;
    for y in 0..uh {
        for x in 0..uw {
            let (cx, cy) = match rotation {
                90 => (y, h - 1 - x),
                180 => (w - 1 - x, h - 1 - y),
                270 => (w - 1 - y, x),
                _ => (x, y),
            };
            each(y * uw + x, cy * w + cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_answer_is_caught() {
        let good: Vec<f32> = (0..100).map(|i| i as f32 / 100.0).collect();
        assert!(!is_broken(&good));
        assert!(!is_broken(&[0.0; 100]), "an empty room is not an error");
        let mut one = good.clone();
        one[57] = f32::NAN;
        assert!(is_broken(&one), "one NaN is enough");
        one[57] = f32::INFINITY;
        assert!(is_broken(&one));
        assert!(is_broken(&[1.0; 100]), "everything person");
        assert!(is_broken(&[0.5; 100]), "the same half answer everywhere");
    }

    #[test]
    fn a_doubtful_point_is_background() {
        assert_eq!(ramp(0.35, LO, HI), 0.0);
        assert_eq!(ramp(0.75, LO, HI), 1.0);
        assert_eq!(ramp(f32::NAN, LO, HI), 0.0);
        assert!(ramp(0.5, LO, HI) < 0.35);
    }

    #[test]
    fn small_islands_go_and_big_ones_stay() {
        let (w, h) = (100, 60);
        let mut m = vec![0.0f32; w * h];
        let mut put = |x0: usize, y0: usize, s: usize, v: f32| {
            for y in y0..y0 + s {
                for x in x0..x0 + s {
                    m[y * w + x] = v;
                }
            }
        };
        put(10, 10, 30, 0.9);
        put(70, 10, 9, 0.9); // 81 points: 1.35 % stays (another person)
        put(70, 40, 6, 0.3); // the soft rim of the island below
        put(71, 41, 4, 0.9); // 16 points: goes, with its rim
        Islands::new(w * h).run(&mut m, w);
        let sum = |x0: usize, y0: usize, s: usize| -> f32 {
            (y0..y0 + s)
                .flat_map(|y| (x0..x0 + s).map(move |x| (x, y)))
                .map(|(x, y)| m[y * w + x])
                .sum()
        };
        assert!((sum(10, 10, 30) - 810.0).abs() < 0.1);
        assert!((sum(70, 10, 9) - 72.9).abs() < 0.1);
        assert_eq!(sum(68, 38, 10), 0.0);
        // A lone small person far away is still the only person there is.
        let mut m = vec![0.0f32; w * h];
        m[30 * w + 30] = 0.9;
        m[30 * w + 31] = 0.9;
        m[50 * w + 50] = 0.9;
        Islands::new(w * h).run(&mut m, w);
        assert_eq!((m[30 * w + 30], m[50 * w + 50]), (0.9, 0.0));
    }

    /// A shape whose arms meet only at the bottom is one island, whatever the scan met first.
    #[test]
    fn islands_that_meet_later_are_one() {
        let (w, h) = (40, 20);
        let mut m = vec![0.0f32; w * h];
        for y in 0..15 {
            for x in [5, 20] {
                m[y * w + x] = 1.0;
            }
        }
        for x in 5..=20 {
            m[15 * w + x] = 1.0;
        }
        m[2 * w + 35] = 1.0;
        Islands::new(w * h).run(&mut m, w);
        assert_eq!(m.iter().sum::<f32>(), 46.0);
        assert_eq!(m[2 * w + 35], 0.0);
    }

    #[test]
    fn smoothing_follows_background_at_once_and_never_passes_the_fresh_mask() {
        let mut k = [0.9f32, 0.2, 0.2, 0.5, 0.5, 0.9];
        let q = [0.1f32, 0.9, 0.6, 0.55, 0.9, 0.9];
        smooth(&mut k, &q);
        // Down at once; a clear jump at once; half the way; dead band; half the way; same.
        let want = [0.1, 0.9, 0.4, 0.5, 0.7, 0.9];
        for (a, b) in k.iter().zip(want) {
            assert!((a - b).abs() < 1e-6, "{k:?}");
        }
        for a in 0..=20 {
            for b in 0..=20 {
                let (old, fresh) = (a as f32 / 20.0, b as f32 / 20.0);
                let mut k = [old];
                smooth(&mut k, &[fresh]);
                assert!(k[0] <= fresh, "{old} {fresh} -> {}", k[0]);
            }
        }
    }

    #[test]
    fn dilate_moves_the_edge_by_two() {
        let (w, h) = (12, 12);
        let mut m = vec![0.0f32; w * h];
        for y in 3..9 {
            for x in 3..9 {
                m[y * w + x] = 1.0;
            }
        }
        let mut tmp = vec![0.0; w * h];
        dilate(&mut m, w, &mut tmp);
        assert_eq!(m.iter().sum::<f32>(), 100.0);
        assert_eq!(m[w + 1], 1.0);
    }

    #[test]
    fn upright_turns_clockwise() {
        // The camera's top left corner ends up top right after a quarter turn clockwise.
        let corner = |shape: Shape, rot: u32| {
            let mut at = 0;
            upright(shape, rot, |up, cam| {
                if cam == 0 {
                    at = up
                }
            });
            let (w, _) = shape.size();
            (at % w, at / w)
        };
        assert_eq!(corner(Shape::Wide, 0), (0, 0));
        assert_eq!(corner(Shape::Wide, 90), (255, 0));
        assert_eq!(corner(Shape::Wide, 180), (255, 143));
        assert_eq!(corner(Shape::Wide, 270), (0, 143));
        for rot in [0, 90, 180, 270] {
            let mut seen = vec![false; 256 * 144];
            upright(Shape::Wide, rot, |up, cam| {
                assert!(up < seen.len());
                assert!(!std::mem::replace(&mut seen[cam], true));
            });
        }
    }
}
