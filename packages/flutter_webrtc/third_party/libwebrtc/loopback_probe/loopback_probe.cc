// Proves the Windows echo reference pieces of hollow-win-capture.patch:
// LoopbackFrames turns any endpoint rate and layout into 10 ms 48 kHz frames
// in the playout mix's layout, and LoopbackReverse hands the reference back to
// the transport's own mix whenever the sink refuses a frame. Exit 0 = PASS.
#include <cmath>
#include <cstdio>
#include <vector>

#include "api/audio/hollow_loopback_reverse.h"
#include "modules/audio_device/win/hollow_loopback_frames.h"

using webrtc::hollow::LoopbackFrames;
using webrtc::hollow::LoopbackReverse;

namespace {

int failures = 0;

void Check(bool ok, const char* what) {
  std::printf("%s %s\n", ok ? "PASS" : "FAIL", what);
  if (!ok) {
    ++failures;
  }
}

struct Collected {
  std::vector<int16_t> data;
  size_t frames = 0;
  bool sizes_ok = true;
};

template <typename T>
Collected Run(LoopbackFrames& lf, const std::vector<T>& in, size_t channels,
              bool silent = false) {
  Collected c;
  const size_t total = in.size() / channels;
  size_t pos = 0;
  size_t step = 37;  // ragged packets, as WASAPI hands them
  while (pos < total) {
    const size_t n = std::min(step, total - pos);
    lf.Push(in.data() + pos * channels, n, silent,
            [&](const int16_t* d, size_t spc) {
              c.sizes_ok = c.sizes_ok && spc == LoopbackFrames::kOutFrame;
              c.data.insert(c.data.end(), d, d + spc * lf.out_channels());
              ++c.frames;
            });
    pos += n;
    step = step == 37 ? 441 : (step == 441 ? 5 : 37);
  }
  return c;
}

double Rms(const std::vector<int16_t>& x, size_t ch, size_t channels,
           size_t from) {
  double acc = 0;
  size_t n = 0;
  for (size_t i = from * channels + ch; i < x.size(); i += channels, ++n) {
    acc += static_cast<double>(x[i]) * x[i];
  }
  return n ? std::sqrt(acc / n) : 0;
}

void Resamples441() {
  LoopbackFrames lf;
  Check(lf.Configure(44100, 2, true, 2), "44.1 kHz stereo float configures");
  std::vector<float> in(44100 * 2);
  for (size_t i = 0; i < 44100; ++i) {
    const float v = 0.5f * std::sin(2 * 3.14159265 * 1000 * i / 44100.0);
    in[2 * i] = v;
    in[2 * i + 1] = v;
  }
  Collected c = Run(lf, in, 2);
  Check(c.frames == 100 && c.sizes_ok, "1 s at 44.1 kHz = 100 frames of 480");
  const double want = 0.5 / std::sqrt(2.0) * 32767;
  const double got = Rms(c.data, 0, 2, 48000 / 2);
  std::printf("  rms %.0f want %.0f\n", got, want);
  Check(std::fabs(20 * std::log10(got / want)) < 1.0,
        "the tone keeps its level after resampling to 48 kHz");
  int crossings = 0;
  for (size_t i = 24000; i + 1 < c.data.size() / 2; ++i) {
    if ((c.data[2 * i] < 0) != (c.data[2 * (i + 1)] < 0)) {
      ++crossings;
    }
  }
  std::printf("  zero crossings in 0.5 s: %d\n", crossings);
  Check(crossings > 980 && crossings < 1020, "the tone stays at 1 kHz");
}

void OddRates() {
  LoopbackFrames lf;
  Check(!lf.Configure(22050, 2, true, 2), "22.05 kHz is never fed");
  Check(!lf.Configure(11025, 2, true, 2), "11.025 kHz is never fed");
  for (int rate : {96000, 192000, 88200, 176400, 32000, 16000}) {
    LoopbackFrames r;
    std::vector<float> in(static_cast<size_t>(rate) * 2, 0.25f);
    const bool ok = r.Configure(rate, 2, true, 2);
    Collected c = Run(r, in, 2);
    char what[96];
    std::snprintf(what, sizeof(what), "%d Hz -> 100 frames of 48 kHz", rate);
    Check(ok && c.frames == 100 && c.sizes_ok, what);
  }
}

void Layouts() {
  // 5.1 int16: only the centre channel sounds -> the reference is silent;
  // only FL sounds -> left carries it at full level, right is silent.
  LoopbackFrames lf;
  lf.Configure(48000, 6, false, 2);
  std::vector<int16_t> centre(48000 * 6, 0), left(48000 * 6, 0);
  for (size_t i = 0; i < 48000; ++i) {
    centre[6 * i + 2] = 8000;
    left[6 * i] = 8000;
  }
  Collected a = Run(lf, centre, 6);
  Check(Rms(a.data, 0, 2, 0) == 0 && Rms(a.data, 1, 2, 0) == 0,
        "5.1: FL/FR only, the centre does not leak in");
  Collected b = Run(lf, left, 6);
  Check(Rms(b.data, 0, 2, 0) == 8000 && Rms(b.data, 1, 2, 0) == 0,
        "5.1: FL at full level (no -9.5 dB average), FR silent");

  LoopbackFrames mono;
  mono.Configure(48000, 1, false, 2);
  std::vector<int16_t> m(48000, 1234);
  Collected c = Run(mono, m, 1);
  Check(Rms(c.data, 0, 2, 0) == 1234 && Rms(c.data, 1, 2, 0) == 1234,
        "a mono endpoint feeds both sides of a stereo mix");

  LoopbackFrames to_mono;
  to_mono.Configure(48000, 2, false, 1);
  std::vector<int16_t> st(48000 * 2, 0);
  for (size_t i = 0; i < 48000; ++i) {
    st[2 * i] = 500;
  }
  Collected d = Run(to_mono, st, 2);
  Check(to_mono.out_channels() == 1 && d.frames == 100 &&
            Rms(d.data, 0, 1, 0) == 500,
        "a mono playout gets FL in mono frames");

  LoopbackFrames quiet;
  quiet.Configure(48000, 2, false, 2);
  std::vector<int16_t> loud(48000 * 2, 9000);
  Collected e = Run(quiet, loud, 2, /*silent=*/true);
  Check(e.frames == 100 && Rms(e.data, 0, 2, 0) == 0,
        "a packet flagged silent gives zeros");
}

int sink_result = 0;
int sink_calls = 0;
size_t sink_channels = 0;
int sink_rate = 0;

int Sink(void*, const int16_t*, size_t, size_t channels, int rate) {
  ++sink_calls;
  sink_channels = channels;
  sink_rate = rate;
  return sink_result;
}

void HookContract() {
  LoopbackReverse& hook = LoopbackReverse::Get();
  int owner = 0, other = 0;
  std::vector<int16_t> frame(480 * 2, 0);
  Check(!hook.Deliver(frame.data(), 480, 2, 48000) && !hook.feeding(),
        "no transport: refused, not feeding");
  hook.Attach(&owner, &Sink);
  sink_result = 0;
  Check(hook.Deliver(frame.data(), 480, 2, 48000) && hook.feeding() &&
            sink_channels == 2 && sink_rate == 48000,
        "the sink takes a frame: feeding");
  sink_result = -7;  // kBadSampleRateError
  Check(!hook.Deliver(frame.data(), 480, 2, 48000) && !hook.feeding(),
        "an APM error hands the reference back at once");
  sink_result = 0;
  hook.Deliver(frame.data(), 480, 2, 48000);
  hook.Detach(&other);
  Check(hook.feeding(), "another owner's Detach changes nothing");
  hook.Detach(&owner);
  Check(!hook.feeding(), "the owner's Detach clears feeding");
  const int before = sink_calls;
  Check(!hook.Deliver(frame.data(), 480, 2, 48000) && sink_calls == before,
        "after Detach the sink is never called");
}

}  // namespace

int main() {
  Resamples441();
  OddRates();
  Layouts();
  HookContract();
  std::printf("%s (%d failure(s))\n", failures ? "FAIL" : "PASS", failures);
  return failures ? 1 : 0;
}
