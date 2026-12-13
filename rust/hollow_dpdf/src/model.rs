//! DPDFNet-2 48 kHz HR, one spectrum frame at a time, matching Ceva's streaming ONNX export.
//!
//! Layout: every conv activation is `[freq][64 channels]`. The recurrent and buffered state
//! lives in [`State`]; [`State::export_onnx`] writes it in the ONNX graph's flat order.

use crate::kernels::{
    self, dot, dw_conv3, gemm, gemm_h, grouped_linear, gru64_step, gru_gates, layer_norm, Gemm,
};
use crate::weights::{f32_to_f16, Weights, WeightsError};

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

/// Layer groups that may run in fp16 arithmetic (`Model::half`).
pub const HALF_CONV: u32 = 1;
pub const HALF_DPRNN_GEMM: u32 = 2;
pub const HALF_DPRNN_REC: u32 = 4;

fn h16(v: &[f32]) -> Vec<u16> {
    v.iter().map(|&x| f32_to_f16(x)).collect()
}

/// Some(f16 copy) when `on`, for `gemm_h`.
fn sel(on: bool, v: &[u16]) -> Option<&[u16]> {
    on.then_some(v)
}

#[cfg(feature = "profile")]
pub mod prof {
    use std::cell::RefCell;
    use std::time::Instant;
    pub const NAMES: [&str; 10] = [
        "features",
        "erb enc conv",
        "erb dprnn",
        "df enc conv",
        "df dprnn",
        "emb+grus",
        "erb dec",
        "df dec+apply",
        "(dprnn intra rec)",
        "(df convp)",
    ];
    thread_local! {
        pub static ACC: RefCell<([f64; 10], Option<Instant>)> = const { RefCell::new(([0.0; 10], None)) };
    }
    /// Adds to a sub-stage slot without moving the stage clock.
    pub fn add(i: usize, t: Instant) {
        ACC.with(|a| a.borrow_mut().0[i] += t.elapsed().as_secs_f64());
    }
    pub fn start() {
        ACC.with(|a| a.borrow_mut().1 = Some(Instant::now()));
    }
    pub fn mark(i: usize) {
        ACC.with(|a| {
            let mut a = a.borrow_mut();
            let now = Instant::now();
            if let Some(t) = a.1 {
                a.0[i] += (now - t).as_secs_f64();
            }
            a.1 = Some(now);
        });
    }
    pub fn take() -> [f64; 10] {
        ACC.with(|a| std::mem::take(&mut a.borrow_mut().0))
    }
}

macro_rules! mark {
    ($i:expr) => {
        #[cfg(feature = "profile")]
        prof::mark($i);
    };
}

struct Gru {
    wih: Vec<f32>,
    whh: Vec<f32>,
    /// The same matrices in f16: streamed by single-row steps when the file stored them as f16
    /// (the 256-unit cells are memory-bound), and the fp16-math operands.
    wih16: Vec<u16>,
    whh16: Vec<u16>,
    stored_half: bool,
    bih: Vec<f32>,
    bhh: Vec<f32>,
    inp: usize,
    hid: usize,
}

impl Gru {
    fn load(w: &Weights, p: &str, inp: usize, hid: usize) -> Result<Self, WeightsError> {
        let wih = w.get(&format!("{p}.wih"), &[inp, 3 * hid])?;
        let whh = w.get(&format!("{p}.whh"), &[hid, 3 * hid])?;
        Ok(Gru {
            wih: wih.data.clone(),
            whh: whh.data.clone(),
            wih16: h16(&wih.data),
            whh16: h16(&whh.data),
            stored_half: wih.half.is_some() && whh.half.is_some(),
            bih: w.get(&format!("{p}.bih"), &[3 * hid])?.data.clone(),
            bhh: w.get(&format!("{p}.bhh"), &[3 * hid])?.data.clone(),
            inp,
            hid,
        })
    }

    /// `rows` independent cells: h[r] <- GRU(x[r], h[r]).
    #[allow(clippy::too_many_arguments)]
    fn step_batch(
        &self,
        x: &[f32],
        h: &mut [f32],
        rows: usize,
        gi: &mut [f32],
        gh: &mut [f32],
        half: bool,
        a16: &mut [u16],
    ) {
        let g3 = 3 * self.hid;
        if rows == 1 && self.stored_half {
            kernels::matvec_f16w(x, &self.wih16, self.inp, g3, &self.bih, gi);
            kernels::matvec_f16w(h, &self.whh16, self.hid, g3, &self.bhh, gh);
        } else {
            gemm_h(
                x,
                rows,
                self.inp,
                &self.wih,
                g3,
                Some(&self.bih),
                gi,
                false,
                sel(half, &self.wih16),
                a16,
            );
            gemm_h(
                h,
                rows,
                self.hid,
                &self.whh,
                g3,
                Some(&self.bhh),
                gh,
                false,
                sel(half, &self.whh16),
                a16,
            );
        }
        for r in 0..rows {
            gru_gates(
                &gi[r * g3..(r + 1) * g3],
                &mut gh[r * g3..(r + 1) * g3],
                &mut h[r * self.hid..(r + 1) * self.hid],
            );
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
    fn load(
        w: &Weights,
        p: &str,
        groups: usize,
        inp: usize,
        out: usize,
    ) -> Result<Self, WeightsError> {
        Ok(Linear {
            w: w.get(&format!("{p}.w"), &[groups, inp, out])?.data.clone(),
            b: w.get(&format!("{p}.b"), &[groups * out])?.data.clone(),
            groups,
            inp,
            out,
        })
    }
    fn run(&self, x: &[f32], y: &mut [f32], relu: bool) {
        grouped_linear(
            x,
            &self.w,
            &self.b,
            self.groups,
            self.inp,
            self.out,
            y,
            relu,
        );
    }
}

/// Depthwise 3-tap conv with a stride, then a 1x1 conv with bias and ReLU.
struct SepConv {
    dw: Vec<f32>,
    pw: Vec<f32>,
    pw16: Vec<u16>,
    pwb: Vec<f32>,
}

impl SepConv {
    fn load(w: &Weights, p: &str) -> Result<Self, WeightsError> {
        let pw = w.get(&format!("{p}.pw"), &[CH, CH])?.data.clone();
        Ok(SepConv {
            dw: w.get(&format!("{p}.dw"), &[3, CH])?.data.clone(),
            pw16: h16(&pw),
            pw,
            pwb: w.get(&format!("{p}.pwb"), &[CH])?.data.clone(),
        })
    }
}

/// Sub-pixel upsampling: `s` depthwise 3-tap convs interleaved along frequency, then 1x1 + ReLU.
struct SubPixel {
    dw: Vec<f32>,
    pw: Vec<f32>,
    pw16: Vec<u16>,
    pwb: Vec<f32>,
    s: usize,
}

impl SubPixel {
    fn load(w: &Weights, p: &str, s: usize) -> Result<Self, WeightsError> {
        let pw = w.get(&format!("{p}.pw"), &[CH, CH])?.data.clone();
        Ok(SubPixel {
            dw: w.get(&format!("{p}.dw"), &[s, 3, CH])?.data.clone(),
            pw16: h16(&pw),
            pw,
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
        Ok(Pathway {
            s: w.get(&format!("{p}.s"), &[CH])?.data.clone(),
            b: w.get(&format!("{p}.b"), &[CH])?.data.clone(),
        })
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
    /// Both directions' input weights side by side: `[64][fwd 192 | bwd 192]`.
    wih_both: Vec<f32>,
    wih_both16: Vec<u16>,
    bih_both: Vec<f32>,
    fc_intra16: Vec<u16>,
    fc_inter16: Vec<u16>,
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
        let v = |n: &str, s: &[usize]| -> Result<Vec<f32>, WeightsError> {
            Ok(w.get(&format!("{p}.{n}"), s)?.data.clone())
        };
        let fwd = Gru::load(w, &format!("{p}.intra.fwd"), CH, CH)?;
        let bwd = Gru::load(w, &format!("{p}.intra.bwd"), CH, CH)?;
        let mut wih_both = Vec::with_capacity(CH * 6 * CH);
        for k in 0..CH {
            wih_both.extend_from_slice(&fwd.wih[k * 3 * CH..(k + 1) * 3 * CH]);
            wih_both.extend_from_slice(&bwd.wih[k * 3 * CH..(k + 1) * 3 * CH]);
        }
        let bih_both = [fwd.bih.as_slice(), bwd.bih.as_slice()].concat();
        let fc_intra_w = v("fc_intra.w", &[2 * CH, CH])?;
        let fc_inter_w = v("fc_inter.w", &[CH, CH])?;
        Ok(Dprnn {
            fwd,
            bwd,
            wih_both16: h16(&wih_both),
            wih_both,
            bih_both,
            fc_intra16: h16(&fc_intra_w),
            fc_inter16: h16(&fc_inter_w),
            fc_intra_w,
            fc_intra_b: v("fc_intra.b", &[CH])?,
            ln_intra_g: v("ln_intra.g", &[CH])?,
            ln_intra_b: v("ln_intra.b", &[CH])?,
            inter: Gru::load(w, &format!("{p}.inter"), CH, CH)?,
            fc_inter_w,
            fc_inter_b: v("fc_inter.b", &[CH])?,
            ln_inter_g: v("ln_inter.g", &[CH])?,
            ln_inter_b: v("ln_inter.b", &[CH])?,
        })
    }

    /// x: `[rows][64]` in place; `h`: this block's time-recurrent state `[rows][64]`.
    fn run(&self, x: &mut [f32], rows: usize, h: &mut [f32], s: &mut Scratch, half: u32) {
        let g3 = 3 * CH;
        let hg = half & HALF_DPRNN_GEMM != 0;
        let hr = half & HALF_DPRNN_REC != 0;
        // Intra (along frequency, bidirectional, fresh zero state every frame).
        gemm_h(
            x,
            rows,
            CH,
            &self.wih_both,
            2 * g3,
            Some(&self.bih_both),
            &mut s.gi,
            false,
            sel(hg, &self.wih_both16),
            &mut s.a16,
        );
        #[cfg(feature = "profile")]
        let t0 = std::time::Instant::now();
        let mut hf = [0f32; CH];
        let mut hb = [0f32; CH];
        for step in 0..rows {
            let (f, b) = (step, rows - 1 - step);
            gru64_step(
                &s.gi[f * 2 * g3..f * 2 * g3 + g3],
                &self.fwd.whh,
                &self.fwd.bhh,
                &mut hf,
                sel(hr, &self.fwd.whh16),
            );
            gru64_step(
                &s.gi[b * 2 * g3 + g3..(b + 1) * 2 * g3],
                &self.bwd.whh,
                &self.bwd.bhh,
                &mut hb,
                sel(hr, &self.bwd.whh16),
            );
            s.cat[f * 2 * CH..f * 2 * CH + CH].copy_from_slice(&hf);
            s.cat[b * 2 * CH + CH..(b + 1) * 2 * CH].copy_from_slice(&hb);
        }
        #[cfg(feature = "profile")]
        prof::add(8, t0);
        gemm_h(
            &s.cat,
            rows,
            2 * CH,
            &self.fc_intra_w,
            CH,
            Some(&self.fc_intra_b),
            &mut s.t64,
            false,
            sel(hg, &self.fc_intra16),
            &mut s.a16,
        );
        for (xr, tr) in x
            .chunks_exact_mut(CH)
            .zip(s.t64.chunks_exact_mut(CH))
            .take(rows)
        {
            layer_norm(tr, &self.ln_intra_g, &self.ln_intra_b);
            for c in 0..CH {
                xr[c] += tr[c];
            }
        }
        // Inter (along time): one GRU cell per frequency row.
        self.inter
            .step_batch(x, h, rows, &mut s.gi, &mut s.gh, false, &mut s.a16);
        gemm_h(
            h,
            rows,
            CH,
            &self.fc_inter_w,
            CH,
            Some(&self.fc_inter_b),
            &mut s.t64,
            false,
            sel(hg, &self.fc_inter16),
            &mut s.a16,
        );
        for (xr, tr) in x
            .chunks_exact_mut(CH)
            .zip(s.t64.chunks_exact_mut(CH))
            .take(rows)
        {
            layer_norm(tr, &self.ln_inter_g, &self.ln_inter_b);
            for c in 0..CH {
                xr[c] += tr[c];
            }
        }
    }
}

/// All weights, immutable after load; shareable between denoiser instances.
pub struct Model {
    /// `HALF_*` layer groups computed in fp16.
    pub half: u32,
    erb_norm_init: Vec<f32>,
    spec_norm_init: Vec<f32>,
    erb_conv0_w: Vec<f32>,
    erb_conv0_b: Vec<f32>,
    erb_conv: [SepConv; 3],
    dprnn_erb: [Dprnn; 2],
    df_conv0_w: Vec<f32>,
    df_conv0_pw: Vec<f32>,
    df_conv0_pw16: Vec<u16>,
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
    /// Per (group, tap): `[5 out][32 in]`, for the channel-major history.
    df_convp_wt: Vec<f32>,
    /// `[10 out][10 in]`.
    df_convp_pwt: Vec<f32>,
    df_convp_pwb: Vec<f32>,
    df_out: Linear,
}

impl Model {
    pub fn new(w: &Weights) -> Result<Self, WeightsError> {
        let v = |n: &str, s: &[usize]| -> Result<Vec<f32>, WeightsError> {
            Ok(w.get(n, s)?.data.clone())
        };
        Ok(Model {
            half: 0,
            erb_norm_init: v("erb_norm_init", &[BINS])?,
            spec_norm_init: v("spec_norm_init", &[DF_BINS])?,
            erb_conv0_w: v("erb_conv0.w", &[9, CH])?,
            erb_conv0_b: v("erb_conv0.b", &[CH])?,
            erb_conv: [
                SepConv::load(w, "erb_conv1")?,
                SepConv::load(w, "erb_conv2")?,
                SepConv::load(w, "erb_conv3")?,
            ],
            dprnn_erb: [
                Dprnn::load(w, "dprnn_erb.0")?,
                Dprnn::load(w, "dprnn_erb.1")?,
            ],
            df_conv0_w: v("df_conv0.w", &[2, 9, 32])?,
            df_conv0_pw: v("df_conv0.pw", &[CH, CH])?,
            df_conv0_pw16: h16(&v("df_conv0.pw", &[CH, CH])?),
            df_conv0_pwb: v("df_conv0.pwb", &[CH])?,
            df_conv1: SepConv::load(w, "df_conv1")?,
            dprnn_df: [Dprnn::load(w, "dprnn_df.0")?, Dprnn::load(w, "dprnn_df.1")?],
            df_fc_emb: Linear::load(w, "df_fc_emb", 32, 96, 16)?,
            erb_fc_emb: Linear::load(w, "erb_fc_emb", 32, 80, 16)?,
            enc_lin_in: Linear::load(w, "enc_gru.lin_in", 16, 64, 16)?,
            enc_gru: Gru::load(w, "enc_gru.gru0", 256, 256)?,
            enc_lin_out: Linear::load(w, "enc_gru.lin_out", 16, 16, 32)?,
            erbdec_lin_in: Linear::load(w, "erbdec_gru.lin_in", 16, 32, 16)?,
            erbdec_gru: [
                Gru::load(w, "erbdec_gru.gru0", 256, 256)?,
                Gru::load(w, "erbdec_gru.gru1", 256, 256)?,
            ],
            erbdec_lin_out: Linear::load(w, "erbdec_gru.lin_out", 16, 16, 32)?,
            erbdec_fc_emb: Linear::load(w, "erbdec_fc_emb", 32, 16, 80)?,
            convp: [
                Pathway::load(w, "conv3p")?,
                Pathway::load(w, "conv2p")?,
                Pathway::load(w, "conv1p")?,
                Pathway::load(w, "conv0p")?,
            ],
            convt: [
                SubPixel::load(w, "convt3", 2)?,
                SubPixel::load(w, "convt2", 2)?,
                SubPixel::load(w, "convt1", 3)?,
            ],
            conv0_out_w: v("conv0_out.w", &[3, CH])?,
            conv0_out_b: v("conv0_out.b", &[1])?[0],
            dfdec_lin_in: Linear::load(w, "dfdec_gru.lin_in", 8, 64, 32)?,
            dfdec_gru: [
                Gru::load(w, "dfdec_gru.gru0", 256, 256)?,
                Gru::load(w, "dfdec_gru.gru1", 256, 256)?,
            ],
            df_skip: Linear::load(w, "df_skip", 16, 32, 16)?,
            df_convp_wt: {
                let w = v("df_convp.w", &[2, 5, 32, 5])?;
                let mut t = vec![0.0; w.len()];
                for gt in 0..10 {
                    for i in 0..32 {
                        for o in 0..5 {
                            t[gt * 160 + o * 32 + i] = w[gt * 160 + i * 5 + o];
                        }
                    }
                }
                t
            },
            df_convp_pwt: {
                let w = v("df_convp.pw", &[10, 10])?;
                (0..100).map(|j| w[(j % 10) * 10 + j / 10]).collect()
            },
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
        Ring {
            data: vec![0.0; cap * frame],
            frame,
            cap,
            head: 0,
        }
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
        for r in [
            &mut self.erb_hist,
            &mut self.df_hist,
            &mut self.convp_hist,
            &mut self.mask_hist,
            &mut self.coef_hist,
            &mut self.spec_hist,
        ] {
            r.reset();
        }
        for v in self
            .dprnn_erb
            .iter_mut()
            .chain(self.dprnn_df.iter_mut())
            .chain(self.erbdec_h.iter_mut())
            .chain(self.dfdec_h.iter_mut())
        {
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
        for i in 0..5 {
            seg(flat, self.convp_hist.get_mut(i), &mut off);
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
    /// `a` of an fp16 GEMM converted to f16; sized for the largest (`A16_LEN`), since the
    /// audio thread must never grow it.
    a16: Vec<u16>,
}

/// Largest `m * k` of any fp16 GEMM: the last ERB decoder upsampling, 480 rows of 64.
const A16_LEN: usize = 480 * CH;

impl Default for Scratch {
    fn default() -> Self {
        Scratch {
            x: vec![0.0; BINS * 2],
            db: vec![0.0; BINS],
            e: [
                vec![0.0; 480 * CH],
                vec![0.0; 160 * CH],
                vec![0.0; 80 * CH],
                vec![0.0; 40 * CH],
            ],
            e3d: vec![0.0; 40 * CH],
            tmp: vec![0.0; 480 * CH],
            c0: vec![0.0; 96 * CH],
            c1: vec![0.0; 48 * CH],
            gi: vec![0.0; 48 * 6 * CH],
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
            a16: vec![0; A16_LEN],
        }
    }
}

/// One frame: `spec` (481 interleaved re/im pairs, unscaled rfft) -> `out` (same layout).
pub fn process_spec(m: &Model, st: &mut State, s: &mut Scratch, spec: &[f32], out: &mut [f32]) {
    let hc = m.half & HALF_CONV != 0;
    #[cfg(feature = "profile")]
    prof::start();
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
    mark!(0);

    // ERB encoder: 3x3 conv over (3 frames, 480 bins) -> [480][64], then three strided separable convs.
    {
        // im2col: row f = the 3x3 (frame, bin) patch around bin f.
        let cols = &mut s.tmp[..480 * 9];
        for t in 0..3 {
            let fr = &st.erb_hist.get(t)[..480];
            for f in 0..480 {
                let c = &mut cols[f * 9 + t * 3..f * 9 + t * 3 + 3];
                c[0] = if f > 0 { fr[f - 1] } else { 0.0 };
                c[1] = fr[f];
                c[2] = if f + 1 < 480 { fr[f + 1] } else { 0.0 };
            }
        }
        gemm(
            cols,
            480,
            9,
            &m.erb_conv0_w,
            CH,
            Some(&m.erb_conv0_b),
            &mut s.e[0],
            true,
        );
    }
    for (i, (conv, stride)) in m.erb_conv.iter().zip([3, 2, 2]).enumerate() {
        let (lo, hi) = s.e.split_at_mut(i + 1);
        let rows_out = ERB_F[i + 1];
        dw_conv3(&lo[i], ERB_F[i], CH, &conv.dw, stride, &mut s.tmp, 1);
        gemm_h(
            &s.tmp,
            rows_out,
            CH,
            &conv.pw,
            CH,
            Some(&conv.pwb),
            &mut hi[0],
            true,
            sel(hc, &conv.pw16),
            &mut s.a16,
        );
    }
    mark!(1);
    s.e3d.copy_from_slice(&s.e[3]);
    for (b, blk) in m.dprnn_erb.iter().enumerate() {
        let mut h = std::mem::take(&mut st.dprnn_erb[b]);
        let mut x = std::mem::take(&mut s.e3d);
        blk.run(&mut x, ERB_F[3], &mut h, s, m.half);
        s.e3d = x;
        st.dprnn_erb[b] = h;
    }
    mark!(2);

    // DF encoder: grouped 3x3 conv on (re, im) of the low band, 1x1, then a strided separable conv.
    {
        let (cols, grouped) = s.tmp.split_at_mut(2 * DF_BINS * 9);
        for g in 0..2 {
            let cg = &mut cols[g * DF_BINS * 9..(g + 1) * DF_BINS * 9];
            for t in 0..3 {
                let fr = &st.df_hist.get(t)[g * DF_BINS..(g + 1) * DF_BINS];
                for f in 0..DF_BINS {
                    let c = &mut cg[f * 9 + t * 3..f * 9 + t * 3 + 3];
                    c[0] = if f > 0 { fr[f - 1] } else { 0.0 };
                    c[1] = fr[f];
                    c[2] = if f + 1 < DF_BINS { fr[f + 1] } else { 0.0 };
                }
            }
            Gemm::new(
                cg,
                DF_BINS,
                9,
                &m.df_conv0_w[g * 9 * 32..(g + 1) * 9 * 32],
                32,
            )
            .run(&mut grouped[g * 32..], CH);
        }
        gemm_h(
            grouped,
            DF_BINS,
            CH,
            &m.df_conv0_pw,
            CH,
            Some(&m.df_conv0_pwb),
            &mut s.c0,
            true,
            sel(hc, &m.df_conv0_pw16),
            &mut s.a16,
        );
        dw_conv3(&s.c0, DF_F[0], CH, &m.df_conv1.dw, 2, &mut s.tmp, 1);
        gemm_h(
            &s.tmp,
            DF_F[1],
            CH,
            &m.df_conv1.pw,
            CH,
            Some(&m.df_conv1.pwb),
            &mut s.c1,
            true,
            sel(hc, &m.df_conv1.pw16),
            &mut s.a16,
        );
    }
    mark!(3);
    for (b, blk) in m.dprnn_df.iter().enumerate() {
        let mut h = std::mem::take(&mut st.dprnn_df[b]);
        let mut x = std::mem::take(&mut s.c1);
        blk.run(&mut x, DF_F[1], &mut h, s, m.half);
        s.c1 = x;
        st.dprnn_df[b] = h;
    }
    mark!(4);

    // Embedding: [erb 512 | df 512] -> GRU 256 -> 512.
    {
        let (a, b) = s.emb_in.split_at_mut(512);
        m.erb_fc_emb.run(&s.e3d, a, true);
        m.df_fc_emb.run(&s.c1, b, true);
    }
    m.enc_lin_in.run(&s.emb_in, &mut s.v256, true);
    m.enc_gru.step_batch(
        &s.v256,
        &mut st.enc_h,
        1,
        &mut s.gi,
        &mut s.gh,
        false,
        &mut s.a16,
    );
    m.enc_lin_out.run(&st.enc_h, &mut s.emb, true);
    mark!(5);

    // ERB decoder -> per-bin gain mask.
    m.erbdec_lin_in.run(&s.emb, &mut s.v256, true);
    m.erbdec_gru[0].step_batch(
        &s.v256,
        &mut st.erbdec_h[0],
        1,
        &mut s.gi,
        &mut s.gh,
        false,
        &mut s.a16,
    );
    {
        let [h0, h1] = &mut st.erbdec_h;
        m.erbdec_gru[1].step_batch(h0, h1, 1, &mut s.gi, &mut s.gh, false, &mut s.a16);
    }
    m.erbdec_lin_out.run(&st.erbdec_h[1], &mut s.v512, true);
    m.erbdec_fc_emb.run(&s.v512, &mut s.dec[..40 * CH], true);
    for lvl in 0..3 {
        // Skip connection from encoder level 3 - lvl, then upsample.
        let rows = ERB_F[3 - lvl];
        m.convp[lvl].add_into(&s.e[3 - lvl], &mut s.dec[..rows * CH]);
        let sp = &m.convt[lvl];
        for j in 0..sp.s {
            dw_conv3(
                &s.dec,
                rows,
                CH,
                &sp.dw[j * 3 * CH..(j + 1) * 3 * CH],
                1,
                &mut s.up[j * CH..],
                sp.s,
            );
        }
        gemm_h(
            &s.up,
            rows * sp.s,
            CH,
            &sp.pw,
            CH,
            Some(&sp.pwb),
            &mut s.dec,
            true,
            sel(hc, &sp.pw16),
            &mut s.a16,
        );
    }
    m.convp[3].add_into(&s.e[0], &mut s.dec);
    // Rows f-1, f, f+1 are contiguous, so the 3-tap conv is one dot product of 192.
    s.mask[0] = m.conv0_out_b + dot(&s.dec[..2 * CH], &m.conv0_out_w[CH..]);
    for f in 1..479 {
        s.mask[f] = m.conv0_out_b + dot(&s.dec[(f - 1) * CH..(f + 2) * CH], &m.conv0_out_w);
    }
    s.mask[479] = m.conv0_out_b + dot(&s.dec[478 * CH..480 * CH], &m.conv0_out_w[..2 * CH]);
    kernels::sigmoid(&mut s.mask[..480]);
    s.mask[480] = s.mask[478];
    mark!(6);

    // DF decoder -> 5-tap complex filter for the low band.
    m.dfdec_lin_in.run(&s.emb, &mut s.v256, true);
    m.dfdec_gru[0].step_batch(
        &s.v256,
        &mut st.dfdec_h[0],
        1,
        &mut s.gi,
        &mut s.gh,
        false,
        &mut s.a16,
    );
    {
        let [h0, h1] = &mut st.dfdec_h;
        m.dfdec_gru[1].step_batch(h0, h1, 1, &mut s.gi, &mut s.gh, false, &mut s.a16);
    }
    m.df_skip.run(&s.emb, &mut s.dfc, false);
    for j in 0..256 {
        s.dfc[j] += st.dfdec_h[1][j];
    }
    #[cfg(feature = "profile")]
    let t0 = std::time::Instant::now();
    {
        // The history is channel-major ([64][96], as in the ONNX state), so the grouped (5, 1)
        // conv over the last five frames is a wide GEMM: P^T [10][96].
        let fr = st.convp_hist.next_mut();
        for f in 0..DF_BINS {
            for c in 0..CH {
                fr[c * DF_BINS + f] = s.c0[f * CH + c];
            }
        }
        st.convp_hist.advance();
        let (pt, ot) = s.tmp.split_at_mut(10 * DF_BINS);
        for g in 0..2 {
            for t in 0..5 {
                let gemm = Gemm::new(
                    &m.df_convp_wt[(g * 5 + t) * 160..(g * 5 + t + 1) * 160],
                    5,
                    32,
                    &st.convp_hist.get(t)[g * 32 * DF_BINS..],
                    DF_BINS,
                );
                let gemm = if t > 0 { gemm.accumulate() } else { gemm };
                gemm.run(&mut pt[g * 5 * DF_BINS..], DF_BINS);
            }
        }
        Gemm::new(&m.df_convp_pwt, 10, 10, pt, DF_BINS).run(ot, DF_BINS);
        for o in 0..10 {
            for f in 0..DF_BINS {
                s.pconv[f * 10 + o] = (ot[o * DF_BINS + f] + m.df_convp_pwb[o]).max(0.0);
            }
        }
    }
    #[cfg(feature = "profile")]
    prof::add(9, t0);
    m.df_out.run(&s.dfc, &mut s.coefs, false);
    kernels::tanh(&mut s.coefs);
    for (c, p) in s.coefs.iter_mut().zip(&s.pconv) {
        *c += p;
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
    mark!(7);
}
