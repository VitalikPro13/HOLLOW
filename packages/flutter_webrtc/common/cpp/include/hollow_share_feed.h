#ifndef HOLLOW_SHARE_FEED_H_
#define HOLLOW_SHARE_FEED_H_

#include <chrono>
#include <condition_variable>
#include <mutex>
#include <thread>

#include "rtc_audio_source.h"
#include "rtc_types.h"

namespace flutter_webrtc_plugin {

// Stands between a share's capture helper and its audio source, and hands on
// silence for the time no helper delivers.
//
// WebRTC knows the age of a sound only by counting its samples. Without frames
// its clock stands still while the picture's runs on, and after a pause of a
// second a viewer has sound and picture apart for about two minutes.
class ShareFeed : public libwebrtc::RTCAudioSource {
 public:
  explicit ShareFeed(libwebrtc::scoped_refptr<libwebrtc::RTCAudioSource> out);

  // A helper's frame: 10 ms of s16 48 kHz stereo. While a helper delivers, its
  // clock is the clock, however fast or slow it runs.
  void CaptureFrame(const void* audio_data, int bits_per_sample,
                    int sample_rate, size_t number_of_channels,
                    size_t number_of_frames) override;
  SourceType GetSourceType() const override { return out_->GetSourceType(); }

  // The helper was stopped or ended by itself: silence from here on, not only
  // once its frames are missed.
  void HelperGone();

  // Nothing is handed on once this returned, and the thread is gone.
  void Close();

 protected:
  ~ShareFeed() override;

 private:
  using Clock = std::chrono::steady_clock;

  void Fill();

  const libwebrtc::scoped_refptr<libwebrtc::RTCAudioSource> out_;
  std::mutex mutex_;
  std::condition_variable wake_;
  bool closed_ = false;
  bool delivering_ = false;
  // When the next 10 ms are due.
  Clock::time_point due_ = Clock::now();
  // Until then a helper that joined after silence is held to `due_`.
  Clock::time_point joining_until_;
  std::thread filler_;  // LAST: it uses everything above
};

}  // namespace flutter_webrtc_plugin

#endif  // HOLLOW_SHARE_FEED_H_
