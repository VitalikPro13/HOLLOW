// Probes the wrapper's RTCDesktopCapturerImpl
// (src/rtc_desktop_capturer_impl.cc), built from the wrapper source itself:
//   freeze  issue #166: the capture thread waited on the signaling thread
//           (BlockingCall) to report a paused or failed capture while the
//           signaling thread stopped the share and joined the capture thread.
//   canvas  issue #165: a frame whose size changed but whose AREA did not
//           (1280x720 then 720x1280) reused the old buffer and was written
//           past its end; every frame must leave at the first frame's size.
//   inflight  Stop() must wait out a capture already running, so no frame
//           reaches a sink its owner tears down after Stop returns.
// Exit code 0 = PASS, 1 = FAIL. See BUILDING.md for how to build it.
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <unistd.h>
#include <vector>

#include "api/video/i420_buffer.h"
#include "api/video/video_frame.h"
#include "api/video/video_sink_interface.h"
#include "include/base/refcountedobject.h"
#include "include/rtc_desktop_capturer.h"
#include "include/rtc_types.h"
#include "modules/desktop_capture/desktop_and_cursor_composer.h"
#include "modules/desktop_capture/desktop_capture_options.h"
#include "modules/desktop_capture/desktop_capturer.h"
#include "modules/desktop_capture/desktop_frame.h"
#include "rtc_base/ref_counted_object.h"
#include "rtc_base/thread.h"
#include "src/internal/vcm_capturer.h"
#include "src/internal/video_capturer.h"

// The probe drives the capture thread and the frame callback directly; only
// this file sees the capturer's private members.
#define private public
#define protected public
#include "src/rtc_desktop_capturer_impl.h"
#undef protected
#undef private

using libwebrtc::DesktopCapturerObserver;
using libwebrtc::RTCDesktopCapturer;
using libwebrtc::RTCDesktopCapturerImpl;
using libwebrtc::RefCountedObject;
using libwebrtc::scoped_refptr;
using Result = webrtc::DesktopCapturer::Result;

namespace {

[[noreturn]] void Fail(const std::string& why) {
  std::printf("FAIL %s\n", why.c_str());
  std::fflush(stdout);
  _exit(1);
}

// Ends the process if `done` is not set within `ms`: a deadlock never returns.
std::thread Watchdog(const std::atomic<bool>& done, int ms, const char* what) {
  return std::thread([&done, ms, what] {
    for (int waited = 0; waited < ms; waited += 10) {
      if (done.load()) {
        return;
      }
      std::this_thread::sleep_for(std::chrono::milliseconds(10));
    }
    Fail(what);
  });
}

class Observer final : public DesktopCapturerObserver {
 public:
  explicit Observer(webrtc::Thread* signaling) : signaling_(signaling) {}
  void OnStart(scoped_refptr<RTCDesktopCapturer>) override { Heard(); }
  void OnPaused(scoped_refptr<RTCDesktopCapturer> capturer) override {
    if (capturer.get() == nullptr) {
      Fail("OnPaused without its capturer");
    }
    Heard();
    paused++;
  }
  void OnStop(scoped_refptr<RTCDesktopCapturer>) override { Heard(); }
  void OnError(scoped_refptr<RTCDesktopCapturer>) override { Heard(); }

  std::atomic<int> paused{0};
  std::atomic<bool> off_signaling{false};

 private:
  void Heard() {
    if (!signaling_->IsCurrent()) {
      off_signaling = true;
    }
  }
  webrtc::Thread* signaling_;
};

scoped_refptr<RTCDesktopCapturer> NewCapturer(webrtc::Thread* signaling) {
  // No display server is needed: the probe never starts the real backend.
  return new RefCountedObject<RTCDesktopCapturerImpl>(
      libwebrtc::kScreen, -1, signaling, nullptr, false);
}

RTCDesktopCapturerImpl* Impl(const scoped_refptr<RTCDesktopCapturer>& c) {
  return static_cast<RTCDesktopCapturerImpl*>(c.get());
}

// The share is stopped and its capturer destroyed on the signaling thread
// (ScreenCapturerTrackSource is destroyed there) while a capture reports a
// paused stream, as PipeWire does while a resized window renegotiates.
int RunFreeze(int rounds) {
  auto signaling = webrtc::Thread::Create();
  signaling->SetName("probe_signaling", nullptr);
  signaling->Start();
  Observer observer(signaling.get());

  for (int round = 0; round < rounds; ++round) {
    scoped_refptr<RTCDesktopCapturer> capturer = NewCapturer(signaling.get());
    capturer->RegisterDesktopCapturerObserver(&observer);
    std::atomic<bool> stopped{false};
    std::thread dog = Watchdog(stopped, 10000,
                               "freeze: stopping the share never returned "
                               "(signaling and capture threads wait on each "
                               "other)");
    signaling->PostTask([&] {
      RTCDesktopCapturerImpl* impl = Impl(capturer);
      impl->capture_state_ = RTCDesktopCapturer::CS_RUNNING;
      impl->thread_->PostTask([impl] {
        impl->OnCaptureResult(Result::ERROR_TEMPORARY, nullptr);
      });
      // Give the capture thread time to reach its report while this thread
      // is still busy.
      std::this_thread::sleep_for(std::chrono::milliseconds(100));
      capturer->Stop();
      capturer = nullptr;  // the last reference this side holds
      stopped = true;
    });
    dog.join();
  }

  // Every report is still heard, on the signaling thread, after the stop.
  std::atomic<bool> drained{false};
  std::thread dog = Watchdog(drained, 10000, "freeze: reports never drained");
  for (int waited = 0; observer.paused.load() < rounds && waited < 5000;
       waited += 10) {
    std::this_thread::sleep_for(std::chrono::milliseconds(10));
  }
  signaling->BlockingCall([] {});
  drained = true;
  dog.join();
  if (observer.paused.load() != rounds) {
    Fail("freeze: " + std::to_string(observer.paused.load()) + " of " +
         std::to_string(rounds) + " paused reports reached the observer");
  }
  if (observer.off_signaling.load()) {
    Fail("freeze: the observer was called off the signaling thread");
  }
  signaling->Stop();
  std::printf("PASS freeze: %d stops beside a paused report, all heard\n",
              rounds);
  return 0;
}

class Sink final : public webrtc::VideoSinkInterface<webrtc::VideoFrame> {
 public:
  void OnFrame(const webrtc::VideoFrame& frame) override {
    std::lock_guard<std::mutex> lock(mu);
    frames.push_back(frame);
  }
  std::mutex mu;
  std::vector<webrtc::VideoFrame> frames;
};

std::unique_ptr<webrtc::DesktopFrame> WhiteFrame(int w, int h) {
  auto frame = std::make_unique<webrtc::BasicDesktopFrame>(
      webrtc::DesktopSize(w, h));
  std::memset(frame->data(), 0xff, size_t(frame->stride()) * h);
  return frame;
}

int LumaAt(const webrtc::VideoFrame& frame, int x, int y) {
  auto i420 = frame.video_frame_buffer()->ToI420();
  return i420->DataY()[y * i420->StrideY() + x];
}

int RunCanvas() {
  auto signaling = webrtc::Thread::Create();
  signaling->Start();
  scoped_refptr<RTCDesktopCapturer> capturer = NewCapturer(signaling.get());
  RTCDesktopCapturerImpl* impl = Impl(capturer);
  Sink sink;
  impl->AddOrUpdateSink(&sink, webrtc::VideoSinkWants());

  const int sizes[][2] = {{1280, 720}, {720, 1280}, {1280, 720}, {1, 1}};
  for (const auto& size : sizes) {
    impl->OnCaptureResult(Result::SUCCESS, WhiteFrame(size[0], size[1]));
  }
  impl->RemoveSink(&sink);

  std::lock_guard<std::mutex> lock(sink.mu);
  if (sink.frames.size() != 4) {
    Fail("canvas: " + std::to_string(sink.frames.size()) + " of 4 frames left");
  }
  for (size_t i = 0; i < sink.frames.size(); ++i) {
    const webrtc::VideoFrame& f = sink.frames[i];
    if (f.width() != 1280 || f.height() != 720) {
      Fail("canvas: frame " + std::to_string(i) + " left at " +
           std::to_string(f.width()) + "x" + std::to_string(f.height()) +
           ", not the share's 1280x720");
    }
  }
  // The portrait frame is fitted inside the canvas: black bars left and
  // right, the white picture in the middle.
  const webrtc::VideoFrame& portrait = sink.frames[1];
  if (LumaAt(portrait, 0, 360) > 32 || LumaAt(portrait, 1279, 360) > 32) {
    Fail("canvas: the portrait frame has no black bars (luma " +
         std::to_string(LumaAt(portrait, 0, 360)) + ")");
  }
  if (LumaAt(portrait, 640, 360) < 200) {
    Fail("canvas: the portrait frame lost its picture");
  }
  if (LumaAt(sink.frames[2], 0, 360) < 200) {
    Fail("canvas: the landscape frame after it is not whole again");
  }
  if (LumaAt(sink.frames[3], 640, 360) > 32) {
    Fail("canvas: a 1x1 (minimized) frame is not black");
  }
  sink.frames.clear();
  capturer = nullptr;
  signaling->Stop();
  std::printf("PASS canvas: 4 frames of 3 sizes all left at 1280x720\n");
  return 0;
}

// A sink as slow as an encoder copying a frame.
class SlowSink final : public webrtc::VideoSinkInterface<webrtc::VideoFrame> {
 public:
  void OnFrame(const webrtc::VideoFrame&) override {
    std::this_thread::sleep_for(std::chrono::milliseconds(20));
    if (stop_returned.load()) {
      late++;
    }
  }
  std::atomic<bool> stop_returned{false};
  std::atomic<int> late{0};
};

// Stop() while a capture is running: once Stop returns, its owner tears the
// track and its sinks down, so no frame may still be on its way to them.
int RunInflight(int rounds) {
  auto signaling = webrtc::Thread::Create();
  signaling->Start();
  Observer observer(signaling.get());
  for (int round = 0; round < rounds; ++round) {
    scoped_refptr<RTCDesktopCapturer> capturer = NewCapturer(signaling.get());
    capturer->RegisterDesktopCapturerObserver(&observer);
    RTCDesktopCapturerImpl* impl = Impl(capturer);
    SlowSink sink;
    impl->AddOrUpdateSink(&sink, webrtc::VideoSinkWants());
    impl->capture_state_ = RTCDesktopCapturer::CS_RUNNING;
    impl->thread_->PostTask([impl] {
      bool paused = false;
      while (impl->capture_state_ == RTCDesktopCapturer::CS_RUNNING) {
        paused = !paused;
        if (paused) {
          impl->OnCaptureResult(Result::ERROR_TEMPORARY, nullptr);
        } else {
          impl->OnCaptureResult(Result::SUCCESS, WhiteFrame(64, 64));
        }
      }
    });
    std::atomic<bool> stopped{false};
    std::thread dog = Watchdog(stopped, 10000, "inflight: Stop never returned");
    signaling->PostTask([&] {
      std::this_thread::sleep_for(std::chrono::milliseconds(30));
      capturer->Stop();
      sink.stop_returned = true;
      impl->RemoveSink(&sink);
      capturer = nullptr;
      stopped = true;
    });
    dog.join();
    // Let any frame still in flight reach the sink before it goes away.
    std::this_thread::sleep_for(std::chrono::milliseconds(60));
    if (sink.late.load() > 0) {
      Fail("inflight: a frame reached its sink after Stop returned (round " +
           std::to_string(round) + ")");
    }
  }
  signaling->BlockingCall([] {});
  signaling->Stop();
  std::printf("PASS inflight: %d stops mid-capture, no frame after Stop\n",
              rounds);
  return 0;
}

}  // namespace

int main(int argc, char** argv) {
  const std::string mode = argc > 1 ? argv[1] : "";
  if (mode == "freeze") {
    return RunFreeze(argc > 2 ? std::atoi(argv[2]) : 20);
  }
  if (mode == "canvas") {
    return RunCanvas();
  }
  if (mode == "inflight") {
    return RunInflight(argc > 2 ? std::atoi(argv[2]) : 20);
  }
  std::fprintf(stderr,
               "usage: %s freeze [rounds] | canvas | inflight [rounds]\n",
               argv[0]);
  return 2;
}
