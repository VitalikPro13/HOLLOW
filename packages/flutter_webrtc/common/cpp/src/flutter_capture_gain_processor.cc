#include "flutter_capture_gain_processor.h"

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstring>

#ifdef _WIN32
// For MultiByteToWideChar in the record-tap's UTF-8 path handling.
#include <windows.h>
#endif

// MSVC: <windows.h> (pulled in transitively) defines max/min macros that
// break std::max/std::min. No-op on GCC/Clang.
#ifdef max
#undef max
#endif
#ifdef min
#undef min
#endif

// AI noise-suppression runtime binding (hollow_dfn_binding.cc).
// Forward-declared instead of included so the offline g++ chain harness can
// keep compiling this file standalone — a harness driver just defines its
// own stubs:
//   namespace hollow_dfn {
//   int ProcessFrameEx(void*, float*, int, int, int, int) { return 1; }
//   float LastVad(void*) { return -1.0f; }
//   void FreeEngine(void*) {}
//   void SetAttenLim(void*, float) {}
//   void SetPostFilterBeta(void*, float) {}
//   }
namespace hollow_dfn {
int ProcessFrameEx(void* handle, float* buf, int len, int num_bands, int rate,
                   int channels);
float LastVad(void* handle);
void FreeEngine(void* handle);
void SetAttenLim(void* handle, float db);
void SetPostFilterBeta(void* handle, float beta);
}

namespace flutter_webrtc_plugin {

namespace {

// ---------------------------------------------------------------------------
// Tuning constants. WebRTC's APM delivers float PCM in int16 scale
// (~ +/-32768), not +/-1.0 — every dBFS figure below is relative to 32768.
// ---------------------------------------------------------------------------
constexpr float kFullScale = 32768.0f;

// --- Legacy (enhance OFF) path: flat gain + -3 dBFS soft limiter. -----------
constexpr float kLegacyCeiling = 0.7079f * kFullScale;  // -3 dBFS ~23197
constexpr float kLegacyKnee = 0.6f * kLegacyCeiling;
constexpr float kLegacyRange = kLegacyCeiling - kLegacyKnee;

// --- Enhance path ------------------------------------------------------------
// The mic-gain slider's "100%" is a linear 2.0 (kMicGainDisplayUnit in
// settings_provider.dart). In enhance mode the chain owns the loudness, so
// the slider becomes a trim around unity: trim = gain * 0.5 (100% -> 1.0).
constexpr float kEnhanceTrimScale = 0.5f;

// EQ (Vitalik's Adobe Audition curve, ported verbatim):
//   HP 100 Hz, 24 dB/oct (2 cascaded Butterworth biquads)
//   Low shelf 110 Hz +6 dB
//   Peak 291 Hz  -3.0 dB Q 1.5
//   Peak 3000 Hz +2.0 dB Q 1.5
//   Peak 7005 Hz +3.5 dB Q 2.0
//   Peak 12000 Hz +1.5 dB Q 2.0
constexpr float kHpFreq = 100.0f;
// 4th-order Butterworth cascade Qs.
constexpr float kHpQ1 = 0.54119610f;
constexpr float kHpQ2 = 1.30656296f;
constexpr float kShelfFreq = 110.0f;
constexpr float kShelfGainDb = 6.0f;
constexpr float kPeakFreq[4] = {291.0f, 3000.0f, 7005.0f, 12000.0f};
constexpr float kPeakGainDb[4] = {-3.0f, 2.0f, 3.5f, 1.5f};
constexpr float kPeakQ[4] = {1.5f, 1.5f, 2.0f, 2.0f};

// Compressor (Audition single-band): threshold -24 dBFS, 3:1, attack 10 ms,
// release 100 ms, gentle 6 dB soft knee. Makeup gain is RUNTIME-set
// (makeup_db_, the user's "strength" knob; dynamic mode uses kDynMakeupDb).
//
// Pass 2 / RVox retune (2026-07-06): threshold LOWERED -18 -> -24 so that the
// servo's -21 dBFS operating point sits ~+3 dB ABOVE threshold and the
// compressor does real gain reduction (crest-factor reduction = RVox density),
// instead of the old -28-below-a-(-18)-threshold config where it barely
// engaged and the chain topped out ~-24 LUFS. Threshold is a compressor
// property so it applies to BOTH manual and dynamic modes. See
// project_voice_agc_loudness_rvox.
constexpr float kCompThresholdDb = -24.0f;
constexpr float kCompRatio = 3.0f;
constexpr float kCompAttackMs = 10.0f;
constexpr float kCompReleaseMs = 100.0f;
constexpr float kCompKneeDb = 6.0f;

// Limiter (Audition hard limiter): -1 dBFS ceiling. No lookahead (live-call
// latency); a fast gain-smoothed limiter + a tanh safety net instead.
constexpr float kLimCeiling = 0.8913f * kFullScale;  // -1 dBFS ~29206
constexpr float kLimAttackMs = 1.0f;
constexpr float kLimReleaseMs = 100.0f;
// tanh safety net engages just below the ceiling for anything the smoothed
// limiter's finite attack lets through.
constexpr float kSafetyKnee = 0.85f * kLimCeiling;
constexpr float kSafetyRange = kLimCeiling - kSafetyKnee;

// --- Gate + upward compression (dynamic mode only) ---------------------------
// The missing RVox ingredient (HOLLOW_PLAN upward-compression item): the chain
// above is downward-only — soft/trailing speech still drops in level. This
// fused stage sits between the EQ and the downward compressor and does BOTH
// motions from ONE shared envelope:
//   - upward compression: content whose envelope falls below the speech
//     operating point is boosted toward it (3:1, capped +8 dB) — word tails,
//     leaning back, mumbling stay present. The boost target is multiplied by
//     TWO presence factors (the gated-AGC rule — boost only exists while
//     speech is present):
//       SNR presence: boost only for content clearly ABOVE the mic's own
//         tracked noise floor (min-statistics: the floor estimate follows
//         envelope minima fast and creeps up at 1 dB/s) — zero within 6 dB
//         of the floor, full 12 dB above it. This is "never lift the floor"
//         encoded directly: gap noise sits AT the floor (zero), a word tail
//         on a clean mic sits 20 dB above it (full lift). An absolute-level
//         ramp can't do this — the harness proved a noisy mic's servo-lifted
//         gap floor lands at the same absolute envelope as a clean mic's
//         word tails.
//       MODULATION presence: speech pumps its envelope 3-8 Hz; a steady
//         floor does not. Positive-only syllabic modulation (fast envelope
//         minus a 250 ms slow mean, clamped, smoothed 400 ms) — positive-only
//         so the level DROP at a word's end cannot read as modulation. Guards
//         steady noise/tones at speech-adjacent levels (the servo cranks a
//         -50 dBFS floor into the boost zone during long silences; with no
//         modulation gate that noise got +7 dB, and a steady tone grew
//         gain-wobble sidebands);
//   - downward expansion (soft gate): below the gate threshold the curve
//     reverses and CUTS (4:1, capped -14 dB) so the boost can never lift the
//     noise floor between words — the NET curve (boost minus cut) crosses
//     zero at env ~-37 dBFS and floors below that end up BELOW the old
//     chain's (down to -6 dB net). The gate is deliberately close (17 dB
//     under speech) and steep because the boost plateaus at +8: a shallower
//     2:1 gate 24 dB down would leave mediocre mic floors (-45..-50 raw)
//     inside the boost plateau, lifted at steady state — the exact failure
//     this stage must never produce.
// Anti-crackle structure mirrors the Giannoulis compressor: one branchless
// envelope follower, a continuous piecewise curve with soft knees, two
// one-pole-smoothed dB gains summed and applied with ONE multiply. No raw
// gain steps, no per-sample decisions.
// TIMING IS THE LOAD-BEARING PART: the envelope release must outrun the
// boost attack. In a word gap the envelope decays THROUGH the boost region
// toward the floor; because the boost grows slowly (~110 ms) while the
// envelope falls fast (~25 ms), the gate wins the race and gap noise never
// receives the boost. Loud onsets take the opposite path: the envelope rises
// in ~1 ms and the boost ducks in ~4 ms, so an onset arriving during a soft
// stretch is never slammed +8 dB into the limiter. Harness-verified offline
// (see HOLLOW_PLAN + memory project_voice_agc_loudness_rvox) before any
// device build.
constexpr float kUpEnvAttackMs = 1.0f;
constexpr float kUpEnvReleaseMs = 25.0f;
// Speech ENVELOPE operating point at this spot in the chain: the servo
// normalizes speech RMS to -21 dBFS at the trim, then EQ + the fast
// envelope's crest bias land normal speech at ~-15 dBFS envelope.
// Calibrated in the offline harness (measured -14.8), NOT derived on-device.
constexpr float kUpThresholdDb = -15.0f;
constexpr float kUpRatio = 3.0f;
constexpr float kUpMaxBoostDb = 8.0f;
constexpr float kUpKneeDb = 6.0f;
constexpr float kUpBoostAttackMs = 50.0f;
constexpr float kUpBoostReleaseMs = 4.0f;
// SNR presence: min-statistics floor tracker + ramp (see block comment).
// Two alternating sub-window minima; the floor estimate = min of both,
// lightly smoothed. Falls to a new quieter floor instantly, accepts a RISEN
// floor within one-to-two windows (~0.75-1.5 s — must outrun the servo's
// 3 dB/s trim slew, which raises the effective floor during long gaps), and
// REMEMBERS the gap floor straight through words, so gaps need no
// re-convergence. A rate-limited tracker failed in the harness: 1 dB/s
// couldn't follow the servo and re-boosted risen floors for ~15 s.
constexpr float kFloorWindowMs = 750.0f;
constexpr float kFloorSmoothMs = 100.0f;
constexpr float kSnrZeroDb = 6.0f;   // no boost within 6 dB of the floor
constexpr float kSnrFullDb = 12.0f;  // full boost 12 dB above it
// Modulation presence: positive-only syllabic modulation depth in dB.
constexpr float kModSlowMs = 250.0f;   // slow envelope mean
constexpr float kModAvgMs = 400.0f;    // depth smoothing (also acts as hold)
constexpr float kModClampDb = 6.0f;    // onset spikes don't overdrive the avg
constexpr float kModZeroDb = 1.0f;     // depth below this = steady noise
constexpr float kModFullDb = 3.0f;     // depth above this = clearly speech
// The gate threshold is the LOWER of an absolute ceiling and tracked-floor +
// 10 dB. Absolute-only gating ate quiet/intimate speech on mid mics (Razer
// BlackShark field report 2026-07-17): a soft close voice lands at env
// -33..-37 — under the absolute threshold — and got expanded away, while on a
// clean mic that content sits 12+ dB above the real floor and is exactly what
// the upward stage exists to lift. Floor-relative gating frees it; the
// absolute cap keeps noisy mics (floor near speech) at today's behavior, and
// gaps always sit AT the floor, 10 dB under the effective threshold → the
// between-words cut is unchanged.
constexpr float kGateThresholdDb = kUpThresholdDb - 17.0f;
constexpr float kGateAboveFloorDb = 10.0f;
constexpr float kGateRatio = 4.0f;  // soft expander, never a hard gate
constexpr float kGateMaxCutDb = 14.0f;
constexpr float kGateKneeDb = 6.0f;
// Open is fast enough for word onsets (natural onsets ramp over ~10 ms;
// harness measured -0.4 dB over an onset's first 30 ms, peak untouched) while
// staying slow enough not to track envelope ripple when content hovers right
// at the gate threshold.
constexpr float kGateOpenMs = 8.0f;
constexpr float kGateCloseMs = 60.0f;
// RNNoise voice-probability presence: while the AI-NS engine is actively
// denoising it hands the chain a per-10 ms voice probability, and that
// REPLACES the SNR+modulation presence for the upward boost — a trained
// speech model discriminates breath/turbulence from voiced speech, which
// level+modulation gating structurally cannot (the 2026-07-18 breath
// regression). Smoothstep ramp: zero boost at/below kVadZeroProb (breath
// lands ~0.1-0.4, unvoiced consonants dip mid-range but are too short for
// the 50 ms boost attack anyway), full boost at/above kVadFullProb (voiced
// speech sits 0.8+). Frame-rate steps are smoothed by the boost's own
// attack/release. -1 = unavailable -> the SNR+modulation gates take over.
constexpr float kVadZeroProb = 0.40f;
constexpr float kVadFullProb = 0.75f;

// --- De-esser (both enhance modes, fullband path only) -----------------------
// The EQ's 7 kHz presence peak sits exactly on measured sibilance (Razer raw
// capture 2026-07-17: ess centroid 6.3-6.9 kHz), so the chain brightens
// esses along with consonants — a de-esser tames what the EQ boosted. Design
// (crackle-safe, no coefficient morphing): split v = lp + hf at a FIXED
// 4.8 kHz Butterworth lowpass (hf := v - lp, so reconstruction at zero cut
// is exact by construction) and duck ONLY hf. Keyed on the HF-to-fullband
// envelope RATIO — sibilance is "HF dominates", independent of absolute
// level, so weak mics and quiet speech de-ess correctly (the gate lesson) —
// times a level gate so floor hiss (HF-heavy by nature) never triggers it.
// One smoothed dB cut, fast attack / moderate release, soft ramps only.
constexpr float kDeEssSplitFreq = 4800.0f;
constexpr float kDeEssEnvAttackMs = 1.0f;
constexpr float kDeEssEnvReleaseMs = 40.0f;
constexpr float kDeEssRatioZeroDb = -10.0f;  // HF this far under full: clean
constexpr float kDeEssRatioFullDb = -3.0f;   // HF this close to full: ess
constexpr float kDeEssLevelFloorDb = -40.0f; // below this the de-esser sleeps
constexpr float kDeEssLevelRampDb = 6.0f;
constexpr float kDeEssMaxCutDb = 10.0f;
constexpr float kDeEssCutAttackMs = 2.0f;
constexpr float kDeEssCutReleaseMs = 40.0f;

// --- Dynamic mode ------------------------------------------------------------
// Calibrated against the reference that sounded right on real hardware
// (Shure MV6, 2026-07-02): speech ~-19 dBFS RMS at the chain input with a
// 0.34x manual trim + 3.6 dB makeup, i.e. speech RMS ~-28 dBFS AT THE
// COMPRESSOR INPUT. The servo reproduces that operating point for ANY mic:
// a slow speech-gated RMS meter measures the pre-trim input and slews ONE
// trim gain toward (target - meter). Frame-rate decisions, dB-domain slew
// limits, per-sample de-zipper — deliberately NOT a per-sample leveler
// (that's what crackled in the reverted adaptive chains).
// Pass 2 / RVox retune (2026-07-06): target -28 -> -21 (speech now sits ~+3 dB
// over the lowered -24 threshold, so the compressor works) and makeup +3.6 ->
// +9 so output lands at the ~-16 LUFS voice standard. With WebRTC AGC now OFF
// the raw mic is hotter + more dynamic than when -28 was calibrated, so the
// servo mostly CUTS to reach -21 (it has -20 dB of cut range — safe).
constexpr float kDynTargetRmsDb = -21.0f;   // speech RMS at compressor input
constexpr float kDynMakeupDb = 12.5f;       // RVox makeup -> -16 dBFS RMS out
// ^ +12.5 verified in the offline g++ harness (scratchpad pass2_harness.cc):
// speech-band input from -32..-8 dBFS ALL converge to -16.1 dBFS out; a -40
// whisper only reaches -18.8. (+9 landed ~-20 — the servo + soft-knee comp at
// only +3 dB over threshold + net-subtractive EQ ate ~4 dB, so makeup carries it.)
constexpr float kDynSpeechFloorDb = -55.0f; // meter gate: ignore silence
constexpr float kDynMeterTauSec = 2.0f;     // meter integration time
constexpr float kDynUpDbPerSec = 3.0f;      // trim slew, boosting
constexpr float kDynDownDbPerSec = 9.0f;    // trim slew, cutting
// Boost is capped harder than cut: boosting also lifts the noise floor,
// while cutting a hot mic is always safe.
constexpr float kDynTrimMinDb = -20.0f;
constexpr float kDynTrimMaxDb = 12.0f;
constexpr float kDynSmoothMs = 5.0f;        // per-sample trim de-zipper

// Crackle insurance.
constexpr float kDenormal = 1e-15f;
constexpr float kLogFloor = 1e-9f;

inline float SoftLimitLegacy(float x) {
  const float ax = std::fabs(x);
  if (ax <= kLegacyKnee) {
    return x;
  }
  const float over = ax - kLegacyKnee;
  const float limited = kLegacyKnee + kLegacyRange * std::tanh(over / kLegacyRange);
  return x < 0.0f ? -limited : limited;
}

inline float SoftLimitSafety(float x) {
  const float ax = std::fabs(x);
  if (ax <= kSafetyKnee) {
    return x;
  }
  const float over = ax - kSafetyKnee;
  const float limited = kSafetyKnee + kSafetyRange * std::tanh(over / kSafetyRange);
  return x < 0.0f ? -limited : limited;
}

// exp(-1/(t_ms * fs)) time-constant coefficient.
inline float AlphaFromMs(float ms, int fs) {
  const float t = ms * 0.001f * static_cast<float>(fs);
  return t <= 0.0f ? 0.0f : std::exp(-1.0f / t);
}

}  // namespace

// RBJ Audio EQ Cookbook coefficients, normalized by a0. A band whose center
// frequency is too close to (or above) Nyquist collapses to identity.
void FlutterCaptureGainProcessor::SetupFilters(int sample_rate_hz) {
  const float fs = static_cast<float>(sample_rate_hz);
  const float pi = 3.14159265358979323846f;

  struct Coef {
    float b0, b1, b2, a1, a2;
  };
  Coef c[kNumEqStages];
  int n = 0;

  auto identity = []() { return Coef{1.0f, 0.0f, 0.0f, 0.0f, 0.0f}; };
  auto usable = [&](float fc) { return fc < 0.45f * fs; };

  // Highpass (x2 cascade).
  auto highpass = [&](float fc, float q) {
    if (!usable(fc)) return identity();
    const float w0 = 2.0f * pi * fc / fs;
    const float cw = std::cos(w0);
    const float alpha = std::sin(w0) / (2.0f * q);
    const float a0 = 1.0f + alpha;
    return Coef{(1.0f + cw) / 2.0f / a0, -(1.0f + cw) / a0,
                (1.0f + cw) / 2.0f / a0, -2.0f * cw / a0, (1.0f - alpha) / a0};
  };
  // Lowpass (de-esser split). At a sample rate too low for the split
  // frequency it collapses to identity -> hf = 0 -> de-esser inert.
  auto lowpass = [&](float fc, float q) {
    if (!usable(fc)) return identity();
    const float w0 = 2.0f * pi * fc / fs;
    const float cw = std::cos(w0);
    const float alpha = std::sin(w0) / (2.0f * q);
    const float a0 = 1.0f + alpha;
    return Coef{(1.0f - cw) / 2.0f / a0, (1.0f - cw) / a0,
                (1.0f - cw) / 2.0f / a0, -2.0f * cw / a0, (1.0f - alpha) / a0};
  };
  // Low shelf, shelf slope S = 1.
  auto lowshelf = [&](float fc, float gain_db) {
    if (!usable(fc)) return identity();
    const float A = std::pow(10.0f, gain_db / 40.0f);
    const float w0 = 2.0f * pi * fc / fs;
    const float cw = std::cos(w0);
    const float alpha = std::sin(w0) / 2.0f * std::sqrt(2.0f);  // S=1
    const float sqA2a = 2.0f * std::sqrt(A) * alpha;
    const float a0 = (A + 1.0f) + (A - 1.0f) * cw + sqA2a;
    return Coef{A * ((A + 1.0f) - (A - 1.0f) * cw + sqA2a) / a0,
                2.0f * A * ((A - 1.0f) - (A + 1.0f) * cw) / a0,
                A * ((A + 1.0f) - (A - 1.0f) * cw - sqA2a) / a0,
                -2.0f * ((A - 1.0f) + (A + 1.0f) * cw) / a0,
                ((A + 1.0f) + (A - 1.0f) * cw - sqA2a) / a0};
  };
  // Peaking EQ.
  auto peaking = [&](float fc, float gain_db, float q) {
    if (!usable(fc)) return identity();
    const float A = std::pow(10.0f, gain_db / 40.0f);
    const float w0 = 2.0f * pi * fc / fs;
    const float cw = std::cos(w0);
    const float alpha = std::sin(w0) / (2.0f * q);
    const float a0 = 1.0f + alpha / A;
    return Coef{(1.0f + alpha * A) / a0, -2.0f * cw / a0,
                (1.0f - alpha * A) / a0, -2.0f * cw / a0,
                (1.0f - alpha / A) / a0};
  };

  c[n++] = highpass(kHpFreq, kHpQ1);
  c[n++] = highpass(kHpFreq, kHpQ2);
  c[n++] = lowshelf(kShelfFreq, kShelfGainDb);
  for (int i = 0; i < 4; ++i) {
    c[n++] = peaking(kPeakFreq[i], kPeakGainDb[i], kPeakQ[i]);
  }

  for (int chan = 0; chan < kMaxChannels; ++chan) {
    for (int i = 0; i < kNumEqStages; ++i) {
      Biquad& bq = ch_[chan].eq[i];
      bq.b0 = c[i].b0;
      bq.b1 = c[i].b1;
      bq.b2 = c[i].b2;
      bq.a1 = c[i].a1;
      bq.a2 = c[i].a2;
    }
  }
  // De-esser: the CUT rides the subtract-split (phase-coherent by
  // construction), but the DETECTOR needs a TRUE steep highpass — (v - lp)
  // has a phase-mismatch skirt (-3 dB of 2.4 kHz leaks in) and a single HP2
  // still reads strong 3-4 kHz content as "HF"; two cascaded stages
  // (24 dB/oct) key on genuine sibilance-band energy only.
  const Coef dl = lowpass(kDeEssSplitFreq, 0.70710678f);
  const Coef dh = highpass(kDeEssSplitFreq, 0.70710678f);
  for (int chan = 0; chan < kMaxChannels; ++chan) {
    Biquad& bq = ch_[chan].deess_lp;
    bq.b0 = dl.b0;
    bq.b1 = dl.b1;
    bq.b2 = dl.b2;
    bq.a1 = dl.a1;
    bq.a2 = dl.a2;
    Biquad* hps[2] = {&ch_[chan].deess_hp, &ch_[chan].deess_hp2};
    for (Biquad* bh : hps) {
      bh->b0 = dh.b0;
      bh->b1 = dh.b1;
      bh->b2 = dh.b2;
      bh->a1 = dh.a1;
      bh->a2 = dh.a2;
    }
  }

  comp_alpha_a_ = AlphaFromMs(kCompAttackMs, sample_rate_hz);
  comp_alpha_r_ = AlphaFromMs(kCompReleaseMs, sample_rate_hz);
  lim_alpha_a_ = AlphaFromMs(kLimAttackMs, sample_rate_hz);
  lim_alpha_r_ = AlphaFromMs(kLimReleaseMs, sample_rate_hz);
  dyn_smooth_alpha_ = AlphaFromMs(kDynSmoothMs, sample_rate_hz);
  up_env_alpha_a_ = AlphaFromMs(kUpEnvAttackMs, sample_rate_hz);
  up_env_alpha_r_ = AlphaFromMs(kUpEnvReleaseMs, sample_rate_hz);
  up_boost_alpha_up_ = AlphaFromMs(kUpBoostAttackMs, sample_rate_hz);
  up_boost_alpha_dn_ = AlphaFromMs(kUpBoostReleaseMs, sample_rate_hz);
  gate_alpha_open_ = AlphaFromMs(kGateOpenMs, sample_rate_hz);
  gate_alpha_close_ = AlphaFromMs(kGateCloseMs, sample_rate_hz);
  mod_slow_alpha_ = AlphaFromMs(kModSlowMs, sample_rate_hz);
  mod_avg_alpha_ = AlphaFromMs(kModAvgMs, sample_rate_hz);
  de_env_alpha_a_ = AlphaFromMs(kDeEssEnvAttackMs, sample_rate_hz);
  de_env_alpha_r_ = AlphaFromMs(kDeEssEnvReleaseMs, sample_rate_hz);
  de_cut_alpha_a_ = AlphaFromMs(kDeEssCutAttackMs, sample_rate_hz);
  de_cut_alpha_r_ = AlphaFromMs(kDeEssCutReleaseMs, sample_rate_hz);
  floor_smooth_alpha_ = AlphaFromMs(kFloorSmoothMs, sample_rate_hz);
  floor_win_samples_ = std::max(
      1, static_cast<int>(kFloorWindowMs * 0.001f *
                          static_cast<float>(sample_rate_hz)));
}

void FlutterCaptureGainProcessor::ResetState() {
  for (int chan = 0; chan < kMaxChannels; ++chan) {
    ChannelState& s = ch_[chan];
    for (int i = 0; i < kNumEqStages; ++i) {
      s.eq[i].x1 = s.eq[i].x2 = s.eq[i].y1 = s.eq[i].y2 = 0.0f;
    }
    s.comp_y1 = 0.0f;
    s.comp_yl = 0.0f;
    s.lim_gr = 1.0f;
    s.up_env = 0.0f;
    s.up_boost_db = 0.0f;
    // Boot in the gated state (a stream starts in silence) — the gate opens
    // in ~2 ms on the first word instead of popping the pre-speech floor.
    s.gate_cut_db = kGateMaxCutDb;
    s.mod_slow_db = -80.0f;
    s.mod_depth_db = 0.0f;
    // Floor tracker boots HIGH: no boost until real minima are observed.
    s.up_floor_db = 10.0f;
    s.floor_sub_min_db = 10.0f;
    s.floor_prev_min_db = 10.0f;
    s.floor_count = 0;
    s.deess_lp.x1 = s.deess_lp.x2 = s.deess_lp.y1 = s.deess_lp.y2 = 0.0f;
    s.deess_hp.x1 = s.deess_hp.x2 = s.deess_hp.y1 = s.deess_hp.y2 = 0.0f;
    s.deess_hp2.x1 = s.deess_hp2.x2 = s.deess_hp2.y1 = s.deess_hp2.y2 = 0.0f;
    s.de_env_hf = 0.0f;
    s.de_env_fb = 0.0f;
    s.de_cut_db = 0.0f;
  }
  dyn_meter_db_ = 0.0f;
  dyn_meter_primed_ = false;
  dyn_trim_db_ = 0.0f;
  dyn_trim_lin_ = 1.0f;
}

// Fused gate + upward-compression step (see the constants block for the
// design + timing rationale). Shared by the fullband and split-band paths so
// the math can never drift between them. Small and branch-light — inlined
// into the per-sample loops by the compiler.
float FlutterCaptureGainProcessor::GateUpwardGainDb(ChannelState& s,
                                                    float av) {
  // Envelope follower: fast rise, slow fall.
  const float ae = av > s.up_env ? up_env_alpha_a_ : up_env_alpha_r_;
  s.up_env = ae * s.up_env + (1.0f - ae) * av + kDenormal;
  const float env_db =
      20.0f * std::log10(std::max(s.up_env, kLogFloor) / kFullScale);

  // Upward boost target: soft-knee 2:1 lift below the speech point, capped.
  const float under = kUpThresholdDb - env_db;  // > 0 when below speech level
  float bt;
  if (2.0f * under <= -kUpKneeDb) {
    bt = 0.0f;
  } else if (2.0f * under >= kUpKneeDb) {
    bt = under * (1.0f - 1.0f / kUpRatio);
  } else {
    const float t = under + kUpKneeDb * 0.5f;
    bt = (1.0f - 1.0f / kUpRatio) * t * t / (2.0f * kUpKneeDb);
  }
  bt = std::min(bt, kUpMaxBoostDb);
  // SNR presence: min-statistics floor tracker, boost only well above it.
  s.floor_sub_min_db = std::min(s.floor_sub_min_db, env_db);
  if (++s.floor_count >= floor_win_samples_) {
    s.floor_count = 0;
    s.floor_prev_min_db = s.floor_sub_min_db;
    s.floor_sub_min_db = env_db;
  }
  const float floor_raw = std::min(s.floor_sub_min_db, s.floor_prev_min_db);
  s.up_floor_db = floor_smooth_alpha_ * s.up_floor_db +
                  (1.0f - floor_smooth_alpha_) * floor_raw;
  float pr = (env_db - s.up_floor_db - kSnrZeroDb) /
             (kSnrFullDb - kSnrZeroDb);
  pr = std::min(std::max(pr, 0.0f), 1.0f);
  // Modulation presence state: kept warm even while the RNNoise VAD is in
  // charge, so a mid-call fallback (engine bail) resumes with converged
  // gates instead of a cold 250-400 ms transient.
  s.mod_slow_db =
      mod_slow_alpha_ * s.mod_slow_db + (1.0f - mod_slow_alpha_) * env_db;
  const float md = std::min(std::max(env_db - s.mod_slow_db, 0.0f),
                            kModClampDb);
  s.mod_depth_db =
      mod_avg_alpha_ * s.mod_depth_db + (1.0f - mod_avg_alpha_) * md;
  float pm = (s.mod_depth_db - kModZeroDb) / (kModFullDb - kModZeroDb);
  pm = std::min(std::max(pm, 0.0f), 1.0f);
  if (vad_presence_ >= 0.0f) {
    // RNNoise voice probability (see the constants block): the trained
    // model's verdict REPLACES the SNR+modulation presence.
    float pv = (vad_presence_ - kVadZeroProb) / (kVadFullProb - kVadZeroProb);
    pv = std::min(std::max(pv, 0.0f), 1.0f);
    bt *= pv * pv * (3.0f - 2.0f * pv);
  } else {
    bt *= pr * pr * (3.0f - 2.0f * pr);
    bt *= pm * pm * (3.0f - 2.0f * pm);
  }
  const float ab =
      bt > s.up_boost_db ? up_boost_alpha_up_ : up_boost_alpha_dn_;
  s.up_boost_db = ab * s.up_boost_db + (1.0f - ab) * bt;

  // Gate cut target: soft-knee downward expansion below the effective
  // threshold (floor-relative, absolute-capped — see the constants block).
  const float gate_thresh =
      std::min(kGateThresholdDb, s.up_floor_db + kGateAboveFloorDb);
  const float under_g = gate_thresh - env_db;
  float gt;
  if (2.0f * under_g <= -kGateKneeDb) {
    gt = 0.0f;
  } else if (2.0f * under_g >= kGateKneeDb) {
    gt = under_g * (kGateRatio - 1.0f);
  } else {
    const float t = under_g + kGateKneeDb * 0.5f;
    gt = (kGateRatio - 1.0f) * t * t / (2.0f * kGateKneeDb);
  }
  gt = std::min(gt, kGateMaxCutDb);
  const float ag = gt > s.gate_cut_db ? gate_alpha_close_ : gate_alpha_open_;
  s.gate_cut_db = ag * s.gate_cut_db + (1.0f - ag) * gt;

  return s.up_boost_db - s.gate_cut_db;
}

void FlutterCaptureGainProcessor::Initialize(int sample_rate_hz,
                                             int num_channels) {
  sample_rate_ = sample_rate_hz > 0 ? sample_rate_hz : 48000;
  channels_ = num_channels > 0 ? num_channels : 1;
  SetupFilters(sample_rate_);
  ResetState();
  // Fresh stream: the idle time since the last capture session is not a
  // capture gap (the gap sentinel only measures WITHIN a running stream).
  last_process_us_ = 0;
  input_gate_ran_ = false;
  input_gate_fresh_ = true;
}

void FlutterCaptureGainProcessor::Reset(int new_rate) {
  if (new_rate > 0) {
    sample_rate_ = new_rate;
    SetupFilters(sample_rate_);
  }
  ResetState();
  last_process_us_ = 0;
  input_gate_ran_ = false;
  input_gate_fresh_ = true;
}

void FlutterCaptureGainProcessor::Release() {}

// AI noise suppression (RNNoise default / DFN3 optional) — the HEAD of the
// chain. Sits after WebRTC's APM AEC (this whole processor is the capture
// POST-processor) and before trim/EQ, the same slot Krisp uses; NEVER move
// it pre-AEC (nonlinear suppression breaks echo estimation). The buffer is
// fullband mono (see the layout note at the call below), so the Rust
// adapter (ABI v2) only ever exercises its direct-48 kHz and
// 16 kHz-resample paths here — the v1 "48 kHz only" gate was why no
// engine ever denoised a live frame on a 16 kHz-class mic. A rate the
// adapter can't convert (rc 4, e.g. 32 kHz) passes through untouched and
// flips the format flag so Dart can fall back to WebRTC NS.
void FlutterCaptureGainProcessor::ProcessDfn(int num_bands, int buffer_size,
                                             float* buffer) {
  // Shape breadcrumbs for the status getter — stored even with AI NS off so
  // diagnosis never needs a special build.
  last_bands_.store(num_bands, std::memory_order_relaxed);
  last_buffer_size_.store(buffer_size, std::memory_order_relaxed);
  // Default: no engine VAD this frame — every early-out below leaves the
  // gate stage on its own SNR+modulation presence.
  vad_presence_ = -1.0f;
  dfn_vad_.store(-1.0f, std::memory_order_relaxed);
  if (!noise_suppress_ai_.load(std::memory_order_relaxed) ||
      dfn_bailed_.load(std::memory_order_relaxed)) {
    return;
  }
  // Odd while this frame may hold the handle: RetireDfnHandle frees a
  // replaced handle only once it reads an even count after the swap. Both
  // sides are seq_cst, so an even read means this load sees the new handle.
  dfn_seq_.fetch_add(1, std::memory_order_seq_cst);
  struct SeqExit {
    std::atomic<uint64_t>& seq;
    ~SeqExit() { seq.fetch_add(1, std::memory_order_release); }
  } seq_exit{dfn_seq_};
  void* handle = dfn_handle_.load(std::memory_order_seq_cst);
  if (handle == nullptr) {
    return;  // engine still loading (or unavailable) — pass through
  }

  // CRITICAL — the buffer is ALWAYS live FULLBAND mono, never split bands:
  // libwebrtc's CustomProcessingAdapter (webrtc-sdk libwebrtc
  // src/rtc_audio_processing_impl.cc) passes audio->channels()[0] — the
  // merged channel-0 samples, buffer_size = one 10 ms frame at
  // sample_rate_ — while num_bands is the APM's INTERNAL split count, not
  // this buffer's layout. Passing num_bands through as if the buffer were
  // banded runs filterbank synthesis on raw PCM chunks = spectral garbage
  // (the 2026-07-18 Pixel "pixelated mic" field test). Same for channels:
  // only channel 0 is ever handed over.
  const auto t0 = std::chrono::steady_clock::now();
  const int rc = hollow_dfn::ProcessFrameEx(handle, buffer, buffer_size,
                                            /*num_bands=*/1, sample_rate_,
                                            /*channels=*/1);
  const float ms = std::chrono::duration<float, std::milli>(
                       std::chrono::steady_clock::now() - t0)
                       .count();
  if (rc == 4) {
    // Unsupported capture shape: frame untouched. Latch formatOk=false so
    // the Dart reconcile pass re-arms WebRTC NS.
    dfn_format_ok_.store(false, std::memory_order_relaxed);
    if (!dfn_format_logged_) {
      dfn_format_logged_ = true;
      std::fprintf(stderr,
                   "[hollow_dfn] unsupported capture shape (bands=%d rate=%d "
                   "size=%d chans=%d) — AI NS bypassed\n",
                   num_bands, sample_rate_, buffer_size, channels_);
    }
    return;
  }
  dfn_format_ok_.store(true, std::memory_order_relaxed);
  if (rc != 0) {
    // Engine error mid-stream: latch bypass — the frame may be half-written
    // and per-frame retry on the audio thread is how glitches are born.
    dfn_bailed_.store(true, std::memory_order_relaxed);
    std::fprintf(stderr, "[hollow_dfn] process rc=%d — bypassed for session\n",
                 rc);
    return;
  }
  // Frame denoised: pick up the engine's voice probability for the gate
  // stage (RNNoise supplies one; DFN3 returns -1 -> fallback gating).
  vad_presence_ = hollow_dfn::LastVad(handle);
  dfn_vad_.store(vad_presence_, std::memory_order_relaxed);
  // Realtime watchdog: EMA of per-frame cost, 100-frame warmup grace (cold
  // caches / first-inference lazy init). Budget is 10 ms; sustained >6 ms
  // means this device can't afford DFN — latch bypass, keep the call alive.
  const int frames = dfn_frames_.load(std::memory_order_relaxed) + 1;
  dfn_frames_.store(frames, std::memory_order_relaxed);
  const float ema =
      frames == 1
          ? ms
          : 0.98f * dfn_ms_ema_.load(std::memory_order_relaxed) + 0.02f * ms;
  dfn_ms_ema_.store(ema, std::memory_order_relaxed);
  if (frames > 100 && ema > 6.0f) {
    dfn_bailed_.store(true, std::memory_order_relaxed);
    std::fprintf(stderr,
                 "[hollow_dfn] realtime overrun (EMA %.2f ms/frame) — "
                 "bypassed for session\n",
                 ema);
  }
}

void FlutterCaptureGainProcessor::RetireDfnHandle(void* old) {
  if (old == nullptr) return;
  const uint64_t seen = dfn_seq_.load(std::memory_order_seq_cst);
  if (seen & 1u) {
    // A frame is inside, and may hold the old handle: wait for it to leave.
    bool left = false;
    for (int i = 0; i < 200; ++i) {
      if (dfn_seq_.load(std::memory_order_acquire) != seen) {
        left = true;
        break;
      }
      std::this_thread::sleep_for(std::chrono::milliseconds(10));
    }
    if (!left) {
      std::fprintf(stderr,
                   "[hollow_dfn] audio frame stuck for 2 s; old engine kept\n");
      return;
    }
  }
  // A barrier, not held across the free (a DFN3 model takes a while to
  // drop and a slider step waits on this lock): a parameter update still
  // staging into `old` ends first, and every later one loads the new handle.
  { std::lock_guard<std::mutex> lock(dfn_retire_mu_); }
  hollow_dfn::FreeEngine(old);
  dfn_retired_.fetch_add(1, std::memory_order_relaxed);
}

bool FlutterCaptureGainProcessor::ApplyDfnParams(int engine,
                                                 const float* atten_db,
                                                 const float* beta) {
  std::lock_guard<std::mutex> lock(dfn_retire_mu_);
  void* h = dfn_handle_.load(std::memory_order_seq_cst);
  if (h == nullptr || dfn_engine_.load(std::memory_order_relaxed) != engine) {
    return false;
  }
  if (atten_db != nullptr) hollow_dfn::SetAttenLim(h, *atten_db);
  if (beta != nullptr) hollow_dfn::SetPostFilterBeta(h, *beta);
  return true;
}

void FlutterCaptureGainProcessor::Process(int num_bands, int /*num_frames*/,
                                          int buffer_size, float* buffer) {
  if (buffer == nullptr || buffer_size <= 0) {
    return;
  }
  // [SENTINEL] capture-gap detector: >30 ms between Process() calls (3 lost
  // 10 ms frames) = a HAL/driver stall (the mute-churn signature) seen from
  // the audio side. Log-once; counter + worst ride the status map.
  const auto chain_t0 = std::chrono::steady_clock::now();
  const int64_t now_us = std::chrono::duration_cast<std::chrono::microseconds>(
                             chain_t0.time_since_epoch())
                             .count();
  if (last_process_us_ > 0) {
    const int64_t gap_ms = (now_us - last_process_us_) / 1000;
    if (gap_ms > 30) {
      capture_gaps_.store(capture_gaps_.load(std::memory_order_relaxed) + 1,
                          std::memory_order_relaxed);
      if (gap_ms > worst_gap_ms_.load(std::memory_order_relaxed)) {
        worst_gap_ms_.store(static_cast<int>(gap_ms),
                            std::memory_order_relaxed);
      }
      if (!capture_gap_logged_) {
        capture_gap_logged_ = true;
        std::fprintf(stderr,
                     "[SENTINEL] capture gap %lldms (first this session; "
                     "counting further gaps in status)\n",
                     static_cast<long long>(gap_ms));
      }
    }
  }
  last_process_us_ = now_us;

  // Read once per frame: a toggle mid-frame must not judge one half and
  // scale the other.
  const bool input_gate = input_gate_.load(std::memory_order_acquire);
  if (input_gate) MeasureInputGate(num_bands, buffer_size, buffer);
  ProcessChain(num_bands, buffer_size, buffer);
  if (input_gate) {
    ApplyInputGate(num_bands, buffer_size, buffer);
  } else if (input_gate_ran_) {
    ReleaseInputGate(num_bands, buffer_size, buffer);
  }
  input_gate_fresh_ = false;
  RecordTap(num_bands, buffer_size, buffer);

  // [SENTINEL] whole-chain cost EMA — same pattern as the DFN watchdog
  // (EMA, 100-frame warmup grace) but for the ENTIRE Process() chain.
  // Budget is 10 ms/frame; sustained >2 ms is an anomaly worth one line.
  // Never bails — the chain stays live, the status map carries the number.
  const float chain_ms = std::chrono::duration<float, std::milli>(
                             std::chrono::steady_clock::now() - chain_t0)
                             .count();
  const int frames = chain_frames_.load(std::memory_order_relaxed) + 1;
  chain_frames_.store(frames, std::memory_order_relaxed);
  const float ema =
      frames == 1 ? chain_ms
                  : 0.98f * chain_ms_ema_.load(std::memory_order_relaxed) +
                        0.02f * chain_ms;
  chain_ms_ema_.store(ema, std::memory_order_relaxed);
  if (!chain_overrun_logged_ && frames > 100 && ema > 2.0f) {
    chain_overrun_logged_ = true;
    std::fprintf(stderr,
                 "[SENTINEL] audio chain sustained %.2f ms/frame (10 ms "
                 "budget)\n",
                 ema);
  }
}

// ─── Mic-test capture recording (issue #40) ─────────────────────────────────
// The tap sits AFTER ProcessChain in Process(), so the file holds exactly the
// signal a remote peer receives pre-Opus: AI-NS + trim/EQ/gate/compressor/
// de-esser/limiter, dynamic servo included. The old mic test played the LIVE
// loopback instead — users judged their raw-ish monitor mix, not the chain,
// and reported "the real call sounds better than the test".

namespace {

FILE* OpenWriteBinary(const std::string& path) {
#ifdef _WIN32
  int len = MultiByteToWideChar(CP_UTF8, 0, path.c_str(), -1, nullptr, 0);
  if (len <= 0) return nullptr;
  std::wstring w(static_cast<size_t>(len), L'\0');
  MultiByteToWideChar(CP_UTF8, 0, path.c_str(), -1, &w[0], len);
  FILE* f = nullptr;
  if (_wfopen_s(&f, w.c_str(), L"wb") != 0) return nullptr;
  return f;
#else
  return std::fopen(path.c_str(), "wb");
#endif
}

// 44-byte canonical PCM header, mono 16-bit; sizes patched at stop.
void WriteWavHeader(FILE* f, int rate, uint32_t data_bytes) {
  auto w32 = [&](uint32_t v) { std::fwrite(&v, 4, 1, f); };
  auto w16 = [&](uint16_t v) { std::fwrite(&v, 2, 1, f); };
  std::fwrite("RIFF", 1, 4, f);
  w32(36 + data_bytes);
  std::fwrite("WAVE", 1, 4, f);
  std::fwrite("fmt ", 1, 4, f);
  w32(16);
  w16(1);  // PCM
  w16(1);  // mono
  w32(static_cast<uint32_t>(rate));
  w32(static_cast<uint32_t>(rate) * 2u);  // byte rate
  w16(2);   // block align
  w16(16);  // bits per sample
  std::fwrite("data", 1, 4, f);
  w32(data_bytes);
}

void PatchWavSizes(FILE* f, uint32_t data_bytes) {
  const uint32_t riff = 36 + data_bytes;
  std::fseek(f, 4, SEEK_SET);
  std::fwrite(&riff, 4, 1, f);
  std::fseek(f, 40, SEEK_SET);
  std::fwrite(&data_bytes, 4, 1, f);
}

}  // namespace

bool FlutterCaptureGainProcessor::StartCaptureRecord(const std::string& path) {
  if (rec_active_.load(std::memory_order_acquire)) return false;
  if (rec_thread_.joinable()) rec_thread_.join();  // reap a finished drain
  FILE* f = OpenWriteBinary(path);
  if (!f) {
    std::fprintf(stderr, "[hollow_rec] cannot open '%s'\n", path.c_str());
    return false;
  }
  rec_file_ = f;
  rec_data_bytes_ = 0;
  rec_shape_logged_ = false;
  rec_rate_.store(0, std::memory_order_relaxed);
  rec_ring_.assign(48000 * 2, 0.0f);  // 2 s at 48 kHz mono
  rec_w_.store(0, std::memory_order_relaxed);
  rec_r_.store(0, std::memory_order_relaxed);
  rec_active_.store(true, std::memory_order_release);
  rec_thread_ =
      std::thread(&FlutterCaptureGainProcessor::RecordDrainLoop, this);
  return true;
}

void FlutterCaptureGainProcessor::StopCaptureRecord() {
  rec_active_.store(false, std::memory_order_release);
  if (rec_thread_.joinable()) rec_thread_.join();
}

void FlutterCaptureGainProcessor::RecordTap(int num_bands, int buffer_size,
                                            const float* buffer) {
  if (!rec_active_.load(std::memory_order_acquire)) return;
  if (buffer_size <= 0) return;
  // Same shape rule as MeasureCaptureLevel: a fullband mono frame is the
  // whole buffer; otherwise record the first band/channel segment. The APM
  // contract is 10 ms frames, so the segment's own rate is seg_len * 100 —
  // do NOT trust sample_rate_ for the WAV rate: the session shape varies
  // per config, and a strict fullband-only gate produced EMPTY recordings
  // whenever Initialize's rate and the live frame shape disagreed
  // (field-debugged 2026-08-05 — tolerate and label, never re-tighten).
  const bool fullband_mono = buffer_size == sample_rate_ / 100;
  const int seg_len = fullband_mono
                          ? buffer_size
                          : (num_bands > 1 ? buffer_size / num_bands
                                           : buffer_size);
  if (seg_len <= 0) return;
  const int frame_rate = seg_len * 100;

  // Latch the WAV rate on the first frame; if the shape changes mid-take,
  // skip rather than mix rates into one file (log once).
  int expected = 0;
  if (!rec_rate_.compare_exchange_strong(expected, frame_rate,
                                         std::memory_order_relaxed)) {
    if (expected != frame_rate) {
      if (!rec_shape_logged_) {
        rec_shape_logged_ = true;
        std::fprintf(stderr,
                     "[hollow_rec] frame rate changed mid-take (%d -> %d) — "
                     "skipping new shape\n",
                     expected, frame_rate);
      }
      return;
    }
  }

  const size_t cap = rec_ring_.size();
  if (cap == 0) return;
  size_t w = rec_w_.load(std::memory_order_relaxed);
  const size_t r = rec_r_.load(std::memory_order_acquire);
  for (int i = 0; i < seg_len; ++i) {
    if (w - r >= cap) break;  // ring full — drop; drain thread is stalled
    rec_ring_[w % cap] = buffer[i];
    ++w;
  }
  rec_w_.store(w, std::memory_order_release);
}

void FlutterCaptureGainProcessor::RecordDrainLoop() {
  bool header_written = false;
  std::vector<int16_t> tmp;
  auto drain = [&]() {
    const size_t cap = rec_ring_.size();
    if (cap == 0 || rec_file_ == nullptr) return;
    size_t r = rec_r_.load(std::memory_order_relaxed);
    const size_t w = rec_w_.load(std::memory_order_acquire);
    if (w == r) return;
    if (!header_written) {
      int rate = rec_rate_.load(std::memory_order_relaxed);
      if (rate <= 0) rate = 48000;
      WriteWavHeader(rec_file_, rate, 0);
      header_written = true;
    }
    tmp.clear();
    while (r != w) {
      // Samples are float in int16 scale (see kFullScale) — clamp + cast.
      float v = rec_ring_[r % cap];
      if (v > 32767.0f) v = 32767.0f;
      if (v < -32768.0f) v = -32768.0f;
      tmp.push_back(static_cast<int16_t>(v));
      ++r;
    }
    rec_r_.store(r, std::memory_order_release);
    std::fwrite(tmp.data(), sizeof(int16_t), tmp.size(), rec_file_);
    rec_data_bytes_ += static_cast<uint32_t>(tmp.size() * sizeof(int16_t));
  };

  while (rec_active_.load(std::memory_order_acquire)) {
    std::this_thread::sleep_for(std::chrono::milliseconds(20));
    drain();
  }
  drain();  // final flush after Stop flipped the flag

  if (rec_file_ != nullptr) {
    if (!header_written) {
      // No frames ever arrived — leave a valid empty WAV.
      WriteWavHeader(rec_file_, 48000, 0);
    }
    PatchWavSizes(rec_file_, rec_data_bytes_);
    std::fclose(rec_file_);
    rec_file_ = nullptr;
    std::fprintf(stderr, "[hollow_rec] wrote %u bytes of capture audio\n",
                 rec_data_bytes_);
  }
}

// ─── Offline mic-test renderer (issue #40 final design) ─────────────────────
// Raw WAV in → the SAME chain live calls run → processed WAV out. A fresh
// processor instance guarantees no interference with (or from) a live call's
// process-global chain state, and running offline sidesteps every
// session-shape trap the loopback-PC test kept hitting (16 kHz APM paths,
// AEC reference effects — see the 2026-08-05 ledger in memory).

namespace {

FILE* OpenReadBinary(const std::string& path) {
#ifdef _WIN32
  int len = MultiByteToWideChar(CP_UTF8, 0, path.c_str(), -1, nullptr, 0);
  if (len <= 0) return nullptr;
  std::wstring w(static_cast<size_t>(len), L'\0');
  MultiByteToWideChar(CP_UTF8, 0, path.c_str(), -1, &w[0], len);
  FILE* f = nullptr;
  if (_wfopen_s(&f, w.c_str(), L"rb") != 0) return nullptr;
  return f;
#else
  return std::fopen(path.c_str(), "rb");
#endif
}

}  // namespace

bool RenderVoiceWavOffline(const std::string& in_path,
                           const std::string& out_path, float gain,
                           bool enhance, float makeup_db, bool dynamic_mode,
                           void* dfn_handle, int dfn_engine,
                           std::string* error, bool input_gate,
                           float input_gate_db) {
  auto fail = [&](const char* msg) {
    if (error) *error = msg;
    return false;
  };

  // Read the whole input — a 10 s 48 kHz mono take is <1 MB.
  std::vector<uint8_t> bytes;
  {
    FILE* in = OpenReadBinary(in_path);
    if (!in) return fail("cannot open input wav");
    std::fseek(in, 0, SEEK_END);
    const long sz = std::ftell(in);
    std::fseek(in, 0, SEEK_SET);
    if (sz < 44) {
      std::fclose(in);
      return fail("input wav too small");
    }
    bytes.resize(static_cast<size_t>(sz));
    const size_t got = std::fread(bytes.data(), 1, bytes.size(), in);
    std::fclose(in);
    if (got != bytes.size()) return fail("input wav read failed");
  }

  auto rd16 = [&](size_t off) -> uint32_t {
    return static_cast<uint32_t>(bytes[off]) |
           (static_cast<uint32_t>(bytes[off + 1]) << 8);
  };
  auto rd32 = [&](size_t off) -> uint32_t {
    return rd16(off) | (rd16(off + 2) << 16);
  };
  if (std::memcmp(bytes.data(), "RIFF", 4) != 0 ||
      std::memcmp(bytes.data() + 8, "WAVE", 4) != 0) {
    return fail("not a RIFF/WAVE file");
  }
  // Chunk scan: tolerate extra chunks even though our own writer is
  // canonical 44-byte.
  int rate = 0;
  bool fmt_ok = false;
  size_t data_off = 0, data_len = 0;
  for (size_t off = 12; off + 8 <= bytes.size();) {
    const uint32_t chunk_len = rd32(off + 4);
    const size_t body = off + 8;
    if (std::memcmp(bytes.data() + off, "fmt ", 4) == 0 &&
        body + 16 <= bytes.size()) {
      const uint32_t audio_format = rd16(body);
      const uint32_t channels = rd16(body + 2);
      rate = static_cast<int>(rd32(body + 4));
      const uint32_t bits = rd16(body + 14);
      fmt_ok = audio_format == 1 && channels == 1 && bits == 16;
    } else if (std::memcmp(bytes.data() + off, "data", 4) == 0) {
      data_off = body;
      data_len = std::min<size_t>(chunk_len, bytes.size() - body);
    }
    off = body + chunk_len + (chunk_len & 1);
  }
  if (!fmt_ok) return fail("input must be mono 16-bit PCM");
  if (rate < 8000 || rate > 192000) return fail("unsupported sample rate");
  if (data_off == 0 || data_len < 2) return fail("no audio data");

  const int frame = rate / 100;  // the chain's 10 ms frame contract
  if (frame <= 0) return fail("rate too low for 10 ms frames");
  const int16_t* pcm = reinterpret_cast<const int16_t*>(bytes.data() + data_off);
  const size_t n = data_len / 2;

  auto* proc = new FlutterCaptureGainProcessor();
  proc->SetGain(gain);
  proc->SetEnhance(enhance);
  proc->SetEnhanceMakeup(makeup_db);
  proc->SetEnhanceDynamic(dynamic_mode);
  proc->SetInputGate(input_gate, input_gate_db);
  if (dfn_handle != nullptr) {
    proc->SetNoiseSuppressAi(true);
    // The caller owns the cached offline handle; nothing is replaced here.
    (void)proc->PublishDfnHandle(dfn_handle, dfn_engine);
  }
  proc->Initialize(rate, 1);

  std::vector<float> buf(static_cast<size_t>(frame));
  std::vector<int16_t> out_pcm;
  out_pcm.reserve(n);
  for (size_t pos = 0; pos + static_cast<size_t>(frame) <= n;
       pos += static_cast<size_t>(frame)) {
    for (int i = 0; i < frame; ++i) {
      buf[static_cast<size_t>(i)] = static_cast<float>(pcm[pos + i]);
    }
    proc->Process(1, frame, frame, buf.data());
    for (int i = 0; i < frame; ++i) {
      float v = buf[static_cast<size_t>(i)];
      if (v > 32767.0f) v = 32767.0f;
      if (v < -32768.0f) v = -32768.0f;
      out_pcm.push_back(static_cast<int16_t>(v));
    }
  }
  delete proc;

  FILE* out = OpenWriteBinary(out_path);
  if (!out) return fail("cannot open output wav");
  const uint32_t out_bytes =
      static_cast<uint32_t>(out_pcm.size() * sizeof(int16_t));
  WriteWavHeader(out, rate, out_bytes);
  std::fwrite(out_pcm.data(), sizeof(int16_t), out_pcm.size(), out);
  std::fclose(out);
  std::fprintf(stderr, "[hollow_rec] offline render: %u bytes at %d Hz\n",
               out_bytes, rate);
  return true;
}

// Capture level meter decay: how fast the peak-hold falls once you stop
// talking. 40 dB/s empties the hold in ~1.5 s from a speech peak, which is
// slow enough that a ~5 Hz UI poll never misses a syllable and fast enough
// that the indicator drops with the voice rather than trailing it.
constexpr float kLevelDecayDbPerFrame = 0.4f;  // 40 dB/s at 10 ms frames
constexpr float kLevelFloorDb = -100.0f;

// Frame RMS -> decaying peak-hold, in dBFS. Runs in BOTH enhance modes and
// while muted: the caller decides what mute means (the app already gates the
// speaking indicator on its own mute flag, and freezing the meter here would
// strand it at the last pre-mute value).
//
// Measured right after the denoiser and before the chain, so the number is
// the voice as captured — independent of where the servo has currently set
// the trim, which by design drives every mic to the same output level and
// would flatten exactly the differences a VAD needs.
void FlutterCaptureGainProcessor::MeasureCaptureLevel(int num_bands,
                                                      int buffer_size,
                                                      const float* buffer) {
  // Same shape rule as the chain below: a fullband mono frame is the real
  // capture; anything else, measure the first band/channel segment only.
  const bool fullband_mono = buffer_size == sample_rate_ / 100;
  const int seg_len = fullband_mono
                          ? buffer_size
                          : (num_bands > 1 ? buffer_size / num_bands
                                           : buffer_size);
  float held = level_db_.load(std::memory_order_relaxed);
  held -= kLevelDecayDbPerFrame;
  if (seg_len > 0) {
    double sumsq = 0.0;
    for (int i = 0; i < seg_len; ++i) {
      const double v = static_cast<double>(buffer[i]);
      sumsq += v * v;
    }
    const float rms =
        static_cast<float>(std::sqrt(sumsq / static_cast<double>(seg_len)));
    const float rms_db =
        20.0f * std::log10(std::max(rms, kLogFloor) / kFullScale);
    if (rms_db > held) held = rms_db;  // instant attack
  }
  if (held < kLevelFloorDb) held = kLevelFloorDb;
  level_db_.store(held, std::memory_order_relaxed);
}

// Input gate (#160) timing. The hold carries a word's quiet tail and the gaps
// between words (a trailing consonant sits well under speech level); the
// open ramp is short enough that the first syllable's onset survives and
// long enough not to click; the close fade only runs once the hold is over.
// A frame is judged in blocks, so an onset late in a frame opens the gate
// there instead of a frame later.
constexpr int kInputGateHoldFrames = 40;  // 400 ms
constexpr float kInputGateOpenMs = 5.0f;
constexpr float kInputGateCloseMs = 25.0f;
constexpr float kInputGateBlockMs = 2.5f;

namespace {

// Scales n samples by a gain moving from g toward `before` until sample
// `from`, then toward `after`, by at most up/down a sample. Returns the gain
// it ends on.
float RampInputGate(float* x, int n, float g, float before, int from,
                    float after, float up, float down) {
  for (int i = 0; i < n; ++i) {
    const float target = i < from ? before : after;
    if (g < target) {
      g = std::min(target, g + up);
    } else if (g > target) {
      g = std::max(target, g - down);
    }
    x[i] *= g;
  }
  return g;
}

}  // namespace

void FlutterCaptureGainProcessor::InputGateShape(int num_bands,
                                                 int buffer_size, int* seg_len,
                                                 int* segments,
                                                 float* per_ms) const {
  if (num_bands > 1 && buffer_size % num_bands == 0) {
    *seg_len = buffer_size / num_bands;
    *segments = num_bands;
    *per_ms = static_cast<float>(*seg_len) / 10.0f;
  } else {
    *seg_len = buffer_size;
    *segments = 1;
    *per_ms = static_cast<float>(sample_rate_) / 1000.0f;
  }
  if (*per_ms < 1.0f) *per_ms = 1.0f;
}

void FlutterCaptureGainProcessor::MeasureInputGate(int num_bands,
                                                   int buffer_size,
                                                   const float* buffer) {
  if (!input_gate_ran_) {
    // Switched on: a stream that just started is closed until something is
    // loud; one already sending fades out from full sound, never a click.
    input_gate_ran_ = true;
    input_gate_hold_left_ = 0;
    input_gate_gain_ = input_gate_fresh_ ? 0.0f : 1.0f;
  }
  const float threshold = input_gate_db_.load(std::memory_order_relaxed);
  int seg_len = 0, segments = 0;
  float per_ms = 1.0f;
  InputGateShape(num_bands, buffer_size, &seg_len, &segments, &per_ms);
  const int block =
      std::max(1, static_cast<int>(per_ms * kInputGateBlockMs + 0.5f));
  // The first band (or the fullband frame) decides, blocks of it in turn.
  double total = 0.0;
  int onset = -1;
  for (int start = 0; start < seg_len; start += block) {
    const int stop = std::min(seg_len, start + block);
    double sumsq = 0.0;
    for (int i = start; i < stop; ++i) {
      const double v = static_cast<double>(buffer[i]);
      sumsq += v * v;
    }
    total += sumsq;
    if (onset < 0) {
      const float rms = static_cast<float>(
          std::sqrt(sumsq / static_cast<double>(stop - start)));
      const float db =
          20.0f * std::log10(std::max(rms, kLogFloor) / kFullScale);
      if (db >= threshold) onset = start;
    }
  }
  input_gate_onset_ = onset;
  const float rms =
      seg_len > 0
          ? static_cast<float>(std::sqrt(total / static_cast<double>(seg_len)))
          : 0.0f;
  const float db = 20.0f * std::log10(std::max(rms, kLogFloor) / kFullScale);
  float held = input_gate_level_db_.load(std::memory_order_relaxed) -
               kLevelDecayDbPerFrame;
  if (db > held) held = db;
  if (held < kLevelFloorDb) held = kLevelFloorDb;
  input_gate_level_db_.store(held, std::memory_order_relaxed);
}

void FlutterCaptureGainProcessor::ApplyInputGate(int num_bands,
                                                 int buffer_size,
                                                 float* buffer) {
  // Before the onset the gate keeps the course it had: open while a hold
  // runs into this frame, else shut.
  const float before = input_gate_hold_left_ > 0 ? 1.0f : 0.0f;
  float after;
  int from = 0;
  bool open;
  if (input_gate_onset_ >= 0) {
    from = input_gate_onset_;
    after = 1.0f;
    input_gate_hold_left_ = kInputGateHoldFrames;
    open = true;
  } else if (input_gate_hold_left_ > 0) {
    --input_gate_hold_left_;
    after = 1.0f;
    open = true;
  } else {
    after = 0.0f;
    open = false;
  }
  input_gate_open_.store(open, std::memory_order_relaxed);
  int seg_len = 0, segments = 0;
  float per_ms = 1.0f;
  InputGateShape(num_bands, buffer_size, &seg_len, &segments, &per_ms);
  const float up = 1.0f / (kInputGateOpenMs * per_ms);
  const float down = 1.0f / (kInputGateCloseMs * per_ms);
  const float g = input_gate_gain_;
  float end = g;
  for (int s = 0; s < segments; ++s) {
    end = RampInputGate(buffer + s * seg_len, seg_len, g, before, from, after,
                        up, down);
  }
  input_gate_gain_ = end;
}

void FlutterCaptureGainProcessor::ReleaseInputGate(int num_bands,
                                                   int buffer_size,
                                                   float* buffer) {
  input_gate_open_.store(true, std::memory_order_relaxed);
  input_gate_level_db_.store(-100.0f, std::memory_order_relaxed);
  const float g = input_gate_gain_;
  if (g < 1.0f) {
    int seg_len = 0, segments = 0;
    float per_ms = 1.0f;
    InputGateShape(num_bands, buffer_size, &seg_len, &segments, &per_ms);
    const float up = 1.0f / (kInputGateOpenMs * per_ms);
    float end = g;
    for (int s = 0; s < segments; ++s) {
      end = RampInputGate(buffer + s * seg_len, seg_len, g, 1.0f, 0, 1.0f, up,
                          up);
    }
    input_gate_gain_ = end;
  }
  // Pure pass-through from here on: the buffer is not touched again.
  if (input_gate_gain_ >= 1.0f) input_gate_ran_ = false;
}

void FlutterCaptureGainProcessor::ProcessChain(int num_bands, int buffer_size,
                                               float* buffer) {
  ProcessDfn(num_bands, buffer_size, buffer);
  MeasureCaptureLevel(num_bands, buffer_size, buffer);
  const float gain = gain_.load(std::memory_order_relaxed);
  const bool enhance = enhance_.load(std::memory_order_relaxed);
  const bool dynamic = dynamic_.load(std::memory_order_relaxed);
  const bool muted = muted_.load(std::memory_order_relaxed);
  const bool servo_hold = servo_hold_.load(std::memory_order_relaxed);
  const float makeup_db =
      dynamic ? kDynMakeupDb : makeup_db_.load(std::memory_order_relaxed);

  // Layout truth (2026-07-18 Pixel field test — the CRITICAL note in
  // ProcessDfn has the wrapper-source receipts): the buffer is channel 0's
  // LIVE FULLBAND samples — one 10 ms frame at sample_rate_ — while
  // num_bands / channels_ are the APM's INTERNAL metadata, NOT this
  // buffer's layout. Recognize that frame by its size and run the FULL
  // chain on it. Until this fix, 48 kHz-native devices (Pixel, Linux)
  // always reported num_bands=3 and rode the linear-gains-only split
  // branch below — they never got the EQ, de-esser, or limiter. The
  // split-band and multi-channel interpretations survive below ONLY as
  // insurance for an unknown wrapper whose shape doesn't match.
  const bool fullband_mono = buffer_size == sample_rate_ / 100;

  if (!enhance) {
    // Legacy path — flat gain + -3 dBFS soft limiter.
    //
    // A per-sample NONLINEARITY run independently across concatenated
    // split bands would wreck the spectral balance on recombination, so
    // the limiter runs only on a shape known to be fullband (which per
    // the layout note above is every real capture); an unknown shape
    // gets the LINEAR gain only — that commutes with any filterbank and
    // is always safe.
    if (num_bands > 1 && !fullband_mono) {
      if (gain != 1.0f) {
        for (int i = 0; i < buffer_size; ++i) {
          buffer[i] *= gain;
        }
      }
    } else {
      for (int i = 0; i < buffer_size; ++i) {
        buffer[i] = SoftLimitLegacy(buffer[i] * gain);
      }
    }
    return;
  }

  const float manual_trim = gain * kEnhanceTrimScale;
  const float inv_ratio_m1 = (1.0f / kCompRatio) - 1.0f;

  // Segment length carrying ONE time-aligned gain trace: the samples of
  // band 0 (split-band) or of one channel (fullband). The effective layout
  // overrides the APM metadata for the known fullband mono frame (see the
  // layout note above) — that is what routes Pixel/Linux 48 kHz captures
  // into the full chain instead of the split-band branch.
  const int chans_raw = std::min(std::max(channels_, 1), kMaxChannels);
  const int eff_bands = fullband_mono ? 1 : num_bands;
  const int eff_chans = fullband_mono ? 1 : chans_raw;
  const int seg_len = eff_bands > 1
                          ? buffer_size / eff_bands
                          : buffer_size / eff_chans;

  // --- Dynamic-mode servo (frame-rate, speech-gated) -------------------------
  // Measures the PRE-trim RMS of the first segment (band0 / channel 0 — the
  // one real mic), slews the trim toward (target - meter), then the trim is
  // de-zippered per sample in the processing loops below.
  // FROZEN while muted (the APM keeps feeding real mic audio here with the
  // outbound track disabled) and while share audio is active anywhere on the
  // device (room bleed passes the speech floor continuously) — adapting to
  // non-speech buries the voice.
  if (dynamic && seg_len > 0 && !muted && !servo_hold) {
    double sumsq = 0.0;
    for (int i = 0; i < seg_len; ++i) {
      const double v = static_cast<double>(buffer[i]);
      sumsq += v * v;
    }
    const float rms = static_cast<float>(
        std::sqrt(sumsq / static_cast<double>(seg_len)));
    const float rms_db =
        20.0f * std::log10(std::max(rms, kLogFloor) / kFullScale);
    if (rms_db > kDynSpeechFloorDb) {
      // Frame duration: subband samples tick at fs/num_bands.
      const float frame_sec =
          static_cast<float>(seg_len) *
          static_cast<float>(eff_bands > 1 ? eff_bands : 1) /
          static_cast<float>(sample_rate_);
      if (!dyn_meter_primed_) {
        // First speech: snap straight to the right level (nothing has been
        // heard at the wrong level yet), then servo slowly from there.
        dyn_meter_primed_ = true;
        dyn_meter_db_ = rms_db;
        dyn_trim_db_ = std::min(std::max(kDynTargetRmsDb - rms_db,
                                         kDynTrimMinDb),
                                kDynTrimMaxDb);
      } else {
        const float meter_alpha =
            std::min(frame_sec / kDynMeterTauSec, 1.0f);
        dyn_meter_db_ += meter_alpha * (rms_db - dyn_meter_db_);
        const float desired = std::min(
            std::max(kDynTargetRmsDb - dyn_meter_db_, kDynTrimMinDb),
            kDynTrimMaxDb);
        float step = desired - dyn_trim_db_;
        const float max_up = kDynUpDbPerSec * frame_sec;
        const float max_down = kDynDownDbPerSec * frame_sec;
        if (step > max_up) step = max_up;
        if (step < -max_down) step = -max_down;
        dyn_trim_db_ += step;
      }
    }
  }
  const float trim_target =
      dynamic ? std::pow(10.0f, dyn_trim_db_ * 0.05f) : manual_trim;

  // Fill the per-sample trim trace (de-zippered in dynamic mode; constant in
  // manual mode). Shared time-aligned across channels/bands.
  if (seg_len <= 0 || seg_len > kMaxBandLen) {
    // Shape we don't understand — constant trim, no chain.
    for (int i = 0; i < buffer_size; ++i) {
      buffer[i] = SoftLimitLegacy(buffer[i] * trim_target);
    }
    return;
  }
  for (int i = 0; i < seg_len; ++i) {
    dyn_trim_lin_ += (1.0f - dyn_smooth_alpha_) * (trim_target - dyn_trim_lin_);
    band_gain_[i] = dyn_trim_lin_;
  }

  if (eff_bands > 1) {
    // Split-band INSURANCE branch (unknown wrapper shape only — every real
    // capture is the fullband mono frame handled below; see the layout
    // note): the biquad EQ and the limiter are only valid on recombined
    // FULLBAND audio, so they are skipped here. The compressor's per-sample
    // gain is computed on band0 (where nearly all speech energy lives) and
    // re-applied TIME-ALIGNED to the higher bands — subband samples with
    // the same index describe the same instant, and a linear gain commutes
    // with the filterbank. WebRTC's own downstream limiter still prevents
    // hard clipping.
    ChannelState& s = ch_[0];
    for (int i = 0; i < seg_len; ++i) {
      float t = band_gain_[i];
      float v = buffer[i] * t;
      // Gate + upward compression (dynamic mode only): computed on band0
      // (where nearly all speech energy lives), ridden to the higher bands
      // via band_gain_ like the compressor's gain — a linear gain commutes
      // with the filterbank.
      if (dynamic) {
        const float gs =
            std::pow(10.0f, GateUpwardGainDb(s, std::fabs(v)) * 0.05f);
        v *= gs;
        t *= gs;
      }
      const float av = std::fabs(v);
      const float level_db =
          20.0f * std::log10(std::max(av, kLogFloor) / kFullScale);
      const float over = level_db - kCompThresholdDb;
      float yg;
      if (2.0f * over <= -kCompKneeDb) {
        yg = level_db;
      } else if (2.0f * over >= kCompKneeDb) {
        yg = kCompThresholdDb + over / kCompRatio;
      } else {
        const float tt = over + kCompKneeDb * 0.5f;
        yg = level_db + inv_ratio_m1 * tt * tt / (2.0f * kCompKneeDb);
      }
      const float xl = level_db - yg;
      s.comp_y1 = std::max(
          xl, comp_alpha_r_ * s.comp_y1 + (1.0f - comp_alpha_r_) * xl);
      s.comp_yl =
          comp_alpha_a_ * s.comp_yl + (1.0f - comp_alpha_a_) * s.comp_y1;
      const float g = std::pow(10.0f, (makeup_db - s.comp_yl) * 0.05f);
      band_gain_[i] = t * g;
      buffer[i] = v * g;
    }
    for (int b = 1; b < eff_bands; ++b) {
      float* band = buffer + b * seg_len;
      for (int i = 0; i < seg_len; ++i) {
        band[i] = band[i] * band_gain_[i];
      }
    }
    return;
  }

  // Fullband: the known wrapper frame is channel 0 only (eff_chans == 1);
  // the deinterleaved multi-channel interpretation survives for a
  // bands==1 shape that is NOT the 10 ms mono frame. Run the full chain
  // per channel; anything beyond kMaxChannels gets the legacy path.
  if (!fullband_mono &&
      (channels_ > kMaxChannels || buffer_size % chans_raw != 0)) {
    for (int i = 0; i < buffer_size; ++i) {
      buffer[i] = SoftLimitLegacy(buffer[i] * gain);
    }
    return;
  }
  const int frames = seg_len;

  for (int chan = 0; chan < eff_chans; ++chan) {
    ChannelState& s = ch_[chan];
    float* x = buffer + chan * frames;
    for (int i = 0; i < frames; ++i) {
      // Trim (per-sample trace, shared time-aligned across channels).
      float v = x[i] * band_gain_[i] + kDenormal;
      // EQ: 7 fixed biquads, Direct Form I.
      for (int f = 0; f < kNumEqStages; ++f) {
        Biquad& bq = s.eq[f];
        const float y = bq.b0 * v + bq.b1 * bq.x1 + bq.b2 * bq.x2 -
                        bq.a1 * bq.y1 - bq.a2 * bq.y2 + kDenormal;
        bq.x2 = bq.x1;
        bq.x1 = v;
        bq.y2 = bq.y1;
        bq.y1 = y;
        v = y;
      }
      // Gate + upward compression (dynamic mode only) between EQ and
      // compressor: gate BEFORE the compressor so its makeup can never lift
      // the pause noise floor.
      if (dynamic) {
        v *= std::pow(10.0f, GateUpwardGainDb(s, std::fabs(v)) * 0.05f);
      }
      // Compressor: Giannoulis soft-knee gain computer + decoupled smooth
      // peak detector, single dB-domain gain, single multiply.
      const float av = std::fabs(v);
      const float level_db =
          20.0f * std::log10(std::max(av, kLogFloor) / kFullScale);
      const float over = level_db - kCompThresholdDb;
      float yg;
      if (2.0f * over <= -kCompKneeDb) {
        yg = level_db;
      } else if (2.0f * over >= kCompKneeDb) {
        yg = kCompThresholdDb + over / kCompRatio;
      } else {
        const float t = over + kCompKneeDb * 0.5f;
        yg = level_db + inv_ratio_m1 * t * t / (2.0f * kCompKneeDb);
      }
      const float xl = level_db - yg;  // gain reduction, dB >= 0
      s.comp_y1 = std::max(
          xl, comp_alpha_r_ * s.comp_y1 + (1.0f - comp_alpha_r_) * xl);
      s.comp_yl =
          comp_alpha_a_ * s.comp_yl + (1.0f - comp_alpha_a_) * s.comp_y1;
      v *= std::pow(10.0f, (makeup_db - s.comp_yl) * 0.05f);
      // De-esser (see the constants block): split v = lp + hf at a fixed
      // lowpass, duck ONLY hf, keyed on the HF/fullband envelope ratio with
      // a level gate. AFTER the compressor so the full cut lands on the
      // output (pre-comp de-essing gave ~half back: a ducked ess compresses
      // less, so makeup re-lifted it — harness-measured). The ratio key is
      // invariant to the comp's broadband gain. Reconstruction at zero cut
      // is exact by construction.
      {
        Biquad& dl = s.deess_lp;
        const float lp = dl.b0 * v + dl.b1 * dl.x1 + dl.b2 * dl.x2 -
                         dl.a1 * dl.y1 - dl.a2 * dl.y2 + kDenormal;
        dl.x2 = dl.x1;
        dl.x1 = v;
        dl.y2 = dl.y1;
        dl.y1 = lp;
        const float hf = v - lp;
        Biquad& dh = s.deess_hp;
        const float hp1 = dh.b0 * v + dh.b1 * dh.x1 + dh.b2 * dh.x2 -
                          dh.a1 * dh.y1 - dh.a2 * dh.y2 + kDenormal;
        dh.x2 = dh.x1;
        dh.x1 = v;
        dh.y2 = dh.y1;
        dh.y1 = hp1;
        Biquad& dh2 = s.deess_hp2;
        const float hp = dh2.b0 * hp1 + dh2.b1 * dh2.x1 + dh2.b2 * dh2.x2 -
                         dh2.a1 * dh2.y1 - dh2.a2 * dh2.y2 + kDenormal;
        dh2.x2 = dh2.x1;
        dh2.x1 = hp1;
        dh2.y2 = dh2.y1;
        dh2.y1 = hp;
        const float ahf = std::fabs(hp);
        const float afb = std::fabs(v);
        const float ah = ahf > s.de_env_hf ? de_env_alpha_a_ : de_env_alpha_r_;
        s.de_env_hf = ah * s.de_env_hf + (1.0f - ah) * ahf + kDenormal;
        const float af = afb > s.de_env_fb ? de_env_alpha_a_ : de_env_alpha_r_;
        s.de_env_fb = af * s.de_env_fb + (1.0f - af) * afb + kDenormal;
        const float hf_db =
            20.0f * std::log10(std::max(s.de_env_hf, kLogFloor) / kFullScale);
        const float fb_db =
            20.0f * std::log10(std::max(s.de_env_fb, kLogFloor) / kFullScale);
        float ra = (hf_db - fb_db - kDeEssRatioZeroDb) /
                   (kDeEssRatioFullDb - kDeEssRatioZeroDb);
        ra = std::min(std::max(ra, 0.0f), 1.0f);
        float lv = (fb_db - kDeEssLevelFloorDb) / kDeEssLevelRampDb;
        lv = std::min(std::max(lv, 0.0f), 1.0f);
        const float ct = kDeEssMaxCutDb * ra * ra * (3.0f - 2.0f * ra) * lv *
                         lv * (3.0f - 2.0f * lv);
        const float ac = ct > s.de_cut_db ? de_cut_alpha_a_ : de_cut_alpha_r_;
        s.de_cut_db = ac * s.de_cut_db + (1.0f - ac) * ct;
        v = lp + hf * std::pow(10.0f, -s.de_cut_db * 0.05f);
      }
      // Limiter: gain-smoothed (never memoryless) peak limiter into a tanh
      // safety net. Fast attack catches overs; slow release avoids pumping.
      const float pv = std::fabs(v);
      const float target = pv > kLimCeiling ? kLimCeiling / pv : 1.0f;
      if (target < s.lim_gr) {
        s.lim_gr = lim_alpha_a_ * s.lim_gr + (1.0f - lim_alpha_a_) * target;
      } else {
        s.lim_gr = lim_alpha_r_ * s.lim_gr + (1.0f - lim_alpha_r_) * target;
      }
      x[i] = SoftLimitSafety(v * s.lim_gr);
    }
  }
}

}  // namespace flutter_webrtc_plugin
