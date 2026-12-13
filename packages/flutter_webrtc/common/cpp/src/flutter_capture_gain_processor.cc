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

namespace flutter_webrtc_plugin {

namespace {

// WebRTC's APM delivers float PCM in int16 scale (~ +/-32768), not +/-1.0:
// every dBFS figure here is relative to 32768, and the voice ABI takes the
// same scale.
constexpr float kFullScale = 32768.0f;
constexpr float kLogFloor = 1e-9f;
constexpr int kDefaultRate = 48000;

// The rate of a 10 ms frame of `samples`, or 0 when it names no rate the
// chain runs.
int FrameRate(int samples) {
  switch (samples) {
    case 80:
    case 160:
    case 240:
    case 320:
    case 441:
    case 480:
      return samples * 100;
    default:
      return 0;
  }
}

}  // namespace

FlutterCaptureGainProcessor::~FlutterCaptureGainProcessor() {
  StopCaptureRecord();
  hollow_voice::Free(voice_.exchange(nullptr, std::memory_order_seq_cst));
}

bool FlutterCaptureGainProcessor::SetVoiceChain(const std::string& json) {
  int rc = hollow_voice::kOk;
  {
    // Lock order as in CreateLoop: want_mu_, then voice_mu_.
    std::lock_guard<std::mutex> lock(want_mu_);
    std::lock_guard<std::mutex> vlock(voice_mu_);
    void* h = voice_.load(std::memory_order_seq_cst);
    if (h != nullptr) rc = hollow_voice::SetSettings(h, json.c_str());
    if (rc == hollow_voice::kOk) {
      json_ = json;
      ++json_version_;
      have_json_ = true;
    }
  }
  // A capture start sends the settings: that is when a failed create gets
  // another try.
  EnsureVoice(/*retry_failed=*/true);
  return rc == hollow_voice::kOk;
}

void FlutterCaptureGainProcessor::EnsureVoice(bool retry_failed) {
  if (!hollow_voice::Bind()) return;
  const int live = live_rate_.load(std::memory_order_relaxed);
  const int rate = live > 0 ? live : kDefaultRate;
  {
    std::lock_guard<std::mutex> lock(want_mu_);
    if (!have_json_) return;
    want_rate_ = rate;
    const bool have = voice_.load(std::memory_order_seq_cst) != nullptr;
    const bool rate_moved =
        have && live > 0 && voice_rate_.load(std::memory_order_relaxed) != live;
    if (have && !rate_moved) return;
    if (create_failed_.load(std::memory_order_relaxed) && !retry_failed) {
      return;
    }
    // A create already running picks up want_rate_ when it ends.
    if (create_in_flight_.exchange(true, std::memory_order_seq_cst)) return;
    create_threads_.fetch_add(1, std::memory_order_seq_cst);
  }
  // The processor outlives this thread: the plugin's teardown leaves it alive
  // while CreateRunning(), and the decrement is the thread's last touch.
  std::thread([this] {
    CreateLoop();
    create_threads_.fetch_sub(1, std::memory_order_seq_cst);
  }).detach();
}

void FlutterCaptureGainProcessor::CreateLoop() {
  for (;;) {
    int rate;
    std::string json;
    uint64_t version;
    {
      std::lock_guard<std::mutex> lock(want_mu_);
      rate = want_rate_ > 0 ? want_rate_ : kDefaultRate;
      json = json_;
      version = json_version_;
    }
    void* h = hollow_voice::Create(rate, json.c_str());
    if (h != nullptr) {
      hollow_voice::SetMuted(h, muted_.load(std::memory_order_relaxed));
      hollow_voice::SetHold(h, hold_.load(std::memory_order_relaxed));
      RetireVoiceHandle(PublishVoiceHandle(h, rate));
      std::fprintf(stderr, "[hollow_voice] chain ready at %d Hz\n", rate);
    } else {
      std::fprintf(stderr,
                   "[hollow_voice] create failed at %d Hz; frames pass "
                   "through\n",
                   rate);
    }
    create_failed_.store(h == nullptr, std::memory_order_relaxed);
    std::lock_guard<std::mutex> lock(want_mu_);
    if (h != nullptr) {
      // A settings, mute or hold change that landed while the handle loaded
      // went to the old handle (or none): hand the newest to this one.
      std::lock_guard<std::mutex> vlock(voice_mu_);
      void* live = voice_.load(std::memory_order_seq_cst);
      if (live != nullptr) {
        // Settings sent while no handle existed were never judged: a refusal
        // keeps the ones this handle was made with.
        if (json_version_ != version &&
            hollow_voice::SetSettings(live, json_.c_str()) !=
                hollow_voice::kOk) {
          json_ = json;
        }
        hollow_voice::SetMuted(live, muted_.load(std::memory_order_relaxed));
        hollow_voice::SetHold(live, hold_.load(std::memory_order_relaxed));
      }
    }
    if (h != nullptr && want_rate_ > 0 && want_rate_ != rate) continue;
    create_in_flight_.store(false, std::memory_order_seq_cst);
    return;
  }
}

void FlutterCaptureGainProcessor::SetMuted(bool muted) {
  muted_.store(muted, std::memory_order_relaxed);
  std::lock_guard<std::mutex> lock(voice_mu_);
  hollow_voice::SetMuted(voice_.load(std::memory_order_seq_cst), muted);
}

void FlutterCaptureGainProcessor::SetServoHold(bool hold) {
  hold_.store(hold, std::memory_order_relaxed);
  std::lock_guard<std::mutex> lock(voice_mu_);
  hollow_voice::SetHold(voice_.load(std::memory_order_seq_cst), hold);
}

FlutterCaptureGainProcessor::VoiceState FlutterCaptureGainProcessor::State()
    const {
  if (!hollow_voice::IsBound()) return VoiceState::kUnavailable;
  void* h = voice_.load(std::memory_order_acquire);
  if (h != nullptr) {
    return bypassed_.load(std::memory_order_relaxed) == h
               ? VoiceState::kBypassed
               : VoiceState::kReady;
  }
  if (create_in_flight_.load(std::memory_order_relaxed)) {
    return VoiceState::kLoading;
  }
  return create_failed_.load(std::memory_order_relaxed) ? VoiceState::kFailed
                                                         : VoiceState::kLoading;
}

bool FlutterCaptureGainProcessor::VoiceStats(HollowVoiceStats* out) {
  std::lock_guard<std::mutex> lock(voice_mu_);
  void* h = voice_.load(std::memory_order_seq_cst);
  if (h == nullptr) return false;
  std::memset(out, 0, sizeof(*out));
  out->size = sizeof(*out);
  return hollow_voice::Stats(h, out) == hollow_voice::kOk;
}

void* FlutterCaptureGainProcessor::PublishVoiceHandle(void* handle, int rate) {
  voice_rate_.store(rate, std::memory_order_relaxed);
  handle_frames_.store(0, std::memory_order_relaxed);
  return voice_.exchange(handle, std::memory_order_seq_cst);
}

void FlutterCaptureGainProcessor::RetireVoiceHandle(void* old) {
  if (old == nullptr) return;
  const uint64_t seen = voice_seq_.load(std::memory_order_seq_cst);
  if (seen & 1u) {
    // A frame is inside, and may hold the old handle: wait for it to leave.
    bool left = false;
    for (int i = 0; i < 200; ++i) {
      if (voice_seq_.load(std::memory_order_acquire) != seen) {
        left = true;
        break;
      }
      std::this_thread::sleep_for(std::chrono::milliseconds(10));
    }
    if (!left) {
      std::fprintf(stderr,
                   "[hollow_voice] audio frame stuck for 2 s; old handle "
                   "kept\n");
      return;
    }
  }
  // A barrier, not held across the free: a settings or stats call still
  // inside `old` ends first, and every later one loads the new handle.
  { std::lock_guard<std::mutex> lock(voice_mu_); }
  // No frame can mark `old` any more; a later handle at its address must not
  // read as bypassed.
  void* expected = old;
  bypassed_.compare_exchange_strong(expected, nullptr,
                                    std::memory_order_relaxed);
  hollow_voice::Free(old);
  retired_.fetch_add(1, std::memory_order_relaxed);
}

void FlutterCaptureGainProcessor::StreamRestarted(int rate) {
  if (rate > 0) sample_rate_ = rate;
  live_rate_.store(sample_rate_, std::memory_order_relaxed);
  // Fresh stream: the idle time since the last capture session is not a
  // capture gap, and the chain starts from clean state with its settings.
  last_process_us_ = 0;
  input_gate_ran_ = false;
  input_gate_fresh_ = true;
  reset_pending_ = true;
  // The readings describe this stream from here on.
  last_rc_.store(hollow_voice::kOk, std::memory_order_relaxed);
}

void FlutterCaptureGainProcessor::Initialize(int sample_rate_hz,
                                             int /*num_channels*/) {
  StreamRestarted(sample_rate_hz);
}

void FlutterCaptureGainProcessor::Reset(int new_rate) {
  StreamRestarted(new_rate);
}

void FlutterCaptureGainProcessor::Release() {}

// The buffer is ALWAYS channel 0's live FULLBAND samples, one 10 ms frame at
// the stream rate: libwebrtc's CustomProcessingAdapter (webrtc-sdk
// src/rtc_audio_processing_impl.cc) passes audio->channels()[0], while
// num_bands is the APM's INTERNAL split count, not this buffer's layout
// (the 2026-07-18 Pixel "pixelated mic"). The frame runs at its own 10 ms
// rate (the announced stream rate can disagree with the live shape); a size
// that names no rate passes through, reported as rc 4 and counted, so the
// app never reads a chain that does not run as one that does.
void FlutterCaptureGainProcessor::ProcessVoice(int buffer_size,
                                               float* buffer) {
  // Odd while this frame may hold the handle (see RetireVoiceHandle). Both
  // sides are seq_cst, so an even read there means this load sees the new
  // handle.
  voice_seq_.fetch_add(1, std::memory_order_seq_cst);
  struct SeqExit {
    std::atomic<uint64_t>& seq;
    ~SeqExit() { seq.fetch_add(1, std::memory_order_release); }
  } seq_exit{voice_seq_};
  void* h = voice_.load(std::memory_order_seq_cst);
  if (h == nullptr) {
    // Still loading or unavailable: untouched, and counted.
    raw_frames_.store(raw_frames_.load(std::memory_order_relaxed) + 1,
                      std::memory_order_relaxed);
    return;
  }
  // A panicked handle stays alone until a new one is published.
  if (bypassed_.load(std::memory_order_relaxed) == h) return;
  if (reset_pending_) {
    reset_pending_ = false;
    hollow_voice::Reset(h);
    handle_frames_.store(0, std::memory_order_relaxed);
  }
  handle_frames_.store(handle_frames_.load(std::memory_order_relaxed) + 1,
                       std::memory_order_relaxed);
  const int rate = FrameRate(buffer_size);
  int rc = hollow_voice::kUnsupported;
  if (rate == 0) {
    shape_skips_.store(shape_skips_.load(std::memory_order_relaxed) + 1,
                       std::memory_order_relaxed);
  } else {
    rc = hollow_voice::Process(h, buffer, buffer_size, rate);
  }
  last_rc_.store(rc, std::memory_order_relaxed);
  if (rc == hollow_voice::kOk || rc == hollow_voice::kEngineError) return;
  if (rc == hollow_voice::kPanic) {
    // A panic would repeat every frame: pass through until a new handle.
    bypassed_.store(h, std::memory_order_relaxed);
  }
  if (!rc_logged_) {
    rc_logged_ = true;
    std::fprintf(stderr,
                 "[hollow_voice] process rc=%d (rate=%d size=%d); frame "
                 "untouched\n",
                 rc, sample_rate_, buffer_size);
  }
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
  last_buffer_size_.store(buffer_size, std::memory_order_relaxed);

  // Read once per frame: a toggle mid-frame must not judge one half and
  // scale the other.
  const bool input_gate = input_gate_.load(std::memory_order_acquire);
  if (input_gate) MeasureInputGate(num_bands, buffer_size, buffer);
  MeasureCaptureLevel(buffer_size, buffer);
  ProcessVoice(buffer_size, buffer);
  if (input_gate) {
    ApplyInputGate(num_bands, buffer_size, buffer);
  } else if (input_gate_ran_) {
    ReleaseInputGate(num_bands, buffer_size, buffer);
  }
  input_gate_fresh_ = false;
  RecordTap(num_bands, buffer_size, buffer);

  // [SENTINEL] whole-Process() cost EMA, 100-frame warmup grace. Budget is
  // 10 ms/frame; sustained >2 ms is an anomaly worth one line. Never bails.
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
// The tap sits after the voice chain and the input gate in Process(), so the
// file holds exactly the signal a remote peer receives pre-Opus. The old mic
// test played the LIVE loopback instead: users judged their raw-ish monitor
// mix, not the chain, and reported "the real call sounds better than the test".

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
                           const std::string& out_path,
                           const std::string& json, std::string* error,
                           bool input_gate, float input_gate_db) {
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

  // ONE cached offline handle per process (a create loads the weights and
  // calibrates); only these serialized renders touch it, and a rate change
  // replaces it.
  static std::mutex offline_mu;
  static void* offline_voice = nullptr;
  static int offline_rate = 0;
  std::lock_guard<std::mutex> offline_lock(offline_mu);
  // Seam 1: every field has a default, so an empty object is the default chain.
  const std::string settings = json.empty() ? std::string("{}") : json;
  if (!hollow_voice::Bind()) return fail("voice chain unavailable");
  if (FrameRate(frame) == 0) return fail("unsupported sample rate");
  if (offline_voice == nullptr || offline_rate != rate) {
    hollow_voice::Free(offline_voice);
    offline_voice = hollow_voice::Create(rate, settings.c_str());
    offline_rate = offline_voice != nullptr ? rate : 0;
  }
  if (offline_voice == nullptr) return fail("voice chain could not start");
  if (hollow_voice::SetSettings(offline_voice, settings.c_str()) !=
      hollow_voice::kOk) {
    return fail("voice settings did not parse");
  }

  auto* proc = new FlutterCaptureGainProcessor();
  proc->SetInputGate(input_gate, input_gate_db);
  // The cache owns the handle: it is taken back before the processor goes.
  (void)proc->PublishVoiceHandle(offline_voice, rate);
  proc->Initialize(rate, 1);

  std::vector<float> buf(static_cast<size_t>(frame));
  std::vector<int16_t> out_pcm;
  out_pcm.reserve(n);
  bool ran = true;
  for (size_t pos = 0; pos + static_cast<size_t>(frame) <= n;
       pos += static_cast<size_t>(frame)) {
    for (int i = 0; i < frame; ++i) {
      buf[static_cast<size_t>(i)] = static_cast<float>(pcm[pos + i]);
    }
    proc->Process(1, frame, frame, buf.data());
    const int rc = proc->LastProcessRc();
    if (rc != hollow_voice::kOk && rc != hollow_voice::kEngineError) {
      ran = false;
      break;
    }
    for (int i = 0; i < frame; ++i) {
      float v = buf[static_cast<size_t>(i)];
      if (v > 32767.0f) v = 32767.0f;
      if (v < -32768.0f) v = -32768.0f;
      out_pcm.push_back(static_cast<int16_t>(v));
    }
  }
  (void)proc->PublishVoiceHandle(nullptr, 0);
  delete proc;
  if (!ran) {
    // A handle that panicked answers 3 for good: the next render makes a
    // fresh one.
    hollow_voice::Free(offline_voice);
    offline_voice = nullptr;
    offline_rate = 0;
    return fail("voice chain could not process this take");
  }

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

// Frame RMS -> decaying peak-hold, in dBFS, of the frame as it reaches the
// processor. Runs while muted too: the app gates the speaking indicator on
// its own mute flag, and a frozen meter would strand it at the last value.
void FlutterCaptureGainProcessor::MeasureCaptureLevel(int buffer_size,
                                                      const float* buffer) {
  float held = level_db_.load(std::memory_order_relaxed);
  held -= kLevelDecayDbPerFrame;
  double sumsq = 0.0;
  for (int i = 0; i < buffer_size; ++i) {
    const double v = static_cast<double>(buffer[i]);
    sumsq += v * v;
  }
  const float rms =
      static_cast<float>(std::sqrt(sumsq / static_cast<double>(buffer_size)));
  const float rms_db =
      20.0f * std::log10(std::max(rms, kLogFloor) / kFullScale);
  if (rms_db > held) held = rms_db;  // instant attack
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

}  // namespace flutter_webrtc_plugin
