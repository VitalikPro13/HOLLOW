//! Streaming DPDFNet-2 48 kHz HR speech enhancement in pure Rust.
//!
//! The network is Ceva's DPDFNet (Apache-2.0, <https://github.com/ceva-ip/DPDFNet>); this crate
//! re-implements the inference of its T=1 streaming ONNX export by hand so a call can denoise
//! without an ML runtime. Weights come from `tools/convert_weights.py`.
//!
//! Framing matches the `dpdfnet` package's `StreamEnhancer`: 960-sample Vorbis window, 480 hop,
//! unscaled rfft in, irfft + window + overlap-add out.

mod fft;
mod kernels;
mod model;
mod weights;

use std::sync::Arc;

#[doc(hidden)]
pub use kernels::half_max;
#[cfg(feature = "profile")]
pub use model::prof;
pub use model::{BINS, STATE_LEN};
pub use weights::{Weights, WeightsError};

/// Samples per call of [`Denoiser::process_frame`] (10 ms at 48 kHz).
pub const HOP: usize = 480;
/// Interleaved (re, im) floats in one spectrum frame.
pub const SPEC_LEN: usize = 2 * BINS;
/// Output delay of [`Denoiser::process_frame`] against its input, in samples: one hop of
/// framing plus the model's own four-hop look-ahead.
pub const LATENCY_SAMPLES: usize = 5 * HOP;

/// The loaded network, shared by any number of [`Denoiser`]s.
pub struct Model(model::Model);

impl Model {
    /// Loads with the precision the file was made for: [`Precision::F16`] for the f16 weight
    /// file, [`Precision::F32`] for the f32 one.
    pub fn new(weights: &Weights) -> Result<Arc<Self>, WeightsError> {
        Self::with_precision(
            weights,
            if weights.is_half() {
                Precision::F16
            } else {
                Precision::F32
            },
        )
    }

    pub fn with_precision(weights: &Weights, p: Precision) -> Result<Arc<Self>, WeightsError> {
        let mask = match p {
            Precision::F32 | Precision::F16 => 0,
            Precision::F16Math => model::HALF_CONV | model::HALF_DPRNN_GEMM | model::HALF_DPRNN_REC,
        };
        Self::with_half_mask(weights, mask)
    }

    /// True when this CPU runs [`Precision::F16Math`] in fp16 arithmetic (aarch64 with FEAT_FP16).
    pub fn has_fp16_math() -> bool {
        kernels::has_fp16_math()
    }

    /// Experimental: run the given layer groups in fp16 arithmetic (bit mask, see `model::HALF_*`).
    #[doc(hidden)]
    pub fn with_half_mask(weights: &Weights, mask: u32) -> Result<Arc<Self>, WeightsError> {
        let mut m = model::Model::new(weights)?;
        m.half = mask;
        Ok(Arc::new(Model(m)))
    }
}

/// Arithmetic precision of the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Precision {
    /// f32 everywhere: matches ONNX Runtime to about 135 dB.
    F32,
    /// f32 arithmetic; the 256-unit GRUs stream their f16-stored weights (half the memory
    /// traffic). With the f16 weight file this is about 78 dB from ONNX Runtime.
    F16,
    /// fp16 multiply-accumulate in the dual-path RNNs and the 1x1 convolutions (about 80% of the
    /// work) when the CPU has FEAT_FP16, else the same as `F16`. About 72 dB from ONNX Runtime.
    /// Faster on Apple M-series; slower than `F16` on the A15 (iPhone 13), so not the default.
    F16Math,
}

/// One mono 48 kHz stream.
pub struct Denoiser {
    model: Arc<Model>,
    state: model::State,
    scratch: model::Scratch,
    fft: fft::Fft,
    window: [f32; fft::N],
    in_buf: [f32; fft::N],
    out_buf: [f32; fft::N],
    frame: [f32; fft::N],
    spec_c: [fft::C; BINS],
    spec: [f32; SPEC_LEN],
    spec_out: [f32; SPEC_LEN],
    primed: bool,
}

impl Denoiser {
    pub fn new(model: Arc<Model>) -> Self {
        let state = model::State::new(&model.0);
        Denoiser {
            model,
            state,
            scratch: model::Scratch::default(),
            fft: fft::Fft::new(),
            window: fft::vorbis_window(),
            in_buf: [0.0; fft::N],
            out_buf: [0.0; fft::N],
            frame: [0.0; fft::N],
            spec_c: [fft::C::default(); BINS],
            spec: [0.0; SPEC_LEN],
            spec_out: [0.0; SPEC_LEN],
            primed: false,
        }
    }

    /// Back to the state of a fresh denoiser.
    pub fn reset(&mut self) {
        self.state.reset(&self.model.0);
        self.in_buf = [0.0; fft::N];
        self.out_buf = [0.0; fft::N];
        self.primed = false;
    }

    /// Denoises 10 ms. The first call only fills the analysis window and returns silence, so the
    /// stream equals `StreamEnhancer`'s output delayed by one hop.
    pub fn process_frame(&mut self, input: &[f32; HOP], output: &mut [f32; HOP]) {
        if !self.primed {
            self.in_buf[HOP..].copy_from_slice(input);
            self.primed = true;
            output.fill(0.0);
            return;
        }
        self.in_buf.copy_within(HOP.., 0);
        self.in_buf[HOP..].copy_from_slice(input);
        for i in 0..fft::N {
            self.frame[i] = self.in_buf[i] * self.window[i];
        }
        self.fft.rfft(&self.frame, &mut self.spec_c);
        for (i, c) in self.spec_c.iter().enumerate() {
            self.spec[2 * i] = c.re;
            self.spec[2 * i + 1] = c.im;
        }
        model::process_spec(
            &self.model.0,
            &mut self.state,
            &mut self.scratch,
            &self.spec,
            &mut self.spec_out,
        );
        for (i, c) in self.spec_c.iter_mut().enumerate() {
            *c = fft::C {
                re: self.spec_out[2 * i],
                im: self.spec_out[2 * i + 1],
            };
        }
        self.fft.irfft(&self.spec_c, &mut self.frame);
        for i in 0..fft::N {
            self.out_buf[i] += self.frame[i] * self.window[i];
        }
        output.copy_from_slice(&self.out_buf[..HOP]);
        self.out_buf.copy_within(HOP.., 0);
        self.out_buf[HOP..].fill(0.0);
    }

    /// One step of the network itself: the ONNX graph's `spec` -> `spec_e`, both `[481][re, im]`.
    pub fn process_spec(&mut self, spec: &[f32; SPEC_LEN], out: &mut [f32; SPEC_LEN]) {
        model::process_spec(&self.model.0, &mut self.state, &mut self.scratch, spec, out);
    }

    /// The network state in the ONNX graph's flat `state_out` layout.
    pub fn export_state(&self, flat: &mut [f32; STATE_LEN]) {
        self.state.export_onnx(flat);
    }

    /// Loads a state in the ONNX graph's flat `state_in` layout.
    pub fn import_state(&mut self, flat: &[f32; STATE_LEN]) {
        self.state.import_onnx(flat);
    }
}

/// Kernel timings for tuning (examples/kbench); not part of the API.
#[doc(hidden)]
pub mod __bench {
    use crate::kernels::Gemm;
    use std::time::Instant;

    pub fn simd() -> &'static str {
        crate::kernels::simd_name()
    }

    /// Median nanoseconds of 100 chained 64-unit GRU steps (`half`: fp16 recurrent matvec).
    pub fn gru64_ns_h(half: bool) -> f64 {
        let gi = vec![0.1f32; 192];
        let w: Vec<f32> = (0..64 * 192)
            .map(|i| ((i % 7) as f32 - 3.0) * 0.01)
            .collect();
        let w16: Vec<u16> = w.iter().map(|&v| crate::weights::f32_to_f16(v)).collect();
        let b = vec![0.05f32; 192];
        let mut h = [0.0f32; 64];
        let mut v = Vec::new();
        for _ in 0..500 {
            let t = Instant::now();
            for _ in 0..100 {
                crate::kernels::gru64_step(&gi, &w, &b, &mut h, half.then_some(&w16[..]));
            }
            v.push(t.elapsed().as_nanos() as f64);
        }
        v.sort_by(|x, y| x.partial_cmp(y).unwrap());
        std::hint::black_box(h);
        v[v.len() / 10]
    }

    /// 10th-percentile nanoseconds of one GEMM with f16 weights (fp16 math when available).
    pub fn gemm_ns_h(m: usize, k: usize, n: usize) -> f64 {
        let a = vec![0.5f32; m * k];
        let b = vec![0.25f32; k * n];
        let b16: Vec<u16> = b.iter().map(|&v| crate::weights::f32_to_f16(v)).collect();
        let bias = vec![0.1f32; n];
        let mut c = vec![0f32; m * n];
        let mut a16 = vec![0u16; m * k];
        let mut v = Vec::new();
        for _ in 0..2000 {
            let t = Instant::now();
            Gemm::new(&a, m, k, &b, n)
                .bias(&bias)
                .half(Some(&b16))
                .run_a16(&mut c, n, &mut a16);
            v.push(t.elapsed().as_nanos() as f64);
        }
        v.sort_by(|x, y| x.partial_cmp(y).unwrap());
        v[v.len() / 10]
    }

    /// Median nanoseconds of 100 chained 64-unit GRU steps.
    pub fn gru64_ns() -> f64 {
        let gi = vec![0.1f32; 192];
        let w: Vec<f32> = (0..64 * 192)
            .map(|i| ((i % 7) as f32 - 3.0) * 0.01)
            .collect();
        let b = vec![0.05f32; 192];
        let mut h = [0.0f32; 64];
        let mut v = Vec::new();
        for _ in 0..500 {
            let t = Instant::now();
            for _ in 0..100 {
                crate::kernels::gru64_step(&gi, &w, &b, &mut h, None);
            }
            v.push(t.elapsed().as_nanos() as f64);
        }
        v.sort_by(|x, y| x.partial_cmp(y).unwrap());
        std::hint::black_box(h);
        v[v.len() / 2]
    }

    /// Same chain with the matvec only (no gates), for comparison.
    pub fn matvec64_ns() -> f64 {
        let w: Vec<f32> = (0..64 * 192)
            .map(|i| ((i % 7) as f32 - 3.0) * 0.01)
            .collect();
        let b = vec![0.05f32; 192];
        let mut h = [0.0f32; 64];
        let mut gh = [0.0f32; 192];
        let mut v = Vec::new();
        for _ in 0..500 {
            let t = Instant::now();
            for _ in 0..100 {
                Gemm::new(&h, 1, 64, &w, 192).bias(&b).run(&mut gh, 192);
                for i in 0..64 {
                    h[i] = (gh[i] + gh[64 + i] + gh[128 + i]) * 0.3;
                }
            }
            v.push(t.elapsed().as_nanos() as f64);
        }
        v.sort_by(|x, y| x.partial_cmp(y).unwrap());
        std::hint::black_box(h);
        v[v.len() / 2]
    }

    /// Median nanoseconds of the 256x768 GRU matvec with f32 and with f16-stored weights.
    pub fn gru256_ns() -> (f64, f64) {
        let x = vec![0.3f32; 256];
        let w: Vec<f32> = (0..256 * 768)
            .map(|i| ((i % 13) as f32 - 6.0) * 0.01)
            .collect();
        let w16: Vec<u16> = w.iter().map(|&v| crate::weights::f32_to_f16(v)).collect();
        let b = vec![0.0f32; 768];
        let mut out = vec![0f32; 768];
        let mut a = Vec::new();
        let mut h = Vec::new();
        for _ in 0..1000 {
            let t = Instant::now();
            Gemm::new(&x, 1, 256, &w, 768).bias(&b).run(&mut out, 768);
            a.push(t.elapsed().as_nanos() as f64);
            let t = Instant::now();
            crate::kernels::matvec_f16w(&x, &w16, 256, 768, &b, &mut out);
            h.push(t.elapsed().as_nanos() as f64);
        }
        a.sort_by(|x, y| x.partial_cmp(y).unwrap());
        h.sort_by(|x, y| x.partial_cmp(y).unwrap());
        (a[a.len() / 2], h[h.len() / 2])
    }

    /// Median nanoseconds of sigmoid over 4096 values.
    pub fn sigmoid_ns() -> f64 {
        let mut x: Vec<f32> = (0..4096).map(|i| (i as f32 - 2048.0) * 0.003).collect();
        let mut v = Vec::new();
        for _ in 0..500 {
            let t = Instant::now();
            crate::kernels::sigmoid(&mut x);
            v.push(t.elapsed().as_nanos() as f64);
        }
        v.sort_by(|x, y| x.partial_cmp(y).unwrap());
        v[v.len() / 2]
    }

    /// Median nanoseconds of one `[m][k] x [k][n]` GEMM with bias.
    pub fn gemm_ns(m: usize, k: usize, n: usize) -> f64 {
        let a = vec![0.5f32; m * k];
        let b = vec![0.25f32; k * n];
        let bias = vec![0.1f32; n];
        let mut c = vec![0f32; m * n];
        let mut v = Vec::new();
        for _ in 0..2000 {
            let t = Instant::now();
            Gemm::new(&a, m, k, &b, n).bias(&bias).run(&mut c, n);
            v.push(t.elapsed().as_nanos() as f64);
        }
        v.sort_by(|x, y| x.partial_cmp(y).unwrap());
        v[v.len() / 2]
    }
}
