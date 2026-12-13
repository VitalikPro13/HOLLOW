//! The chain's settings: one versioned JSON value (V2 seam 1), mirrored by Dart's
//! `voice_chain_settings.dart`. Every field defaults, unknown fields are ignored, and
//! [`Settings::clamped`] pulls every number into its range: a value out of range is
//! clamped, never an error. `tests/settings_vectors.json` pins Rust and Dart together.

use serde::{Deserialize, Serialize};

/// Most EQ bands a setting may carry; extra bands are dropped.
pub const MAX_EQ_BANDS: usize = 8;
/// The seam version this build writes. A newer one parses field by field (see
/// [`Settings::from_json`]).
pub const VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    #[serde(deserialize_with = "version_or_one")]
    pub v: u32,
    /// UI only (default, natural, broadcast, custom); the chain ignores it, so a value of
    /// the wrong type reads as the default instead of refusing the settings.
    #[serde(deserialize_with = "string_or_default")]
    pub preset: String,
    /// Manual trim before the chain.
    pub gain_db: f32,
    pub ns: Ns,
    pub hpf: Hpf,
    pub eq: Eq,
    pub deess: Deess,
    pub leveler: Leveler,
    pub upward: Upward,
    pub comp: Comp,
    pub limiter: Limiter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    #[default]
    Auto,
    Dpdfnet,
    Rnnoise,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ns {
    pub on: bool,
    /// An unknown engine name reads as `auto`.
    #[serde(deserialize_with = "engine_or_auto")]
    pub engine: Engine,
    /// 1 = full suppression; lower values mix the original back (attenuation limit).
    pub strength: f32,
    /// Share of the original mixed back into loud stretches next to speech that the engine
    /// would cut (laughter, a shout); 0 = off. Pauses and noise alone stay suppressed.
    pub keep_loud: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hpf {
    pub on: bool,
    pub hz: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BandKind {
    LowShelf,
    Peak,
    HighShelf,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Band {
    /// A band whose kind this build does not know is dropped by [`Settings::clamped`].
    #[serde(deserialize_with = "kind_or_none")]
    pub kind: Option<BandKind>,
    pub hz: f32,
    pub gain_db: f32,
    pub q: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Eq {
    pub on: bool,
    pub bands: Vec<Band>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Deess {
    pub on: bool,
    /// 0..1, 0.5 = the 0.15 chain's de-esser (10 dB most cut).
    pub amount: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Leveler {
    pub on: bool,
    /// Speech RMS the leveler steers to, dBFS.
    pub target_db: f32,
    pub max_boost_db: f32,
    pub max_cut_db: f32,
    /// Boost speed; cuts move three times as fast.
    pub rate_db_s: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Upward {
    pub on: bool,
    pub threshold_db: f32,
    /// OBS meaning: 1 = no boost, lower = more (boost = (1 - ratio) x distance under threshold).
    pub ratio: f32,
    pub knee_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    /// Below this the boost fades out; None = (threshold - 60) / 2, OBS's floor.
    pub floor_db: Option<f32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Comp {
    pub on: bool,
    pub threshold_db: f32,
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    /// None = auto: half the static curve's gain reduction at 0 dBFS.
    pub makeup_db: Option<f32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limiter {
    pub on: bool,
    /// True-peak ceiling, dBTP.
    pub ceiling_db: f32,
    pub release_ms: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            v: 1,
            preset: "default".into(),
            gain_db: 0.0,
            ns: Ns::default(),
            hpf: Hpf::default(),
            eq: Eq::default(),
            deess: Deess::default(),
            leveler: Leveler::default(),
            upward: Upward::default(),
            comp: Comp::default(),
            limiter: Limiter::default(),
        }
    }
}

impl Default for Ns {
    fn default() -> Self {
        Ns {
            on: true,
            engine: Engine::Auto,
            strength: 1.0,
            keep_loud: 0.0,
        }
    }
}

impl Default for Hpf {
    fn default() -> Self {
        Hpf { on: true, hz: 80.0 }
    }
}

impl Default for Band {
    fn default() -> Self {
        Band {
            kind: Some(BandKind::Peak),
            hz: 1000.0,
            gain_db: 0.0,
            q: 1.0,
        }
    }
}

/// The 0.15 chain's EQ ("Studio"), exactly as `SetupFilters` built it: the low shelf has
/// shelf slope 1, which is Q = 1/sqrt(2) (0.7071) in the cookbook's Q form.
// 0.7071, not FRAC_1_SQRT_2: the value Dart's model and the vector file carry.
#[allow(clippy::approx_constant)]
pub fn studio_bands() -> Vec<Band> {
    let b = |kind, hz, gain_db, q| Band {
        kind: Some(kind),
        hz,
        gain_db,
        q,
    };
    vec![
        b(BandKind::LowShelf, 110.0, 6.0, 0.7071),
        b(BandKind::Peak, 291.0, -3.0, 1.5),
        b(BandKind::Peak, 3000.0, 2.0, 1.5),
        b(BandKind::Peak, 7005.0, 3.5, 2.0),
        b(BandKind::Peak, 12000.0, 1.5, 2.0),
    ]
}

/// The default EQ bands ("Gentle", Broadcast's curve): Studio's shape at about half its
/// gains. Studio's +6 dB low shelf booms on close-mic plosives, and its top feeds the
/// de-esser.
#[allow(clippy::approx_constant)]
pub fn gentle_bands() -> Vec<Band> {
    let b = |kind, hz, gain_db, q| Band {
        kind: Some(kind),
        hz,
        gain_db,
        q,
    };
    vec![
        b(BandKind::LowShelf, 110.0, 2.0, 0.7071),
        b(BandKind::Peak, 291.0, -1.5, 1.5),
        b(BandKind::Peak, 3000.0, 1.5, 1.5),
        b(BandKind::Peak, 7005.0, 2.0, 2.0),
        b(BandKind::Peak, 12000.0, 1.5, 2.0),
    ]
}

impl Default for Eq {
    fn default() -> Self {
        // Off in the Default preset (Vitalik's blind test, Dec 13: no EQ or de-esser sounded
        // most natural); turning it on starts from the Gentle curve.
        Eq {
            on: false,
            bands: gentle_bands(),
        }
    }
}

impl Default for Deess {
    fn default() -> Self {
        Deess {
            on: false,
            // Most cut 3 dB: at 0.5 (10 dB) every ordinary "s" took the full cut.
            amount: 0.15,
        }
    }
}

impl Default for Leveler {
    fn default() -> Self {
        Leveler {
            on: true,
            target_db: -18.0,
            max_boost_db: 12.0,
            max_cut_db: 12.0,
            rate_db_s: 2.0,
        }
    }
}

impl Default for Upward {
    fn default() -> Self {
        Upward {
            on: true,
            threshold_db: -29.0,
            ratio: 0.7,
            knee_db: 10.0,
            attack_ms: 10.0,
            release_ms: 100.0,
            floor_db: None,
        }
    }
}

impl Default for Comp {
    fn default() -> Self {
        Comp {
            on: true,
            threshold_db: -12.0,
            ratio: 2.5,
            attack_ms: 6.0,
            release_ms: 120.0,
            // The leveler sets the level; makeup would only push speech into the limiter.
            makeup_db: Some(0.0),
        }
    }
}

impl Default for Limiter {
    fn default() -> Self {
        Limiter {
            on: true,
            ceiling_db: -1.0,
            release_ms: 60.0,
        }
    }
}

fn engine_or_auto<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Engine, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v.as_str() {
        Some("dpdfnet") => Engine::Dpdfnet,
        Some("rnnoise") => Engine::Rnnoise,
        _ => Engine::Auto,
    })
}

fn version_or_one<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(v.as_u64()
        .map_or(VERSION, |n| n.min(u32::MAX as u64) as u32))
}

fn string_or_default<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(v.as_str()
        .map_or_else(|| Settings::default().preset, str::to_owned))
}

fn kind_or_none<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<BandKind>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v.as_str() {
        Some("low_shelf") => Some(BandKind::LowShelf),
        Some("peak") => Some(BandKind::Peak),
        Some("high_shelf") => Some(BandKind::HighShelf),
        _ => None,
    })
}

/// Clamps into `[lo, hi]`; a non-finite value takes `fallback`.
fn c(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        fallback
    }
}

/// Ranges, shared with Dart through the vector file: (min, max).
pub mod range {
    pub const GAIN_DB: (f32, f32) = (-20.0, 20.0);
    pub const STRENGTH: (f32, f32) = (0.0, 1.0);
    pub const KEEP_LOUD: (f32, f32) = (0.0, 1.0);
    /// The high-pass snaps to the nearest of these (a tie goes down).
    pub const HPF_HZ: [f32; 5] = [60.0, 80.0, 100.0, 120.0, 150.0];
    pub const BAND_HZ: (f32, f32) = (20.0, 20000.0);
    pub const BAND_GAIN_DB: (f32, f32) = (-12.0, 12.0);
    pub const BAND_Q: (f32, f32) = (0.1, 10.0);
    pub const DEESS_AMOUNT: (f32, f32) = (0.0, 1.0);
    pub const LEVEL_TARGET_DB: (f32, f32) = (-30.0, -6.0);
    pub const LEVEL_MAX_DB: (f32, f32) = (0.0, 24.0);
    pub const LEVEL_RATE_DB_S: (f32, f32) = (0.5, 10.0);
    pub const UP_THRESHOLD_DB: (f32, f32) = (-60.0, -10.0);
    pub const UP_RATIO: (f32, f32) = (0.3, 1.0);
    pub const UP_KNEE_DB: (f32, f32) = (0.0, 20.0);
    pub const UP_ATTACK_MS: (f32, f32) = (1.0, 100.0);
    pub const UP_RELEASE_MS: (f32, f32) = (10.0, 1000.0);
    pub const UP_FLOOR_DB: (f32, f32) = (-90.0, -20.0);
    pub const COMP_THRESHOLD_DB: (f32, f32) = (-40.0, 0.0);
    pub const COMP_RATIO: (f32, f32) = (1.0, 10.0);
    pub const COMP_ATTACK_MS: (f32, f32) = (0.5, 100.0);
    pub const COMP_RELEASE_MS: (f32, f32) = (10.0, 1000.0);
    pub const MAKEUP_DB: (f32, f32) = (0.0, 24.0);
    pub const CEILING_DB: (f32, f32) = (-6.0, 0.0);
    pub const LIM_RELEASE_MS: (f32, f32) = (10.0, 500.0);
}

impl Settings {
    /// Parses the seam JSON; `Err` leaves the caller's settings as they were. A newer
    /// version (`v` above [`VERSION`]) that does not parse whole keeps every field that
    /// does and defaults the rest: a field this build reads differently must not cost the
    /// user every other setting.
    pub fn from_json(json: &str) -> Result<Settings, String> {
        let value: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
        // serde reads a struct from an array too (fields by position): never accept one.
        if !value.is_object() {
            return Err("settings are not a JSON object".to_owned());
        }
        match serde_json::from_value::<Settings>(value.clone()) {
            Ok(s) => Ok(s.clamped()),
            Err(_) if newer(&value) => Ok(field_by_field(value).clamped()),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Every number pulled into its range (the same ranges as Dart's model), unknown EQ
    /// kinds dropped, at most [`MAX_EQ_BANDS`] bands.
    pub fn clamped(mut self) -> Settings {
        use range::*;
        let d = Settings::default();
        self.gain_db = c(self.gain_db, GAIN_DB.0, GAIN_DB.1, d.gain_db);
        self.ns.strength = c(self.ns.strength, STRENGTH.0, STRENGTH.1, d.ns.strength);
        self.ns.keep_loud = c(self.ns.keep_loud, KEEP_LOUD.0, KEEP_LOUD.1, d.ns.keep_loud);
        self.hpf.hz = if self.hpf.hz.is_finite() {
            let hz = self.hpf.hz;
            HPF_HZ.iter().copied().fold(HPF_HZ[0], |best, v| {
                if (v - hz).abs() < (best - hz).abs() {
                    v
                } else {
                    best
                }
            })
        } else {
            d.hpf.hz
        };
        self.eq.bands.retain(|b| b.kind.is_some());
        self.eq.bands.truncate(MAX_EQ_BANDS);
        for b in &mut self.eq.bands {
            b.hz = c(b.hz, BAND_HZ.0, BAND_HZ.1, 1000.0);
            b.gain_db = c(b.gain_db, BAND_GAIN_DB.0, BAND_GAIN_DB.1, 0.0);
            b.q = c(b.q, BAND_Q.0, BAND_Q.1, 1.0);
        }
        self.deess.amount = c(
            self.deess.amount,
            DEESS_AMOUNT.0,
            DEESS_AMOUNT.1,
            d.deess.amount,
        );
        let l = &mut self.leveler;
        l.target_db = c(
            l.target_db,
            LEVEL_TARGET_DB.0,
            LEVEL_TARGET_DB.1,
            d.leveler.target_db,
        );
        l.max_boost_db = c(
            l.max_boost_db,
            LEVEL_MAX_DB.0,
            LEVEL_MAX_DB.1,
            d.leveler.max_boost_db,
        );
        l.max_cut_db = c(
            l.max_cut_db,
            LEVEL_MAX_DB.0,
            LEVEL_MAX_DB.1,
            d.leveler.max_cut_db,
        );
        l.rate_db_s = c(
            l.rate_db_s,
            LEVEL_RATE_DB_S.0,
            LEVEL_RATE_DB_S.1,
            d.leveler.rate_db_s,
        );
        let u = &mut self.upward;
        u.threshold_db = c(
            u.threshold_db,
            UP_THRESHOLD_DB.0,
            UP_THRESHOLD_DB.1,
            d.upward.threshold_db,
        );
        u.ratio = c(u.ratio, UP_RATIO.0, UP_RATIO.1, d.upward.ratio);
        u.knee_db = c(u.knee_db, UP_KNEE_DB.0, UP_KNEE_DB.1, d.upward.knee_db);
        u.attack_ms = c(
            u.attack_ms,
            UP_ATTACK_MS.0,
            UP_ATTACK_MS.1,
            d.upward.attack_ms,
        );
        u.release_ms = c(
            u.release_ms,
            UP_RELEASE_MS.0,
            UP_RELEASE_MS.1,
            d.upward.release_ms,
        );
        // Only null means automatic; a non-finite number takes the field's default.
        u.floor_db = match u.floor_db {
            Some(f) if f.is_finite() => Some(f.clamp(UP_FLOOR_DB.0, UP_FLOOR_DB.1)),
            Some(_) => d.upward.floor_db,
            None => None,
        };
        let k = &mut self.comp;
        k.threshold_db = c(
            k.threshold_db,
            COMP_THRESHOLD_DB.0,
            COMP_THRESHOLD_DB.1,
            d.comp.threshold_db,
        );
        k.ratio = c(k.ratio, COMP_RATIO.0, COMP_RATIO.1, d.comp.ratio);
        k.attack_ms = c(
            k.attack_ms,
            COMP_ATTACK_MS.0,
            COMP_ATTACK_MS.1,
            d.comp.attack_ms,
        );
        k.release_ms = c(
            k.release_ms,
            COMP_RELEASE_MS.0,
            COMP_RELEASE_MS.1,
            d.comp.release_ms,
        );
        k.makeup_db = match k.makeup_db {
            Some(m) if m.is_finite() => Some(m.clamp(MAKEUP_DB.0, MAKEUP_DB.1)),
            Some(_) => d.comp.makeup_db,
            None => None,
        };
        let m = &mut self.limiter;
        m.ceiling_db = c(
            m.ceiling_db,
            CEILING_DB.0,
            CEILING_DB.1,
            d.limiter.ceiling_db,
        );
        m.release_ms = c(
            m.release_ms,
            LIM_RELEASE_MS.0,
            LIM_RELEASE_MS.1,
            d.limiter.release_ms,
        );
        self
    }

    /// True when `v` is a newer seam version than this build's.
    pub fn is_newer(&self) -> bool {
        self.v > VERSION
    }

    /// The upward compressor's floor in force: the explicit one, or OBS's (threshold - 60) / 2.
    pub fn upward_floor_db(&self) -> f32 {
        self.upward
            .floor_db
            .unwrap_or((self.upward.threshold_db - 60.0) / 2.0)
    }

    /// The compressor's makeup in force.
    pub fn comp_makeup_db(&self) -> f32 {
        self.comp
            .makeup_db
            .unwrap_or_else(|| -self.comp.threshold_db * (1.0 - 1.0 / self.comp.ratio) * 0.5)
    }
}

fn newer(value: &serde_json::Value) -> bool {
    value
        .get("v")
        .and_then(|v| v.as_u64())
        .is_some_and(|v| v > VERSION as u64)
}

/// Keeps each top-level field, or each field of a section, that parses on its own.
fn field_by_field(value: serde_json::Value) -> Settings {
    use serde_json::{Map, Value};
    let parses = |k: &str, v: &Value| {
        let mut m = Map::new();
        m.insert(k.to_owned(), v.clone());
        serde_json::from_value::<Settings>(Value::Object(m)).is_ok()
    };
    let Value::Object(top) = value else {
        return Settings::default();
    };
    let mut kept = Map::new();
    for (k, v) in top {
        if parses(&k, &v) {
            kept.insert(k, v);
        } else if let Value::Object(section) = v {
            let ok: Map<String, Value> = section
                .into_iter()
                .filter(|(f, x)| {
                    let mut one = Map::new();
                    one.insert(f.clone(), x.clone());
                    parses(&k, &Value::Object(one))
                })
                .collect();
            kept.insert(k, Value::Object(ok));
        }
    }
    serde_json::from_value(Value::Object(kept)).unwrap_or_default()
}
