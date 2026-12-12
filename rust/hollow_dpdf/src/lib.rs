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
    pub fn new(weights: &Weights) -> Result<Arc<Self>, WeightsError> {
        Ok(Arc::new(Model(model::Model::new(weights)?)))
    }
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
        model::process_spec(&self.model.0, &mut self.state, &mut self.scratch, &self.spec, &mut self.spec_out);
        for (i, c) in self.spec_c.iter_mut().enumerate() {
            *c = fft::C { re: self.spec_out[2 * i], im: self.spec_out[2 * i + 1] };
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
