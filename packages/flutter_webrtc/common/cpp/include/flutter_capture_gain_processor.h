#ifndef FLUTTER_CAPTURE_GAIN_PROCESSOR_HXX
#define FLUTTER_CAPTURE_GAIN_PROCESSOR_HXX

#include <atomic>
#include <cstdint>
#include <cstdio>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "hollow_voice_binding.h"
#include "rtc_audio_processing.h"

namespace flutter_webrtc_plugin {

// Hollow fork: the capture post-processor, run AFTER WebRTC's APM (echo
// canceller; AGC stays off) on the local microphone. The voice chain itself
// (noise suppression, high-pass, EQ, de-esser, leveler, upward compressor,
// compressor, limiter) is ONE Rust implementation in hollow_core, reached
// through hollow_voice_binding; this class is the glue around it: settings
// hand-off, the handle's lifetime, the #160 input gate, the level readouts,
// the mic-test record tap and the sentinels.
//
// Process() runs on the realtime audio thread: no allocation, no lock, no
// syscall. Frames pass through untouched until a voice handle exists, and
// whenever the binding is unavailable.
class FlutterCaptureGainProcessor
    : public libwebrtc::RTCAudioProcessing::CustomProcessing {
 public:
  FlutterCaptureGainProcessor() = default;
  // Frees the live handle: only after the audio pipeline let go of this
  // processor (the plugin deletes it after LibWebRTC::Terminate).
  ~FlutterCaptureGainProcessor() override;

  // The whole chain's settings (seam 1 JSON), applied to the live handle and
  // kept for the next create only once Rust took them (with no handle yet the
  // create judges them); a JSON Rust cannot parse leaves the chain and the
  // kept settings as they were and returns false. Starts the background
  // create when no handle exists (a capture start always sends it). Platform
  // thread.
  bool SetVoiceChain(const std::string& json);
  // Starts a background create when the binding is up, settings were given
  // and there is no handle, or the live capture rate moved away from the
  // handle's. After a failed create only `retry_failed` (a capture start)
  // tries again, never the level poll.
  // Platform thread; the level poll calls it too.
  void EnsureVoice(bool retry_failed);

  // Mic muted: the leveler must not learn from what the mic hears while the
  // track is disabled (feedback_capture_servo_mute_freeze). Thread-safe.
  void SetMuted(bool muted);
  // Share audio active on this device: adaptation holds for the whole share.
  // Thread-safe.
  void SetServoHold(bool hold);

  // Manual input threshold (#160). On: the capture leaves as silence until a
  // 2.5 ms block of it, measured as it reaches this processor (after the
  // platform's echo canceller and WebRTC's own pre-processing, BEFORE the
  // voice chain), rises to threshold_db (dBFS); it opens from that block over
  // a short ramp and stays open for a hold after the last loud frame, then
  // fades. Off: the buffer is never touched once a gate switched off has
  // ramped back to full sound (within one frame). Thread-safe, live.
  void SetInputGate(bool enabled, float threshold_db) {
    input_gate_db_.store(threshold_db, std::memory_order_relaxed);
    // Release: the audio thread that sees the switch sees its threshold.
    input_gate_.store(enabled, std::memory_order_release);
  }
  // Whether the gate passed the last frame (true while the gate is off).
  bool InputGateOpen() const {
    return input_gate_open_.load(std::memory_order_relaxed);
  }
  // Decaying peak-hold of the frame RMS the gate judges, in dBFS; -100 while
  // the gate is off. Feeds the Settings meter during a call.
  float InputGateLevelDb() const {
    return input_gate_level_db_.load(std::memory_order_relaxed);
  }
  // Capture loudness as it reaches the processor (before the chain), dBFS, a
  // decaying peak-hold of the frame RMS (-100 = silence). The speaking
  // indicator reads it when the chain supplies no voice probability.
  float CaptureLevelDb() const {
    return level_db_.load(std::memory_order_relaxed);
  }

  // Handle state for the status map.
  enum class VoiceState { kLoading, kReady, kFailed, kUnavailable, kBypassed };
  VoiceState State() const;
  // Lock-free snapshot from Rust, taken under the retire lock so the handle
  // cannot be freed under it. False when no handle is published.
  bool VoiceStats(HollowVoiceStats* out);
  int LastProcessRc() const {
    return last_rc_.load(std::memory_order_relaxed);
  }
  // Frames whose size named no supported rate (never reached Rust), and
  // frames offered to the live handle since it was published or the stream
  // restarted: with Rust's own frame count they tell a chain that runs from
  // one that only reads "ready".
  int ShapeSkips() const {
    return shape_skips_.load(std::memory_order_relaxed);
  }
  int HandleFrames() const {
    return handle_frames_.load(std::memory_order_relaxed);
  }
  // Frames that left with no voice handle (none created yet, or the binding
  // is missing): the capture ran unprocessed. Capture starts wait for the
  // handle, so a call reads 0 here.
  int RawFrames() const { return raw_frames_.load(std::memory_order_relaxed); }
  int SampleRate() const { return live_rate_.load(std::memory_order_relaxed); }
  int LastBufferSize() const {
    return last_buffer_size_.load(std::memory_order_relaxed);
  }
  // Smoothed whole-Process() cost per 10 ms frame, and the capture-gap
  // counter/worst since the processor was made.
  float ChainMsEma() const {
    return chain_ms_ema_.load(std::memory_order_relaxed);
  }
  int CaptureGaps() const {
    return capture_gaps_.load(std::memory_order_relaxed);
  }
  int WorstGapMs() const {
    return worst_gap_ms_.load(std::memory_order_relaxed);
  }

  // Handle swap (#176). Publish returns the handle it replaced; Retire frees
  // it once no frame can still be inside it: the audio thread brackets its
  // use with voice_seq_ (odd while inside), so an even count read after the
  // swap means every later frame loads the new handle. A frame stuck for 2 s
  // keeps the old one (leaked, never freed under it). Background threads.
  void* PublishVoiceHandle(void* handle, int rate);
  void RetireVoiceHandle(void* old);
  // Whether a background create thread still runs (the plugin's teardown
  // leaves the processor alive then, rather than free it under that thread).
  // It reads false only once that thread touched the processor for the last
  // time.
  bool CreateRunning() const {
    return create_threads_.load(std::memory_order_seq_cst) != 0;
  }
  // Test hook: handles this processor freed through RetireVoiceHandle.
  int RetiredVoiceHandles() const {
    return retired_.load(std::memory_order_relaxed);
  }

  // Mic-test capture recording (issue #40): taps the PROCESSED capture,
  // byte-for-byte what feeds the encoder, into a mono 16-bit WAV. Start/Stop
  // on the platform thread; the audio thread only pushes into a preallocated
  // SPSC ring and a drain thread does the file I/O.
  bool StartCaptureRecord(const std::string& path);
  void StopCaptureRecord();
  bool CaptureRecordActive() const {
    return rec_active_.load(std::memory_order_relaxed);
  }

  // CustomProcessing
  void Initialize(int sample_rate_hz, int num_channels) override;
  void Process(int num_bands, int num_frames, int buffer_size,
               float* buffer) override;
  void Reset(int new_rate) override;
  void Release() override;

 private:
  void StreamRestarted(int rate);
  // One frame through the voice handle, inside the seq bracket.
  void ProcessVoice(int buffer_size, float* buffer);
  void CreateLoop();
  void RecordTap(int num_bands, int buffer_size, const float* buffer);
  void RecordDrainLoop();
  void MeasureCaptureLevel(int buffer_size, const float* buffer);
  // Input gate (SetInputGate): judge the incoming frame, then scale the
  // processed one; Release ramps a gate switched off back to full sound.
  void MeasureInputGate(int num_bands, int buffer_size, const float* buffer);
  void ApplyInputGate(int num_bands, int buffer_size, float* buffer);
  void ReleaseInputGate(int num_bands, int buffer_size, float* buffer);
  // The gate's view of a buffer: one segment per band of a split-band frame,
  // else the whole buffer, and that segment's samples per millisecond.
  void InputGateShape(int num_bands, int buffer_size, int* seg_len,
                      int* segments, float* per_ms) const;

  std::atomic<bool> muted_{false};
  std::atomic<bool> hold_{false};

  // Voice handle and its rate. The audio thread only loads it inside the seq
  // bracket.
  std::atomic<void*> voice_{nullptr};
  std::atomic<int> voice_rate_{0};
  std::atomic<uint64_t> voice_seq_{0};
  std::atomic<int> retired_{0};
  // Serializes every platform-thread call into the live handle (settings,
  // flags, stats) against a retire freeing it. Never taken on the audio thread.
  std::mutex voice_mu_;
  // Settings and the create request: json_ (with its version, so a create
  // that raced a settings change applies the newer one), the rate to create
  // at, and whether a create runs or failed. Guarded by want_mu_.
  std::mutex want_mu_;
  std::string json_;
  uint64_t json_version_ = 0;
  bool have_json_ = false;
  int want_rate_ = 0;
  std::atomic<bool> create_in_flight_{false};
  std::atomic<bool> create_failed_{false};
  // Create threads alive; each one's very last touch of the processor is its
  // decrement (see CreateRunning).
  std::atomic<int> create_threads_{0};
  // The handle that answered rc 3 (a Rust panic), set on the audio thread:
  // that handle is left alone for good. Keyed to the handle so a swap racing
  // the panicking frame never marks its successor.
  std::atomic<void*> bypassed_{nullptr};
  std::atomic<int> last_rc_{0};
  // Frames whose size named no supported rate, and frames offered to the
  // live handle since its publish or the last stream restart.
  std::atomic<int> shape_skips_{0};
  std::atomic<int> handle_frames_{0};
  std::atomic<int> raw_frames_{0};
  bool rc_logged_ = false;  // audio thread only

  // Live stream shape: written on the audio thread, read by EnsureVoice and
  // the status map.
  std::atomic<int> live_rate_{0};
  std::atomic<int> last_buffer_size_{0};
  // Audio thread only: the stream (re)started, so the handle is reset before
  // its next frame.
  bool reset_pending_ = false;

  std::atomic<float> level_db_{-100.0f};

  // Input gate settings (platform thread writes) and readouts (audio thread
  // writes). The rest is audio-thread state: where this frame first crossed
  // the line (-1 = nowhere), frames of hold left, the gain ramp, whether the
  // gate ran last frame, and whether the stream has run any frame yet (a gate
  // on from a stream's start opens from silence, one switched on mid-stream
  // fades from full sound).
  std::atomic<bool> input_gate_{false};
  std::atomic<float> input_gate_db_{-50.0f};
  std::atomic<bool> input_gate_open_{true};
  std::atomic<float> input_gate_level_db_{-100.0f};
  int input_gate_onset_ = -1;
  int input_gate_hold_left_ = 0;
  float input_gate_gain_ = 0.0f;
  bool input_gate_ran_ = false;
  bool input_gate_fresh_ = true;
  int sample_rate_ = 48000;  // audio thread only (Initialize/Reset)

  // Sentinels: each anomaly logs once; counters ride the status map. Single
  // writer (audio thread).
  std::atomic<float> chain_ms_ema_{0.0f};
  std::atomic<int> chain_frames_{0};
  std::atomic<int> capture_gaps_{0};
  std::atomic<int> worst_gap_ms_{0};
  bool chain_overrun_logged_ = false;
  bool capture_gap_logged_ = false;
  // Last Process() entry (0 = fresh stream, so idle time between capture
  // sessions never counts as a gap).
  int64_t last_process_us_ = 0;

  // Mic-test record state. SPSC ring: audio thread writes (rec_w_), drain
  // thread reads (rec_r_); indices only grow, addressed modulo the size.
  std::atomic<bool> rec_active_{false};
  std::vector<float> rec_ring_;
  std::atomic<size_t> rec_w_{0};
  std::atomic<size_t> rec_r_{0};
  // WAV rate, latched by the tap from the FIRST live frame's 10 ms shape
  // (never from Initialize's rate: they can disagree; see RecordTap).
  std::atomic<int> rec_rate_{0};
  std::thread rec_thread_;
  FILE* rec_file_ = nullptr;       // drain thread only (after Start hands off)
  uint32_t rec_data_bytes_ = 0;    // drain thread only
  bool rec_shape_logged_ = false;  // audio thread only
};

// Offline mic-test render (issue #40): a FRESH processor (never the
// process-global one a live call may own) over a mono 16-bit PCM WAV, with
// the chain set to `json`, written as a processed WAV. Blocking file and DSP
// work: background thread only. False with `error` set on failure, a chain
// that could not start or run included: the mic test never plays the raw
// take back as processed.
bool RenderVoiceWavOffline(const std::string& in_path,
                           const std::string& out_path,
                           const std::string& json, std::string* error,
                           bool input_gate = false,
                           float input_gate_db = -50.0f);

}  // namespace flutter_webrtc_plugin

#endif  // FLUTTER_CAPTURE_GAIN_PROCESSOR_HXX
