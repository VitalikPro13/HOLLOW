//! Time per picture on one thread.
//!
//! cargo run --release --example bench -- [pictures per size] [plain]
use hollow_blur::{
    set_plain, simd_name, Answer, Blur, Format, Level, Model, Picture, PictureMut, Shape, STAGES,
};
use std::time::Instant;

/// A smooth head and shoulders on noise: the time does not depend on what is seen.
fn camera(w: usize, h: usize) -> [Vec<u8>; 3] {
    let mut s = 1u32;
    let y = (0..w * h)
        .map(|i| {
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let (x, y) = (i % w, i / w);
            let near = x.abs_diff(w / 2) * 3 < w.min(h) && y * 5 > h;
            (if near { 150 } else { 90 }) + (s >> 27) as u8
        })
        .collect();
    let c = |v| vec![v; w.div_ceil(2) * h.div_ceil(2)];
    [y, c(118), c(140)]
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let n: usize = a.get(1).map_or(300, |v| v.parse().unwrap());
    set_plain(a.iter().any(|v| v == "plain"));
    println!("kernels: {}", simd_name());
    for shape in [Shape::Wide, Shape::Square] {
        let mut m = Model::load(shape).unwrap();
        let (w, h) = shape.size();
        let (x, mut y) = (vec![0.4; w * h * 3], vec![0.0; w * h]);
        let mut t: Vec<f64> = (0..n)
            .map(|_| {
                let t = Instant::now();
                m.run(&x, &mut y);
                t.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        t.sort_by(f64::total_cmp);
        println!(
            "model {shape:?}: median {:.2} ms, p95 {:.2}",
            t[n / 2],
            t[n * 95 / 100]
        );
    }
    for (w, h) in [(1920, 1080), (1280, 720), (720, 1280), (640, 480)] {
        for level in [Level::Full, Level::Smaller, Level::Whole] {
            let [y, u, v] = camera(w, h);
            let mut blur = Blur::new().unwrap();
            let ctl = blur.control();
            ctl.pin_level(Some(level));
            let (ow, oh) = blur.output_size(w, h);
            let ocw = ow.div_ceil(2);
            let mut out = [
                vec![0; ow * oh],
                vec![0; ocw * oh.div_ceil(2)],
                vec![0; ocw * oh.div_ceil(2)],
            ];
            let mut t = Vec::with_capacity(n);
            for k in 0..n + 20 {
                let input = Picture {
                    format: Format::I420,
                    width: w,
                    height: h,
                    rotation: 0,
                    full_range: false,
                    y: &y,
                    u: &u,
                    v: &v,
                    stride_y: w,
                    stride_u: w.div_ceil(2),
                    stride_v: w.div_ceil(2),
                };
                let [oy, ou, ov] = &mut out;
                let mut output = PictureMut {
                    width: ow,
                    height: oh,
                    y: oy,
                    u: ou,
                    v: ov,
                    stride_y: ow,
                    stride_u: ocw,
                    stride_v: ocw,
                };
                let start = Instant::now();
                assert!(matches!(blur.process(&input, &mut output), Answer::Send(_)));
                if k >= 20 {
                    t.push(start.elapsed().as_secs_f64() * 1e3);
                }
            }
            t.sort_by(f64::total_cmp);
            let stages: Vec<String> = STAGES
                .iter()
                .zip(ctl.stats().ms_stage)
                .map(|(n, v)| format!("{n} {v:.2}"))
                .collect();
            println!(
                "{w}x{h} {level:?}: median {:.2} ms, p95 {:.2}, max {:.2} | {}",
                t[n / 2],
                t[n * 95 / 100],
                t[n - 1],
                stages.join(", ")
            );
        }
    }
}
