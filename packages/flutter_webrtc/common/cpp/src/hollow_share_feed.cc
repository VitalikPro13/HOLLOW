#include "hollow_share_feed.h"

#include <cstdint>
#include <system_error>

#include "../../../test_apps/screen_audio_test/share_pcm_frame.h"

namespace flutter_webrtc_plugin {

namespace {

constexpr auto kFrame = std::chrono::milliseconds(10);
// A running helper this late has stalled. Less is ordinary jitter, and filling
// it would only take the place of the sound still on its way.
constexpr auto kStall = std::chrono::milliseconds(200);
// How far ahead of the clock a helper that joins may run: one delivery of it.
constexpr auto kEarly = std::chrono::milliseconds(30);
constexpr auto kJoining = std::chrono::seconds(1);
// Nobody waits for the silence of a computer that slept.
constexpr auto kLongest = std::chrono::seconds(2);

constexpr int16_t kSilence[share_pcm::kSamples] = {};

}  // namespace

ShareFeed::ShareFeed(libwebrtc::scoped_refptr<libwebrtc::RTCAudioSource> out)
    : out_(out) {
  try {
    filler_ = std::thread([this] { Fill(); });
  } catch (const std::system_error&) {
    // No thread to be had: the share has its sound, only not its silence.
  }
}

ShareFeed::~ShareFeed() { Close(); }

void ShareFeed::CaptureFrame(const void* audio_data, int bits_per_sample,
                             int sample_rate, size_t number_of_channels,
                             size_t number_of_frames) {
  std::lock_guard<std::mutex> lock(mutex_);
  if (closed_) return;
  const auto now = Clock::now();
  if (!delivering_) {
    delivering_ = true;
    joining_until_ = now + kJoining;
  }
  if (now < joining_until_) {
    // Sound held up by a stall, or saved up while the helper started: its time
    // went out as silence, and twice would put the clock ahead.
    if (due_ > now + kEarly) return;
    due_ += kFrame;
  } else {
    due_ = now + kFrame;
  }
  out_->CaptureFrame(audio_data, bits_per_sample, sample_rate,
                     number_of_channels, number_of_frames);
}

void ShareFeed::HelperGone() {
  std::lock_guard<std::mutex> lock(mutex_);
  delivering_ = false;
  wake_.notify_all();
}

void ShareFeed::Close() {
  {
    std::lock_guard<std::mutex> lock(mutex_);
    closed_ = true;
    wake_.notify_all();
  }
  if (filler_.joinable()) filler_.join();
}

void ShareFeed::Fill() {
  std::unique_lock<std::mutex> lock(mutex_);
  while (!closed_) {
    const auto from = delivering_ ? due_ + kStall : due_;
    if (Clock::now() < from) {
      wake_.wait_until(lock, from);
      continue;
    }
    delivering_ = false;
    const auto now = Clock::now();
    if (now - due_ > kLongest) due_ = now;
    for (; due_ <= now; due_ += kFrame) {
      out_->CaptureFrame(kSilence, 16, share_pcm::kRate, share_pcm::kChannels,
                         share_pcm::kFrames);
    }
  }
}

}  // namespace flutter_webrtc_plugin
