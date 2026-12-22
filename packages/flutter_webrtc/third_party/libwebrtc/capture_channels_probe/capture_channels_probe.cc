// Proves item 9 of hollow-screencast.patch: whatever the capture post-processor
// (Hollow's voice chain) makes of channel 0 is what EVERY output channel
// carries. Runs the wrapper's real CustomProcessingAdapter inside a real APM,
// in the call's configuration (AEC3 on), with a marker processor that writes
// a constant. Exit 0 = PASS.
#include <cstdio>
#include <vector>

#include "base/refcountedobject.h"
#include "modules/audio_processing/include/audio_processing.h"
#include "rtc_audio_processing_impl.h"

namespace {

int failures = 0;

void Check(bool ok, const char* what) {
  std::printf("%s %s\n", ok ? "PASS" : "FAIL", what);
  if (!ok) ++failures;
}

constexpr float kMark = 1000.0f;  // int16 scale

class Marker : public libwebrtc::RTCAudioProcessing::CustomProcessing {
 public:
  void Initialize(int, int) override {}
  void Process(int, int, int buffer_size, float* buffer) override {
    ++calls;
    for (int i = 0; i < buffer_size; ++i) buffer[i] = kMark;
  }
  void Reset(int) override {}
  void Release() override {}
  int calls = 0;
};

struct Result {
  bool all_mark = true;     // every sample of every channel is the mark
  bool channels_equal = true;
  bool any_mark = false;
  int calls = 0;
};

// Feeds 20 frames of a different tone per channel and judges the last one.
Result Run(int rate, int channels, bool aec, bool with_processor) {
  std::printf("run %d Hz %d ch aec=%d processor=%d\n", rate, channels, aec,
              with_processor);
  auto* impl =
      new libwebrtc::RefCountedObject<libwebrtc::RTCAudioProcessingImpl>();
  impl->AddRef();
  Marker marker;
  if (with_processor) impl->SetCapturePostProcessing(&marker);
  auto apm = impl->GetAudioProcessing();
  webrtc::AudioProcessing::Config config;
  config.echo_canceller.enabled = aec;
  config.high_pass_filter.enabled = aec;
  apm->ApplyConfig(config);

  const int frames = rate / 100;
  const webrtc::StreamConfig stream(rate, channels);
  std::vector<int16_t> in(frames * channels), out(frames * channels);
  Result r;
  for (int f = 0; f < 20; ++f) {
    for (int i = 0; i < frames; ++i) {
      for (int c = 0; c < channels; ++c) {
        // Channel c: a square wave of its own period and level.
        const int period = 24 + 16 * c;
        in[i * channels + c] = static_cast<int16_t>(
            ((f * frames + i) / (period / 2)) % 2 ? 3000 + 2000 * c
                                                  : -3000 - 2000 * c);
      }
    }
    apm->ProcessStream(in.data(), stream, stream, out.data());
  }
  for (int i = 0; i < frames; ++i) {
    for (int c = 0; c < channels; ++c) {
      const int16_t v = out[i * channels + c];
      if (v != static_cast<int16_t>(kMark)) r.all_mark = false;
      if (v == static_cast<int16_t>(kMark)) r.any_mark = true;
      if (v != out[i * channels]) r.channels_equal = false;
    }
  }
  r.calls = marker.calls;
  impl->Release();
  return r;
}

}  // namespace

int main() {
  std::setvbuf(stdout, nullptr, _IONBF, 0);
  {
    const Result r = Run(48000, 2, true, true);
    Check(r.calls > 0, "48 kHz stereo, AEC3 on: the processor ran");
    Check(r.all_mark, "48 kHz stereo, AEC3 on: both channels carry the "
                      "processed signal");
  }
  {
    const Result r = Run(48000, 2, false, true);
    Check(r.calls > 0 && r.all_mark,
          "48 kHz stereo, no AEC: both channels carry the processed signal");
  }
  {
    const Result r = Run(16000, 2, true, true);
    Check(r.calls > 0 && r.all_mark,
          "16 kHz stereo (no fullband buffer): both channels processed");
  }
  {
    const Result r = Run(48000, 1, true, true);
    Check(r.calls > 0 && r.all_mark, "48 kHz mono: the channel is processed");
  }
  {
    const Result r = Run(44100, 2, true, true);
    Check(r.calls > 0 && r.channels_equal,
          "44.1 kHz stereo: both channels carry the same signal");
  }
  {
    // No processor bound: the adapter copies nothing, the capture's own
    // stereo passes as libwebrtc made it.
    const Result r = Run(48000, 2, false, false);
    Check(!r.any_mark && !r.channels_equal,
          "48 kHz stereo, no processor: channels left as captured");
  }
  std::printf("%s\n", failures ? "FAILED" : "ALL PASS");
  return failures ? 1 : 0;
}
