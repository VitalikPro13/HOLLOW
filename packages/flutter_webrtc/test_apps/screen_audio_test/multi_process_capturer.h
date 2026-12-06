#ifndef SCREEN_AUDIO_TEST_MULTI_PROCESS_CAPTURER_H_
#define SCREEN_AUDIO_TEST_MULTI_PROCESS_CAPTURER_H_

// Windows-only: capture a SET of process ids via WASAPI process-loopback INCLUDE
// and MIX them into one 48kHz-stereo 10ms stream. This is the per-app (window)
// share path — Discord captures each target application's audio with an INCLUDE
// filter and mixes; there is no per-audio-session filter in Windows, so a set of
// INCLUDE captures + a mixer is the correct model.
//
// Each underlying ProcessAudioCapturer delivers 10ms (480-frame) stereo chunks
// asynchronously. We buffer each source independently and a mixer thread emits a
// steady 10ms combined frame, zero-filling any source that is momentarily short
// (a silent app simply contributes silence — exactly the right answer, with NO
// fallback to system-wide capture).

#ifdef _WIN32

#include <windows.h>

#include <atomic>
#include <deque>
#include <functional>
#include <memory>
#include <mutex>
#include <thread>
#include <unordered_map>
#include <vector>

class ProcessAudioCapturer;

class MultiProcessCapturer {
 public:
  // Same shape as ProcessAudioCapturer's callback: always 48kHz, 16-bit, 2ch,
  // 480 frames (10ms).
  using FrameCallback = std::function<void(const void* data,
                                           int bits_per_sample,
                                           int sample_rate,
                                           size_t channels,
                                           size_t frames)>;

  MultiProcessCapturer();
  ~MultiProcessCapturer();

  MultiProcessCapturer(const MultiProcessCapturer&) = delete;
  MultiProcessCapturer& operator=(const MultiProcessCapturer&) = delete;

  // Start INCLUDE-capturing every pid in `pids` and mixing. Returns false only
  // when process loopback is unsupported. An empty `pids` still "succeeds" and
  // emits silence (the app renders no audio) — callers must NOT treat that as a
  // reason to fall back to system capture.
  bool Start(FrameCallback cb, const std::vector<DWORD>& pids);
  void Stop();

  // While running, adds an INCLUDE capture for each pid not captured yet (an
  // app that opens audio after the share began). Returns the pids started.
  // A pid whose process cannot be watched (no SYNCHRONIZE handle) is never
  // captured; one that could not be watched or started is retried only after
  // kRetryAfterMs. Start, Stop, AddSources, RemoveSources, ExitedPids and Pids
  // are called from ONE thread: only that thread changes the source list's
  // shape.
  std::vector<DWORD> AddSources(const std::vector<DWORD>& pids);
  // Stops these pids' captures; their slots are reused by later adds.
  void RemoveSources(const std::vector<DWORD>& pids);
  // Captured pids whose process has exited.
  std::vector<DWORD> ExitedPids() const;
  // Captured pids.
  std::vector<DWORD> Pids() const;

 private:
  struct Source {
    std::unique_ptr<ProcessAudioCapturer> capturer;  // null = free slot
    DWORD pid = 0;
    // Held while captured: the pid cannot be reused by another process, and
    // it signals the process's exit.
    HANDLE process = nullptr;
    std::deque<int16_t> buffer;  // interleaved stereo, guarded by mix_mutex_
  };

  void StopSlot(Source* src);

  void MixThread();
  void OnSourceFrame(size_t index, const int16_t* pcm, size_t samples);

  FrameCallback callback_;
  // Grows only under mix_mutex_ (the mixer and capture threads read it there);
  // slots are never removed while running, so a capture's index stays valid.
  std::vector<std::unique_ptr<Source>> sources_;

  // pid -> when it last failed to be watched or started (control thread).
  std::unordered_map<DWORD, ULONGLONG> failed_at_;

  std::mutex mix_mutex_;          // guards sources_ growth + every buffer
  std::atomic<bool> running_{false};
  std::thread mix_thread_;
  HANDLE stop_event_ = nullptr;
};

#endif  // _WIN32

#endif  // SCREEN_AUDIO_TEST_MULTI_PROCESS_CAPTURER_H_
