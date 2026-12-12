//! Denoises raw f32 mono 48 kHz audio through `process_frame` and writes it aligned to the
//! input (the stream's latency removed, same length), for listening and offline comparison.
//!
//! cargo run --release --example render -- <weights.bin> <in.f32> <out.f32>
use hollow_dpdf::{Denoiser, Model, Weights, HOP, LATENCY_SAMPLES};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let w = Weights::parse(&std::fs::read(&a[1]).unwrap()).unwrap();
    // HOLLOW_DPDF_HALF=<mask> picks fp16 layer groups (7 = Precision::F16Math).
    let model = match std::env::var("HOLLOW_DPDF_HALF")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        Some(mask) => Model::with_half_mask(&w, mask).unwrap(),
        None => Model::new(&w).unwrap(),
    };
    let mut d = Denoiser::new(model);
    let x: Vec<f32> = std::fs::read(&a[2])
        .unwrap()
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let hops = (x.len() + LATENCY_SAMPLES).div_ceil(HOP);
    let mut y = Vec::with_capacity(hops * HOP);
    let mut out = [0f32; HOP];
    for k in 0..hops {
        let mut inp = [0f32; HOP];
        let s = (k * HOP).min(x.len());
        let e = ((k + 1) * HOP).min(x.len());
        inp[..e - s].copy_from_slice(&x[s..e]);
        d.process_frame(&inp, &mut out);
        y.extend_from_slice(&out);
    }
    let aligned = &y[LATENCY_SAMPLES..LATENCY_SAMPLES + x.len()];
    std::fs::write(
        &a[3],
        aligned
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<u8>>(),
    )
    .unwrap();
}
