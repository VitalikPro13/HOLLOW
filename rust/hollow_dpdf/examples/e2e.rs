//! End-to-end parity: `process_frame` over whole takes vs `dpdfnet.StreamEnhancer`
//! (files from `tools/make_reference.py e2e`).
//!
//! cargo run --release --example e2e -- <weights.bin> <ref_dir> <stem> [<stem> ...]
use hollow_dpdf::{Denoiser, Model, Weights, HOP};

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
    10.0 * (p / e).log10()
}

/// Lag of `y` behind `x` that maximises their correlation, searched over 0..max.
fn best_lag(x: &[f32], y: &[f32], max: usize) -> usize {
    let n = x.len().min(y.len()).saturating_sub(max).min(48000 * 4);
    (0..max)
        .max_by(|&a, &b| {
            let c = |l: usize| -> f64 { (0..n).map(|i| x[i] as f64 * y[i + l] as f64).sum() };
            c(a).partial_cmp(&c(b)).unwrap()
        })
        .unwrap()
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
    for stem in &a[3..] {
        let x = read_f32(&format!("{}/{stem}_in.f32", a[2]));
        let r = read_f32(&format!("{}/{stem}_out.f32", a[2]));
        let mut d = Denoiser::new(model.clone());
        let mut y = vec![0f32; x.len().div_ceil(HOP) * HOP + HOP];
        let mut inp = [0f32; HOP];
        let mut out = [0f32; HOP];
        for (k, chunk) in y.chunks_exact_mut(HOP).enumerate() {
            inp.fill(0.0);
            let s = (k * HOP).min(x.len());
            let e = ((k + 1) * HOP).min(x.len());
            inp[..e - s].copy_from_slice(&x[s..e]);
            d.process_frame(&inp, &mut out);
            chunk.copy_from_slice(&out);
        }
        let lag = best_lag(&r, &y, 2 * HOP);
        let n = r.len().min(y.len() - HOP);
        println!(
            "{stem}: {} samples, best alignment lag {lag} (expected {HOP}), snr vs StreamEnhancer {:.2} dB, package output lags input by {} samples",
            x.len(),
            snr(&r[..n], &y[HOP..HOP + n]),
            best_lag(&x, &r, 6 * HOP)
        );
    }
}
