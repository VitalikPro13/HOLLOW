//! Graph-level parity against ONNX Runtime (files from `tools/make_reference.py graph`).
//!
//! cargo run --release --example parity -- <weights.bin> <ref_dir> <name>
use hollow_dpdf::{Denoiser, Model, Weights, SPEC_LEN, STATE_LEN};

fn read_f32(path: &str) -> Vec<f32> {
    let b = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    b.chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

fn snr(reference: &[f32], test: &[f32]) -> f64 {
    let (mut p, mut e) = (0f64, 0f64);
    for (r, t) in reference.iter().zip(test) {
        p += (*r as f64).powi(2);
        e += (*r as f64 - *t as f64).powi(2);
    }
    if e == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (p / e).log10()
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let w = Weights::parse(&std::fs::read(&a[1]).unwrap()).unwrap();
    // HOLLOW_DPDF_HALF=<mask> overrides the fp16 layer groups (model::HALF_*) for experiments.
    let model = match std::env::var("HOLLOW_DPDF_HALF")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        Some(mask) => Model::with_half_mask(&w, mask).unwrap(),
        None => Model::new(&w).unwrap(),
    };
    let spec = read_f32(&format!("{}/{}_spec.f32", a[2], a[3]));
    let spece = read_f32(&format!("{}/{}_spece.f32", a[2], a[3]));
    let states = read_f32(&format!("{}/{}_states.f32", a[2], a[3]));
    let frames = (spec.len() / SPEC_LEN).min(
        std::env::var("HOLLOW_PARITY_FRAMES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(usize::MAX),
    );
    let mut d = Denoiser::new(model.clone());
    let mut out = vec![0f32; spec.len()];
    let mut st = Box::new([0f32; STATE_LEN]);
    let mut snap = 0;
    let mut worst = (f64::INFINITY, 0);
    println!(
        "frames {frames}, weights {}",
        if w.is_half() { "f16" } else { "f32" }
    );
    for t in 0..frames {
        let i: &[f32; SPEC_LEN] = spec[t * SPEC_LEN..(t + 1) * SPEC_LEN].try_into().unwrap();
        let o: &mut [f32; SPEC_LEN] = (&mut out[t * SPEC_LEN..(t + 1) * SPEC_LEN])
            .try_into()
            .unwrap();
        d.process_spec(i, o);
        let r = &spece[t * SPEC_LEN..(t + 1) * SPEC_LEN];
        let e: f64 = r.iter().map(|v| (*v as f64).powi(2)).sum();
        if e > 1e-6 {
            let s = snr(r, o);
            if s < worst.0 {
                worst = (s, t);
            }
        }
        if (t + 1) % 1000 == 0 || t == frames - 1 {
            d.export_state(&mut st);
            let refst = &states[snap * STATE_LEN..(snap + 1) * STATE_LEN];
            let maxd = refst
                .iter()
                .zip(st.iter())
                .map(|(a, b)| (a - b).abs())
                .fold(0f32, f32::max);
            println!(
                "frame {:>6}: spec_e snr (last 1000) {:7.2} dB | state snr {:7.2} dB, max abs diff {:.3e}",
                t + 1,
                snr(&spece[(t + 1).saturating_sub(1000) * SPEC_LEN..(t + 1) * SPEC_LEN], &out[(t + 1).saturating_sub(1000) * SPEC_LEN..(t + 1) * SPEC_LEN]),
                snr(refst, &st[..]),
                maxd
            );
            snap += 1;
        }
    }
    let n = frames * SPEC_LEN;
    println!("overall spec_e snr {:.2} dB over {frames} frames; worst frame {} at {:.2} dB; max |f16 acc| {:.1}", snr(&spece[..n], &out[..n]), worst.1, worst.0, hollow_dpdf::half_max());

    // One step from ONNX's own state isolates a single frame's error from accumulated drift.
    let mut one = Denoiser::new(model);
    let s0: &[f32; STATE_LEN] = states[..STATE_LEN].try_into().unwrap();
    one.import_state(s0);
    let i: &[f32; SPEC_LEN] = spec[1000 * SPEC_LEN..1001 * SPEC_LEN].try_into().unwrap();
    let mut o = [0f32; SPEC_LEN];
    one.process_spec(i, &mut o);
    println!(
        "single step from ONNX state at frame 1000: snr {:.2} dB",
        snr(&spece[1000 * SPEC_LEN..1001 * SPEC_LEN], &o)
    );
}
