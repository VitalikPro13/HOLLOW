//! Offline render through the production chain, for the evaluation rig and listening.
//!
//! voice_render --in a.wav --out b.wav [--settings s.json] [--csv frames.csv] [--no-align]
//!
//! Any channel count in (downmixed to mono), any rate the chain takes (8, 16, 24, 32,
//! 44.1, 48 kHz). The output is float WAV at the input rate, the same length as the
//! input, shifted back by the chain's own delay unless `--no-align`. `--csv` writes one
//! row of stats per 10 ms frame.
use std::io::Write;

use hollow_voice::settings::Settings;
use hollow_voice::{frame_len, Voice};

fn usage() -> ! {
    eprintln!(
        "usage: voice_render --in a.wav --out b.wav [--settings s.json] [--csv frames.csv] [--no-align]"
    );
    std::process::exit(2)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut inp, mut out, mut set, mut csv, mut align) = (None, None, None, None, true);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--in" => inp = args.next(),
            "--out" => out = args.next(),
            "--settings" => set = args.next(),
            "--csv" => csv = args.next(),
            "--no-align" => align = false,
            _ => usage(),
        }
    }
    let (Some(inp), Some(out)) = (inp, out) else {
        usage()
    };
    if let Err(e) = run(&inp, &out, set.as_deref(), csv.as_deref(), align) {
        eprintln!("voice_render: {e}");
        std::process::exit(1);
    }
}

fn run(
    inp: &str,
    out: &str,
    set: Option<&str>,
    csv: Option<&str>,
    align: bool,
) -> Result<(), String> {
    let mut r = hound::WavReader::open(inp).map_err(|e| format!("{inp}: {e}"))?;
    let spec = r.spec();
    let ch = spec.channels.max(1) as usize;
    let rate = spec.sample_rate;
    let len = frame_len(rate).ok_or(format!("{inp}: rate {rate} is not one the chain takes"))?;
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().collect::<Result<_, _>>(),
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1u64 << (spec.bits_per_sample - 1)) as f32;
            r.samples::<i32>()
                .map(|s| s.map(|v| v as f32 * scale))
                .collect::<Result<_, _>>()
        }
    }
    .map_err(|e| format!("{inp}: {e}"))?;
    let mono: Vec<f32> = samples
        .chunks(ch)
        .map(|c| c.iter().sum::<f32>() / ch as f32)
        .collect();

    let settings = match set {
        Some(p) => {
            let j = std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"))?;
            Settings::from_json(&j).map_err(|e| format!("{p}: {e}"))?
        }
        None => Settings::default(),
    };
    let mut voice = Voice::new(rate, settings)?;
    voice.set_offline(true);
    // The delay as the chain starts (engine chosen); an automatic fallback mid-file
    // would move it, and the stats show when.
    let delay = if align {
        (voice.delay_ms() as f64 * rate as f64 / 1000.0).round() as usize
    } else {
        0
    };
    let mut w = csv
        .map(|p| std::fs::File::create(p).map(std::io::BufWriter::new))
        .transpose()
        .map_err(|e| format!("csv: {e}"))?;
    if let Some(w) = &mut w {
        writeln!(
            w,
            "frame,engine,fallback,ns_ms,vad,input_db,output_db,leveler_db,upward_db,comp_gr_db,limiter_gr_db,deess_gr_db,delay_ms"
        )
        .map_err(|e| e.to_string())?;
    }
    let total = mono.len() + delay;
    let mut y = Vec::with_capacity(total.div_ceil(len) * len);
    let mut frame = vec![0f32; len];
    let mut pos = 0;
    while pos < total {
        frame.fill(0.0);
        let end = (pos + len).min(mono.len());
        if pos < end {
            frame[..end - pos].copy_from_slice(&mono[pos..end]);
        }
        voice.process(&mut frame, rate);
        y.extend_from_slice(&frame);
        if let Some(w) = &mut w {
            let s = voice.last_stats();
            writeln!(
                w,
                "{},{},{},{:.3},{:.3},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2}",
                s.frames,
                s.engine,
                s.fallback,
                s.ns_ms_ema,
                s.vad,
                s.input_db,
                s.output_db,
                s.leveler_db,
                s.upward_db,
                s.comp_gr_db,
                s.limiter_gr_db,
                s.deess_gr_db,
                s.delay_ms
            )
            .map_err(|e| e.to_string())?;
        }
        pos += len;
    }
    let spec_out = hound::WavSpec {
        channels: 1,
        sample_rate: rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut wr = hound::WavWriter::create(out, spec_out).map_err(|e| format!("{out}: {e}"))?;
    for v in &y[delay..delay + mono.len()] {
        wr.write_sample(*v).map_err(|e| e.to_string())?;
    }
    wr.finalize().map_err(|e| e.to_string())?;
    let s = voice.last_stats();
    if s.fallback != 0 {
        eprintln!(
            "voice_render: {inp}: noise suppression fell back (engine {}, fallback {})",
            s.engine, s.fallback
        );
    }
    Ok(())
}
