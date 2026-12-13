// The REAL runtime binding (hollow_voice_binding.cc) against a passthrough
// stub of hollow_core's voice ABI (voice_abi_stub.c built as
// libhollow_core.so), through the REAL capture processor. Run by
// run_native_tests.sh (mode voice-abi) three times: with the right ABI
// ("bound": settings start a create, frames run through it, stats, flags and
// the stream-restart reset reach Rust), with a wrong ABI version and with a
// symbol missing ("unbound": the binding refuses, frames pass untouched).
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <thread>
#include <vector>

#include "flutter_capture_gain_processor.h"
#include "hollow_voice_binding.h"

using flutter_webrtc_plugin::FlutterCaptureGainProcessor;
using State = FlutterCaptureGainProcessor::VoiceState;

namespace {

void Expect(bool ok, const char* what) {
  if (!ok) {
    std::fprintf(stderr, "FAIL: %s\n", what);
    std::exit(1);
  }
}

void WaitCreates(FlutterCaptureGainProcessor* proc) {
  const auto until = std::chrono::steady_clock::now() + std::chrono::seconds(5);
  while (proc->CreateRunning() && std::chrono::steady_clock::now() < until) {
    std::this_thread::sleep_for(std::chrono::milliseconds(1));
  }
  Expect(!proc->CreateRunning(), "the create ended");
}

void Frames(FlutterCaptureGainProcessor* proc, int n, int rate, bool* untouched) {
  const int len = rate / 100;
  for (int i = 0; i < n; ++i) {
    std::vector<float> f(len), in(len);
    for (int k = 0; k < len; ++k) in[k] = f[k] = 1000.0f * static_cast<float>(k % 7);
    proc->Process(1, len, len, f.data());
    if (std::memcmp(f.data(), in.data(), len * sizeof(float)) != 0) *untouched = false;
  }
}

int Bound() {
  Expect(hollow_voice::Bind(), "the stub binds");
  auto* proc = new FlutterCaptureGainProcessor();
  proc->Initialize(48000, 1);
  Expect(proc->SetVoiceChain("{\"v\":1}"), "settings accepted");
  WaitCreates(proc);
  Expect(proc->State() == State::kReady, "a handle is ready");
  Expect(!proc->SetVoiceChain("not json"), "a bad JSON is refused");
  proc->SetMuted(true);
  proc->SetServoHold(true);
  bool untouched = true;
  Frames(proc, 25, 48000, &untouched);
  Expect(untouched, "the passthrough stub leaves frames as they came");
  HollowVoiceStats st{};
  Expect(proc->VoiceStats(&st), "stats read");
  Expect(st.frames == 25, "every frame reached Rust");
  Expect(st.leveler_db == 1.0f && st.upward_db == 1.0f, "mute and hold reached Rust");
  Expect(st.comp_gr_db == 1.0f, "the stream start reset the handle once");
  Expect(proc->LastProcessRc() == hollow_voice::kOk, "rc 0");

  // The stream restarts at 16 kHz: the old handle runs its frames at their
  // own rate until the level poll swaps in one made at the new rate.
  proc->Initialize(16000, 1);
  Frames(proc, 3, 16000, &untouched);
  Expect(proc->LastProcessRc() == hollow_voice::kOk, "16 kHz runs on the old handle");
  Expect(proc->VoiceStats(&st) && st.limiter_gr_db == 16000.0f,
         "at the frame's own rate");
  // A size that names no rate never reaches Rust: rc 4, counted.
  {
    const uint64_t before = st.frames;
    std::vector<float> odd(7, 1000.0f);
    proc->Process(1, 7, 7, odd.data());
    Expect(odd[0] == 1000.0f, "an unknown shape is untouched");
    Expect(proc->LastProcessRc() == hollow_voice::kUnsupported, "rc 4 reported");
    Expect(proc->ShapeSkips() == 1, "the skip is counted");
    Expect(proc->VoiceStats(&st) && st.frames == before, "Rust never saw it");
  }
  proc->EnsureVoice(false);
  WaitCreates(proc);
  Frames(proc, 10, 16000, &untouched);
  Expect(proc->VoiceStats(&st) && st.frames == 10,
         "the 16 kHz handle runs: the refused JSON never became its settings");
  Expect(st.leveler_db == 1.0f && st.upward_db == 1.0f,
         "the new handle took mute and hold");
  Expect(proc->RetiredVoiceHandles() == 1, "the 48 kHz handle was freed");

  // A create Rust refuses: frames pass, the state says so.
  auto* failing = new FlutterCaptureGainProcessor();
  failing->Initialize(48000, 1);
  failing->SetVoiceChain("{\"fail\":1}");
  WaitCreates(failing);
  Expect(failing->State() == State::kFailed, "a refused create reads failed");
  Frames(failing, 3, 48000, &untouched);
  Expect(untouched, "frames pass without a handle");
  delete failing;
  delete proc;
  std::puts("voice-abi bound: ok");
  return 0;
}

int Unbound() {
  Expect(!hollow_voice::Bind(), "the binding refuses this library");
  auto* proc = new FlutterCaptureGainProcessor();
  proc->Initialize(48000, 1);
  (void)proc->SetVoiceChain("{\"v\":1}");
  Expect(!proc->CreateRunning(), "no create without a binding");
  Expect(proc->State() == State::kUnavailable, "the state reads unavailable");
  bool untouched = true;
  Frames(proc, 10, 48000, &untouched);
  Expect(untouched, "frames pass untouched");
  HollowVoiceStats st{};
  Expect(!proc->VoiceStats(&st), "no stats without a handle");
  delete proc;
  std::puts("voice-abi unbound: ok");
  return 0;
}

// Against hollow_core's REAL chain (mode voice-abi-real): settings create a
// handle, a tone in noise comes out changed, every frame counts, the stats
// name a running engine and its delay, another rate runs on the same
// handle, and settings that do not parse start the chain on its defaults
// before a handle exists and are refused by a live one.
int Real() {
  Expect(hollow_voice::Bind(), "hollow_core's voice ABI binds");
  auto* proc = new FlutterCaptureGainProcessor();
  proc->Initialize(48000, 1);
  Expect(proc->SetVoiceChain("{}"), "default settings accepted");
  WaitCreates(proc);
  Expect(proc->State() == State::kReady, "a handle is ready");
  uint32_t seed = 12345;
  bool changed = false;
  for (int n = 0; n < 300; ++n) {
    std::vector<float> f(480), in(480);
    for (int k = 0; k < 480; ++k) {
      seed = seed * 1664525u + 1013904223u;
      const float noise = (static_cast<float>(seed >> 8) / 16777216.0f - 0.5f) * 2000.0f;
      in[k] = f[k] = 6000.0f * std::sin(0.0575f * static_cast<float>(n * 480 + k)) + noise;
    }
    proc->Process(1, 480, 480, f.data());
    if (std::memcmp(f.data(), in.data(), sizeof(float) * 480) != 0) changed = true;
    Expect(proc->LastProcessRc() == hollow_voice::kOk, "rc 0 on every frame");
  }
  Expect(changed, "the chain changed the audio");
  HollowVoiceStats st{};
  Expect(proc->VoiceStats(&st), "stats read");
  std::printf("real: engine %d fallback %d frames %llu delay %.1f ms ns %.3f ms "
              "in %.1f out %.1f dB\n",
              st.engine, st.fallback, static_cast<unsigned long long>(st.frames),
              st.delay_ms, st.ns_ms_ema, st.input_db, st.output_db);
  Expect(st.frames == 300, "every frame reached Rust");
  Expect(st.engine == 1 || st.engine == 2, "a noise suppressor runs");
  Expect(st.delay_ms > 0.0f, "the chain reports its delay");
  proc->Initialize(16000, 1);
  bool untouched = true;
  Frames(proc, 20, 16000, &untouched);
  Expect(proc->LastProcessRc() == hollow_voice::kOk, "16 kHz runs on the same handle");
  // A JSON that does not parse, sent before any handle: Rust starts the chain
  // on its defaults (never no chain), and a live handle refuses it.
  auto* junk = new FlutterCaptureGainProcessor();
  junk->Initialize(48000, 1);
  (void)junk->SetVoiceChain("{\"ns\":");
  WaitCreates(junk);
  Expect(junk->State() == State::kReady, "unparsable settings still start the chain");
  Expect(!junk->SetVoiceChain("{\"ns\":"), "a live handle refuses them");
  Frames(junk, 3, 48000, &untouched);
  Expect(junk->LastProcessRc() == hollow_voice::kOk, "the chain runs on defaults");
  delete junk;
  delete proc;
  std::puts("voice-abi real: ok");
  return 0;
}

}  // namespace

int main(int argc, char** argv) {
  if (argc > 1 && std::strcmp(argv[1], "unbound") == 0) return Unbound();
  if (argc > 1 && std::strcmp(argv[1], "real") == 0) return Real();
  return Bound();
}
