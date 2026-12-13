// #176 for the voice chain handle: a handle the processor replaces (the live
// capture rate moved, so a new one is created at the new rate) is freed once
// the audio thread has left it, never under a frame or under a settings,
// mute or stats call; one handle stays alive.
//
// Built by run_native_tests.sh (mode voice-swap) twice, under ThreadSanitizer
// and AddressSanitizer, against the REAL FlutterCaptureGainProcessor and a
// fake voice ABI that counts live handles and poisons freed ones. An audio
// thread runs Process() flat out and restarts the stream at another rate now
// and then; a platform thread sends settings, mute, hold and stats calls and
// asks for the handle the way the plugin's handlers do, so every create and
// swap goes through the processor's own create loop.
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <thread>
#include <vector>

#include "flutter_capture_gain_processor.h"
#include "hollow_voice_binding.h"

using flutter_webrtc_plugin::FlutterCaptureGainProcessor;

namespace {

constexpr unsigned kAlive = 0xA11CEu;
constexpr unsigned kDead = 0xDEADu;

struct FakeVoice {
  std::atomic<unsigned> magic{kAlive};
  int rate = 0;
  std::atomic<int> settings{0};  // the N of the last "{\"n\":N}" it took
  std::atomic<bool> muted{false};
  std::atomic<bool> hold{false};
  std::atomic<uint64_t> frames{0};
};

std::atomic<int> g_live{0};
std::atomic<int> g_creates{0};
std::atomic<int> g_used_after_free{0};
std::atomic<int> g_create_delay_us{0};
std::atomic<bool> g_create_fails{false};
// Counts creates that have read their settings: a test waits on it to send
// newer settings while one is surely in flight.
std::atomic<int> g_creates_entered{0};
std::atomic<bool> g_process_panics{false};
std::atomic<int> g_process_calls{0};
std::atomic<int> g_frames_ok{0};
// When set, the next SetMuted into a handle flips the processor's own mute
// from inside it: the change lands after the create read the flag and before
// the handle is published.
std::atomic<FlutterCaptureGainProcessor*> g_flip_mute{nullptr};

void Expect(bool ok, const char* what) {
  if (!ok) {
    std::fprintf(stderr, "FAIL: %s\n", what);
    std::exit(1);
  }
}

void Check(void* handle) {
  auto* v = static_cast<FakeVoice*>(handle);
  if (v->magic.load() != kAlive) g_used_after_free.fetch_add(1);
}

int SettingsN(const char* json) {
  const char* p = json != nullptr ? std::strstr(json, "\"n\":") : nullptr;
  return p != nullptr ? std::atoi(p + 4) : 0;
}

std::string Json(int n) { return "{\"n\":" + std::to_string(n) + "}"; }

void WaitCreates(FlutterCaptureGainProcessor* proc) {
  while (proc->CreateRunning()) std::this_thread::yield();
}

}  // namespace

namespace hollow_voice {

bool Bind() { return true; }
bool IsBound() { return true; }

void* Create(int rate, const char* json) {
  g_creates_entered.fetch_add(1);
  if (int d = g_create_delay_us.load()) {
    std::this_thread::sleep_for(std::chrono::microseconds(d));
  }
  if (g_create_fails.load()) return nullptr;
  g_creates.fetch_add(1);
  auto* v = new FakeVoice();
  v->rate = rate;
  v->settings.store(SettingsN(json));
  g_live.fetch_add(1);
  return v;
}

// Settings and stats linger inside the handle like the audio thread does: a
// retire that skipped the lock barrier frees under them.
int SetSettings(void* handle, const char* json) {
  Check(handle);
  static_cast<FakeVoice*>(handle)->settings.store(SettingsN(json));
  std::this_thread::sleep_for(std::chrono::microseconds(100));
  Check(handle);
  return 0;
}

int Process(void* handle, float* buf, int len, int rate) {
  Check(handle);
  g_process_calls.fetch_add(1);
  auto* v = static_cast<FakeVoice*>(handle);
  if (g_process_panics.load()) return kPanic;
  // Linger inside the handle, as a real frame does, to widen the window in
  // which a swap could free it under this frame.
  std::this_thread::sleep_for(std::chrono::microseconds(200));
  for (int i = 0; i < len; ++i) buf[i] *= 0.5f;
  v->frames.fetch_add(1);
  g_frames_ok.fetch_add(1);
  return kOk;
}

void SetMuted(void* handle, bool muted) {
  if (handle == nullptr) return;
  Check(handle);
  static_cast<FakeVoice*>(handle)->muted.store(muted);
  if (auto* proc = g_flip_mute.exchange(nullptr)) proc->SetMuted(!muted);
}

void SetHold(void* handle, bool hold) {
  if (handle == nullptr) return;
  Check(handle);
  static_cast<FakeVoice*>(handle)->hold.store(hold);
}

void Reset(void* handle) { Check(handle); }

int Stats(void* handle, HollowVoiceStats* out) {
  Check(handle);
  std::this_thread::sleep_for(std::chrono::microseconds(100));
  Check(handle);
  out->frames = static_cast<FakeVoice*>(handle)->frames.load();
  out->engine = 1;
  out->delay_ms = 40.0f;
  return 0;
}

void Free(void* handle) {
  if (handle == nullptr) return;
  auto* v = static_cast<FakeVoice*>(handle);
  v->magic.store(kDead);
  g_live.fetch_sub(1);
  delete v;
}

}  // namespace hollow_voice

int main() {
  auto* proc = new FlutterCaptureGainProcessor();
  proc->Initialize(48000, 1);
  Expect(proc->State() == FlutterCaptureGainProcessor::VoiceState::kLoading,
         "no settings yet: nothing created");
  proc->EnsureVoice(true);
  Expect(g_creates.load() == 0, "no create before the first settings");

  std::atomic<bool> stop{false};
  std::atomic<int> restarts{0};
  std::thread audio([&] {
    std::vector<float> frame(480, 1000.0f);
    int n = 0;
    while (!stop.load()) {
      // A stream restart at another rate every ~40 frames, as a device
      // switch or a Windows 16 kHz mic does.
      const int rate = (n / 40) % 2 == 0 ? 48000 : 16000;
      if (n % 40 == 0) {
        proc->Initialize(rate, 1);
        restarts.fetch_add(1);
      }
      std::fill(frame.begin(), frame.end(), 1000.0f);
      proc->Process(1, rate / 100, rate / 100, frame.data());
      ++n;
    }
  });

  // The platform thread: settings, mute, hold, stats, and the level poll
  // that asks for a handle at the live rate.
  int last_n = 0;
  bool last_muted = false;
  bool last_hold = false;
  const auto until = std::chrono::steady_clock::now() + std::chrono::seconds(4);
  while (std::chrono::steady_clock::now() < until) {
    ++last_n;
    Expect(proc->SetVoiceChain(Json(last_n)), "settings parsed");
    last_muted = last_n % 3 == 0;
    last_hold = last_n % 5 == 0;
    proc->SetMuted(last_muted);
    proc->SetServoHold(last_hold);
    HollowVoiceStats st{};
    (void)proc->VoiceStats(&st);
    proc->EnsureVoice(false);
    std::this_thread::sleep_for(std::chrono::microseconds(300 + (last_n * 37) % 500));
  }
  stop.store(true);
  audio.join();
  WaitCreates(proc);

  // The live handle carries what was asked last, whatever raced its create.
  auto* live = static_cast<FakeVoice*>(proc->PublishVoiceHandle(nullptr, 0));
  Expect(live != nullptr, "a handle is live");
  Expect(live->settings.load() == last_n, "the live handle has the newest settings");
  Expect(live->muted.load() == last_muted, "the live handle has the mute flag");
  Expect(live->hold.load() == last_hold, "the live handle has the hold flag");
  std::printf("restarts %d, created %d, retired %d, live %d, used after free %d\n",
              restarts.load(), g_creates.load(), proc->RetiredVoiceHandles(),
              g_live.load(), g_used_after_free.load());
  Expect(g_creates.load() > 2, "rate moves made new handles");
  Expect(g_used_after_free.load() == 0, "nothing used a freed handle");
  Expect(g_live.load() == 1, "one handle alive after the swaps");
  Expect(proc->RetiredVoiceHandles() == g_creates.load() - 1,
         "every replaced handle freed");
  Expect(g_frames_ok.load() > 0, "frames ran through the handles");
  (void)proc->PublishVoiceHandle(live, live->rate);

  // A rate wanted while a create is in flight: the loop creates it next.
  const int first = live->rate == 48000 ? 16000 : 48000;
  const int rate = live->rate;
  g_create_delay_us.store(20000);
  proc->Initialize(first, 1);
  proc->EnsureVoice(false);
  Expect(proc->CreateRunning(), "a create for the moved rate runs");
  proc->Initialize(rate, 1);
  proc->EnsureVoice(false);
  WaitCreates(proc);
  g_create_delay_us.store(0);
  {
    HollowVoiceStats st{};
    Expect(proc->VoiceStats(&st), "stats from the live handle");
    Expect(st.delay_ms == 40.0f, "stats come from Rust");
  }
  auto* after = static_cast<FakeVoice*>(proc->PublishVoiceHandle(nullptr, 0));
  Expect(after != nullptr && after->rate == rate,
         "the rate asked for last is the one running");
  hollow_voice::Free(after);

  // Settings and a mute that land while a handle loads reach that handle.
  hollow_voice::Free(proc->PublishVoiceHandle(nullptr, 0));
  g_create_delay_us.store(20000);
  const int entered = g_creates_entered.load();
  Expect(proc->SetVoiceChain(Json(1000)), "settings parsed");
  Expect(proc->CreateRunning(), "a create runs");
  while (g_creates_entered.load() == entered) std::this_thread::yield();
  Expect(proc->SetVoiceChain(Json(1001)), "settings parsed");
  proc->SetMuted(false);
  g_flip_mute.store(proc);
  WaitCreates(proc);
  g_create_delay_us.store(0);
  {
    auto* h = static_cast<FakeVoice*>(proc->PublishVoiceHandle(nullptr, 0));
    Expect(h != nullptr && h->settings.load() == 1001,
           "settings sent during the create reach the new handle");
    Expect(h->muted.load(), "a mute that landed before the publish reaches it");
    hollow_voice::Free(h);
  }
  last_n = 1001;

  // A failed create: frames pass through, the level poll does not retry, the
  // next capture start (settings) does.
  g_create_fails.store(true);
  proc->EnsureVoice(true);
  WaitCreates(proc);
  Expect(proc->State() == FlutterCaptureGainProcessor::VoiceState::kFailed,
         "a failed create reads failed");
  const int len = rate / 100;
  std::vector<float> f(len, 1000.0f);
  proc->Process(1, len, len, f.data());
  Expect(f[0] == 1000.0f, "no handle: the frame is untouched");
  g_create_fails.store(false);
  const int before = g_creates.load();
  proc->EnsureVoice(false);
  WaitCreates(proc);
  Expect(g_creates.load() == before, "the poll does not retry a failed create");
  Expect(proc->SetVoiceChain(Json(++last_n)), "settings parsed");
  WaitCreates(proc);
  Expect(g_creates.load() == before + 1, "a capture start retries it");
  Expect(proc->State() == FlutterCaptureGainProcessor::VoiceState::kReady,
         "the retried create is ready");

  // A Rust panic: the frame is untouched and the handle is left alone for the
  // rest of its life.
  g_process_panics.store(true);
  const int calls = g_process_calls.load();
  std::fill(f.begin(), f.end(), 1000.0f);
  proc->Process(1, len, len, f.data());
  Expect(f[0] == 1000.0f, "a panicked frame is untouched");
  proc->Process(1, len, len, f.data());
  Expect(g_process_calls.load() == calls + 1, "a panicked handle is not called again");
  Expect(proc->State() == FlutterCaptureGainProcessor::VoiceState::kBypassed,
         "a panicked handle reads bypassed");
  Expect(proc->LastProcessRc() == hollow_voice::kPanic, "the rc is reported");
  g_process_panics.store(false);

  // The processor frees its own handle; LeakSanitizer judges the rest.
  delete proc;
  Expect(g_live.load() == 0, "the processor freed its handle");
  std::puts("voice-swap: ok");
  return 0;
}
