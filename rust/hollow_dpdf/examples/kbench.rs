//! Kernel timings on this machine (10th percentile or median, see `__bench`).
use hollow_dpdf::__bench::*;
fn main() {
    println!(
        "gru64_step f32: {:.1} ns, fp16 matvec: {:.1} ns",
        gru64_ns_h(false) / 100.0,
        gru64_ns_h(true) / 100.0
    );
    let (a, h) = gru256_ns();
    println!("gru256 matvec: f32 {a:.0} ns, f16 weights {h:.0} ns");
    for (m, k, n) in [
        (40, 64, 384),
        (40, 128, 64),
        (40, 64, 192),
        (480, 64, 64),
        (160, 64, 64),
    ] {
        let f = gemm_ns(m, k, n);
        let h = gemm_ns_h(m, k, n);
        let macs = (m * k * n) as f64;
        println!("m {m:>3} k {k:>3} n {n:>3}: f32 {f:7.0} ns {:5.1} GMAC/s | fp16 {h:7.0} ns {:5.1} GMAC/s", macs / f, macs / h);
    }
}
