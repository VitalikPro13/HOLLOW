#include "hollow_helper_pipe.h"

#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <iterator>

#include "../../../test_apps/screen_audio_test/share_pcm_frame.h"

namespace flutter_webrtc_plugin {

void HelperPipe::Deliver(const uint8_t* data, size_t size) {
  rest_.insert(rest_.end(), data, data + size);
  auto at = rest_.begin();
  int16_t frame[share_pcm::kSamples];
  while (!stopping_ && static_cast<size_t>(rest_.end() - at) >=
                           share_pcm::kFrameBytes) {
    const auto body = at + sizeof(share_pcm::kHead);
    if (std::equal(at, body, share_pcm::kHead) &&
        std::equal(std::begin(share_pcm::kTail), std::end(share_pcm::kTail),
                   body + share_pcm::kPayload)) {
      std::copy_n(body, share_pcm::kPayload, reinterpret_cast<uint8_t*>(frame));
      source_->CaptureFrame(frame, 16, share_pcm::kRate, share_pcm::kChannels,
                            share_pcm::kFrames);
      at += share_pcm::kFrameBytes;
      continue;
    }
    at = std::search(at + 1, rest_.end(), std::begin(share_pcm::kHead),
                     std::end(share_pcm::kHead));
    // The next mark may have begun with the last bytes here.
    if (at == rest_.end()) at -= sizeof(share_pcm::kHead) - 1;
  }
  rest_.erase(rest_.begin(), at);
}

void HelperPipe::LogBytes(const char* data, size_t size) {
  constexpr size_t kLongest = 500;
  for (size_t i = 0; i < size; i++) {
    if (data[i] != '\n') {
      if (data[i] != '\r' && line_.size() < kLongest) line_ += data[i];
      continue;
    }
    if (!line_.empty() && events_.log) events_.log(line_);
    line_.clear();
  }
}

}  // namespace flutter_webrtc_plugin
