//! Filters raw I420 pictures (rows without padding, one after the other), for looking at.
//!
//! cargo run --release --example still -- <in.yuv> <width> <height> <rotation> <level 1..3> <out.yuv>
use hollow_blur::{Answer, Blur, Format, Level, Picture, PictureMut};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let n = |i: usize| a[i].parse::<usize>().unwrap();
    let (w, h, rotation) = (n(2), n(3), n(4) as u32);
    let level = [Level::Full, Level::Smaller, Level::Whole][n(5) - 1];
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let data = std::fs::read(&a[1]).unwrap();
    let mut blur = Blur::new().unwrap();
    blur.control().pin_level(Some(level));
    let (ow, oh) = blur.output_size(w, h);
    let (ocw, och) = (ow.div_ceil(2), oh.div_ceil(2));
    let mut all = Vec::new();
    for p in data.chunks_exact(w * h + 2 * cw * ch) {
        let (y, c) = p.split_at(w * h);
        let (u, v) = c.split_at(cw * ch);
        let input = Picture {
            format: Format::I420,
            width: w,
            height: h,
            rotation,
            full_range: false,
            y,
            u,
            v,
            stride_y: w,
            stride_u: cw,
            stride_v: cw,
        };
        let mut out = vec![0; ow * oh + 2 * ocw * och];
        let (y, c) = out.split_at_mut(ow * oh);
        let (u, v) = c.split_at_mut(ocw * och);
        let mut output = PictureMut {
            width: ow,
            height: oh,
            y,
            u,
            v,
            stride_y: ow,
            stride_u: ocw,
            stride_v: ocw,
        };
        match blur.process(&input, &mut output) {
            Answer::Send(shown) => println!("{ow}x{oh} {shown:?}"),
            Answer::Nothing(why) => panic!("{why:?}"),
        }
        all.extend_from_slice(&out);
    }
    std::fs::write(&a[6], all).unwrap();
}
