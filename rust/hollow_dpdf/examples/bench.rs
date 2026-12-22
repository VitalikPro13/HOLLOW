//! Per-10 ms-frame cost of `process_frame` on one thread.
//!
//! cargo run --release --example bench -- <weights.bin> [<audio.f32>] [frames]
//! (`--features profile` adds a per-stage breakdown).
use hollow_dpdf::{Denoiser, Model, Weights, HOP};
use std::time::Instant;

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
    let audio: Vec<f32> = match a.get(2) {
        Some(p) => std::fs::read(p)
            .unwrap()
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect(),
        None => {
            let mut s = 1u32;
            (0..48000 * 10)
                .map(|_| {
                    s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                    ((s >> 8) as f32 / 16777216.0 - 0.5) * 0.1
                })
                .collect()
        }
    };
    let frames: usize = a.get(3).map(|v| v.parse().unwrap()).unwrap_or(3000);
    let mut d = Denoiser::new(model);
    let mut out = [0f32; HOP];
    let hops = audio.len() / HOP;
    let mut v = Vec::with_capacity(frames);
    for k in 0..frames + 200 {
        let inp: &[f32; HOP] = audio[(k % hops) * HOP..(k % hops + 1) * HOP]
            .try_into()
            .unwrap();
        let t = Instant::now();
        d.process_frame(inp, &mut out);
        if k >= 200 {
            v.push(t.elapsed().as_secs_f64() * 1e3);
        }
        #[cfg(feature = "profile")]
        if k == 199 {
            hollow_dpdf::prof::take();
        }
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let med = v[v.len() / 2];
    println!(
        "hollow_dpdf ({}, {}): per 10 ms frame median {med:.3} ms p99 {:.3} max {:.3} | {:.1}% of one core",
        if w.is_half() { "f16" } else { "f32" },
        hollow_dpdf::__bench::simd(),
        v[(v.len() as f64 * 0.99) as usize],
        v.last().unwrap(),
        med * 10.0
    );
    #[cfg(feature = "profile")]
    {
        let p = hollow_dpdf::prof::take();
        let tot: f64 = p[..8].iter().sum();
        for (n, t) in hollow_dpdf::prof::NAMES.iter().zip(p) {
            println!(
                "  {n:>14}: {:.3} ms/frame ({:.1}%)",
                t * 1e3 / frames as f64,
                100.0 * t / tot
            );
        }
    }
}
