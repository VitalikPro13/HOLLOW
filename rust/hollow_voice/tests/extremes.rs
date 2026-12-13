//! Every setting at the ends of its range, odd JSON, and every capture rate keep the
//! chain finite and under its ceiling.

use hollow_voice::settings::Settings;
use hollow_voice::Voice;

fn noise(n: usize, seed: u32, amp: f32) -> Vec<f32> {
    let mut s = seed;
    (0..n)
        .map(|_| {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            amp * ((s >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0)
        })
        .collect()
}

fn run_all(v: &mut Voice, rate: u32, x: &[f32]) -> Vec<f32> {
    let n = rate as usize / 100;
    let mut y = Vec::new();
    for c in x.chunks_exact(n) {
        let mut f = c.to_vec();
        v.process(&mut f, rate);
        y.extend_from_slice(&f);
    }
    y
}

#[test]
fn eq_bands_at_range_ends_stay_finite() {
    for kind in ["low_shelf", "peak", "high_shelf"] {
        for hz in [20.0, 100.0, 1000.0, 10000.0, 20000.0] {
            for g in [-12.0, 12.0] {
                for q in [0.1, 10.0] {
                    let j = format!(
                        r#"{{"ns":{{"on":false}},"leveler":{{"on":false}},"upward":{{"on":false}},"comp":{{"on":false}},"limiter":{{"on":false}},"eq":{{"bands":[{{"kind":"{kind}","hz":{hz},"gain_db":{g},"q":{q}}}]}}}}"#
                    );
                    let s = Settings::from_json(&j).unwrap();
                    let mut v = Voice::new(48000, s).unwrap();
                    let y = run_all(&mut v, 48000, &noise(48000, 7, 0.3));
                    assert!(
                        y.iter().all(|v| v.is_finite() && v.abs() <= 1.0),
                        "{kind} {hz} {g} {q}"
                    );
                }
            }
        }
    }
}

#[test]
fn hot_settings_hold_the_ceiling_at_every_rate() {
    let j = r#"{"gain_db":20,"ns":{"on":false},"leveler":{"max_boost_db":24,"target_db":-6,"rate_db_s":10},
      "upward":{"threshold_db":-10,"ratio":0.3,"knee_db":0,"attack_ms":1,"floor_db":-90},
      "comp":{"ratio":1,"makeup_db":24},"limiter":{"ceiling_db":0,"release_ms":10},"unknown":{"x":[1,2]}}"#;
    let s = Settings::from_json(j).unwrap();
    for rate in [8000u32, 16000, 24000, 32000, 44100, 48000] {
        let mut v = Voice::new(rate, s.clone()).unwrap();
        let y = run_all(&mut v, rate, &noise(rate as usize * 2, 3, 3.9));
        let pk = y.iter().fold(0f32, |m, v| m.max(v.abs()));
        assert!(
            pk <= 1.0 + 1e-6 && y.iter().all(|v| v.is_finite()),
            "{rate}: {pk}"
        );
    }
}

#[test]
fn odd_json_never_panics() {
    for j in [
        r#"{"eq":{"bands":[{"kind":"peak","hz":1e39,"q":-1e39,"gain_db":1e39}]}}"#,
        r#"{"hpf":{"hz":-5}}"#,
        r#"{"upward":{"floor_db":null},"comp":{"makeup_db":null}}"#,
        r#"{"ns":{"engine":42,"strength":-3}}"#,
        r#"{"eq":{"bands":[{},{},{},{},{},{},{},{},{},{},{}]}}"#,
        &format!("{}{}", "[".repeat(200), "]".repeat(200)),
        r#"{"v":999,"preset":"x"}"#,
        "",
        "null",
    ] {
        let _ = Settings::from_json(j);
    }
}
