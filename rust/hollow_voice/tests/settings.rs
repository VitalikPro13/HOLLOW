//! Seam 1: the shared vector file pins Rust's parse + clamp to Dart's model.

use hollow_voice::settings::Settings;
use serde_json::Value;

fn vectors() -> Value {
    let p = format!("{}/tests/settings_vectors.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap()
}

/// Equal as JSON, numbers within f32 precision.
fn same(a: &Value, b: &Value, path: &str) -> Result<(), String> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            if (x - y).abs() <= 1e-5 * x.abs().max(1.0) {
                Ok(())
            } else {
                Err(format!("{path}: {x} != {y}"))
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            if x.len() != y.len() {
                return Err(format!("{path}: keys {:?} vs {:?}", x.keys(), y.keys()));
            }
            for (k, v) in x {
                same(
                    v,
                    y.get(k).ok_or(format!("{path}.{k} missing"))?,
                    &format!("{path}.{k}"),
                )?;
            }
            Ok(())
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                return Err(format!("{path}: {} items vs {}", x.len(), y.len()));
            }
            for (i, (u, v)) in x.iter().zip(y).enumerate() {
                same(u, v, &format!("{path}[{i}]"))?;
            }
            Ok(())
        }
        _ if a == b => Ok(()),
        _ => Err(format!("{path}: {a} != {b}")),
    }
}

#[test]
fn vectors_parse_and_clamp_to_the_expected_settings() {
    let v = vectors();
    let cases = v["cases"].as_array().unwrap();
    assert!(cases.len() >= 15);
    for c in cases {
        let name = c["name"].as_str().unwrap();
        let input = match &c["input"] {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let got = Settings::from_json(&input).unwrap_or_else(|e| panic!("{name}: {e}"));
        let got: Value = serde_json::from_str(&got.to_json()).unwrap();
        if let Err(e) = same(&got, &c["expect"], "") {
            panic!("{name}: {e}\n got {got}");
        }
    }
}

#[test]
fn rejected_inputs_fail_whole() {
    let v = vectors();
    for c in v["rust_rejects"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let input = c["input"].as_str().unwrap();
        assert!(Settings::from_json(input).is_err(), "{name} parsed");
    }
}

#[test]
fn default_equals_the_vector_default_and_seam_numbers() {
    let d = Settings::default();
    let v = vectors();
    let got: Value = serde_json::from_str(&d.to_json()).unwrap();
    same(&got, &v["cases"][0]["expect"], "").unwrap();
    assert!((d.upward_floor_db() - -44.5).abs() < 1e-6);
    assert_eq!(d.comp_makeup_db(), 0.0);
}

#[test]
fn non_finite_numbers_take_their_default() {
    // JSON has no NaN, but a struct built in Rust can carry one.
    let mut s = Settings {
        gain_db: f32::NAN,
        ..Default::default()
    };
    s.hpf.hz = f32::INFINITY;
    s.ns.keep_loud = f32::NAN;
    s.upward.floor_db = Some(f32::NAN);
    s.comp.makeup_db = Some(f32::NEG_INFINITY);
    let c = s.clamped();
    assert_eq!(c.gain_db, 0.0);
    assert_eq!(c.hpf.hz, 80.0);
    assert_eq!(c.ns.keep_loud, 0.0);
    assert_eq!(c.upward.floor_db, None);
    // A non-finite makeup takes the field's default (0 dB); only JSON null means auto.
    assert_eq!(c.comp.makeup_db, Some(0.0));
}

/// The UI-only fields never cost the settings: a wrong-typed preset or version reads as
/// its default and everything else still applies.
#[test]
fn ui_only_fields_of_the_wrong_type_never_refuse() {
    let s = Settings::from_json(r#"{"preset": 5, "v": "one", "gain_db": 3}"#).unwrap();
    assert_eq!(s.preset, "default");
    assert_eq!(s.v, 1);
    assert_eq!(s.gain_db, 3.0);
    assert!(!s.is_newer());
    let s = Settings::from_json(r#"{"preset": {"x": 1}, "v": 1.5}"#).unwrap();
    assert_eq!((s.preset.as_str(), s.v), ("default", 1));
}

/// A newer seam version (a downgrade with a newer stored setting) keeps every field that
/// parses and defaults the rest; this version stays strict.
#[test]
fn a_newer_version_parses_field_by_field() {
    let j = r#"{"v": 2, "gain_db": "loud", "ns": {"on": 1, "strength": 0.5},
        "hpf": {"hz": 120}, "eq": {"on": false, "bands": "flat"}, "future": {"x": [1]}}"#;
    let s = Settings::from_json(j).unwrap();
    let d = Settings::default();
    assert!(s.is_newer());
    assert_eq!(s.v, 2);
    assert_eq!(s.gain_db, d.gain_db);
    assert_eq!((s.ns.on, s.ns.strength), (d.ns.on, 0.5));
    assert_eq!(s.hpf.hz, 120.0);
    assert_eq!((s.eq.on, &s.eq.bands), (false, &d.eq.bands));
    // Still clamped.
    let s = Settings::from_json(r#"{"v": 7, "gain_db": 99, "comp": {"on": "yes"}}"#).unwrap();
    assert_eq!((s.gain_db, s.comp.on), (20.0, d.comp.on));
    // Not an object, or this version: refused as before.
    assert!(Settings::from_json(r#"[{"v": 2}]"#).is_err());
    assert!(Settings::from_json(r#"{"v": 1, "gain_db": "loud"}"#).is_err());
}
