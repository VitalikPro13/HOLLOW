#ifndef HOLLOW_HELPER_PIPE_H_
#define HOLLOW_HELPER_PIPE_H_

#include <atomic>
#include <memory>
#include <string>
#include <thread>
#include <vector>

#include "rtc_audio_source.h"
#include "rtc_types.h"

namespace flutter_webrtc_plugin {

// Runs one capture helper process (screen_audio_capturer `--out pcm`) and hands
// the sound it writes to an audio source: 10 ms frames of 16-bit 48 kHz stereo.
//
// The helper never outlives this object: its input ends when it should stop,
// it is killed if it does not, and the system ends it if Hollow dies first.
// Start and Stop belong to one thread at a time and may block (Stop up to about
// two seconds), so never the platform thread. Neither waits for a WebRTC
// thread.
class HelperPipe {
 public:
  HelperPipe();
  ~HelperPipe();

  HelperPipe(const HelperPipe&) = delete;
  HelperPipe& operator=(const HelperPipe&) = delete;

  // False when the helper could not be started. `source` gets frames until Stop
  // returns or the helper ends by itself.
  bool Start(const std::string& exe, const std::vector<std::string>& args,
             libwebrtc::scoped_refptr<libwebrtc::RTCAudioSource> source);

  // Returns once the process is gone and no further frame can reach the source.
  void Stop();

 private:
  struct Child;

  void Read();
  // Hands on the whole frames in `data`; keeps a rest for the next read.
  void Deliver(const uint8_t* data, size_t size);

  std::unique_ptr<Child> child_;
  std::thread reader_;
  std::atomic<bool> stopping_{false};
  libwebrtc::scoped_refptr<libwebrtc::RTCAudioSource> source_;
  std::vector<uint8_t> rest_;  // reader thread only
};

}  // namespace flutter_webrtc_plugin

#endif  // HOLLOW_HELPER_PIPE_H_
