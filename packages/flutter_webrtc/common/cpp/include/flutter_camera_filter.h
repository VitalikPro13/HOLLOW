#ifndef FLUTTER_WEBRTC_CAMERA_FILTER_HXX
#define FLUTTER_WEBRTC_CAMERA_FILTER_HXX

#include <chrono>
#include <cstdint>
#include <memory>
#include <mutex>
#include <vector>

#include "rtc_video_processor.h"

namespace flutter_webrtc_plugin {

// Hollow fork (#31): the background blur of ONE camera, between the capture and
// everything that shows, encodes or records it.
//
// The promise: while it is on, a picture leaves only when hollow_core's filter
// said so. Every failure holds the picture back, and only SetOn(false), the
// person's own press, lets the camera's own picture through. There is always a
// gate, with or without a working filter behind it.
class FlutterCameraFilter : public libwebrtc::RTCVideoProcessor {
 public:
  struct State {
    bool on = false;
    uint32_t level = 0;
    uint32_t trouble = 0;
    bool wants_30 = false;
    int width = 0;  // of the last picture that left
    int height = 0;
    double ms_average = 0;
    int64_t sent = 0;  // pictures that left, clear ones included
    int64_t held = 0;
    int64_t ms_since_sent = -1;  // -1 = none left yet
  };

  // `handle` = hollow_blur::Create()'s, owned from here on; nullptr = no filter.
  FlutterCameraFilter(void* handle, bool on);

  bool usable();
  bool on();

  // Once this returned true, no picture of the other kind leaves Process().
  // False = blur_unavailable: for on, nothing can be filtered and nothing leaves;
  // for off, a picture has hung inside the filter for over a second and blur
  // stays on. Never waits for the filter.
  bool SetOn(bool on);

  // The track is switched off while its camera runs (Linux keeps it open). The
  // filter rests and black goes out: a disabled track turns black only when a
  // picture comes, so holding them would leave the last one on every screen.
  void SetPaused(bool paused);

  State Snapshot();

  // The camera is gone. Nothing leaves from now on, and the filter is freed once
  // no picture is inside. The gate itself stays on the source for good, because
  // a sender can keep the source past us, and a source without its gate would
  // send the room. That costs a few hundred bytes per opened camera.
  static void Retire(std::unique_ptr<FlutterCameraFilter> filter);

  libwebrtc::scoped_refptr<libwebrtc::RTCVideoFrame> Process(
      libwebrtc::scoped_refptr<libwebrtc::RTCVideoFrame> frame) override;

  ~FlutterCameraFilter() override;

 private:
  using Frame = libwebrtc::scoped_refptr<libwebrtc::RTCVideoFrame>;

  int Filter(void* handle, const Frame& frame, Frame* out);
  Frame Black(int width, int height);
  void CountSent(const Frame& frame);
  // With the lock held and no picture inside.
  void Release();

  // Never held while a picture is inside the filter, so a slow or stuck one
  // cannot stall the platform thread.
  std::mutex mutex_;
  void* handle_;
  bool on_;
  bool paused_ = false;
  bool dead_ = false;
  bool closed_ = false;
  bool busy_ = false;
  std::chrono::steady_clock::time_point busy_since_;
  int shape_[3] = {0, 0, 0};  // width, height, rotation of the last one filtered
  State counts_;
  std::chrono::steady_clock::time_point last_sent_;

  // The camera thread's while `busy_`.
  std::vector<uint8_t> output_;
  Frame black_;
};

}  // namespace flutter_webrtc_plugin

#endif  // FLUTTER_WEBRTC_CAMERA_FILTER_HXX
