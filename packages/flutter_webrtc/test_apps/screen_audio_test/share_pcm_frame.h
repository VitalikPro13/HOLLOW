#ifndef SHARE_PCM_FRAME_H_
#define SHARE_PCM_FRAME_H_

#include <cstddef>
#include <cstdint>

// What the capture helper writes with `--out pcm` and the plugin's HelperPipe
// reads: 10 ms of s16 48 kHz stereo between two marks. Samples alone have no
// edges, so one stray or lost byte would turn every later one into loud noise.
namespace share_pcm {

constexpr int kRate = 48000;
constexpr size_t kChannels = 2;
constexpr size_t kFrames = kRate / 100;
constexpr size_t kSamples = kFrames * kChannels;
constexpr size_t kPayload = kSamples * sizeof(int16_t);

constexpr uint8_t kHead[4] = {'H', 'P', 'C', 'M'};
constexpr uint8_t kTail[4] = {'M', 'C', 'P', 'H'};
constexpr size_t kFrameBytes = sizeof(kHead) + kPayload + sizeof(kTail);

}  // namespace share_pcm

#endif  // SHARE_PCM_FRAME_H_
