//! Golden vectors from ONNX Runtime and dpdfnet.StreamEnhancer (tools/make_golden.py).
//! Needs the weight files from tools/convert_weights.py in weights/ (or $HOLLOW_DPDF_WEIGHTS).

use hollow_dpdf::{Denoiser, Model, Precision, Weights, HOP, SPEC_LEN, STATE_LEN};
use std::sync::Arc;

fn data(name: &str) -> Vec<f32> {
    let p = format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"));
    let b = std::fs::read(&p).unwrap_or_else(|e| panic!("{p}: {e}"));
    b.chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

fn model(kind: &str) -> Arc<Model> {
    Model::new(&weights(kind)).unwrap()
}

fn weights(kind: &str) -> Weights {
    let dir = std::env::var("HOLLOW_DPDF_WEIGHTS")
        .unwrap_or_else(|_| format!("{}/weights", env!("CARGO_MANIFEST_DIR")));
    let p = format!("{dir}/dpdfnet2_48khz_hr_{kind}.bin");
    let b = std::fs::read(&p)
        .unwrap_or_else(|e| panic!("{p}: {e}; run tools/convert_weights.py first"));
    Weights::parse(&b).unwrap()
}

fn snr(reference: &[f32], test: &[f32]) -> f64 {
    assert_eq!(reference.len(), test.len());
    let (mut p, mut e) = (0f64, 0f64);
    for (r, t) in reference.iter().zip(test) {
        p += (*r as f64).powi(2);
        e += (*r as f64 - *t as f64).powi(2);
    }
    10.0 * (p / e.max(1e-300)).log10()
}

fn run_graph(m: Arc<Model>) -> f64 {
    let spec = data("golden_spec.f32");
    let want = data("golden_spece.f32");
    let mut d = Denoiser::new(m);
    let mut got = vec![0f32; spec.len()];
    for (i, o) in spec
        .chunks_exact(SPEC_LEN)
        .zip(got.chunks_exact_mut(SPEC_LEN))
    {
        d.process_spec(i.try_into().unwrap(), o.try_into().unwrap());
    }
    snr(&want, &got)
}

fn run_stream(m: Arc<Model>) -> f64 {
    let x = data("golden_in.f32");
    let want = data("golden_out.f32");
    let mut d = Denoiser::new(m);
    let mut y = Vec::new();
    let mut out = [0f32; HOP];
    for chunk in x.chunks(HOP).chain(std::iter::once(&[0f32; HOP][..])) {
        let mut inp = [0f32; HOP];
        inp[..chunk.len()].copy_from_slice(chunk);
        d.process_frame(&inp, &mut out);
        y.extend_from_slice(&out);
    }
    snr(&want, &y[HOP..HOP + want.len()])
}

#[test]
fn graph_matches_onnx_runtime() {
    let s = run_graph(model("f32"));
    assert!(s >= 80.0, "spec_e snr {s:.2} dB");
}

#[test]
fn stream_matches_stream_enhancer() {
    let s = run_stream(model("f32"));
    assert!(s >= 60.0, "audio snr {s:.2} dB");
}

#[test]
fn half_weights_stay_close() {
    let g = run_graph(model("f16"));
    let s = run_stream(model("f16"));
    assert!(
        g >= 30.0 && s >= 30.0,
        "f16: spec_e {g:.2} dB, audio {s:.2} dB"
    );
}

/// The fp16 GEMMs really run in fp16 where the CPU has it (the f16 copy of each GEMM's
/// input lives in the denoiser's own scratch): with only the convolution GEMMs in fp16
/// (mask 1 = `HALF_CONV`), the output is not the f32 path's.
#[test]
fn fp16_math_takes_the_fp16_path() {
    if !Model::has_fp16_math() {
        return;
    }
    let w = weights("f16");
    let mut a = Denoiser::new(Model::new(&w).unwrap());
    let mut b = Denoiser::new(Model::with_half_mask(&w, 1).unwrap());
    let (mut ya, mut yb) = ([0f32; HOP], [0f32; HOP]);
    let mut diff = 0f32;
    for f in 0..20 {
        let x: [f32; HOP] = std::array::from_fn(|i| {
            let n = (f * HOP + i) as f32;
            0.2 * (n * 0.023).sin() + 0.05 * (n * 12.9898).sin().fract()
        });
        a.process_frame(&x, &mut ya);
        b.process_frame(&x, &mut yb);
        assert!(yb.iter().all(|v| v.is_finite()));
        diff = ya
            .iter()
            .zip(&yb)
            .fold(diff, |m, (p, q)| m.max((p - q).abs()));
    }
    assert!(diff > 0.0, "the fp16 GEMMs ran in f32");
}

#[test]
fn fp16_math_stays_close() {
    let m = Model::with_precision(&weights("f16"), Precision::F16Math).unwrap();
    let g = run_graph(m.clone());
    let s = run_stream(m);
    assert!(
        g >= 30.0 && s >= 30.0,
        "fp16 math: spec_e {g:.2} dB, audio {s:.2} dB"
    );
}

#[test]
fn state_round_trips_through_the_onnx_layout() {
    let m = model("f32");
    let spec = data("golden_spec.f32");
    let frames: Vec<&[f32; SPEC_LEN]> = spec
        .chunks_exact(SPEC_LEN)
        .map(|c| c.try_into().unwrap())
        .collect();
    let mut a = Denoiser::new(m.clone());
    let mut o = [0f32; SPEC_LEN];
    for f in &frames[..12] {
        a.process_spec(f, &mut o);
    }
    let mut flat = Box::new([0f32; STATE_LEN]);
    a.export_state(&mut flat);
    let mut b = Denoiser::new(m.clone());
    b.import_state(&flat);
    let mut again = Box::new([0f32; STATE_LEN]);
    b.export_state(&mut again);
    assert!(flat
        .iter()
        .zip(again.iter())
        .all(|(x, y)| x.to_bits() == y.to_bits()));
    let mut ob = [0f32; SPEC_LEN];
    for f in &frames[12..] {
        a.process_spec(f, &mut o);
        b.process_spec(f, &mut ob);
        assert_eq!(o, ob);
    }
}

#[test]
fn reset_equals_a_fresh_denoiser() {
    let m = model("f32");
    let x = data("golden_in.f32");
    let mut used = Denoiser::new(m.clone());
    let mut out = [0f32; HOP];
    for c in x.chunks_exact(HOP).take(10) {
        used.process_frame(c.try_into().unwrap(), &mut out);
    }
    used.reset();
    let mut fresh = Denoiser::new(m);
    let mut out2 = [0f32; HOP];
    for c in x.chunks_exact(HOP) {
        used.process_frame(c.try_into().unwrap(), &mut out);
        fresh.process_frame(c.try_into().unwrap(), &mut out2);
        assert_eq!(out, out2);
    }
}
