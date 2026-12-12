//! DPDFNet-2 48 kHz HR, one spectrum frame at a time, matching Ceva's streaming ONNX export.
//!
//! Layout: every conv activation is `[freq][64 channels]`. The recurrent and buffered state
//! lives in [`State`]; [`State::export_onnx`] writes it in the ONNX graph's flat order.

use crate::kernels::{dw_conv3, gemm, grouped_linear, gru_gates, layer_norm, sigmoid};
use crate::weights::{Weights, WeightsError};

pub const BINS: usize = 481;
/// Bins the deep filter covers (0..4.8 kHz).
pub const DF_BINS: usize = 96;
pub const STATE_LEN: usize = 56436;
const CH: usize = 64;
const ERB_F: [usize; 4] = [480, 160, 80, 40];
const DF_F: [usize; 2] = [96, 48];
const WNORM: f32 = 0.001_041_666_7;
const INV_WNORM: f32 = 960.0;
const ALPHA: f32 = 0.98;
const ONE_MINUS_ALPHA: f32 = 0.02;

struct Gru {
    wih: Vec<f32>,
    whh: Vec<f32>,
    bih: Vec<f32>,
    bhh: Vec<f32>,
    inp: usize,
    hid: usize,
}

impl Gru {
    fn load(w: &Weights, p: &str, inp: usize, hid: usize) -> Result<Self, WeightsError> {
        Ok(Gru {
            wih: w.get(&format!("{p}.wih"), &[inp, 3 * hid])?.data.clone(),
            whh: w.get(&format!("{p}.whh"), &[hid, 3 * hid])?.data.clone(),
            bih: w.get(&format!("{p}.bih"), &[3 * hid])?.data.clone(),
            bhh: w.get(&format!("{p}.bhh"), &[3 * hid])?.data.clone(),
            inp,
            hid,
        })
    }

    /// `rows` independent cells: h[r] <- GRU(x[r], h[r]).
    fn step_batch(&self, x: &[f32], h: &mut [f32], rows: usize, gi: &mut [f32], gh: &mut [f32]) {
        let g3 = 3 * self.hid;
        gemm(x, rows, self.inp, &self.wih, g3, Some(&self.bih), gi, false);
        gemm(h, rows, self.hid, &self.whh, g3, Some(&self.bhh), gh, false);
        for r in 0..rows {
            gru_gates(&gi[r * g3..(r + 1) * g3], &gh[r * g3..(r + 1) * g3], &mut h[r * self.hid..(r + 1) * self.hid]);
        }
    }
}

struct Linear {
    w: Vec<f32>,
    b: Vec<f32>,
    groups: usize,
    inp: usize,
    out: usize,
}

impl Linear {
    fn load(w: &Weights, p: &str, groups: usize, inp: usize, out: usize) -> Result<Self, WeightsError> {
        Ok(Linear {
            w: w.get(&format!("{p}.w"), &[groups, inp, out])?.data.clone(),
            b: w.get(&format!("{p}.b"), &[groups * out])?.data.clone(),
            groups,
            inp,
            out,
        })
    }
    fn run(&self, x: &[f32], y: &mut [f32], relu: bool) {
        grouped_linear(x, &self.w, &self.b, self.groups, self.inp, self.out, y, relu);
    }
}

/// Depthwise 3-tap conv with a stride, then a 1x1 conv with bias and ReLU.
struct SepConv {
    dw: Vec<f32>,
    pw: Vec<f32>,
    pwb: Vec<f32>,
}

impl SepConv {
    fn load(w: &Weights, p: &str) -> Result<Self, WeightsError> {
        Ok(SepConv {
            dw: w.get(&format!("{p}.dw"), &[3, CH])?.data.clone(),
            pw: w.get(&format!("{p}.pw"), &[CH, CH])?.data.clone(),
            pwb: w.get(&format!("{p}.pwb"), &[CH])?.data.clone(),
        })
    }
}

/// Sub-pixel upsampling: `s` depthwise 3-tap convs interleaved along frequency, then 1x1 + ReLU.
struct SubPixel {
    dw: Vec<f32>,
    pw: Vec<f32>,
    pwb: Vec<f32>,
    s: usize,
}

impl SubPixel {
    fn load(w: &Weights, p: &str, s: usize) -> Result<Self, WeightsError> {
        Ok(SubPixel {
            dw: w.get(&format!("{p}.dw"), &[s, 3, CH])?.data.clone(),
            pw: w.get(&format!("{p}.pw"), &[CH, CH])?.data.clone(),
            pwb: w.get(&format!("{p}.pwb"), &[CH])?.data.clone(),
            s,
        })
    }
}

struct Pathway {
    s: Vec<f32>,
    b: Vec<f32>,
}

impl Pathway {
    fn load(w: &Weights, p: &str) -> Result<Self, WeightsError> {
        Ok(Pathway { s: w.get(&format!("{p}.s"), &[CH])?.data.clone(), b: w.get(&format!("{p}.b"), &[CH])?.data.clone() })
    }
    /// acc[f][c] += relu(x[f][c] * s[c] + b[c]).
    fn add_into(&self, x: &[f32], acc: &mut [f32]) {
        for (xr, ar) in x.chunks_exact(CH).zip(acc.chunks_exact_mut(CH)) {
            for c in 0..CH {
                ar[c] += (xr[c] * self.s[c] + self.b[c]).max(0.0);
            }
        }
    }
}

struct Dprnn {
    fwd: Gru,
    bwd: Gru,
    fc_intra_w: Vec<f32>,
    fc_intra_b: Vec<f32>,
    ln_intra_g: Vec<f32>,
    ln_intra_b: Vec<f32>,
    inter: Gru,
    fc_inter_w: Vec<f32>,
    fc_inter_b: Vec<f32>,
    ln_inter_g: Vec<f32>,
    ln_inter_b: Vec<f32>,
}

impl Dprnn {
    fn load(w: &Weights, p: &str) -> Result<Self, WeightsError> {
        let v = |n: &str, s: &[usize]| -> Result<Vec<f32>, WeightsError> { Ok(w.get(&format!("{p}.{n}"), s)?.data.clone()) };
        Ok(Dprnn {
            fwd: Gru::load(w, &format!("{p}.intra.fwd"), CH, CH)?,
            bwd: Gru::load(w, &format!("{p}.intra.bwd"), CH, CH)?,
            fc_intra_w: v("fc_intra.w", &[2 * CH, CH])?,
            fc_intra_b: v("fc_intra.b", &[CH])?,
            ln_intra_g: v("ln_intra.g", &[CH])?,
            ln_intra_b: v("ln_intra.b", &[CH])?,
            inter: Gru::load(w, &format!("{p}.inter"), CH, CH)?,
            fc_inter_w: v("fc_inter.w", &[CH, CH])?,
            fc_inter_b: v("fc_inter.b", &[CH])?,
            ln_inter_g: v("ln_inter.g", &[CH])?,
            ln_inter_b: v("ln_inter.b", &[CH])?,
        })
    }

    /// x: `[rows][64]` in place; `h`: this block's time-recurrent state `[rows][64]`.
    fn run(&self, x: &mut [f32], rows: usize, h: &mut [f32], s: &mut Scratch) {
        let g3 = 3 * CH;
        // Intra (along frequency, bidirectional, fresh zero state every frame).
        for (dir, gru) in [(0usize, &self.fwd), (1, &self.bwd)] {
            gemm(x, rows, CH, &gru.wih, g3, Some(&gru.bih), &mut s.gi, false);
            let mut hcur = [0f32; CH];
            for step in 0..rows {
                let f = if dir == 0 { step } else { rows - 1 - step };
                gemm(&hcur, 1, CH, &gru.whh, g3, Some(&gru.bhh), &mut s.gh[..g3], false);
                gru_gates(&s.gi[f * g3..(f + 1) * g3], &s.gh[..g3], &mut hcur);
                s.cat[f * 2 * CH + dir * CH..f * 2 * CH + (dir + 1) * CH].copy_from_slice(&hcur);
            }
        }
        gemm(&s.cat, rows, 2 * CH, &self.fc_intra_w, CH, Some(&self.fc_intra_b), &mut s.t64, false);
        for (xr, tr) in x.chunks_exact_mut(CH).zip(s.t64.chunks_exact_mut(CH)).take(rows) {
            layer_norm(tr, &self.ln_intra_g, &self.ln_intra_b);
            for c in 0..CH {
                xr[c] += tr[c];
            }
        }
        // Inter (along time): one GRU cell per frequency row.
        self.inter.step_batch(x, h, rows, &mut s.gi, &mut s.gh);
        gemm(h, rows, CH, &self.fc_inter_w, CH, Some(&self.fc_inter_b), &mut s.t64, false);
        for (xr, tr) in x.chunks_exact_mut(CH).zip(s.t64.chunks_exact_mut(CH)).take(rows) {
            layer_norm(tr, &self.ln_inter_g, &self.ln_inter_b);
            for c in 0..CH {
                xr[c] += tr[c];
            }
        }
    }
}

/// All weights, immutable after load; shareable between denoiser instances.
pub struct Model {
    erb_norm_init: Vec<f32>,
    spec_norm_init: Vec<f32>,
    erb_conv0_w: Vec<f32>,
    erb_conv0_b: Vec<f32>,
    erb_conv: [SepConv; 3],
    dprnn_erb: [Dprnn; 2],
    df_conv0_w: Vec<f32>,
    df_conv0_pw: Vec<f32>,
    df_conv0_pwb: Vec<f32>,
    df_conv1: SepConv,
    dprnn_df: [Dprnn; 2],
    df_fc_emb: Linear,
    erb_fc_emb: Linear,
    enc_lin_in: Linear,
    enc_gru: Gru,
    enc_lin_out: Linear,
    erbdec_lin_in: Linear,
    erbdec_gru: [Gru; 2],
    erbdec_lin_out: Linear,
    erbdec_fc_emb: Linear,
    convp: [Pathway; 4],
    convt: [SubPixel; 3],
    conv0_out_w: Vec<f32>,
    conv0_out_b: f32,
    dfdec_lin_in: Linear,
    dfdec_gru: [Gru; 2],
    df_skip: Linear,
    df_convp_w: Vec<f32>,
    df_convp_pw: Vec<f32>,
    df_convp_pwb: Vec<f32>,
    df_out: Linear,
}

impl Model {
    pub fn new(w: &Weights) -> Result<Self, WeightsError> {
        let v = |n: &str, s: &[usize]| -> Result<Vec<f32>, WeightsError> { Ok(w.get(n, s)?.data.clone()) };
        Ok(Model {
            erb_norm_init: v("erb_norm_init", &[BINS])?,
            spec_norm_init: v("spec_norm_init", &[DF_BINS])?,
            erb_conv0_w: v("erb_conv0.w", &[9, CH])?,
            erb_conv0_b: v("erb_conv0.b", &[CH])?,
            erb_conv: [SepConv::load(w, "erb_conv1")?, SepConv::load(w, "erb_conv2")?, SepConv::load(w, "erb_conv3")?],
            dprnn_erb: [Dprnn::load(w, "dprnn_erb.0")?, Dprnn::load(w, "dprnn_erb.1")?],
            df_conv0_w: v("df_conv0.w", &[2, 9, 32])?,
            df_conv0_pw: v("df_conv0.pw", &[CH, CH])?,
            df_conv0_pwb: v("df_conv0.pwb", &[CH])?,
            df_conv1: SepConv::load(w, "df_conv1")?,
            dprnn_df: [Dprnn::load(w, "dprnn_df.0")?, Dprnn::load(w, "dprnn_df.1")?],
            df_fc_emb: Linear::load(w, "df_fc_emb", 32, 96, 16)?,
            erb_fc_emb: Linear::load(w, "erb_fc_emb", 32, 80, 16)?,
            enc_lin_in: Linear::load(w, "enc_gru.lin_in", 16, 64, 16)?,
            enc_gru: Gru::load(w, "enc_gru.gru0", 256, 256)?,
            enc_lin_out: Linear::load(w, "enc_gru.lin_out", 16, 16, 32)?,
            erbdec_lin_in: Linear::load(w, "erbdec_gru.lin_in", 16, 32, 16)?,
            erbdec_gru: [Gru::load(w, "erbdec_gru.gru0", 256, 256)?, Gru::load(w, "erbdec_gru.gru1", 256, 256)?],
            erbdec_lin_out: Linear::load(w, "erbdec_gru.lin_out", 16, 16, 32)?,
            erbdec_fc_emb: Linear::load(w, "erbdec_fc_emb", 32, 16, 80)?,
            convp: [Pathway::load(w, "conv3p")?, Pathway::load(w, "conv2p")?, Pathway::load(w, "conv1p")?, Pathway::load(w, "conv0p")?],
            convt: [SubPixel::load(w, "convt3", 2)?, SubPixel::load(w, "convt2", 2)?, SubPixel::load(w, "convt1", 3)?],
            conv0_out_w: v("conv0_out.w", &[3, CH])?,
            conv0_out_b: v("conv0_out.b", &[1])?[0],
            dfdec_lin_in: Linear::load(w, "dfdec_gru.lin_in", 8, 64, 32)?,
            dfdec_gru: [Gru::load(w, "dfdec_gru.gru0", 256, 256)?, Gru::load(w, "dfdec_gru.gru1", 256, 256)?],
            df_skip: Linear::load(w, "df_skip", 16, 32, 16)?,
            df_convp_w: v("df_convp.w", &[2, 5, 32, 5])?,
            df_convp_pw: v("df_convp.pw", &[10, 10])?,
            df_convp_pwb: v("df_convp.pwb", &[10])?,
            df_out: Linear::load(w, "df_out", 16, 16, 60)?,
        })
    }
}

/// Fixed-capacity frame history; slot `head` holds the oldest frame.
#[derive(Clone)]
struct Ring {
    data: Vec<f32>,
    frame: usize,
    cap: usize,
    head: usize,
}

impl Ring {
    fn new(cap: usize, frame: usize) -> Self {
        Ring { data: vec![0.0; cap * frame], frame, cap, head: 0 }
    }
    /// Replaces the oldest frame with `x`.
    fn push(&mut self, x: &[f32]) {
        let h = self.head;
        self.data[h * self.frame..(h + 1) * self.frame].copy_from_slice(x);
        self.head = (h + 1) % self.cap;
    }
    /// Frame `i`, 0 = oldest.
    fn get(&self, i: usize) -> &[f32] {
        let s = (self.head + i) % self.cap;
        &self.data[s * self.frame..(s + 1) * self.frame]
    }
    fn get_mut(&mut self, i: usize) -> &mut [f32] {
        let s = (self.head + i) % self.cap;
        &mut self.data[s * self.frame..(s + 1) * self.frame]
    }
    /// The slot the next `push` overwrites, for writing a frame in place.
    fn next_mut(&mut self) -> &mut [f32] {
        let h = self.head;
        &mut self.data[h * self.frame..(h + 1) * self.frame]
    }
    fn advance(&mut self) {
        self.head = (self.head + 1) % self.cap;
    }
    fn reset(&mut self) {
        self.data.fill(0.0);
        self.head = 0;
    }
}

/// Everything that carries over between frames.
#[derive(Clone)]
pub struct State {
    erb_mu: Vec<f32>,
    spec_s: Vec<f32>,
    erb_hist: Ring,
    df_hist: Ring,
    dprnn_erb: [Vec<f32>; 2],
    dprnn_df: [Vec<f32>; 2],
    enc_h: Vec<f32>,
    erbdec_h: [Vec<f32>; 2],
    dfdec_h: [Vec<f32>; 2],
    convp_hist: Ring,
    mask_hist: Ring,
    coef_hist: Ring,
    spec_hist: Ring,
}

impl State {
    pub fn new(m: &Model) -> Self {
        State {
            erb_mu: m.erb_norm_init.clone(),
            spec_s: m.spec_norm_init.clone(),
            erb_hist: Ring::new(3, BINS),
            df_hist: Ring::new(3, 2 * DF_BINS),
            dprnn_erb: [vec![0.0; ERB_F[3] * CH], vec![0.0; ERB_F[3] * CH]],
            dprnn_df: [vec![0.0; DF_F[1] * CH], vec![0.0; DF_F[1] * CH]],
            enc_h: vec![0.0; 256],
            erbdec_h: [vec![0.0; 256], vec![0.0; 256]],
            dfdec_h: [vec![0.0; 256], vec![0.0; 256]],
            convp_hist: Ring::new(5, DF_BINS * CH),
            mask_hist: Ring::new(3, BINS * 2),
            coef_hist: Ring::new(3, DF_BINS * 10),
            spec_hist: Ring::new(5, BINS * 2),
        }
    }

    pub fn reset(&mut self, m: &Model) {
        self.erb_mu.copy_from_slice(&m.erb_norm_init);
        self.spec_s.copy_from_slice(&m.spec_norm_init);
        for r in [&mut self.erb_hist, &mut self.df_hist, &mut self.convp_hist, &mut self.mask_hist, &mut self.coef_hist, &mut self.spec_hist] {
            r.reset();
        }
        for v in self.dprnn_erb.iter_mut().chain(self.dprnn_df.iter_mut()).chain(self.erbdec_h.iter_mut()).chain(self.dfdec_h.iter_mut()) {
            v.fill(0.0);
        }
        self.enc_h.fill(0.0);
    }

    /// Copies every state segment to (`to_onnx`) or from the ONNX graph's flat state, in its order.
    fn walk(&mut self, flat: &mut [f32], to_onnx: bool) {
        let mut off = 0;
        let seg = |flat: &mut [f32], src: &mut [f32], off: &mut usize| {
            let dst = &mut flat[*off..*off + src.len()];
            if to_onnx {
                dst.copy_from_slice(src);
            } else {
                src.copy_from_slice(dst);
            }
            *off += src.len();
        };
        seg(flat, &mut self.erb_mu, &mut off);
        seg(flat, &mut self.spec_s, &mut off);
        for i in 0..3 {
            seg(flat, self.erb_hist.get_mut(i), &mut off);
        }
        for v in self.dprnn_erb.iter_mut() {
            seg(flat, v, &mut off);
        }
        for i in 0..3 {
            seg(flat, self.df_hist.get_mut(i), &mut off);
        }
        for v in self.dprnn_df.iter_mut() {
            seg(flat, v, &mut off);
        }
        seg(flat, &mut self.enc_h, &mut off);
        for v in self.erbdec_h.iter_mut().chain(self.dfdec_h.iter_mut()) {
            seg(flat, v, &mut off);
        }
        // ONNX keeps the pathway history channel-major ([64][96]); ours is [96][64].
        for i in 0..5 {
            let fr = self.convp_hist.get_mut(i);
            for c in 0..CH {
                for f in 0..DF_BINS {
                    let o = &mut flat[off + c * DF_BINS + f];
                    if to_onnx {
                        *o = fr[f * CH + c];
                    } else {
                        fr[f * CH + c] = *o;
                    }
                }
            }
            off += CH * DF_BINS;
        }
        for i in 0..3 {
            seg(flat, self.mask_hist.get_mut(i), &mut off);
        }
        // ONNX coefficient frames are [order 5][96][2]; ours are [96][order 5 * 2].
        for i in 0..3 {
            let fr = self.coef_hist.get_mut(i);
            for o in 0..5 {
                for f in 0..DF_BINS {
                    for ri in 0..2 {
                        let v = &mut flat[off + (o * DF_BINS + f) * 2 + ri];
                        if to_onnx {
                            *v = fr[f * 10 + o * 2 + ri];
                        } else {
                            fr[f * 10 + o * 2 + ri] = *v;
                        }
                    }
                }
            }
            off += 10 * DF_BINS;
        }
        for i in 0..5 {
            seg(flat, self.spec_hist.get_mut(i), &mut off);
        }
        debug_assert_eq!(off, STATE_LEN);
    }

    /// Writes the state in the ONNX graph's `state_out` layout (56436 floats).
    pub fn export_onnx(&self, flat: &mut [f32]) {
        let mut me = self.clone();
        me.walk(flat, true);
    }

    /// Loads a state from the ONNX graph's `state_in` layout.
    pub fn import_onnx(&mut self, flat: &[f32]) {
        let mut tmp = flat.to_vec();
        self.walk(&mut tmp, false);
    }
}

/// Per-frame scratch, sized once.
pub struct Scratch {
    x: Vec<f32>,
    db: Vec<f32>,
    e: [Vec<f32>; 4],
    e3d: Vec<f32>,
    tmp: Vec<f32>,
    c0: Vec<f32>,
    c1: Vec<f32>,
    gi: Vec<f32>,
    gh: Vec<f32>,
    cat: Vec<f32>,
    t64: Vec<f32>,
    emb_in: Vec<f32>,
    v256: Vec<f32>,
    emb: Vec<f32>,
    v512: Vec<f32>,
    dec: Vec<f32>,
    up: Vec<f32>,
    mask: Vec<f32>,
    dfc: Vec<f32>,
    pconv: Vec<f32>,
    coefs: Vec<f32>,
}

impl Default for Scratch {
    fn default() -> Self {
        Scratch {
            x: vec![0.0; BINS * 2],
            db: vec![0.0; BINS],
            e: [vec![0.0; 480 * CH], vec![0.0; 160 * CH], vec![0.0; 80 * CH], vec![0.0; 40 * CH]],
            e3d: vec![0.0; 40 * CH],
            tmp: vec![0.0; 480 * CH],
            c0: vec![0.0; 96 * CH],
            c1: vec![0.0; 48 * CH],
            gi: vec![0.0; 48 * 3 * CH],
            gh: vec![0.0; 48 * 3 * CH],
            cat: vec![0.0; 48 * 2 * CH],
            t64: vec![0.0; 48 * CH],
            emb_in: vec![0.0; 1024],
            v256: vec![0.0; 256],
            emb: vec![0.0; 512],
            v512: vec![0.0; 512],
            dec: vec![0.0; 480 * CH],
            up: vec![0.0; 480 * CH],
            mask: vec![0.0; BINS],
            dfc: vec![0.0; 256],
            pconv: vec![0.0; DF_BINS * 10],
            coefs: vec![0.0; DF_BINS * 10],
        }
    }
}

/// One frame: `spec` (481 interleaved re/im pairs, unscaled rfft) -> `out` (same layout).
pub fn process_spec(m: &Model, st: &mut State, s: &mut Scratch, spec: &[f32], out: &mut [f32]) {
    // Features: dB magnitude with a running mean, and the low band divided by its running magnitude.
    for i in 0..BINS * 2 {
        s.x[i] = spec[i] * WNORM;
    }
    let erb_in = st.erb_hist.next_mut();
    for f in 0..BINS {
        let (re, im) = (s.x[2 * f], s.x[2 * f + 1]);
        let mag = (re * re + im * im).sqrt();
        let db = (mag + 1e-10).ln() / std::f32::consts::LN_10 * 10.0;
        let mu = st.erb_mu[f] * ALPHA + db * ONE_MINUS_ALPHA;
        st.erb_mu[f] = mu;
        erb_in[f] = (db - mu) / 40.0;
        s.db[f] = mag;
    }
    st.erb_hist.advance();
    let df_in = st.df_hist.next_mut();
    for f in 0..DF_BINS {
        let sn = st.spec_s[f] * ALPHA + s.db[f] * ONE_MINUS_ALPHA;
        st.spec_s[f] = sn;
        let d = (sn + 1e-12).sqrt();
        df_in[f] = s.x[2 * f] / d;
        df_in[DF_BINS + f] = s.x[2 * f + 1] / d;
    }
    st.df_hist.advance();

    // ERB encoder: 3x3 conv over (3 frames, 480 bins) -> [480][64], then three strided separable convs.
    {
        let e0 = &mut s.e[0];
        for f in 0..480 {
            let o = &mut e0[f * CH..(f + 1) * CH];
            o.copy_from_slice(&m.erb_conv0_b);
            for t in 0..3 {
                let fr = st.erb_hist.get(t);
                for k in 0..3 {
                    let src = f as isize + k as isize - 1;
                    if !(0..480).contains(&src) {
                        continue;
                    }
                    let xv = fr[src as usize];
                    let wr = &m.erb_conv0_w[(t * 3 + k) * CH..(t * 3 + k + 1) * CH];
                    for c in 0..CH {
                        o[c] += xv * wr[c];
                    }
                }
            }
            for v in o.iter_mut() {
                *v = v.max(0.0);
            }
        }
    }
    for (i, (conv, stride)) in m.erb_conv.iter().zip([3, 2, 2]).enumerate() {
        let (lo, hi) = s.e.split_at_mut(i + 1);
        let rows_out = ERB_F[i + 1];
        dw_conv3(&lo[i], ERB_F[i], CH, &conv.dw, stride, &mut s.tmp);
        gemm(&s.tmp, rows_out, CH, &conv.pw, CH, Some(&conv.pwb), &mut hi[0], true);
    }
    s.e3d.copy_from_slice(&s.e[3]);
    for (b, blk) in m.dprnn_erb.iter().enumerate() {
        let mut h = std::mem::take(&mut st.dprnn_erb[b]);
        let mut x = std::mem::take(&mut s.e3d);
        blk.run(&mut x, ERB_F[3], &mut h, s);
        s.e3d = x;
        st.dprnn_erb[b] = h;
    }

    // DF encoder: grouped 3x3 conv on (re, im) of the low band, 1x1, then a strided separable conv.
    {
        s.tmp[..96 * CH].fill(0.0);
        for g in 0..2 {
            for t in 0..3 {
                let fr = &st.df_hist.get(t)[g * DF_BINS..(g + 1) * DF_BINS];
                for f in 0..DF_BINS {
                    let o = &mut s.tmp[f * CH + g * 32..f * CH + g * 32 + 32];
                    for k in 0..3 {
                        let src = f as isize + k as isize - 1;
                        if !(0..DF_BINS as isize).contains(&src) {
                            continue;
                        }
                        let xv = fr[src as usize];
                        let wr = &m.df_conv0_w[(g * 9 + t * 3 + k) * 32..(g * 9 + t * 3 + k + 1) * 32];
                        for c in 0..32 {
                            o[c] += xv * wr[c];
                        }
                    }
                }
            }
        }
        gemm(&s.tmp, DF_BINS, CH, &m.df_conv0_pw, CH, Some(&m.df_conv0_pwb), &mut s.c0, true);
        dw_conv3(&s.c0, DF_F[0], CH, &m.df_conv1.dw, 2, &mut s.tmp);
        gemm(&s.tmp, DF_F[1], CH, &m.df_conv1.pw, CH, Some(&m.df_conv1.pwb), &mut s.c1, true);
    }
    for (b, blk) in m.dprnn_df.iter().enumerate() {
        let mut h = std::mem::take(&mut st.dprnn_df[b]);
        let mut x = std::mem::take(&mut s.c1);
        blk.run(&mut x, DF_F[1], &mut h, s);
        s.c1 = x;
        st.dprnn_df[b] = h;
    }

    // Embedding: [erb 512 | df 512] -> GRU 256 -> 512.
    {
        let (a, b) = s.emb_in.split_at_mut(512);
        m.erb_fc_emb.run(&s.e3d, a, true);
        m.df_fc_emb.run(&s.c1, b, true);
    }
    m.enc_lin_in.run(&s.emb_in, &mut s.v256, true);
    m.enc_gru.step_batch(&s.v256, &mut st.enc_h, 1, &mut s.gi, &mut s.gh);
    m.enc_lin_out.run(&st.enc_h, &mut s.emb, true);

    // ERB decoder -> per-bin gain mask.
    m.erbdec_lin_in.run(&s.emb, &mut s.v256, true);
    m.erbdec_gru[0].step_batch(&s.v256, &mut st.erbdec_h[0], 1, &mut s.gi, &mut s.gh);
    {
        let [h0, h1] = &mut st.erbdec_h;
        m.erbdec_gru[1].step_batch(h0, h1, 1, &mut s.gi, &mut s.gh);
    }
    m.erbdec_lin_out.run(&st.erbdec_h[1], &mut s.v512, true);
    m.erbdec_fc_emb.run(&s.v512, &mut s.dec[..40 * CH], true);
    for lvl in 0..3 {
        // Skip connection from encoder level 3 - lvl, then upsample.
        let rows = ERB_F[3 - lvl];
        m.convp[lvl].add_into(&s.e[3 - lvl], &mut s.dec[..rows * CH]);
        let sp = &m.convt[lvl];
        for j in 0..sp.s {
            dw_conv3(&s.dec, rows, CH, &sp.dw[j * 3 * CH..(j + 1) * 3 * CH], 1, &mut s.tmp);
            for f in 0..rows {
                let d = (f * sp.s + j) * CH;
                s.up[d..d + CH].copy_from_slice(&s.tmp[f * CH..(f + 1) * CH]);
            }
        }
        gemm(&s.up, rows * sp.s, CH, &sp.pw, CH, Some(&sp.pwb), &mut s.dec, true);
    }
    m.convp[3].add_into(&s.e[0], &mut s.dec);
    for f in 0..480 {
        let mut acc = m.conv0_out_b;
        for k in 0..3 {
            let src = f as isize + k as isize - 1;
            if !(0..480).contains(&src) {
                continue;
            }
            let dr = &s.dec[src as usize * CH..(src as usize + 1) * CH];
            let wr = &m.conv0_out_w[k * CH..(k + 1) * CH];
            for c in 0..CH {
                acc += dr[c] * wr[c];
            }
        }
        s.mask[f] = sigmoid(acc);
    }
    s.mask[480] = s.mask[478];

    // DF decoder -> 5-tap complex filter for the low band.
    m.dfdec_lin_in.run(&s.emb, &mut s.v256, true);
    m.dfdec_gru[0].step_batch(&s.v256, &mut st.dfdec_h[0], 1, &mut s.gi, &mut s.gh);
    {
        let [h0, h1] = &mut st.dfdec_h;
        m.dfdec_gru[1].step_batch(h0, h1, 1, &mut s.gi, &mut s.gh);
    }
    m.df_skip.run(&s.emb, &mut s.dfc, false);
    for j in 0..256 {
        s.dfc[j] += st.dfdec_h[1][j];
    }
    st.convp_hist.push(&s.c0);
    {
        // Grouped (5, 1) conv over the last five c0 frames: [96][10].
        s.tmp[..DF_BINS * 10].fill(0.0);
        for g in 0..2 {
            for t in 0..5 {
                let fr = st.convp_hist.get(t);
                for f in 0..DF_BINS {
                    let xr = &fr[f * CH + g * 32..f * CH + g * 32 + 32];
                    let o = &mut s.tmp[f * 10 + g * 5..f * 10 + g * 5 + 5];
                    for (i, &xv) in xr.iter().enumerate() {
                        let wr = &m.df_convp_w[((g * 5 + t) * 32 + i) * 5..((g * 5 + t) * 32 + i + 1) * 5];
                        for oo in 0..5 {
                            o[oo] += xv * wr[oo];
                        }
                    }
                }
            }
        }
        gemm(&s.tmp, DF_BINS, 10, &m.df_convp_pw, 10, Some(&m.df_convp_pwb), &mut s.pconv, true);
    }
    m.df_out.run(&s.dfc, &mut s.coefs, false);
    for (c, p) in s.coefs.iter_mut().zip(&s.pconv) {
        *c = c.tanh() + p;
    }

    // Apply: mask the spectrum from 2 frames ago, then the deep filter over the last 5 masked frames.
    st.mask_hist.push(&s.x);
    st.coef_hist.push(&s.coefs);
    {
        let old = st.mask_hist.get(0);
        let dst = st.spec_hist.next_mut();
        for f in 0..BINS {
            dst[2 * f] = old[2 * f] * s.mask[f];
            dst[2 * f + 1] = old[2 * f + 1] * s.mask[f];
        }
    }
    st.spec_hist.advance();
    let coef = st.coef_hist.get(0);
    for f in 0..DF_BINS {
        let (mut rr, mut ii, mut ri, mut ir) = (0f32, 0f32, 0f32, 0f32);
        for n in 0..5 {
            let sp = st.spec_hist.get(n);
            let (sr, si) = (sp[2 * f], sp[2 * f + 1]);
            let (cr, ci) = (coef[f * 10 + n * 2], coef[f * 10 + n * 2 + 1]);
            rr += sr * cr;
            ii += si * ci;
            ri += sr * ci;
            ir += si * cr;
        }
        out[2 * f] = (rr - ii) * INV_WNORM;
        out[2 * f + 1] = (ri + ir) * INV_WNORM;
    }
    let mid = st.spec_hist.get(2);
    for i in 2 * DF_BINS..2 * BINS {
        out[i] = mid[i] * INV_WNORM;
    }
}
