// #160: the manual input threshold in the capture post-processor.
//
// Built by run_native_tests.sh (mode input-gate) under AddressSanitizer
// against the REAL FlutterCaptureGainProcessor (the Windows and Linux port).
// Every check compares a gated processor with an ungated twin fed the same
// frames: the gate sits after the chain and never feeds back into it, so the
// twin's output is exactly what the gate scales. Each check runs without a
// voice handle (frames pass through) and with a fake stateful one standing in
// for hollow_core's Rust chain.
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <vector>

#include "flutter_capture_gain_processor.h"
#include "hollow_voice_binding.h"

using flutter_webrtc_plugin::FlutterCaptureGainProcessor;

// A stand-in for the Rust chain with state carried across frames (a one-pole
// smoother and a level-dependent gain), so any feedback from the gate into
// the chain would show. The binding is never bound: no create runs.
namespace {
struct FakeChain {
  float y1 = 0.0f;
  float g = 1.0f;
};
}  // namespace

namespace hollow_voice {
bool Bind() { return false; }
bool IsBound() { return false; }
void* Create(int, const char*) { return nullptr; }
int SetSettings(void*, const char*) { return 0; }
int Process(void* handle, float* buf, int len, int) {
  auto* c = static_cast<FakeChain*>(handle);
  for (int i = 0; i < len; ++i) {
    c->y1 = 0.6f * buf[i] + 0.4f * c->y1;
    c->g = 0.999f * c->g + 0.001f * (std::fabs(c->y1) > 3000.0f ? 0.5f : 1.5f);
    buf[i] = c->y1 * c->g;
  }
  return 0;
}
void SetMuted(void*, bool) {}
void SetHold(void*, bool) {}
void Reset(void* handle) { *static_cast<FakeChain*>(handle) = FakeChain(); }
int Stats(void*, HollowVoiceStats*) { return 1; }
void Free(void* handle) { delete static_cast<FakeChain*>(handle); }
}  // namespace hollow_voice

namespace {

constexpr int kRate = 48000;
constexpr int kFrame = kRate / 100;

int g_failures = 0;

void Expect(bool ok, const char* what) {
  if (!ok) {
    std::fprintf(stderr, "FAIL: %s\n", what);
    ++g_failures;
  }
}

// One 10 ms frame of a 440 Hz tone whose PEAK is `peak_db` dBFS, in the
// processor's int16-scale floats, continuing the phase across frames.
std::vector<float> Tone(float peak_db, int frame_index) {
  std::vector<float> f(kFrame);
  const float amp = 32768.0f * std::pow(10.0f, peak_db / 20.0f);
  for (int i = 0; i < kFrame; ++i) {
    const double t = static_cast<double>(frame_index * kFrame + i) / kRate;
    f[i] = amp * static_cast<float>(std::sin(2.0 * M_PI * 440.0 * t));
  }
  return f;
}

FlutterCaptureGainProcessor* Make(bool chain) {
  auto* p = new FlutterCaptureGainProcessor();
  if (chain) (void)p->PublishVoiceHandle(new FakeChain(), kRate);
  p->Initialize(kRate, 1);
  return p;
}

bool SameBits(const std::vector<float>& a, const std::vector<float>& b) {
  return std::memcmp(a.data(), b.data(), a.size() * sizeof(float)) == 0;
}

bool AllZero(const std::vector<float>& a) {
  for (float v : a) {
    if (v != 0.0f) return false;
  }
  return true;
}

// Off = the processor as it was before the gate existed: never configured,
// configured off, and switched off after running on all give the ungated
// output bit for bit.
void OffIsUntouched(bool chain) {
  auto* plain = Make(chain);
  auto* off = Make(chain);
  auto* was_on = Make(chain);
  off->SetInputGate(false, -40.0f);
  was_on->SetInputGate(true, -40.0f);
  for (int n = 0; n < 200; ++n) {
    if (n == 100) was_on->SetInputGate(false, -40.0f);
    // Speech-like level changes so the chain's state moves.
    const float level = (n / 10) % 2 == 0 ? -20.0f : -55.0f;
    auto a = Tone(level, n), b = a, c = a;
    plain->Process(1, kFrame, kFrame, a.data());
    off->Process(1, kFrame, kFrame, b.data());
    was_on->Process(1, kFrame, kFrame, c.data());
    Expect(SameBits(a, b), "gate configured off changed the audio");
    if (n >= 100) Expect(SameBits(a, c), "gate switched off still changes the audio");
    Expect(off->InputGateOpen(), "an off gate reports closed");
  }
  Expect(was_on->InputGateOpen(), "a gate switched off reports closed");
  Expect(was_on->InputGateLevelDb() <= -100.0f,
         "a gate switched off keeps reporting a level");
  delete plain;
  delete off;
  delete was_on;
}

// Under the line nothing leaves, from the first frame on.
void QuietIsSilence(bool chain) {
  auto* p = Make(chain);
  p->SetInputGate(true, -40.0f);
  for (int n = 0; n < 100; ++n) {
    auto f = Tone(-60.0f, n);
    p->Process(1, kFrame, kFrame, f.data());
    Expect(AllZero(f), "a frame under the threshold left with sound");
    Expect(!p->InputGateOpen(), "the gate reports open on a quiet mic");
  }
  // A 440 Hz tone at -60 dBFS peak is about -63 dBFS RMS.
  const float level = p->InputGateLevelDb();
  Expect(level > -66.0f && level < -60.0f, "the gate level is not the raw RMS");
  // Lowering the line under the mic lets it through, live.
  p->SetInputGate(true, -70.0f);
  auto f = Tone(-60.0f, 100);
  p->Process(1, kFrame, kFrame, f.data());
  Expect(!AllZero(f), "a lowered threshold did not open the gate");
  delete p;

  // Switched off while shut: the readouts say off at once (the glow and
  // the Settings bar read them).
  auto* shut = Make(chain);
  shut->SetInputGate(true, -40.0f);
  for (int n = 0; n < 20; ++n) {
    auto q = Tone(-60.0f, n);
    shut->Process(1, kFrame, kFrame, q.data());
  }
  Expect(!shut->InputGateOpen(), "the gate is not shut on a quiet mic");
  shut->SetInputGate(false, -40.0f);
  auto q = Tone(-60.0f, 20);
  shut->Process(1, kFrame, kFrame, q.data());
  Expect(shut->InputGateOpen(), "a gate switched off while shut reports shut");
  Expect(shut->InputGateLevelDb() <= -100.0f,
         "a gate switched off keeps reporting a level");
  delete shut;
}

// A word: its onset passes within the open ramp, its tail and the gaps
// after it pass whole during the hold, then a short fade, then silence.
void WordPassesWhole(bool chain) {
  auto* gated = Make(chain);
  auto* plain = Make(chain);
  gated->SetInputGate(true, -40.0f);
  const int quiet_before = 20, loud = 30, quiet_after = 100;
  const int hold_frames = 400 / 10;  // kInputGateHoldMs
  const int ramp = kRate * 5 / 1000;   // kInputGateOpenMs in samples
  for (int n = 0; n < quiet_before + loud + quiet_after; ++n) {
    const bool is_loud = n >= quiet_before && n < quiet_before + loud;
    auto g = Tone(is_loud ? -20.0f : -60.0f, n);
    auto r = g;
    gated->Process(1, kFrame, kFrame, g.data());
    plain->Process(1, kFrame, kFrame, r.data());
    const int after = n - (quiet_before + loud);
    if (n < quiet_before) {
      Expect(AllZero(g), "the gate opened before the word");
    } else if (n == quiet_before) {
      Expect(g[0] == 0.0f || std::fabs(g[0]) <= std::fabs(r[0]),
             "the open ramp overshoots");
      bool whole = true;
      for (int i = ramp + 1; i < kFrame; ++i) whole = whole && g[i] == r[i];
      Expect(whole, "the first loud frame is not whole after the open ramp");
      Expect(gated->InputGateOpen(), "the gate reports closed on the word");
    } else if (is_loud) {
      Expect(SameBits(g, r), "a loud frame was changed");
    } else if (after < hold_frames) {
      Expect(SameBits(g, r), "the hold cut the word's tail");
      Expect(gated->InputGateOpen(), "the gate reports closed during the hold");
    } else if (after >= hold_frames + 3) {
      Expect(AllZero(g), "the gate never closed after the hold");
      Expect(!gated->InputGateOpen(), "the gate reports open after the hold");
    }
  }
  delete gated;
  delete plain;
}


// A frame of quiet (-60 dBFS peak) that turns into `peak_db` at sample `from`.
std::vector<float> LateOnset(float peak_db, int from, int frame_index) {
  auto f = Tone(-60.0f, frame_index);
  const auto loud = Tone(peak_db, frame_index);
  for (int i = from; i < kFrame; ++i) f[i] = loud[i];
  return f;
}

// A syllable starting late in a frame: its first 2.5 ms are over the line
// although the whole frame's level is not. The gate opens from that block,
// never a frame later.
void LateOnsetOpens(bool chain) {
  auto* gated = Make(chain);
  auto* plain = Make(chain);
  gated->SetInputGate(true, -30.0f);
  for (int n = 0; n < 20; ++n) {
    auto g = Tone(-60.0f, n), r = g;
    gated->Process(1, kFrame, kFrame, g.data());
    plain->Process(1, kFrame, kFrame, r.data());
  }
  const int onset = kFrame * 3 / 4;  // the last 2.5 ms block
  auto g = LateOnset(-24.0f, onset, 20), r = g;
  gated->Process(1, kFrame, kFrame, g.data());
  plain->Process(1, kFrame, kFrame, r.data());
  Expect(gated->InputGateOpen(), "a late onset left the gate shut");
  bool before_silent = true, after_heard = false, never_louder = true;
  for (int i = 0; i < kFrame; ++i) {
    if (i < onset && g[i] != 0.0f) before_silent = false;
    if (i > onset && g[i] != 0.0f) after_heard = true;
    if (std::fabs(g[i]) > std::fabs(r[i])) never_louder = false;
  }
  Expect(before_silent, "the gate opened before the onset");
  Expect(after_heard, "the onset's block left as silence");
  Expect(never_louder, "the open ramp overshoots");
  // The ramp began at the onset, so the next frame is whole once it ends.
  const int ramp = kRate * 5 / 1000;
  auto g2 = Tone(-24.0f, 21), r2 = g2;
  gated->Process(1, kFrame, kFrame, g2.data());
  plain->Process(1, kFrame, kFrame, r2.data());
  bool whole = true;
  for (int i = ramp - (kFrame - onset) + 1; i < kFrame; ++i) {
    whole = whole && g2[i] == r2[i];
  }
  Expect(whole, "the ramp did not start at the onset");
  delete gated;
  delete plain;
}

// Switched off while shut: the sound comes back over the open ramp, never
// as a step (a click), and is untouched from the next frame on.
void SwitchOffRamps(bool chain) {
  auto* gated = Make(chain);
  auto* plain = Make(chain);
  gated->SetInputGate(true, -40.0f);
  for (int n = 0; n < 20; ++n) {
    auto g = Tone(-60.0f, n), r = g;
    gated->Process(1, kFrame, kFrame, g.data());
    plain->Process(1, kFrame, kFrame, r.data());
  }
  gated->SetInputGate(false, -40.0f);
  const int ramp = kRate * 5 / 1000;
  auto g = Tone(-20.0f, 20), r = g;
  gated->Process(1, kFrame, kFrame, g.data());
  plain->Process(1, kFrame, kFrame, r.data());
  Expect(gated->InputGateOpen(), "a gate switched off reports shut");
  Expect(gated->InputGateLevelDb() <= -100.0f,
         "a gate switched off keeps reporting a level");
  double head_g = 0.0, head_r = 0.0;
  bool never_louder = true, whole_after = true;
  for (int i = 0; i < kFrame; ++i) {
    if (std::fabs(g[i]) > std::fabs(r[i])) never_louder = false;
    if (i < ramp / 2) {
      head_g += std::fabs(g[i]);
      head_r += std::fabs(r[i]);
    }
    if (i > ramp && g[i] != r[i]) whole_after = false;
  }
  Expect(head_g < head_r * 0.5, "switching off jumped straight to full sound");
  Expect(never_louder, "the switch-off ramp overshoots");
  Expect(whole_after, "the switch-off ramp outlasted itself");
  for (int n = 21; n < 40; ++n) {
    auto g2 = Tone(n % 2 ? -20.0f : -60.0f, n), r2 = g2;
    gated->Process(1, kFrame, kFrame, g2.data());
    plain->Process(1, kFrame, kFrame, r2.data());
    Expect(SameBits(g2, r2), "a gate switched off still changes the audio");
  }
  delete gated;
  delete plain;
}

// Switched on mid-stream over a quiet mic: the sound fades out over the
// close fade, never cut to silence in one sample.
void SwitchOnFades(bool chain) {
  auto* gated = Make(chain);
  auto* plain = Make(chain);
  for (int n = 0; n < 20; ++n) {
    auto g = Tone(-20.0f, n), r = g;
    gated->Process(1, kFrame, kFrame, g.data());
    plain->Process(1, kFrame, kFrame, r.data());
  }
  gated->SetInputGate(true, -40.0f);
  for (int n = 20; n < 26; ++n) {
    auto g = Tone(-50.0f, n), r = g;
    gated->Process(1, kFrame, kFrame, g.data());
    plain->Process(1, kFrame, kFrame, r.data());
    if (n == 20) {
      double head_g = 0.0, head_r = 0.0;
      for (int i = 0; i < kFrame / 10; ++i) {
        head_g += std::fabs(g[i]);
        head_r += std::fabs(r[i]);
      }
      Expect(head_g > head_r * 0.9, "switching on cut the sound in one step");
    }
    if (n >= 23) Expect(AllZero(g), "switched on over quiet, the gate never closed");
  }
  delete gated;
  delete plain;
}

// A split-band frame: every band takes the same gain at the same moment
// (one ramp per band, never one ramp run across the bands in a row).
void BandsShareTheRamp(bool chain) {
  constexpr int kBands = 3, kBand = kFrame / kBands;
  auto* gated = Make(chain);
  auto* plain = Make(chain);
  gated->SetInputGate(true, -40.0f);
  auto banded = [&](float peak_db, int n) {
    const auto t = Tone(peak_db, n);
    std::vector<float> f(kFrame);
    for (int b = 0; b < kBands; ++b) {
      for (int i = 0; i < kBand; ++i) f[b * kBand + i] = t[i];
    }
    return f;
  };
  for (int n = 0; n < 21; ++n) {
    auto g = banded(n < 20 ? -60.0f : -20.0f, n), r = g;
    gated->Process(kBands, kBand, kFrame, g.data());
    plain->Process(kBands, kBand, kFrame, r.data());
    if (n < 20) continue;
    bool same = true;
    for (int i = 0; i < kBand; ++i) {
      const float r0 = r[i];
      if (r0 == 0.0f) continue;
      const float g0 = g[i] / r0;
      for (int b = 1; b < kBands; ++b) {
        const float rb = r[b * kBand + i];
        if (rb == 0.0f) continue;
        if (std::fabs(g[b * kBand + i] / rb - g0) > 1e-4f) same = false;
      }
    }
    Expect(same, "the bands took different gains in the opening frame");
  }
  delete gated;
  delete plain;
}

// No voice handle (still loading, or hollow_core without the chain): every
// frame leaves exactly as it came, gate off.
void NoHandleIsPassthrough() {
  auto* p = Make(false);
  for (int n = 0; n < 50; ++n) {
    auto a = Tone((n / 5) % 2 == 0 ? -20.0f : -55.0f, n), b = a;
    p->Process(1, kFrame, kFrame, a.data());
    Expect(SameBits(a, b), "a frame without a voice handle was changed");
  }
  delete p;
}

}  // namespace

int main() {
  NoHandleIsPassthrough();
  for (bool chain : {false, true}) {
    OffIsUntouched(chain);
    QuietIsSilence(chain);
    WordPassesWhole(chain);
    LateOnsetOpens(chain);
    SwitchOffRamps(chain);
    SwitchOnFades(chain);
    BandsShareTheRamp(chain);
  }
  if (g_failures != 0) {
    std::fprintf(stderr, "input-gate: %d check(s) failed\n", g_failures);
    return 1;
  }
  std::printf("input-gate: ok\n");
  return 0;
}
