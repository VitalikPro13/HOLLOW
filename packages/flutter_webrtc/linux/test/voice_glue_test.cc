// The capture processor's glue rules around the voice handle, each a way the
// chain could stop running while the app believed it ran (review of v2-glue,
// Dec 13): a frame Rust never saw is counted and reported, a refused settings
// JSON never becomes the next create's, a failed create is not retried by
// every level poll, the teardown never frees the processor under its create
// thread, a panic latch belongs to the handle that panicked, and the offline
// render reports a chain that could not start instead of handing back the
// input as "processed".
//
// Built by run_native_tests.sh (mode voice-glue) under ASan + UBSan against
// the REAL FlutterCaptureGainProcessor and a fake voice ABI.
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <thread>
#include <vector>

// The teardown check reads the create lock itself.
#define private public
#include "flutter_capture_gain_processor.h"
#undef private
#include "hollow_voice_binding.h"

using flutter_webrtc_plugin::FlutterCaptureGainProcessor;
using flutter_webrtc_plugin::RenderVoiceWavOffline;
using State = FlutterCaptureGainProcessor::VoiceState;

namespace {

struct FakeVoice {
  int rate = 0;
  std::atomic<uint64_t> frames{0};
  std::atomic<int> last_rate{0};
};

std::atomic<bool> g_bound{true};
std::atomic<int> g_creates{0};
std::atomic<int> g_failed_creates{0};
std::atomic<bool> g_create_fails{false};
std::atomic<bool> g_panic{false};
// When set, the next Process publishes this handle from inside the frame and
// then panics: the swap lands while the old handle's frame is still running.
std::atomic<void*> g_publish_mid_frame{nullptr};
FlutterCaptureGainProcessor* g_proc = nullptr;

bool Bad(const char* j) { return j != nullptr && std::strstr(j, "\"bad\"") != nullptr; }

void Expect(bool ok, const char* what) {
  if (!ok) {
    std::fprintf(stderr, "FAIL: %s\n", what);
    std::exit(1);
  }
}

void WaitCreates(FlutterCaptureGainProcessor* p) {
  while (p->CreateRunning()) std::this_thread::yield();
}

void Feed(FlutterCaptureGainProcessor* p, int len, int n) {
  std::vector<float> f(static_cast<size_t>(len), 1000.0f);
  for (int i = 0; i < n; ++i) p->Process(1, len, len, f.data());
}

}  // namespace

namespace hollow_voice {

bool Bind() { return g_bound.load(); }
bool IsBound() { return g_bound.load(); }

void* Create(int rate, const char* json) {
  g_creates.fetch_add(1);
  if (g_create_fails.load() || Bad(json)) {
    g_failed_creates.fetch_add(1);
    return nullptr;
  }
  auto* v = new FakeVoice();
  v->rate = rate;
  return v;
}

int SetSettings(void*, const char* json) { return Bad(json) ? kBadArgs : kOk; }

// The real chain's contract: any supported rate on any handle, len = rate/100.
int Process(void* h, float* buf, int len, int rate) {
  auto* v = static_cast<FakeVoice*>(h);
  if (void* next = g_publish_mid_frame.exchange(nullptr)) {
    (void)g_proc->PublishVoiceHandle(next, rate);
    return kPanic;
  }
  if (g_panic.load()) return kPanic;
  if (len != rate / 100) return kBadArgs;
  for (int i = 0; i < len; ++i) buf[i] *= 0.5f;
  v->last_rate.store(rate);
  v->frames.fetch_add(1);
  return kOk;
}

void SetMuted(void*, bool) {}
void SetHold(void*, bool) {}
void Reset(void*) {}

int Stats(void* h, HollowVoiceStats* out) {
  auto* v = static_cast<FakeVoice*>(h);
  out->engine = 1;
  out->frames = v->frames.load();
  return 0;
}

void Free(void* h) { delete static_cast<FakeVoice*>(h); }

}  // namespace hollow_voice

namespace {

FakeVoice* Live(FlutterCaptureGainProcessor* p) {
  return static_cast<FakeVoice*>(p->voice_.load());
}

// A frame whose size names no supported rate never reaches Rust; it is
// reported (rc 4, counted), never read as a chain that runs. A frame whose
// size disagrees with the stream's announced rate runs at its own 10 ms rate.
void ShapeSkip() {
  auto* p = new FlutterCaptureGainProcessor();
  p->Initialize(48000, 1);
  Feed(p, 480, 5);
  Expect(p->RawFrames() == 5, "frames with no handle yet are counted raw");
  Expect(p->SetVoiceChain("{}"), "settings accepted");
  WaitCreates(p);
  Expect(p->State() == State::kReady, "ready");
  Feed(p, 160, 50);
  Expect(p->RawFrames() == 5, "frames through the handle are not raw");
  Expect(p->LastProcessRc() == hollow_voice::kOk, "a 10 ms frame at 16 kHz runs");
  Expect(Live(p)->frames.load() == 50, "every 16 kHz frame reached Rust");
  Expect(Live(p)->last_rate.load() == 16000, "at the frame's own rate");
  Expect(p->ShapeSkips() == 0, "nothing skipped");
  Feed(p, 7, 3);
  Expect(p->LastProcessRc() == hollow_voice::kUnsupported, "an unknown shape reads rc 4");
  Expect(p->ShapeSkips() == 3, "each skipped frame counted");
  Expect(Live(p)->frames.load() == 50, "the skipped frames never reached Rust");
  Expect(p->HandleFrames() == 53, "frames the handle was offered");
  // A stream restart starts the readings over.
  p->Initialize(48000, 1);
  Feed(p, 480, 2);
  Expect(p->LastProcessRc() == hollow_voice::kOk, "a new stream clears the rc");
  Expect(p->HandleFrames() == 2, "offered frames count from the restart");
  delete p;
  std::puts("  ok   shape skip reported");
}

// A JSON Rust refuses while a handle lives is not kept: a rate-move create
// later starts from the last settings Rust took.
void RefusedJsonNotKept() {
  g_creates = 0;
  g_failed_creates = 0;
  auto* p = new FlutterCaptureGainProcessor();
  p->Initialize(48000, 1);
  Expect(p->SetVoiceChain("{}"), "settings accepted");
  WaitCreates(p);
  Expect(!p->SetVoiceChain("{\"bad\""), "a refused JSON returns false");
  WaitCreates(p);
  p->Initialize(16000, 1);
  for (int i = 0; i < 25; ++i) {
    p->EnsureVoice(false);
    WaitCreates(p);
  }
  Expect(g_failed_creates.load() == 0, "the refused JSON never fed a create");
  Expect(g_creates.load() == 2, "one create, then one for the moved rate");
  Expect(p->State() == State::kReady, "ready at the new rate");
  delete p;
  std::puts("  ok   a refused JSON never becomes the settings");
}

// A create that fails is not retried by the level poll, a rate-move create
// included; only a capture start (settings) retries.
void FailedCreateLatched() {
  g_creates = 0;
  auto* p = new FlutterCaptureGainProcessor();
  p->Initialize(48000, 1);
  Expect(p->SetVoiceChain("{}"), "settings accepted");
  WaitCreates(p);
  g_create_fails = true;
  p->Initialize(16000, 1);
  for (int i = 0; i < 25; ++i) {
    p->EnsureVoice(false);
    WaitCreates(p);
  }
  Expect(g_creates.load() == 2, "a failed rate-move create is not retried per poll");
  Expect(p->State() == State::kReady, "the old handle keeps running");
  Feed(p, 160, 3);
  Expect(p->LastProcessRc() == hollow_voice::kOk, "and runs the new rate");
  g_create_fails = false;
  Expect(p->SetVoiceChain("{}"), "settings accepted");
  WaitCreates(p);
  Expect(g_creates.load() == 3, "a capture start retries");
  delete p;
  std::puts("  ok   a failed create is latched for the poll");
}

// The plugin deletes the processor once CreateRunning() reads false: by then
// the create thread must have left every member, its lock included.
void TeardownAfterCreate() {
  int held = 0;
  for (int i = 0; i < 20000; ++i) {
    auto* p = new FlutterCaptureGainProcessor();
    p->SetVoiceChain("{}");
    while (p->CreateRunning()) {
    }
    if (!p->want_mu_.try_lock()) {
      ++held;
      p->want_mu_.lock();
    }
    p->want_mu_.unlock();
    delete p;
  }
  std::printf("  teardown with the create lock still held: %d of 20000\n", held);
  Expect(held == 0, "the create thread is gone when CreateRunning() is false");
  std::puts("  ok   teardown waits for the create thread to leave");
}

// A handle swapped in while the old one's frame panics is not marked
// bypassed: the latch belongs to the handle that panicked.
void BypassKeyedToHandle() {
  auto* p = new FlutterCaptureGainProcessor();
  g_proc = p;
  p->Initialize(48000, 1);
  Expect(p->SetVoiceChain("{}"), "settings accepted");
  WaitCreates(p);
  auto* fresh = static_cast<FakeVoice*>(hollow_voice::Create(48000, "{}"));
  auto* old = Live(p);
  g_publish_mid_frame.store(fresh);
  Feed(p, 480, 1);
  Expect(Live(p) == fresh, "the new handle is live");
  Expect(p->State() == State::kReady, "the new handle is not bypassed");
  Feed(p, 480, 4);
  Expect(fresh->frames.load() == 4, "frames run through the new handle");
  hollow_voice::Free(old);
  // A panic on the live handle bypasses it for good.
  g_panic = true;
  Feed(p, 480, 2);
  Expect(p->State() == State::kBypassed, "the panicked handle reads bypassed");
  g_panic = false;
  Feed(p, 480, 2);
  Expect(fresh->frames.load() == 4, "a bypassed handle is not called again");
  g_proc = nullptr;
  delete p;
  std::puts("  ok   the panic latch belongs to its handle");
}

std::string WriteWav(int rate, int samples) {
  char path[] = "/tmp/voice_glue_XXXXXX";
  const int fd = mkstemp(path);
  Expect(fd >= 0, "temp file");
  FILE* f = fdopen(fd, "wb");
  auto w32 = [&](uint32_t v) { std::fwrite(&v, 4, 1, f); };
  auto w16 = [&](uint16_t v) { std::fwrite(&v, 2, 1, f); };
  const uint32_t data = static_cast<uint32_t>(samples) * 2u;
  std::fwrite("RIFF", 1, 4, f);
  w32(36 + data);
  std::fwrite("WAVEfmt ", 1, 8, f);
  w32(16);
  w16(1);
  w16(1);
  w32(static_cast<uint32_t>(rate));
  w32(static_cast<uint32_t>(rate) * 2u);
  w16(2);
  w16(16);
  std::fwrite("data", 1, 4, f);
  w32(data);
  for (int i = 0; i < samples; ++i) w16(static_cast<uint16_t>(1000));
  std::fclose(f);
  return path;
}

// The mic test never plays the raw take back as "processed".
void RenderReportsFailure() {
  const std::string in = WriteWav(48000, 4800);
  const std::string out = in + ".out.wav";
  std::string err;
  g_create_fails = true;
  Expect(!RenderVoiceWavOffline(in, out, "{}", &err), "a create that fails fails the render");
  Expect(!err.empty(), "with a reason");
  g_create_fails = false;
  g_bound = false;
  err.clear();
  Expect(!RenderVoiceWavOffline(in, out, "{}", &err), "no chain in hollow_core fails the render");
  g_bound = true;
  err.clear();
  Expect(RenderVoiceWavOffline(in, out, "{}", &err), "a working chain renders");
  g_panic = true;
  err.clear();
  Expect(!RenderVoiceWavOffline(in, out, "{}", &err), "a panic mid-render fails it");
  g_panic = false;
  err.clear();
  Expect(RenderVoiceWavOffline(in, out, "{}", &err), "the next render gets a fresh handle");
  std::remove(in.c_str());
  std::remove(out.c_str());
  std::puts("  ok   the offline render reports a chain that could not run");
}

}  // namespace

int main(int argc, char** argv) {
  // One case by name (argv[1]) or all of them.
  const struct {
    const char* name;
    void (*run)();
  } cases[] = {{"shape", ShapeSkip},        {"json", RefusedJsonNotKept},
               {"latch", FailedCreateLatched}, {"teardown", TeardownAfterCreate},
               {"bypass", BypassKeyedToHandle}, {"render", RenderReportsFailure}};
  for (const auto& c : cases) {
    if (argc < 2 || std::strcmp(argv[1], c.name) == 0) c.run();
  }
  std::puts("voice-glue: ok");
  return 0;
}
