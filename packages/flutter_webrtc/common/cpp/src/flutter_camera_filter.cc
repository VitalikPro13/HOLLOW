#include "flutter_camera_filter.h"

#include <algorithm>
#include <utility>

#include "hollow_blur_binding.h"

namespace flutter_webrtc_plugin {

using libwebrtc::RTCVideoFrame;

namespace {

// Longer inside the filter than this is a hang, not a slow picture.
constexpr std::chrono::milliseconds kHung{1000};

int Chroma(int side) { return (side + 1) / 2; }

// The last row ends with the picture: a cropped buffer has no padding after it.
uint64_t PlaneBytes(int stride, int width, int height) {
  return static_cast<uint64_t>(stride) * (height - 1) + width;
}

}  // namespace

FlutterCameraFilter::FlutterCameraFilter(void* handle, bool on)
    : handle_(handle), on_(on) {}

FlutterCameraFilter::~FlutterCameraFilter() { hollow_blur::Free(handle_); }

bool FlutterCameraFilter::usable() {
  std::lock_guard<std::mutex> lock(mutex_);
  return handle_ != nullptr && !dead_;
}

bool FlutterCameraFilter::on() {
  std::lock_guard<std::mutex> lock(mutex_);
  return on_;
}

bool FlutterCameraFilter::SetOn(bool on) {
  std::lock_guard<std::mutex> lock(mutex_);
  const bool hung =
      busy_ && std::chrono::steady_clock::now() - busy_since_ > kHung;
  if (!on) {
    if (on_ && hung) return false;
    on_ = false;
    return true;
  }
  if (!on_) hollow_blur::Reset(handle_);
  on_ = true;
  return handle_ != nullptr && !dead_ && !hung;
}

void FlutterCameraFilter::SetPaused(bool paused) {
  std::lock_guard<std::mutex> lock(mutex_);
  if (paused_ && !paused) hollow_blur::Reset(handle_);
  paused_ = paused;
}

FlutterCameraFilter::State FlutterCameraFilter::Snapshot() {
  std::lock_guard<std::mutex> lock(mutex_);
  State now = counts_;
  now.on = on_;
  if (now.sent > 0) {
    now.ms_since_sent = std::chrono::duration_cast<std::chrono::milliseconds>(
                            std::chrono::steady_clock::now() - last_sent_)
                            .count();
  }
  HollowBlurStats stats = {};
  if (!dead_ && hollow_blur::Stats(handle_, &stats)) {
    now.level = stats.level;
    now.trouble = stats.trouble;
    now.wants_30 = stats.wants_30 != 0;
    now.ms_average = stats.ms_avg;
  }
  return now;
}

void FlutterCameraFilter::Retire(std::unique_ptr<FlutterCameraFilter> filter) {
  if (!filter) return;
  {
    std::lock_guard<std::mutex> lock(filter->mutex_);
    filter->closed_ = true;
    if (!filter->busy_) filter->Release();
  }
  // Reachable for good, never destroyed: the source still calls it.
  static std::mutex mutex;
  static auto* retired = new std::vector<FlutterCameraFilter*>();
  std::lock_guard<std::mutex> lock(mutex);
  retired->push_back(filter.release());
}

void FlutterCameraFilter::Release() {
  hollow_blur::Free(std::exchange(handle_, nullptr));
  std::vector<uint8_t>().swap(output_);
  black_ = nullptr;
}

FlutterCameraFilter::Frame FlutterCameraFilter::Process(Frame frame) {
  if (!frame) return nullptr;
  void* handle = nullptr;
  bool black = false;
  {
    std::lock_guard<std::mutex> lock(mutex_);
    if (closed_) return nullptr;
    if (!on_) {
      CountSent(frame);
      return frame;
    }
    black = paused_;
    if (!black) {
      if (handle_ == nullptr || dead_) {
        counts_.held++;
        return nullptr;
      }
      const int shape[3] = {frame->width(), frame->height(),
                            static_cast<int>(frame->rotation())};
      if (!std::equal(shape, shape + 3, shape_)) {
        if (shape_[0] != 0) hollow_blur::Reset(handle_);
        std::copy(shape, shape + 3, shape_);
      }
      handle = handle_;
    }
    busy_ = true;
    busy_since_ = std::chrono::steady_clock::now();
  }

  Frame out;
  const int answer = black ? hollow_blur::kSend : Filter(handle, frame, &out);
  if (black) out = Black(frame->width(), frame->height());

  std::lock_guard<std::mutex> lock(mutex_);
  busy_ = false;
  if (answer == hollow_blur::kDead) dead_ = true;
  if (closed_) {
    Release();
    return nullptr;
  }
  // Switched off meanwhile: that answer may already be out, and the next picture
  // is the clear one it promised.
  if (!out || !on_) {
    counts_.held++;
    return nullptr;
  }
  CountSent(out);
  return out;
}

int FlutterCameraFilter::Filter(void* handle, const Frame& frame, Frame* out) {
  const int width = frame->width();
  const int height = frame->height();
  int out_width = 0;
  int out_height = 0;
  if (!hollow_blur::OutputSize(handle, width, height, &out_width, &out_height) ||
      out_width < 1 || out_height < 1 || out_width > width ||
      out_height > height) {
    return hollow_blur::kBadArgs;
  }

  HollowBlurInput in = {};
  in.size = sizeof(in);
  in.format = hollow_blur::kI420;
  in.width = width;
  in.height = height;
  in.rotation = static_cast<int>(frame->rotation());
  in.y = frame->DataY();
  in.u = frame->DataU();
  in.v = frame->DataV();
  in.stride_y = frame->StrideY();
  in.stride_u = frame->StrideU();
  in.stride_v = frame->StrideV();
  in.len_y = PlaneBytes(in.stride_y, width, height);
  in.len_u = PlaneBytes(in.stride_u, Chroma(width), Chroma(height));
  in.len_v = PlaneBytes(in.stride_v, Chroma(width), Chroma(height));

  const int chroma_width = Chroma(out_width);
  const size_t luma = static_cast<size_t>(out_width) * out_height;
  const size_t chroma = static_cast<size_t>(chroma_width) * Chroma(out_height);
  output_.resize(luma + 2 * chroma);
  HollowBlurOutput to = {};
  to.size = sizeof(to);
  to.width = out_width;
  to.height = out_height;
  to.y = output_.data();
  to.u = to.y + luma;
  to.v = to.u + chroma;
  to.len_y = luma;
  to.len_u = chroma;
  to.len_v = chroma;
  to.stride_y = out_width;
  to.stride_u = chroma_width;
  to.stride_v = chroma_width;

  const int answer = hollow_blur::Process(handle, in, to);
  // The one place a filtered picture is made: any other answer makes none.
  if (answer == hollow_blur::kSend) {
    *out = RTCVideoFrame::Create(out_width, out_height, to.y, to.stride_y, to.u,
                                 to.stride_u, to.v, to.stride_v);
  }
  return answer;
}

FlutterCameraFilter::Frame FlutterCameraFilter::Black(int width, int height) {
  if (!black_ || black_->width() != width || black_->height() != height) {
    const std::vector<uint8_t> luma(static_cast<size_t>(width) * height, 16);
    const std::vector<uint8_t> chroma(
        static_cast<size_t>(Chroma(width)) * Chroma(height), 128);
    black_ = RTCVideoFrame::Create(width, height, luma.data(), width,
                                   chroma.data(), Chroma(width), chroma.data(),
                                   Chroma(width));
  }
  return black_;
}

void FlutterCameraFilter::CountSent(const Frame& frame) {
  counts_.sent++;
  counts_.width = frame->width();
  counts_.height = frame->height();
  last_sent_ = std::chrono::steady_clock::now();
}

}  // namespace flutter_webrtc_plugin
