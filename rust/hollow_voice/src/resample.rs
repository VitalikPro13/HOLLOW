//! Rate adaptation between a capture rate and the chain's 48 kHz, one 10 ms frame at a
//! time: a rational polyphase resampler (Kaiser-windowed sinc). Every supported rate is a
//! multiple of 100, so a frame always maps to exactly 480 samples and back, and the
//! phase pattern repeats each frame. Filters are built once per process (`OnceLock`);
//! a stream holds only its history.

use std::f64::consts::PI;
use std::sync::OnceLock;

/// Capture rates the chain takes (seam 2).
pub const RATES: [u32; 6] = [8000, 16000, 24000, 32000, 44100, 48000];
pub const CHAIN_RATE: u32 = 48000;
/// Most input samples one frame can hold (48 kHz).
pub const MAX_FRAME: usize = 480;

/// Taps per zero crossing of the narrower side, and the Kaiser beta (about -80 dB).
const SPAN: usize = 48;
const BETA: f64 = 7.86;

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, h) = (1.0, 1.0, x / 2.0);
    for k in 1..60 {
        term *= (h / k as f64) * (h / k as f64);
        sum += term;
        if term < 1e-18 * sum {
            break;
        }
    }
    sum
}

/// One direction `from -> to`: up by `l`, down by `m`, prototype at `l * from`.
pub struct Filter {
    l: usize,
    m: usize,
    /// Taps per output sample (the prototype length is `taps * l`).
    taps: usize,
    /// Polyphase table: phase p holds taps h[p + j*l] * l for j in 0..taps.
    poly: Vec<f32>,
    pub in_len: usize,
    pub out_len: usize,
    /// Group delay in seconds.
    pub delay_s: f64,
}

impl Filter {
    fn new(from: u32, to: u32) -> Filter {
        let g = gcd(from as u64, to as u64);
        let (l, m) = ((to as u64 / g) as usize, (from as u64 / g) as usize);
        let high = from as f64 * l as f64;
        let narrow = from.min(to) as f64;
        // Prototype length so the narrower rate sees SPAN taps; the transition band
        // ends at its Nyquist, so nothing folds back above the -80 dB stopband.
        let taps = SPAN * l.max(m) / l + 1;
        let n = taps * l;
        let df = (80.0 - 8.0) / (14.36 * (n as f64 / high)); // Kaiser transition width, Hz
        let fc = (narrow / 2.0 - df / 2.0).max(narrow * 0.25);
        let mid = (n - 1) as f64 / 2.0;
        let i0b = bessel_i0(BETA);
        let mut h = vec![0f64; n];
        for (k, v) in h.iter_mut().enumerate() {
            let t = k as f64 - mid;
            let x = 2.0 * fc / high * t;
            let sinc = if x == 0.0 {
                1.0
            } else {
                (PI * x).sin() / (PI * x)
            };
            let r = t / mid;
            *v = 2.0 * fc / high * sinc * bessel_i0(BETA * (1.0 - r * r).max(0.0).sqrt()) / i0b;
        }
        let sum: f64 = h.iter().sum();
        let mut poly = vec![0f32; n];
        for p in 0..l {
            for j in 0..taps {
                // Unit DC gain through each phase: the prototype sums to 1 over all n
                // taps, and each output sees one phase of l, hence the factor l.
                poly[p * taps + j] = (h[p + j * l] / sum * l as f64) as f32;
            }
        }
        Filter {
            l,
            m,
            taps,
            poly,
            in_len: from as usize / 100,
            out_len: to as usize / 100,
            delay_s: mid / high,
        }
    }

    /// History samples a stream must keep.
    pub fn hist(&self) -> usize {
        self.taps
    }
}

/// Both directions for one capture rate.
pub struct Pair {
    pub up: Filter,
    pub down: Filter,
}

impl Pair {
    /// Round-trip delay in milliseconds.
    pub fn delay_ms(&self) -> f32 {
        ((self.up.delay_s + self.down.delay_s) * 1000.0) as f32
    }
}

/// The shared filters for a rate other than 48 kHz.
pub fn pair(rate: u32) -> Option<&'static Pair> {
    static PAIRS: [OnceLock<Pair>; 5] = [
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
    ];
    let i = RATES[..5].iter().position(|&r| r == rate)?;
    Some(PAIRS[i].get_or_init(|| Pair {
        up: Filter::new(rate, CHAIN_RATE),
        down: Filter::new(CHAIN_RATE, rate),
    }))
}

/// One stream's history for one direction: `buf` holds the last `hist` inputs followed
/// by the frame being converted.
pub struct Stream {
    buf: Vec<f32>,
    hist: usize,
}

impl Stream {
    /// Sized for the largest filter of any rate, so a rate change never allocates.
    pub fn new() -> Stream {
        let hist = RATES[..5]
            .iter()
            .filter_map(|&r| pair(r))
            .map(|p| p.up.hist().max(p.down.hist()))
            .max()
            .unwrap_or(0);
        Stream {
            buf: vec![0.0; hist + MAX_FRAME],
            hist,
        }
    }

    pub fn reset(&mut self) {
        self.buf.fill(0.0);
    }

    /// Converts one frame: `input.len() == f.in_len`, `output.len() == f.out_len`.
    pub fn run(&mut self, f: &Filter, input: &[f32], output: &mut [f32]) {
        debug_assert!(input.len() == f.in_len && output.len() == f.out_len);
        let base = self.hist; // buf[base + i] = input[i]; history sits below base
        self.buf[base..base + f.in_len].copy_from_slice(input);
        for (k, o) in output.iter_mut().enumerate() {
            // Output k sits at high-rate time k*m; the newest input it uses is i.
            let t = k * f.m;
            let (i, p) = (t / f.l, t % f.l);
            let row = &f.poly[p * f.taps..(p + 1) * f.taps];
            let mut acc = 0f32;
            let newest = base + i;
            for (j, &c) in row.iter().enumerate() {
                acc += c * self.buf[newest - j];
            }
            *o = acc;
        }
        // Keep the last `hist` inputs for the next frame.
        self.buf.copy_within(f.in_len..f.in_len + base, 0);
    }
}

impl Default for Stream {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, hz: f64, n: usize, off: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (0.5 * (2.0 * PI * hz * (i + off) as f64 / rate as f64).sin()) as f32)
            .collect()
    }

    fn rms(x: &[f32]) -> f64 {
        (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    /// A 1 kHz tone survives the round trip at every rate at unit gain and nearly clean.
    #[test]
    fn round_trip_keeps_a_tone_at_every_rate() {
        for &rate in &RATES[..5] {
            let p = pair(rate).unwrap();
            let (mut up, mut down) = (Stream::new(), Stream::new());
            let n_in = p.up.in_len;
            let frames = 60;
            let x = tone(rate, 1000.0, n_in * frames, 0);
            let _ = x.len();
            let mut y = Vec::new();
            let mut mid = vec![0f32; 480];
            let mut out = vec![0f32; n_in];
            for c in x.chunks(n_in) {
                up.run(&p.up, c, &mut mid);
                down.run(&p.down, &mid, &mut out);
                y.extend_from_slice(&out);
            }
            // Least-squares fit of the 1 kHz tone (any phase): what is left over is
            // the resampler's own noise and distortion.
            let b = &y[n_in * 10..n_in * 50];
            let (mut sc, mut cc) = (0f64, 0f64);
            for (i, v) in b.iter().enumerate() {
                let w = 2.0 * PI * 1000.0 * (i + n_in * 10) as f64 / rate as f64;
                sc += *v as f64 * w.sin();
                cc += *v as f64 * w.cos();
            }
            let (a_s, a_c) = (2.0 * sc / b.len() as f64, 2.0 * cc / b.len() as f64);
            let amp = (a_s * a_s + a_c * a_c).sqrt();
            assert!(
                (amp / 0.5 - 1.0).abs() < 0.01,
                "rate {rate}: gain {}",
                amp / 0.5
            );
            let err: Vec<f32> = b
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let w = 2.0 * PI * 1000.0 * (i + n_in * 10) as f64 / rate as f64;
                    v - (a_s * w.sin() + a_c * w.cos()) as f32
                })
                .collect();
            let snr = 20.0 * (amp / 2f64.sqrt() / rms(&err)).log10();
            assert!(snr > 70.0, "rate {rate}: residual snr {snr:.1} dB");
        }
    }

    /// Upsampling makes no image: a tone near the capture Nyquist leaves nothing
    /// above that Nyquist at 48 kHz.
    #[test]
    fn upsampling_rejects_images() {
        let rate = 16000;
        let p = pair(rate).unwrap();
        let mut up = Stream::new();
        let x = tone(rate, 3000.0, 160 * 100, 0);
        let mut y = Vec::new();
        let mut mid = vec![0f32; 480];
        for c in x.chunks(160) {
            up.run(&p.up, c, &mut mid);
            y.extend_from_slice(&mid);
        }
        // The first image of 3 kHz at 16 kHz is 13 kHz: measure it by a DFT bin.
        let seg = &y[4800..4800 + 9600];
        let bin = |hz: f64| {
            let (mut re, mut im) = (0f64, 0f64);
            for (i, v) in seg.iter().enumerate() {
                let w = 2.0 * PI * hz * i as f64 / 48000.0;
                re += *v as f64 * w.cos();
                im += *v as f64 * w.sin();
            }
            (re * re + im * im).sqrt()
        };
        let img = 20.0 * (bin(13000.0) / bin(3000.0)).log10();
        assert!(img < -70.0, "image at {img:.1} dB");
    }
}
