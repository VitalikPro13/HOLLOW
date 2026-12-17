#ifndef HOLLOW_VOICE_WAV_H
#define HOLLOW_VOICE_WAV_H

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

// Hollow fork: the WAV half of the mic test's offline render (issue #40), one
// copy for the C++ plugin (Windows, Linux) and the darwin one, so a take is
// read, cut into frames, clipped and written the same way everywhere. Plain C
// because the darwin capture processor is Objective-C. Paths stay with the
// callers: only Windows needs wide ones.

typedef struct {
  int16_t* pcm;  // mono; free with HollowWavFree
  size_t count;
  int rate;
} HollowWavTake;

// One 10 ms frame in place, int16-scale floats. 0 stops the render.
typedef int (*HollowWavFrameFn)(void* ctx, float* buf, int frames);

static inline void HollowWavFree(HollowWavTake* take) {
  free(take->pcm);
  take->pcm = NULL;
  take->count = 0;
}

// 44-byte canonical header, mono 16-bit PCM. 1 when all of it was written.
static inline int HollowWavWriteHeader(FILE* f, int rate, uint32_t data_bytes) {
  const uint32_t riff = 36u + data_bytes;
  const uint32_t fmt_len = 16u;
  const uint32_t hz = (uint32_t)rate;
  const uint32_t byte_rate = hz * 2u;
  const uint16_t pcm = 1u, mono = 1u, block = 2u, bits = 16u;
  return fwrite("RIFF", 1, 4, f) == 4 && fwrite(&riff, 4, 1, f) == 1 &&
         fwrite("WAVEfmt ", 1, 8, f) == 8 && fwrite(&fmt_len, 4, 1, f) == 1 &&
         fwrite(&pcm, 2, 1, f) == 1 && fwrite(&mono, 2, 1, f) == 1 &&
         fwrite(&hz, 4, 1, f) == 1 && fwrite(&byte_rate, 4, 1, f) == 1 &&
         fwrite(&block, 2, 1, f) == 1 && fwrite(&bits, 2, 1, f) == 1 &&
         fwrite("data", 1, 4, f) == 4 && fwrite(&data_bytes, 4, 1, f) == 1;
}

static inline uint32_t HollowWavU16(const uint8_t* p) {
  return (uint32_t)p[0] | ((uint32_t)p[1] << 8);
}

static inline uint32_t HollowWavU32(const uint8_t* p) {
  return HollowWavU16(p) | (HollowWavU16(p + 2) << 16);
}

// The samples of a whole WAV in memory, extra chunks tolerated. NULL on
// success, else the reason.
static inline const char* HollowWavParse(const uint8_t* bytes, size_t size,
                                         HollowWavTake* take) {
  size_t off, data_off = 0, data_len = 0;
  int fmt_ok = 0, rate = 0;
  if (size < 44) return "input wav too small";
  if (memcmp(bytes, "RIFF", 4) != 0 || memcmp(bytes + 8, "WAVE", 4) != 0) {
    return "not a RIFF/WAVE file";
  }
  for (off = 12; off + 8 <= size;) {
    const size_t chunk_len = HollowWavU32(bytes + off + 4);
    const size_t body = off + 8;
    if (memcmp(bytes + off, "fmt ", 4) == 0 && body + 16 <= size) {
      rate = (int)HollowWavU32(bytes + body + 4);
      fmt_ok = HollowWavU16(bytes + body) == 1 &&
               HollowWavU16(bytes + body + 2) == 1 &&
               HollowWavU16(bytes + body + 14) == 16;
    } else if (memcmp(bytes + off, "data", 4) == 0) {
      data_off = body;
      data_len = chunk_len < size - body ? chunk_len : size - body;
    }
    if (chunk_len > size - body) break;
    off = body + chunk_len + (chunk_len & 1u);
  }
  if (!fmt_ok) return "input must be mono 16-bit PCM";
  if (rate < 8000 || rate > 192000) return "unsupported sample rate";
  if (data_off == 0 || data_len < 2) return "no audio data";
  take->pcm = (int16_t*)malloc(data_len);
  if (take->pcm == NULL) return "out of memory";
  take->count = data_len / 2;
  take->rate = rate;
  memcpy(take->pcm, bytes + data_off, take->count * 2);
  return NULL;
}

// Reads and closes `in`; a 10 s take at 48 kHz is under 1 MB, so it is held
// whole. NULL on success, else the reason.
static inline const char* HollowWavRead(FILE* in, HollowWavTake* take) {
  const char* err;
  uint8_t* bytes;
  long size;
  take->pcm = NULL;
  take->count = 0;
  take->rate = 0;
  if (in == NULL) return "cannot open input wav";
  fseek(in, 0, SEEK_END);
  size = ftell(in);
  fseek(in, 0, SEEK_SET);
  if (size < 44) {
    fclose(in);
    return "input wav too small";
  }
  bytes = (uint8_t*)malloc((size_t)size);
  if (bytes == NULL || fread(bytes, 1, (size_t)size, in) != (size_t)size) {
    free(bytes);
    fclose(in);
    return "input wav read failed";
  }
  fclose(in);
  err = HollowWavParse(bytes, (size_t)size, take);
  free(bytes);
  return err;
}

// Runs the take through `frame` in place, 10 ms at a time. What is left over
// at the end goes: the chain has no shorter frame. 0 when a frame stopped it.
static inline int HollowWavProcess(HollowWavTake* take, HollowWavFrameFn frame,
                                   void* ctx) {
  const int frames = take->rate / 100;
  size_t pos;
  int i, ok = 1;
  float* buf = (float*)malloc(sizeof(float) * (size_t)frames);
  if (buf == NULL) return 0;
  take->count -= take->count % (size_t)frames;
  for (pos = 0; ok && pos < take->count; pos += (size_t)frames) {
    for (i = 0; i < frames; ++i) buf[i] = (float)take->pcm[pos + (size_t)i];
    ok = frame(ctx, buf, frames);
    for (i = 0; ok && i < frames; ++i) {
      const float v = buf[i];
      take->pcm[pos + (size_t)i] =
          (int16_t)(v > 32767.0f ? 32767.0f : v < -32768.0f ? -32768.0f : v);
    }
  }
  free(buf);
  return ok;
}

// Writes the take and closes `out`. NULL on success, else the reason.
static inline const char* HollowWavWrite(FILE* out, const HollowWavTake* take) {
  int ok;
  if (out == NULL) return "cannot open output wav";
  ok = HollowWavWriteHeader(out, take->rate, (uint32_t)(take->count * 2)) &&
       fwrite(take->pcm, 2, take->count, out) == take->count;
  if (fclose(out) != 0) ok = 0;
  return ok ? NULL : "output wav write failed";
}

#endif  // HOLLOW_VOICE_WAV_H
