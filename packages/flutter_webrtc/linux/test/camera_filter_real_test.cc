// The camera's background blur (#31) through the REAL libwebrtc this fork ships
// and hollow_core's REAL filter: pictures go in where a camera's do
// (VideoCapturer::OnFrame), a renderer on the track sees what everybody sees.
// No camera, no window, no sound. Exit 0 = passed.
//   Linux:   run_native_tests.sh camera-blur-real, HOLLOW_CORE_LIB=<library>
//   Windows: windows\test\camera_filter_real_test.cmd <hollow_core.dll>
//
// `camera <times>` is another matter: it OPENS THE REAL CAMERA, light and all,
// that many times with blur on and closes it while a picture may be inside the
// filter, in the plugin's own order. Windows only (does DirectShow's stop wait
// for that picture?): V4L2 cannot be opened again right after a close.
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "flutter_camera_filter.h"
#include "hollow_blur_binding.h"
#include "libwebrtc.h"
#include "rtc_mediaconstraints.h"
#include "rtc_peerconnection_factory.h"
#include "rtc_video_device.h"
#include "rtc_video_renderer.h"
#include "rtc_video_source.h"
#include "rtc_video_track.h"

using namespace libwebrtc;
using flutter_webrtc_plugin::FlutterCameraFilter;

namespace {

constexpr int kWidth = 1280;
constexpr int kHeight = 720;

void Check(bool ok, const std::string& what) {
  if (ok) return;
  std::fprintf(stderr, "FAIL: %s\n", what.c_str());
  std::fflush(stderr);
  std::_Exit(1);
}

struct Seen {
  int width = 0;
  int height = 0;
  double sharp = 0;  // share of points with a hard edge beside them
  double mean = 0;
};

class Viewer : public RTCVideoRenderer<scoped_refptr<RTCVideoFrame>> {
 public:
  void OnFrame(scoped_refptr<RTCVideoFrame> frame) override {
    Seen now;
    now.width = frame->width();
    now.height = frame->height();
    int64_t sum = 0;
    int edges = 0;
    for (int row = 0; row < now.height; row++) {
      const uint8_t* y = frame->DataY() + size_t(row) * frame->StrideY();
      for (int x = 0; x < now.width; x++) {
        sum += y[x];
        if (x > 0 && std::abs(y[x] - y[x - 1]) > 40) edges++;
      }
    }
    const double points = double(now.width) * now.height;
    now.sharp = edges / points;
    now.mean = sum / points;
    std::lock_guard<std::mutex> lock(mutex_);
    seen_.push_back(now);
  }
  std::vector<Seen> Take() {
    std::lock_guard<std::mutex> lock(mutex_);
    return std::move(seen_);
  }

 private:
  std::mutex mutex_;
  std::vector<Seen> seen_;
};

// A room of hard stripes, 8 points wide, that move with `shift`.
scoped_refptr<RTCVideoFrame> Room(int width, int height, int shift) {
  std::vector<uint8_t> y(size_t(width) * height);
  std::vector<uint8_t> c(size_t((width + 1) / 2) * ((height + 1) / 2), 128);
  for (int row = 0; row < height; row++) {
    for (int x = 0; x < width; x++) {
      y[size_t(row) * width + x] = ((x + shift) / 8 + row / 8) % 2 ? 200 : 60;
    }
  }
  return RTCVideoFrame::Create(width, height, y.data(), width, c.data(),
                               (width + 1) / 2, c.data(), (width + 1) / 2);
}

// `count` pictures at 30 a second from a thread of their own.
void Film(const scoped_refptr<RTCVideoSource>& source, int count,
          int width = kWidth, int height = kHeight) {
  std::thread([&] {
    for (int i = 0; i < count; i++) {
      source->OnCapturedFrame(Room(width, height, i * 3));
      std::this_thread::sleep_for(std::chrono::milliseconds(33));
    }
  }).join();
}

#ifdef _WIN32
// FlutterMediaStream::GetUserVideo, then MediaStreamTrackDispose.
void OpenAndClose(const scoped_refptr<RTCPeerConnectionFactory>& factory,
                  const scoped_refptr<RTCVideoDevice>& device, int turn) {
  char name[256] = {};
  char id[256] = {};
  Check(device->NumberOfDevices() > 0, "no camera");
  device->GetDeviceName(0, name, 256, id, 256);
  auto filter =
      std::make_unique<FlutterCameraFilter>(hollow_blur::Create(), true);
  Check(filter->usable(), "no filter from hollow_core");
  auto capturer = device->Create(name, 0, 1280, 720, 30);
  Check(capturer.get() && capturer->StartCapture(), "the camera does not open");
  auto source = factory->CreateVideoSource(capturer, "video_input",
                                           RTCMediaConstraints::Create());
  source->AddProcessor(filter.get());
  auto track = factory->CreateVideoTrack(source, "camera");

  const auto start = std::chrono::steady_clock::now();
  const auto since = [&start] {
    return std::chrono::duration<double, std::milli>(
               std::chrono::steady_clock::now() - start)
        .count();
  };
  while (filter->Snapshot().sent < 3) {
    Check(since() < 10000, "no picture in 10 s");
    std::this_thread::sleep_for(std::chrono::milliseconds(1));
  }
  // Another moment of the 33 ms between two pictures every time.
  std::this_thread::sleep_for(std::chrono::milliseconds(turn * 7 % 34));
  const auto state = filter->Snapshot();
  const double stop = since();
  capturer->StopCapture();
  std::printf("%d: %s, %lld sent, %lld held, %.1f ms a picture, stop %.0f ms\n",
              turn, name, (long long)state.sent, (long long)state.held,
              state.ms_average, since() - stop);
  std::fflush(stdout);
  FlutterCameraFilter::Retire(std::move(filter));
}
#endif

}  // namespace

int main(int argc, char** argv) {
  LibWebRTC::Initialize();
  auto factory = LibWebRTC::CreateRTCPeerConnectionFactory();
  factory->Initialize();
#ifdef _WIN32
  if (argc > 2 && std::string(argv[1]) == "camera") {
    const auto device = factory->GetVideoDevice();
    for (int i = 1; i <= std::atoi(argv[2]); i++) OpenAndClose(factory, device, i);
    // A picture that comes too late has a moment to crash us.
    std::this_thread::sleep_for(std::chrono::seconds(2));
    std::printf("camera: %s times, passed\n", argv[2]);
    std::fflush(stdout);
    std::_Exit(0);
  }
#endif
  {
    auto source =
        factory->CreateCustomVideoSource("camera", RTCMediaConstraints::Create());
    auto filter =
        std::make_unique<FlutterCameraFilter>(hollow_blur::Create(), false);
    Check(filter->usable(), "no filter from hollow_core");
    source->AddProcessor(filter.get());
    auto track = factory->CreateVideoTrack(source, "camera");
    Viewer viewer;
    track->AddRenderer(&viewer);

    Film(source, 10);
    auto seen = viewer.Take();
    Check(seen.size() >= 8, "off: pictures are missing");
    for (const Seen& one : seen) Check(one.sharp > 0.1, "off: not the room");

    Check(filter->SetOn(true), "blur does not switch on");
    Film(source, 90);
    seen = viewer.Take();
    Check(seen.size() >= 80, "on: pictures are missing");
    double worst = 0;
    for (const Seen& one : seen) worst = std::max(worst, one.sharp);
    // The clear room is over 0.12; a mistake of the model may keep a patch.
    std::printf("on: %zu pictures, most sharp points in one %.4f\n",
                seen.size(), worst);
    Check(worst < 0.03, "on: the room can be read");
    auto now = filter->Snapshot();
    std::printf("level %u trouble %u, %.2f ms a picture, %lld sent, %lld held\n",
                now.level, now.trouble, now.ms_average, (long long)now.sent,
                (long long)now.held);
    Check(now.level >= 1 && now.level <= 3 && now.ms_average > 0, "no stats");
    Check(now.held == 0, "pictures were held back");
    Check(now.width == seen.back().width && now.height == seen.back().height,
          "the stats name another size");

    // An uneven size, as libwebrtc's adapter makes them.
    Film(source, 5, 642, 362);
    seen = viewer.Take();
    Check(!seen.empty(), "another size: nothing left");
    for (const Seen& one : seen) Check(one.sharp < 0.03, "another size: clear");

    filter->SetPaused(true);
    Film(source, 3);
    seen = viewer.Take();
    Check(!seen.empty(), "paused: nothing left");
    for (const Seen& one : seen) Check(one.mean == 16, "paused: not black");
    filter->SetPaused(false);

    Check(filter->SetOn(false), "blur does not switch off");
    Film(source, 3);
    seen = viewer.Take();
    Check(!seen.empty() && seen.back().sharp > 0.1, "off again: not the room");

    // Closed under a running camera: the gate stays shut.
    filter->SetOn(true);
    std::thread late([&] { Film(source, 30); });
    std::this_thread::sleep_for(std::chrono::milliseconds(300));
    FlutterCameraFilter::Retire(std::move(filter));
    std::this_thread::sleep_for(std::chrono::milliseconds(200));
    viewer.Take();
    late.join();
    Check(viewer.Take().empty(), "a picture after the camera closed");
    track->RemoveRenderer(&viewer);
  }
  std::printf("camera_filter_real_test: passed\n");
  std::fflush(stdout);
  // The process ends here: libwebrtc's own teardown is not what is tested.
  std::_Exit(0);
}
