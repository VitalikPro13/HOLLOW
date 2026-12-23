#ifndef HOLLOW_HELPER_PIPE_H_
#define HOLLOW_HELPER_PIPE_H_

#include <atomic>
#include <functional>
#include <memory>
#include <string>
#include <thread>
#include <vector>

#include "rtc_audio_source.h"
#include "rtc_types.h"

namespace flutter_webrtc_plugin {

// Runs one capture helper process (screen_audio_capturer `--out pcm`) and hands
// the frames it writes (share_pcm_frame.h) to an audio source.
//
// The helper never outlives this object: its input ends when it should stop,
// it is killed if it does not, and the system ends it if Hollow dies first.
// Start and Stop belong to one thread at a time and may block (Stop up to about
// two seconds), so never the platform thread. Neither waits for a WebRTC
// thread.
class HelperPipe {
 public:
  // Both are called on threads of this class, never once Stop has returned.
  struct Events {
    // The helper ended and nobody asked it to: its source is silent from here.
    std::function<void()> ended;
    // One line the helper wrote about itself.
    std::function<void(const std::string& line)> log;
  };

  explicit HelperPipe(Events events = {});
  ~HelperPipe();

  HelperPipe(const HelperPipe&) = delete;
  HelperPipe& operator=(const HelperPipe&) = delete;

  // False when the helper could not be started. `source` gets frames until Stop
  // returns or the helper ends by itself.
  bool Start(const std::string& exe, const std::vector<std::string>& args,
             libwebrtc::scoped_refptr<libwebrtc::RTCAudioSource> source);

  // Returns once no further frame can reach the source. The process is gone too,
  // unless the system holds on to it past the kill.
  void Stop();

 private:
  struct Child;

  void Read();
  // Hands on the whole frames in `data`; keeps a rest for the next read. Bytes
  // outside a frame are dropped, and so is a frame that lost some.
  void Deliver(const uint8_t* data, size_t size);
  void LogBytes(const char* data, size_t size);

  std::unique_ptr<Child> child_;
  std::thread reader_;
  std::atomic<bool> stopping_{false};
  libwebrtc::scoped_refptr<libwebrtc::RTCAudioSource> source_;
  std::vector<uint8_t> rest_;  // reader thread only
  std::string line_;           // the thread that reads the helper's log only
  const Events events_;
};

}  // namespace flutter_webrtc_plugin

#endif  // HOLLOW_HELPER_PIPE_H_
