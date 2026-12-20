// Probes the share capture loop's pacing (hollow-screencast.patch item 10,
// #201), built from the wrapper source itself with a fake capturer that costs
// a set time per frame. A share asked for 60 fps must deliver a steady ~60
// whatever the process's timer resolution (Windows: default 15.6 ms, or 1 ms
// raised by anything else in the process), 30 fps a steady ~30, and the
// pacing's timer must be released on every stop. Exit code 0 = PASS.
// pace_probe_coarse builds it with a pacing clock that steps every 15.625 ms,
// as webrtc::TimeMicros (timeGetTime) does on a quiet Windows machine: the
// RED for reading slots from that clock.
#include <algorithm>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <functional>
#include <memory>
#include <mutex>
#include <ratio>
#include <string>
#include <thread>
#include <vector>

#ifdef _WIN32
#include <windows.h>
#include <timeapi.h>
#endif

#include "api/video/video_frame.h"
#include "api/video/video_sink_interface.h"
#include "include/base/refcountedobject.h"
#include "include/rtc_desktop_capturer.h"
#include "modules/desktop_capture/desktop_capturer.h"
#include "modules/desktop_capture/desktop_frame.h"
#include "rtc_base/thread.h"
#ifndef PACE_PROBE_OLD
#include "src/internal/hollow_frame_pacer.h"
#endif
#include "src/internal/video_capturer.h"

// The probe swaps the backend for a fake and reads the pacing state, so it
// compiles the capturer's source in its own unit with the members opened: on
// Windows the access level is part of a member's mangled name, and a separate
// unit would not link.
// Every header the capturer's source pulls in comes first, so only its own
// class is opened.
#include "api/sequence_checker.h"
#include "api/video/i420_buffer.h"
#include "include/rtc_types.h"
#include "modules/desktop_capture/desktop_and_cursor_composer.h"
#include "modules/desktop_capture/desktop_capture_options.h"
#include "rtc_base/checks.h"
#include "rtc_base/logging.h"
#include "rtc_base/ref_counted_object.h"
#include "rtc_base/time_utils.h"
#include "src/internal/vcm_capturer.h"
#include "third_party/libyuv/include/libyuv.h"
// Everything the capturer's source includes, before the access macros below.
#include "api/sequence_checker.h"
#include "rtc_base/time_utils.h"
#if __has_include("src/internal/hollow_frame_pacer.h")
#include "src/internal/hollow_frame_pacer.h"
#endif
#if defined(WEBRTC_WIN)
#if defined(RTC_ENABLE_WIN_WGC)
#include <windows.foundation.metadata.h>
#include <windows.graphics.capture.h>
#include <windows.security.authorization.appcapabilityaccess.h>
#include <wrl/client.h>
#include <wrl/event.h>

#include "modules/desktop_capture/win/wgc_capturer_win.h"
#include "rtc_base/win/get_activation_factory.h"
#include "rtc_base/win/hstring.h"
#endif
#include <windows.h>
#include <timeapi.h>

#include "rtc_base/win/scoped_com_initializer.h"
#endif
#define private public
#define protected public
#include "src/rtc_desktop_capturer_impl.cc"
#undef protected
#undef private

using libwebrtc::RTCDesktopCapturer;
using libwebrtc::RTCDesktopCapturerImpl;
using libwebrtc::RefCountedObject;
using libwebrtc::scoped_refptr;
using Clock = std::chrono::steady_clock;

namespace {

int failures = 0;

void Check(bool ok, const std::string& what) {
  std::printf("%s %s\n", ok ? "PASS" : "FAIL", what.c_str());
  std::fflush(stdout);
  if (!ok) ++failures;
}

// A screen capturer whose every frame costs `work_us` of CPU.
class FakeCapturer final : public webrtc::DesktopCapturer {
 public:
  explicit FakeCapturer(int work_us) : work_us_(work_us) {}
  void Start(Callback* callback) override { callback_ = callback; }
  void CaptureFrame() override {
    const auto until = Clock::now() + std::chrono::microseconds(work_us_);
    while (Clock::now() < until) {
    }
    auto frame = std::make_unique<webrtc::BasicDesktopFrame>(
        webrtc::DesktopSize(64, 64));
    std::fill(frame->data(), frame->data() + frame->stride() * 64, 0x80);
    callback_->OnCaptureResult(Result::SUCCESS, std::move(frame));
  }
  bool GetSourceList(SourceList* sources) override { return true; }
  bool SelectSource(SourceId id) override { return true; }

 private:
  int work_us_;
  Callback* callback_ = nullptr;
};

class TimingSink final : public webrtc::VideoSinkInterface<webrtc::VideoFrame> {
 public:
  void OnFrame(const webrtc::VideoFrame&) override {
    std::lock_guard<std::mutex> lock(mu);
    at.push_back(Clock::now());
  }
  std::mutex mu;
  std::vector<Clock::time_point> at;
};

struct Reading {
  double fps = 0, sd_ms = 0, worst_ms = 0, stop_ms = 0;
  int64_t start_us = 0;
  bool paced_while_running = false;
  bool period_while_running = false;
  bool period_at_end = false;
  bool released_after_stop = false;
};

// PACE_PROBE_OLD builds the probe against the wrapper before item 10 (the
// RED run), which has no pacing state to read.
bool PacingHeld(RTCDesktopCapturerImpl* impl) {
#if defined(WEBRTC_WIN) && !defined(PACE_PROBE_OLD)
  return impl->pace_timer_ != nullptr || impl->pace_period_;
#else
  (void)impl;
  return false;
#endif
}

// `settled` runs on the capture thread once the share has run 300 ms.
Reading Run(int fps, int work_us, int seconds,
            std::function<void(RTCDesktopCapturerImpl*)> settled = nullptr) {
  auto signaling = webrtc::Thread::Create();
  signaling->Start();
  scoped_refptr<RTCDesktopCapturer> capturer =
      new RefCountedObject<RTCDesktopCapturerImpl>(
          libwebrtc::kScreen, -1, signaling.get(), nullptr, false);
  auto* impl = static_cast<RTCDesktopCapturerImpl*>(capturer.get());
  impl->thread_->BlockingCall(
      [impl, work_us] { impl->capturer_.reset(new FakeCapturer(work_us)); });
  TimingSink sink;
  impl->AddOrUpdateSink(&sink, webrtc::VideoSinkWants());
  Reading r;
  capturer->Start(fps);
  std::this_thread::sleep_for(std::chrono::milliseconds(300));
  if (settled) impl->thread_->BlockingCall([impl, &settled] { settled(impl); });
#ifndef PACE_PROBE_OLD
  r.start_us = impl->pace_start_us_;
#endif
  r.paced_while_running =
      impl->thread_->BlockingCall([impl] { return PacingHeld(impl); });
#if defined(WEBRTC_WIN) && !defined(PACE_PROBE_OLD)
  r.period_while_running =
      impl->thread_->BlockingCall([impl] { return impl->pace_period_; });
#endif
  std::this_thread::sleep_for(std::chrono::seconds(seconds));
#if defined(WEBRTC_WIN) && !defined(PACE_PROBE_OLD)
  r.period_at_end =
      impl->thread_->BlockingCall([impl] { return impl->pace_period_; });
#endif
  const auto stop_at = Clock::now();
  capturer->Stop();
  r.stop_ms =
      std::chrono::duration<double, std::milli>(Clock::now() - stop_at).count();
  // Read at once, not after the loop's next turn: once Stop returns nothing
  // of the pacing may be held.
  r.released_after_stop = !PacingHeld(impl);
  impl->RemoveSink(&sink);
  capturer = nullptr;
  signaling->Stop();

  std::vector<double> gaps;
  {
    std::lock_guard<std::mutex> lock(sink.mu);
    // The first 300 ms settle; judge the rest.
    const auto from = sink.at.empty() ? Clock::now()
                                      : sink.at.front() +
                                            std::chrono::milliseconds(300);
    for (size_t i = 1; i < sink.at.size(); ++i) {
      if (sink.at[i - 1] < from) continue;
      gaps.push_back(
          std::chrono::duration<double, std::milli>(sink.at[i] - sink.at[i - 1])
              .count());
    }
  }
  if (gaps.empty()) return r;
  double sum = 0, sq = 0;
  for (double g : gaps) {
    sum += g;
    sq += g * g;
    r.worst_ms = std::max(r.worst_ms, g);
  }
  const double mean = sum / gaps.size();
  r.fps = 1000.0 / mean;
  r.sd_ms = std::sqrt(std::max(0.0, sq / gaps.size() - mean * mean));
  return r;
}

void Judge(const char* label, int fps, int work_us, double lo, double hi) {
  const Reading r = Run(fps, work_us, 3);
  std::printf("  %s: %d fps asked, %d us per capture -> %.1f fps, gap sd "
              "%.2f ms, worst gap %.1f ms\n",
              label, fps, work_us, r.fps, r.sd_ms, r.worst_ms);
  Check(r.fps >= lo && r.fps <= hi,
        std::string(label) + ": " + std::to_string(fps) + " fps share delivers " +
            std::to_string(lo).substr(0, 4) + ".." +
            std::to_string(hi).substr(0, 4) + " fps");
#ifdef HOLLOW_PACE_FORCE_PERIOD
  const double steady_ms = fps > 30 ? 4.0 : 9.0;  // 15.6 ms waits at 30 fps
#else
  const double steady_ms = 4.0;
#endif
  Check(r.sd_ms < steady_ms, std::string(label) + ": steady (gap sd under " +
                                 std::to_string(int(steady_ms)) + " ms)");
#if defined(WEBRTC_WIN) && !defined(PACE_PROBE_OLD)
#ifdef HOLLOW_PACE_FORCE_PERIOD
  // No high-resolution timer (before Windows 10 1803): above 30 fps the
  // capture holds 1 ms resolution while it runs, at 30 and below nothing.
  Check(r.period_while_running == (fps > 30),
        std::string(label) + (fps > 30 ? ": holds 1 ms resolution while it runs"
                                        : ": holds no timer resolution"));
#else
  Check(r.paced_while_running,
        std::string(label) + ": a high-resolution wait is held while it runs");
  Check(!r.period_while_running,
        std::string(label) + ": the timer resolution is left alone");
#endif
#endif
#ifndef PACE_PROBE_OLD
  Check(r.released_after_stop,
        std::string(label) + ": the pacing timer is released on Stop");
#endif
}

#ifndef PACE_PROBE_OLD
void PacerMath() {
  using libwebrtc::hollow::NextPaceSlot;
  const int64_t I = 16666;
  auto s = NextPaceSlot(0, I, 0, 2000);
  Check(s.slot == 1 && s.due_us == I, "pacer: on time, the next slot");
  s = NextPaceSlot(0, I, 0, I + 5000);
  Check(s.slot == 1 && s.due_us == I, "pacer: a little late, run now");
  s = NextPaceSlot(0, I, 0, 4 * I + 100);
  Check(s.slot == 4, "pacer: far behind, skip the missed slots, no burst");
  s = NextPaceSlot(0, I, 3, 2 * I);
  Check(s.slot == 4, "pacer: never a slot already captured");
}

// The slots are read from a clock that moves in microseconds. timeGetTime
// (webrtc::TimeMicros on Windows) moves in whole ticks: 1 ms at best, 15.6 ms
// on a quiet machine, which no other process's timer then refines.
void PacerClock() {
  std::vector<int64_t> steps;
  int64_t last = libwebrtc::hollow::PaceNowUs();
  const auto give_up = Clock::now() + std::chrono::seconds(2);
  while (steps.size() < 200 && Clock::now() < give_up) {
    const int64_t t = libwebrtc::hollow::PaceNowUs();
    if (t != last) {
      steps.push_back(t - last);
      last = t;
    }
  }
  std::sort(steps.begin(), steps.end());
  const int64_t median = steps.empty() ? -1 : steps[steps.size() / 2];
  std::printf("  pacing clock: %zu steps in the spin, median %lld us\n",
              steps.size(), static_cast<long long>(median));
  Check(median >= 0 && median < 100,
        "pacer: the pacing clock moves in microseconds, not timer ticks");
}

void StopWakesTheWait() {
  // 1 fps: the loop waits about 1 s for its next slot; Stop must not wait it out.
  const Reading r = Run(1, 1000, 0);
  std::printf("  1 fps share: Stop took %.1f ms\n", r.stop_ms);
  Check(r.stop_ms < 100, "Stop wakes a capture waiting for its slot");
  Check(r.released_after_stop, "1 fps: the pacing timer is released on Stop");
}

#if defined(WEBRTC_WIN) && !defined(HOLLOW_PACE_FORCE_PERIOD)
void TimerFailure() {
  // The timer stops working mid-share (a handle no timer call accepts): the
  // loop must fall back to coarse pacing, never post at once every turn.
  const Reading r = Run(60, 2000, 3, [](RTCDesktopCapturerImpl* impl) {
    CloseHandle(impl->pace_timer_);
    impl->pace_timer_ = CreateEventW(nullptr, TRUE, FALSE, nullptr);
  });
  std::printf("  timer fails mid-share: 60 fps asked -> %.1f fps, gap sd %.2f "
              "ms, holds 1 ms resolution %d\n",
              r.fps, r.sd_ms, r.period_at_end ? 1 : 0);
  Check(r.fps >= 50.0 && r.fps <= 61.0,
        "timer fails: the rate stays bounded (coarse pacing, 1 ms held)");
  Check(r.period_at_end, "timer fails: the capture holds 1 ms resolution");
  Check(r.released_after_stop, "timer fails: everything released on Stop");
}
#endif
#endif

}  // namespace

int main() {
  std::setvbuf(stdout, nullptr, _IONBF, 0);
#ifndef PACE_PROBE_OLD
  PacerMath();
  PacerClock();
  StopWakesTheWait();
#if defined(WEBRTC_WIN) && !defined(HOLLOW_PACE_FORCE_PERIOD)
  TimerFailure();
#endif
#endif
  Judge("default resolution", 60, 2000, 56.0, 61.0);
  Judge("default resolution, slow capture", 60, 9000, 55.0, 61.0);
  Judge("default resolution", 30, 2000, 28.5, 30.5);
#ifdef _WIN32
  // Something else in the process raises the resolution: the rate must not move.
  timeBeginPeriod(1);
  Judge("1 ms resolution held elsewhere", 60, 2000, 56.0, 61.0);
  Judge("1 ms resolution held elsewhere", 30, 2000, 28.5, 30.5);
  timeEndPeriod(1);
#endif
  // Start and stop again: every start takes the timer, every stop gives it back.
  int whole_ms_starts = 0;
  for (int i = 0; i < 5; ++i) {
    const Reading r = Run(60, 1000, 0);
    if (!r.released_after_stop) {
      Check(false, "restart " + std::to_string(i) + ": timer released");
    }
    if (r.start_us % 1000 == 0) ++whole_ms_starts;
  }
#ifndef PACE_PROBE_OLD
  // A start read from timeGetTime falls on a whole millisecond every time.
  Check(whole_ms_starts < 5, "the first slot is read from the fine clock");
#endif
  std::printf("%s\n", failures ? "FAILED" : "ALL PASS");
  return failures ? 1 : 0;
}
