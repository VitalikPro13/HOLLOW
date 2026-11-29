// #176: an AI noise suppression engine SWAP (RNNoise <-> DFN3) used to leave
// the old engine allocated for the life of the process (12-17 MB per DFN3).
// The swap now frees it once the audio thread has left it.
//
// Built by run_native_tests.sh (mode dfn-swap) twice, under ThreadSanitizer
// and AddressSanitizer, against the REAL FlutterCaptureGainProcessor and a
// fake engine ABI that counts live engines and poisons freed ones. An audio
// thread runs Process() flat out while another thread swaps engines the way
// the plugin's setNoiseSuppressAi handler does, and a third stages
// parameters into the loaded engine.
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <thread>
#include <vector>

#include "flutter_capture_gain_processor.h"
#include "hollow_dfn_binding.h"

using flutter_webrtc_plugin::FlutterCaptureGainProcessor;

namespace {

constexpr unsigned kAlive = 0xA11CEu;
constexpr unsigned kDead = 0xDEADu;

struct FakeEngine {
  std::atomic<unsigned> magic{kAlive};
  std::atomic<float> atten{0.0f};
  int kind = 0;
};

std::atomic<int> g_live{0};
std::atomic<int> g_creates{0};
std::atomic<int> g_used_after_free{0};
// A DFN3 model load takes 100-500 ms; phase 3 slows creates to hold one in
// flight while Dart asks for another engine.
std::atomic<int> g_create_delay_us{0};

void Expect(bool ok, const char* what) {
  if (!ok) {
    std::fprintf(stderr, "FAIL: %s\n", what);
    std::exit(1);
  }
}

}  // namespace

namespace hollow_dfn {

bool Bind() { return true; }
bool IsBound() { return true; }

void* CreateEngine(int engine) {
  if (int d = g_create_delay_us.load()) {
    std::this_thread::sleep_for(std::chrono::microseconds(d));
  }
  g_creates.fetch_add(1);
  auto* e = new FakeEngine();
  e->kind = engine;
  g_live.fetch_add(1);
  return e;
}

void FreeEngine(void* handle) {
  if (handle == nullptr) return;
  auto* e = static_cast<FakeEngine*>(handle);
  e->magic.store(kDead);
  g_live.fetch_sub(1);
  delete e;
}

int ProcessFrameEx(void* handle, float* buf, int len, int, int, int) {
  auto* e = static_cast<FakeEngine*>(handle);
  if (e->magic.load() != kAlive) g_used_after_free.fetch_add(1);
  // Linger inside the engine, as a real denoise does, to widen the window
  // in which a swap could free it under this frame.
  std::this_thread::sleep_for(std::chrono::microseconds(200));
  for (int i = 0; i < len; ++i) buf[i] *= 0.5f;
  return 0;
}

float LastVad(void* handle) {
  auto* e = static_cast<FakeEngine*>(handle);
  if (e->magic.load() != kAlive) g_used_after_free.fetch_add(1);
  return 0.5f;
}

void SetAttenLim(void* handle, float db) {
  auto* e = static_cast<FakeEngine*>(handle);
  if (e->magic.load() != kAlive) g_used_after_free.fetch_add(1);
  e->atten.store(db);
}

void SetPostFilterBeta(void* handle, float) {
  auto* e = static_cast<FakeEngine*>(handle);
  if (e->magic.load() != kAlive) g_used_after_free.fetch_add(1);
}

}  // namespace hollow_dfn

// The plugin's swap, as flutter_webrtc.cc's setNoiseSuppressAi runs it.
static void Swap(FlutterCaptureGainProcessor* proc, int engine,
                 float atten = 30.0f) {
  FlutterCaptureGainProcessor::DfnWant want;
  want.engine = engine;
  want.atten_db = atten;
  proc->ApplyDfnParams(engine, &atten, nullptr);
  if (!proc->WantDfnEngine(want)) return;
  FlutterCaptureGainProcessor::DfnWant now = want;
  for (;;) {
    void* h = hollow_dfn::CreateEngine(now.engine);
    if (h != nullptr) {
      hollow_dfn::SetAttenLim(h, now.atten_db);
      proc->RetireDfnHandle(proc->PublishDfnHandle(h, now.engine));
    }
    if (!proc->NextDfnCreate(now.engine, h != nullptr, &now)) return;
  }
}

static int Other(int engine) {
  return engine == hollow_dfn::kEngineDfn3 ? hollow_dfn::kEngineRnnoise
                                           : hollow_dfn::kEngineDfn3;
}

int main() {
  auto* proc = new FlutterCaptureGainProcessor();
  proc->Initialize(48000, 1);
  proc->SetNoiseSuppressAi(true);

  std::atomic<bool> stop{false};
  std::thread audio([&] {
    std::vector<float> frame(480, 1000.0f);
    while (!stop.load()) proc->Process(1, 480, 480, frame.data());
  });
  std::atomic<bool> stop_params{false};
  std::thread params([&] {
    while (!stop_params.load()) {
      const float atten = 20.0f;
      proc->ApplyDfnParams(hollow_dfn::kEngineDfn3, &atten, nullptr);
      proc->ApplyDfnParams(hollow_dfn::kEngineRnnoise, &atten, nullptr);
    }
  });

  // Phase 1: a burst of swaps.
  constexpr int kSwaps = 60;
  for (int i = 0; i < kSwaps; ++i) {
    Swap(proc, i % 2 == 0 ? hollow_dfn::kEngineDfn3 : hollow_dfn::kEngineRnnoise);
  }
  // The same engine again: a parameter update, no new engine.
  const int creates = g_creates.load();
  Swap(proc, proc->DfnEngine());
  Expect(g_creates.load() == creates, "the loaded engine is not created again");

  // Phase 2: swaps spaced so each lands while a frame is inside an engine:
  // a retire that skipped the wait for the frame frees under it.
  while (proc->DfnFramesProcessed() == 0) std::this_thread::yield();
  constexpr int kSpaced = 400;
  for (int i = 0; i < kSpaced; ++i) {
    std::this_thread::sleep_for(std::chrono::microseconds(150 + (i * 37) % 200));
    Swap(proc, Other(proc->DfnEngine()));
  }

  // Phase 3 judges the parameters an engine starts with: no live updates.
  stop_params.store(true);
  params.join();

  // Phase 3: Dart asks for another engine, with its own parameters, while a
  // create is in flight: the create that follows makes the wanted engine
  // with the wanted parameters, and nothing is lost between the two threads.
  g_create_delay_us.store(20000);
  const int first = Other(proc->DfnEngine());
  std::thread slow([&] { Swap(proc, first, 10.0f); });
  while (!proc->DfnCreateRunning()) std::this_thread::yield();
  FlutterCaptureGainProcessor::DfnWant later;
  later.engine = Other(first);
  later.atten_db = 40.0f;
  Expect(!proc->WantDfnEngine(later), "a create was in flight");
  slow.join();
  Expect(!proc->DfnCreateRunning(), "the create ended");
  g_create_delay_us.store(0);

  stop.store(true);
  audio.join();

  std::printf("live engines %d, created %d, retired %d, used after free %d\n",
              g_live.load(), g_creates.load(), proc->RetiredDfnHandles(),
              g_used_after_free.load());
  Expect(g_used_after_free.load() == 0, "no frame used a freed engine");
  Expect(g_live.load() == 1, "one engine alive after the swaps");
  Expect(proc->RetiredDfnHandles() == g_creates.load() - 1,
         "every replaced engine freed");
  Expect(proc->DfnFramesProcessed() > 0, "frames ran through the engines");

  auto* last = static_cast<FakeEngine*>(proc->PublishDfnHandle(nullptr, -1));
  Expect(last != nullptr && last->kind == later.engine,
         "the engine asked for last is the one running");
  Expect(last->atten.load() == 40.0f,
         "it runs with the parameters asked with it");
  // The processor itself is process-global in the plugin; free the last
  // engine so LeakSanitizer judges only the swaps.
  hollow_dfn::FreeEngine(last);
  delete proc;
  std::puts("dfn-swap: ok");
  return 0;
}
