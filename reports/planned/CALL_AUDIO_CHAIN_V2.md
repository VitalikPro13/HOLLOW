# Call audio chain v2: DPDFNet, new dynamics, full settings

Status: APPROVED by Vitalik (Dec 12 2026, decisions in section 9). Build starts next session.
Plan item: HOLLOW_PLAN "Call audio rework, measured". Private working notes: tmp6.txt.

## 1. What we know (measured Dec 12)

- Noise suppression: DPDFNet-2 48 kHz HR beat RNNoise by ear on every take and on the
  private evaluation set (145 clips: voices, languages, devices, noises, rooms). Mean scores:
  DNSMOS OVRL 3.17 vs 2.96 (RNNoise only) vs 2.55 (app today); ViSQOL 3.40 vs 3.16 vs 2.67.
  Speech level kept within 0.2 to 1.7 dB.
- Engine: our own Rust port (`rust/hollow_dpdf`, branch `audio/dpdfnet-rs`), f16 weights
  (5.2 MB, committed), 0.81 ms per 10 ms frame on an iPhone 13 mini, about 0.6 ms on an M4
  and an AVX2 PC. Output delay 50 ms (40 ms model look-ahead + 10 ms framing) vs about 10 ms
  for RNNoise.
- The "shallow call" sound is the dynamics, not the EQ. Today's chain lifts room silence by
  13 dB and knocks by 7 dB and sits on the limiter; it is the lowest-scoring chain on the set,
  below the raw mic. Its one real win is loudness evenness (16 LU spread down to 3.5 LU).
  The static EQ costs about nothing on any score and sounds good by ear.
- An OBS-style upward compressor with a floor (its boost fades to zero below
  (threshold - 60) / 2 dB) halves the spread (10.6 LU) without lifting silence. That is the
  target shape, plus a slow leveler.
- DPDFNet weak spots the chain must handle: 8 kHz Bluetooth call-mode input (scores below the
  raw mic), whisper (cut by about 12 dB), laughter (ViSQOL 2.92 vs 3.96 raw), reverberant
  rooms (suppressed tails sound choppy).

## 2. Targets (judged on the private evaluation set, then by blind listening)

| Measure | App today | Target |
|---|---|---|
| DNSMOS OVRL, all clips | 2.55 | at least DPDFNet alone (3.17) |
| ViSQOL, clips with a reference | 2.67 | at least DPDFNet + EQ (3.31) |
| Room silence lift | +13 dB | 0 dB or lower |
| Knock lift in pauses | +7 dB | 0 dB or lower |
| Loudness spread on one speaker | 3.5 LU | 6 LU or less |
| Speech kept | n/a | no worse than -1 dB |
| True peak | -1 dBTP (on the limiter) | -1 dBTP, limiter rarely active |
| 8 kHz Bluetooth input | below raw | at least raw |

## 3. The chain (48 kHz, 10 ms frames, capture side only)

```
mic -> OS/WebRTC capture (AEC; AGC off)
    -> 0 sanitize (non-finite samples to 0, reset NS state on a non-finite output)
    -> 1 input gate (#160 manual threshold, unchanged, off by default)
    -> 2 noise suppression   DPDFNet-2 | RNNoise | off      (+ strength)
    -> 3 high-pass           80 Hz default, 24 dB/oct
    -> 4 EQ                  "Studio" curve default (today's curve), parametric
    -> 5 de-esser            unchanged
    -> 6 leveler             slow, speech-gated, frozen in pauses and while muted
    -> 7 upward compressor   with a floor (OBS shape)
    -> 8 compressor          gentle, peaks only
    -> 9 limiter             -1 dBTP ceiling
    -> 10 tanh safety         unchanged
-> Opus
```

Starting values, to be tuned (section 6):

| Stage | Parameters (start) | Range in settings |
|---|---|---|
| Noise suppression | Automatic (DPDFNet-2, RNNoise on weak or narrowband input), strength 100% | engine: Automatic, DPDFNet, RNNoise, Off; strength 0-100% (attenuation limit, mixes some original back) |
| High-pass | 80 Hz | Off, 60, 80, 100, 120, 150 Hz |
| EQ | Studio (low shelf 110 Hz +6, peaks 291 Hz -3, 3 kHz +2, 7 kHz +3.5, 12 kHz +1.5) | presets Flat, Studio, Warm, Bright, Custom; per band frequency, gain, Q |
| De-esser | as today | amount |
| Leveler | target -18 dBFS speech RMS, up to +12/-12 dB, 3 dB/s, moves only on speech | target, max boost |
| Upward compressor | threshold -28 dB, ratio 0.7:1, knee 10, attack 10 ms, release 100 ms, floor at (threshold - 60) / 2 | threshold, ratio, floor, attack, release, knee |
| Compressor | threshold -16 dB, ratio 3:1, attack 6 ms, release 150 ms, makeup auto | threshold, ratio, attack, release, makeup |
| Limiter | ceiling -1 dBTP, release 60 ms | ceiling, release |

Rules that come from the measurements:
- Nothing after noise suppression may raise a pause: the leveler freezes when the denoiser's
  voice probability is low, and the upward compressor has its floor. The eval gates "silence
  lift <= 0" and "knock lift <= 0" pin this.
- Narrowband input (capture or device at 16 kHz or less, Bluetooth hands-free) uses RNNoise
  in Automatic mode; DPDFNet is fullband-trained and does worse there.
- Low-end devices (0.15.2, Vitalik Dec 14): Automatic uses RNNoise where the OS reports 4 or
  fewer logical CPU threads. DPDFNet kept real time on a 2-core sharer, so no timing verdict
  fired, yet it cost about 18% of the screen share frame rate. A choice by name is kept.
- Weak devices: Automatic only. A device that cannot keep real time (calibration fast frames
  over 5 ms, re-timed later; or live median over 5 ms and p99 over 8 ms in two 5 s windows)
  falls back to RNNoise and Settings says so. An engine chosen by name is never judged on time
  (Vitalik, Dec 13: DPDFNet is the default; device pass: iPhone 13 mini 2.1-2.4 ms, M4 2-3 ms
  per frame on the capture thread, the M4 gap vs calibration being clock scaling).
- The strength control (attenuation limit) is the planned answer to whisper, laughter and
  reverb tails; its default comes from tuning.

## 4. Where it runs: one Rust implementation (DECIDED)

Today every DSP stage exists three times (C++ for Windows/Linux, Objective-C for macOS/iOS,
Java for Android) and only noise suppression is shared Rust (hollow_dfn, called by dlsym).
Recommended: move the WHOLE post-processing chain (stages 0 to 10) into one Rust crate
(`hollow_voice`, next to hollow_dpdf), called once per 10 ms frame through the existing C
ABI. The three ports keep only glue: buffers, settings, level readouts, the gate.
- One implementation to tune, test and ship; the offline rig and the evaluation set run the
  exact production code on every platform.
- Settings become one struct (serde) passed whole, so no stage can drift between platforms.
- Cost: a migration of each port's stages; the call path does not change.

DFN3 is removed entirely (rejected by ear and on the set), which drops the deep_filter and
tract dependencies from hollow_core. The Rust DPDFNet port is the default noise suppressor on
every platform; RNNoise stays only as the lightweight alternative (a user choice, plus the
automatic narrowband and can't-keep-up cases in section 3).

Delay: the port adds 10 ms of framing on top of the model's 40 ms look-ahead. Removing that
10 ms is a goal of the integration (the capture processor already hands us 10 ms frames, so
the port should not need its own extra buffering); measure the end-to-end delay before and
after.

## 5. Settings (wireframe; widgets are Hollow components, copy is draft)

Settings > Audio & video > Voice (the simple view stays simple):

```
Voice
  Noise suppression                      [on ]   Removes keyboard, fan and room noise
  Voice enhancement                      [on ]   EQ and gentle dynamics for a clear voice
  Automatic level                        [on ]   Keeps your level steady
  Gain                                   ----o----  (only when Automatic level is off)
  Hear yourself                          [Test microphone]
Advanced
  Voice processing                       [Customize]   Preset: Default
```

Customize opens a dialog on desktop and a full page on phones:

```
Voice processing                                   Preset [Default v]  [Reset]
  Live: [Test microphone]  Processed | Original    input ||||||....   reduction ||....
  ---------------------------------------------------------------------------
  Noise suppression     [on ]  Engine [Automatic v]  Strength ------o 100%
                               Running: DPDFNet (0.8 ms per frame)
  High-pass filter      [on ]  [80 Hz v]
  EQ                    [on ]  Preset [Studio v]
                               (curve preview)  band list: freq / gain / Q
  De-esser              [on ]  Amount ----o---
  Automatic level       [on ]  Target ----o---   Max boost ----o---
  Upward compressor     [on ]  Threshold, Ratio, Floor, Attack, Release, Knee
  Compressor            [on ]  Threshold, Ratio, Attack, Release, Makeup
  Limiter               [on ]  Ceiling, Release
```

- Presets: Default (tuned), Natural (noise suppression + high-pass only), Broadcast (more
  compression), Custom (any edit). Reset returns to Default.
- Every stage shows a live gain-reduction or boost readout while the mic test runs.
- Settings are per device (mics differ), not synced between devices. Stored as one versioned
  JSON value; unknown fields are ignored so older builds keep working.
- Hover help on desktop only; nothing on long-press (touch).

## 6. Tuning procedure

1. Build `hollow_voice` offline first; the rig runs it on the private evaluation set.
2. Grid over the few parameters that matter (noise suppression strength; upward threshold,
   ratio, floor; compressor threshold, ratio, release; leveler target and max boost), each
   candidate scored on all clips.
3. Keep only candidates that pass the hard gates (silence and knock lift, true peak, speech
   kept, narrowband at least raw); rank by DNSMOS OVRL and ViSQOL; check the weak-spot groups
   (whisper, laughter, reverb) separately.
4. Three finalists plus the app today, raw and DPDFNet alone go into a blind MUSHRA page for
   Vitalik and friends; the winner becomes Default.

## 7. Call delay meter

A small readout in the call UI (next to the Direct / Relayed / Forwarder badge): estimated
mouth-to-ear delay in ms = half the WebRTC round trip + jitter buffer delay + our capture
chain delay (known: 50 ms with DPDFNet) + an output allowance. Green under 150 ms, amber
150 to 300 ms, red above. Desktop hover shows the breakdown; on phones, tapping the badge
opens the call info sheet with it.

## 8. Build order (next session)

1. `hollow_voice` crate: stages 0 to 10 in Rust, settings struct, C ABI; hollow_dpdf as its
   noise suppressor, RNNoise as fallback; unit tests per stage; offline rig on the eval set.
2. Tuning (section 6) and the blind test.
3. Native glue in the three ports (stages move out of C++/ObjC/Java), DFN3 removed.
4. Settings UI (simple view, Customize dialog/page, presets, live meters).
5. Delay meter.
6. Device passes: Windows (after H1, the 16 kHz capture), macOS, Linux, iPhone, Android,
   Bluetooth headset; field check with a friend.

Separate and still open: H1, Windows capture runs through the Voice Capture DMO at 16 kHz;
until fixed, Windows senders would land on the narrowband path.

## 9. Decisions (Vitalik, Dec 12 2026)

1. One Rust implementation of the whole chain (`hollow_voice`): YES.
2. DFN3 removed entirely: YES. The Rust DPDFNet port is the default on all platforms; RNNoise
   stays as the very lightweight alternative.
3. Trim the port's extra 10 ms of framing during integration: YES, wanted.
4. Settings per device, not synced: YES.
5. Presets Default, Natural, Broadcast, Custom: YES.
