//! MediaPipe selfie segmentation: a picture in, "how surely is this point a person" out.
//!
//! Two models share one graph and differ in input size and weights. The layers follow the
//! TFLite graph in order; `tests/golden.rs` holds them to TFLite's own output.

use crate::kernels::{self, look, Act, Depthwise, Gemm};
use crate::weights::{Weights, WeightsError};

pub(crate) const WIDE_WEIGHTS: &[u8] = include_bytes!("../weights/selfie_wide_f16.bin");
const SQUARE_WEIGHTS: &[u8] = include_bytes!("../weights/selfie_square_f16.bin");

/// Which model a picture goes to, judged on the upright picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// Wider than tall.
    Wide,
    /// Held upright, or square.
    Square,
}

impl Shape {
    pub fn of(upright_width: usize, upright_height: usize) -> Shape {
        if upright_width > upright_height {
            Shape::Wide
        } else {
            Shape::Square
        }
    }

    /// Width and height of the model's picture and of its mask.
    pub fn size(self) -> (usize, usize) {
        match self {
            Shape::Wide => (256, 144),
            Shape::Square => (256, 256),
        }
    }
}

/// A 1x1 convolution (the stem's 3x3 one too, over gathered patches): one matrix product.
struct Conv {
    w: Vec<f32>,
    b: Vec<f32>,
    k: usize,
    n: usize,
    act: Act,
}

impl Conv {
    fn load(
        f: &mut Weights,
        name: &str,
        k: usize,
        n: usize,
        act: Act,
    ) -> Result<Self, WeightsError> {
        Ok(Conv {
            w: f.take(&format!("{name}.w"), &[k, n])?,
            b: f.take(&format!("{name}.b"), &[n])?,
            k,
            n,
            act,
        })
    }

    fn run(&self, x: &[f32], out: &mut [f32]) {
        let g = Gemm {
            a: x,
            k: self.k,
            w: &self.w,
            n: self.n,
            bias: &self.b,
            act: self.act,
        };
        kernels::gemm(&g, out);
    }
}

struct Deep {
    w: Vec<f32>,
    b: Vec<f32>,
    c: usize,
    side: usize,
    stride: usize,
    act: Act,
}

impl Deep {
    fn load(
        f: &mut Weights,
        name: &str,
        c: usize,
        side: usize,
        stride: usize,
        act: Act,
    ) -> Result<Self, WeightsError> {
        Ok(Deep {
            w: f.take(&format!("{name}.w"), &[side * side, c])?,
            b: f.take(&format!("{name}.b"), &[c])?,
            c,
            side,
            stride,
            act,
        })
    }

    /// `x` has room for one more point behind the picture; it is zeroed here.
    fn run(&self, x: &mut [f32], (h, w): (usize, usize), out: &mut [f32]) {
        let n = h * w * self.c;
        x[n..n + self.c].fill(0.0);
        let d = Depthwise {
            x: &x[..n + self.c],
            h,
            w,
            c: self.c,
            side: self.side,
            stride: self.stride,
            weights: &self.w,
            bias: &self.b,
            act: self.act,
        };
        kernels::depthwise(&d, out);
    }
}

/// Squeeze and excite: a gain per channel from the picture's average.
struct Gate {
    down: Conv,
    up: Conv,
}

/// The widest layer.
const MAX_C: usize = 128;

impl Gate {
    fn load(f: &mut Weights, name: &str, c: usize, mid: usize) -> Result<Self, WeightsError> {
        Ok(Gate {
            down: Conv::load(f, &format!("{name}.se0"), c, mid, Act::Relu)?,
            up: Conv::load(f, &format!("{name}.se1"), mid, c, Act::None)?,
        })
    }

    /// The gains for the averages in `mean`, in place.
    fn gains(&self, mean: &mut [f32]) {
        let mut mid = [0f32; MAX_C];
        let mid = &mut mid[..self.down.n];
        self.down.run(mean, mid);
        self.up.run(mid, mean);
        kernels::sigmoid(mean);
    }
}

fn mean_of(x: &[f32], out: &mut [f32]) {
    out.fill(0.0);
    for p in x.chunks_exact(out.len()) {
        for (o, v) in out.iter_mut().zip(p) {
            *o += v;
        }
    }
    let n = (x.len() / out.len()) as f32;
    out.iter_mut().for_each(|o| *o /= n);
}

fn scale_by(x: &mut [f32], gains: &[f32]) {
    for p in x.chunks_exact_mut(gains.len()) {
        for (v, g) in p.iter_mut().zip(gains) {
            *v *= g;
        }
    }
}

fn add_to(x: &mut [f32], y: &[f32]) {
    for (a, b) in x.iter_mut().zip(y) {
        *a += b;
    }
}

/// Expand, depthwise, gate, project: MobileNetV3's block.
struct Block {
    expand: Conv,
    deep: Deep,
    gate: Option<Gate>,
    project: Conv,
    residual: bool,
}

struct BlockShape {
    cin: usize,
    mid: usize,
    out: usize,
    side: usize,
    stride: usize,
    act: Act,
    gate: usize,
}

impl Block {
    fn load(f: &mut Weights, name: &str, s: BlockShape) -> Result<Self, WeightsError> {
        Ok(Block {
            expand: Conv::load(f, &format!("{name}.expand"), s.cin, s.mid, s.act)?,
            deep: Deep::load(f, &format!("{name}.dw"), s.mid, s.side, s.stride, s.act)?,
            gate: match s.gate {
                0 => None,
                g => Some(Gate::load(f, name, s.mid, g)?),
            },
            project: Conv::load(f, &format!("{name}.project"), s.mid, s.out, Act::None)?,
            residual: s.stride == 1 && s.cin == s.out,
        })
    }

    fn run(
        &self,
        x: &[f32],
        (h, w): (usize, usize),
        a: &mut [f32],
        b: &mut [f32],
        out: &mut [f32],
    ) {
        let mid = self.expand.n;
        self.expand.run(x, &mut a[..h * w * mid]);
        let n = h.div_ceil(self.deep.stride) * w.div_ceil(self.deep.stride) * mid;
        let b = &mut b[..n];
        self.deep.run(a, (h, w), b);
        if let Some(g) = &self.gate {
            let mut mean = [0f32; MAX_C];
            let mean = &mut mean[..mid];
            mean_of(b, mean);
            g.gains(mean);
            scale_by(b, mean);
        }
        self.project.run(b, out);
        if self.residual {
            add_to(out, x);
        }
    }
}

/// One step back up: double, project, take in the skip connection, refine.
struct Up {
    enter: Conv,
    gate: Gate,
    mix: Conv,
    deep: Deep,
}

impl Up {
    fn load(f: &mut Weights, name: &str, cin: usize, c: usize) -> Result<Self, WeightsError> {
        Ok(Up {
            enter: Conv::load(f, &format!("{name}.in"), cin, c, Act::None)?,
            gate: Gate::load(f, name, c, c)?,
            mix: Conv::load(f, &format!("{name}.mix"), c, c, Act::Relu)?,
            deep: Deep::load(f, &format!("{name}.dw"), c, 3, 1, Act::Relu)?,
        })
    }

    /// `x` `[h][w][cin]` and `skip` `[2h][2w][c]` give `out` `[2h][2w][c]`.
    #[allow(clippy::too_many_arguments)]
    fn run(
        &self,
        x: &[f32],
        (h, w): (usize, usize),
        skip: &[f32],
        a: &mut [f32],
        b: &mut [f32],
        row: &mut [f32],
        out: &mut [f32],
    ) {
        let (cin, c) = (self.enter.k, self.enter.n);
        let n = 4 * h * w * c;
        let wide = &mut b[..4 * h * w * cin];
        kernels::double(x, h, w, cin, row, wide);
        self.enter.run(wide, &mut a[..n]);

        let mut gains = [0f32; MAX_C];
        let gains = &mut gains[..c];
        for (u, s) in a[..n].chunks_exact(c).zip(skip.chunks_exact(c)) {
            for ((m, u), s) in gains.iter_mut().zip(u).zip(s) {
                *m += u + s;
            }
        }
        let points = (4 * h * w) as f32;
        gains.iter_mut().for_each(|m| *m /= points);
        self.gate.gains(gains);
        for (u, s) in a[..n].chunks_exact_mut(c).zip(skip.chunks_exact(c)) {
            for ((u, s), g) in u.iter_mut().zip(s).zip(gains.iter()) {
                *u += s * g;
            }
        }
        self.mix.run(&a[..n], &mut b[..n]);
        self.deep.run(b, (2 * h, 2 * w), &mut out[..n]);
        add_to(&mut out[..n], &b[..n]);
    }
}

struct Net {
    stem: Conv,
    b1: Block,
    b2: Block,
    b3: Block,
    deep: [Block; 5],
    head: Conv,
    head_gate: Conv,
    ups: [Up; 3],
    last: Conv,
}

impl Net {
    fn load(bytes: &[u8]) -> Result<Self, WeightsError> {
        let f = &mut Weights::parse(bytes)?;
        let block = |f: &mut Weights, name, (cin, mid, out), (side, stride), act, gate| {
            let shape = BlockShape {
                cin,
                mid,
                out,
                side,
                stride,
                act,
                gate,
            };
            Block::load(f, name, shape)
        };
        let (relu, swish) = (Act::Relu, Act::HardSwish);
        // The last layer has 4 outputs per point; 4 empty ones make it a multiple of 8.
        let (w4, b1) = (f.take("last.w", &[16, 4])?, f.take("last.b", &[1])?);
        let mut last = Conv {
            w: vec![0.0; 16 * 8],
            b: vec![0.0; 8],
            k: 16,
            n: 8,
            act: Act::None,
        };
        for (d, s) in last.w.chunks_exact_mut(8).zip(w4.chunks_exact(4)) {
            d[..4].copy_from_slice(s);
        }
        last.b[..4].fill(b1[0]);
        Ok(Net {
            stem: Conv::load(f, "stem", 27, 16, swish)?,
            b1: block(f, "b1", (16, 16, 16), (3, 2), relu, 8)?,
            b2: block(f, "b2", (16, 72, 24), (3, 2), relu, 0)?,
            b3: block(f, "b3", (24, 88, 24), (3, 1), relu, 0)?,
            deep: [
                block(f, "b4", (24, 96, 32), (5, 2), swish, 24)?,
                block(f, "b5", (32, 128, 32), (5, 1), swish, 32)?,
                block(f, "b6", (32, 128, 32), (5, 1), swish, 32)?,
                block(f, "b7", (32, 96, 32), (5, 1), swish, 24)?,
                block(f, "b8", (32, 96, 32), (5, 1), swish, 24)?,
            ],
            head: Conv::load(f, "head.conv", 32, 128, relu)?,
            head_gate: Conv::load(f, "head.gate", 32, 128, Act::None)?,
            ups: [
                Up::load(f, "up1", 128, 24)?,
                Up::load(f, "up2", 24, 16)?,
                Up::load(f, "up3", 16, 16)?,
            ],
            last,
        })
    }
}

/// One model with its working memory; [`Model::run`] allocates nothing.
pub struct Model {
    net: Net,
    shape: Shape,
    s0: Vec<f32>,
    s1: Vec<f32>,
    s2: Vec<f32>,
    t: [Vec<f32>; 2],
    a: Vec<f32>,
    b: Vec<f32>,
    row: Vec<f32>,
}

impl Model {
    pub fn load(shape: Shape) -> Result<Self, WeightsError> {
        let net = Net::load(match shape {
            Shape::Wide => WIDE_WEIGHTS,
            Shape::Square => SQUARE_WEIGHTS,
        })?;
        let (w, h) = shape.size();
        let at = |div: usize| (h / div) * (w / div);
        // The biggest layers: b2's expansion at a quarter, `up3`'s doubled input at a half.
        let big = (at(4) * 72).max(at(4) * 128).max(at(2) * 24) + MAX_C;
        Ok(Model {
            net,
            shape,
            s0: vec![0.0; at(2) * 16],
            s1: vec![0.0; at(4) * 16],
            s2: vec![0.0; at(8) * 24],
            t: [vec![0.0; at(2) * 16], vec![0.0; at(2) * 16]],
            a: vec![0.0; big],
            b: vec![0.0; big],
            row: vec![0.0; (w / 2 * 27).max(w / 16 * 128)],
        })
    }

    /// `rgb` is `[h][w][3]` in 0..1, `mask` `[h][w]`; both have the size [`Shape::size`] says.
    pub fn run(&mut self, rgb: &[f32], mask: &mut [f32]) {
        let (w, h) = self.shape.size();
        assert!(rgb.len() == h * w * 3 && mask.len() == h * w, "model: size");
        let at = |div: usize| (h / div, w / div);
        let n = |div: usize, c: usize| h / div * (w / div) * c;
        let Model {
            net,
            s0,
            s1,
            s2,
            t: [t0, t1],
            a,
            b,
            row,
            ..
        } = self;

        // Stem: gather each 3x3 patch, then one matrix product. SAME padding at stride 2 puts
        // the empty row and column at the bottom and right.
        for (y, out) in s0.chunks_exact_mut(w / 2 * 16).enumerate() {
            let patches = &mut row[..w / 2 * 27];
            for ky in 0..3 {
                let from = (2 * y + ky < h).then(|| &rgb[(2 * y + ky) * w * 3..][..w * 3]);
                for (x, p) in patches.chunks_exact_mut(27).enumerate() {
                    let p = &mut p[ky * 9..ky * 9 + 9];
                    p.fill(0.0);
                    if let Some(r) = from {
                        let r = &r[x * 6..(x * 6 + 9).min(w * 3)];
                        p[..r.len()].copy_from_slice(r);
                    }
                }
            }
            net.stem.run(patches, out);
        }

        net.b1.run(s0, at(2), a, b, s1);
        net.b2.run(s1, at(4), a, b, &mut t0[..n(8, 24)]);
        net.b3.run(&t0[..n(8, 24)], at(8), a, b, s2);
        net.deep[0].run(s2, at(8), a, b, &mut t0[..n(16, 32)]);
        for l in &net.deep[1..] {
            l.run(&t0[..n(16, 32)], at(16), a, b, &mut t1[..n(16, 32)]);
            std::mem::swap(t0, t1);
        }

        let mut gains = [0f32; MAX_C];
        let mut mean = [0f32; 32];
        mean_of(&t0[..n(16, 32)], &mut mean);
        net.head_gate.run(&mean, &mut gains);
        kernels::sigmoid(&mut gains);
        net.head.run(&t0[..n(16, 32)], &mut t1[..n(16, 128)]);
        scale_by(&mut t1[..n(16, 128)], &gains);

        net.ups[0].run(&t1[..n(16, 128)], at(16), s2, a, b, row, t0);
        net.ups[1].run(&t0[..n(8, 24)], at(8), s1, a, b, row, t1);
        net.ups[2].run(&t1[..n(4, 16)], at(4), s0, a, b, row, t0);

        look!("model: last features", &t0[..n(2, 16)]);
        // Last layer: every point becomes a 2x2 block.
        let four = &mut a[..n(2, 8)];
        net.last.run(&t0[..n(2, 16)], four);
        for (two, src) in mask
            .chunks_exact_mut(2 * w)
            .zip(four.chunks_exact(w / 2 * 8))
        {
            let (top, low) = two.split_at_mut(w);
            for (x, p) in src.chunks_exact(8).enumerate() {
                top[2 * x..2 * x + 2].copy_from_slice(&p[..2]);
                low[2 * x..2 * x + 2].copy_from_slice(&p[2..4]);
            }
        }
        kernels::sigmoid(mask);
    }
}

/// What finds the person. The product has one, [`Models`]; the tests bring their own to play
/// a broken or a perfect one.
pub trait Finder: Send {
    /// Fills `mask` for an upright picture; sizes as in [`Model::run`].
    fn find(&mut self, shape: Shape, rgb: &[f32], mask: &mut [f32]);
}

/// Both models, ready to run.
pub struct Models {
    wide: Model,
    square: Model,
}

impl Models {
    pub fn load() -> Result<Self, WeightsError> {
        Ok(Models {
            wide: Model::load(Shape::Wide)?,
            square: Model::load(Shape::Square)?,
        })
    }
}

impl Finder for Models {
    fn find(&mut self, shape: Shape, rgb: &[f32], mask: &mut [f32]) {
        match shape {
            Shape::Wide => self.wide.run(rgb, mask),
            Shape::Square => self.square.run(rgb, mask),
        }
    }
}
