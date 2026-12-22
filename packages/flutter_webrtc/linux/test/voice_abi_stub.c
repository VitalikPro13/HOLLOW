/* Test-only passthrough stand-in for hollow_core's voice chain C ABI
 * (rust/hollow_core/src/voice_ffi.rs). The native tests build it as
 * libhollow_core.so (or link it into the binary on darwin) so the REAL
 * runtime binding resolves it: frames come back untouched, the stats count
 * them. STUB_ABI picks the version it reports; STUB_NO_FREE leaves out one
 * symbol. Never shipped. */
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#ifndef STUB_ABI
#define STUB_ABI 1
#endif

#if defined(_WIN32)
#define EXPORT __declspec(dllexport)
#else
#define EXPORT __attribute__((visibility("default")))
#endif

typedef struct {
  uint32_t size;
  int32_t engine;
  int32_t fallback;
  float ns_ms_ema;
  float ns_ms_p99;
  float vad;
  float input_db;
  float output_db;
  float leveler_db;
  float upward_db;
  float comp_gr_db;
  float limiter_gr_db;
  float deess_gr_db;
  float delay_ms;
  uint64_t frames;
} HollowVoiceStats;

typedef struct {
  int32_t rate;
  int32_t muted;
  int32_t hold;
  int32_t resets;
  int32_t last_rate;
  uint64_t frames;
} StubVoice;

EXPORT uint32_t hollow_voice_abi_version(void) { return STUB_ABI; }

EXPORT void* hollow_voice_create(int32_t rate, const char* json) {
  /* Settings that do not parse (here: not an object) or ask to fail refuse
     the create, so a refused JSON that reached a create shows (Rust would
     quietly start on defaults instead and lose the user's settings). */
  if (json != NULL && (json[0] != '{' || strstr(json, "\"fail\"") != NULL)) {
    return NULL;
  }
  StubVoice* v = (StubVoice*)calloc(1, sizeof(StubVoice));
  if (v != NULL) v->rate = rate;
  return v;
}

EXPORT int32_t hollow_voice_set_settings(void* h, const char* json) {
  if (h == NULL || json == NULL || json[0] != '{') return 1;
  return 0;
}

EXPORT int32_t hollow_voice_process(void* h, float* buf, int32_t len,
                                    int32_t rate) {
  StubVoice* v = (StubVoice*)h;
  if (v == NULL || buf == NULL || len != rate / 100) return 1;
  /* The real chain's contract: any supported rate on any handle. */
  if (rate != 8000 && rate != 16000 && rate != 24000 && rate != 32000 &&
      rate != 44100 && rate != 48000) {
    return 4;
  }
  v->last_rate = rate;
  v->frames++;
  return 0;
}

EXPORT void hollow_voice_set_muted(void* h, int32_t muted) {
  if (h != NULL) ((StubVoice*)h)->muted = muted;
}

EXPORT void hollow_voice_set_hold(void* h, int32_t hold) {
  if (h != NULL) ((StubVoice*)h)->hold = hold;
}

EXPORT void hollow_voice_reset(void* h) {
  if (h != NULL) ((StubVoice*)h)->resets++;
}

EXPORT int32_t hollow_voice_stats(void* h, HollowVoiceStats* out) {
  StubVoice* v = (StubVoice*)h;
  if (v == NULL || out == NULL || out->size < sizeof(HollowVoiceStats)) return 1;
  out->engine = 0;
  out->fallback = 0;
  out->vad = -1.0f;
  out->delay_ms = 0.0f;
  out->leveler_db = (float)v->muted;  /* lets a test read the flags back */
  out->upward_db = (float)v->hold;
  out->comp_gr_db = (float)v->resets;
  out->limiter_gr_db = (float)v->last_rate; /* the rate of the last frame */
  out->frames = v->frames;
  return 0;
}

#ifndef STUB_NO_FREE
EXPORT void hollow_voice_free(void* h) { free(h); }
#endif
