#include "hollow_helper_pipe.h"

#include <algorithm>
#include <cstddef>
#include <cstdint>

namespace flutter_webrtc_plugin {

namespace {
constexpr int kRate = 48000;
constexpr size_t kChannels = 2;
constexpr size_t kFrames = kRate / 100;
constexpr size_t kFrameBytes = kFrames * kChannels * sizeof(int16_t);
}  // namespace

void HelperPipe::Deliver(const uint8_t* data, size_t size) {
  rest_.insert(rest_.end(), data, data + size);
  size_t at = 0;
  int16_t frame[kFrames * kChannels];
  for (; rest_.size() - at >= kFrameBytes && !stopping_; at += kFrameBytes) {
    std::copy_n(rest_.data() + at, kFrameBytes,
                reinterpret_cast<uint8_t*>(frame));
    source_->CaptureFrame(frame, 16, kRate, kChannels, kFrames);
  }
  rest_.erase(rest_.begin(), rest_.begin() + static_cast<std::ptrdiff_t>(at));
}

}  // namespace flutter_webrtc_plugin
