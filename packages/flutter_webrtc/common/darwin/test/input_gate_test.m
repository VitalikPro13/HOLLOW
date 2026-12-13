// #160, darwin port: the manual input threshold in the capture processor,
// the same checks as linux/test/input_gate_test.cc. A gated processor is
// compared with an ungated twin fed the same frames: the gate sits after the
// chain and never feeds back into it. Each check runs without a voice handle
// (frames pass through) and with a fake stateful one standing in for
// hollow_core's Rust chain (the symbols the processor resolves with dlsym).
// Built by packages/flutter_webrtc/linux/test/run_native_tests.sh
// input-gate-darwin (AddressSanitizer) against the real CaptureGainProcessor.
#import <Foundation/Foundation.h>
#import <math.h>
#import <string.h>
#import "CaptureGainProcessor.h"

enum { kRate = 48000, kFrame = 480 };

// A stand-in for the Rust chain with state carried across frames, so any
// feedback from the gate into the chain would show.
typedef struct {
  float y1;
  float g;
} FakeChain;

#define EXPORT __attribute__((visibility("default")))
EXPORT uint32_t hollow_voice_abi_version(void) { return 1; }
EXPORT void *hollow_voice_create(int32_t r, const char *j) { return NULL; }
EXPORT int32_t hollow_voice_set_settings(void *h, const char *j) { return 0; }
EXPORT int32_t hollow_voice_process(void *h, float *buf, int32_t len, int32_t r) {
  FakeChain *c = h;
  for (int i = 0; i < len; i++) {
    c->y1 = 0.6f * buf[i] + 0.4f * c->y1;
    c->g = 0.999f * c->g + 0.001f * (fabsf(c->y1) > 3000.0f ? 0.5f : 1.5f);
    buf[i] = c->y1 * c->g;
  }
  return 0;
}
EXPORT void hollow_voice_set_muted(void *h, int32_t m) {}
EXPORT void hollow_voice_set_hold(void *h, int32_t m) {}
EXPORT void hollow_voice_reset(void *h) {
  ((FakeChain *)h)->y1 = 0.0f;
  ((FakeChain *)h)->g = 1.0f;
}
EXPORT int32_t hollow_voice_stats(void *h, void *out) { return 1; }
EXPORT void hollow_voice_free(void *h) { free(h); }

// What the processor reads of an RTCAudioBuffer.
@interface FakeBuffer : NSObject {
 @public
  float samples[kFrame];
}
- (size_t)frames;
- (size_t)channels;
- (float *)rawBufferForChannel:(size_t)channel;
@end
@implementation FakeBuffer
- (size_t)frames { return kFrame; }
- (size_t)channels { return 1; }
- (float *)rawBufferForChannel:(size_t)channel { return samples; }
@end

static int gFailures = 0;

static void Expect(BOOL ok, const char *what) {
  if (!ok) {
    fprintf(stderr, "FAIL: %s\n", what);
    gFailures++;
  }
}

// A 440 Hz tone with its PEAK at peakDb dBFS, int16-scale floats.
static void Tone(FakeBuffer *b, float peakDb, int frameIndex) {
  const float amp = 32768.0f * powf(10.0f, peakDb / 20.0f);
  for (int i = 0; i < kFrame; i++) {
    const double t = (double)(frameIndex * kFrame + i) / kRate;
    b->samples[i] = amp * (float)sin(2.0 * M_PI * 440.0 * t);
  }
}

static CaptureGainProcessor *Make(BOOL chain) {
  CaptureGainProcessor *p = [[CaptureGainProcessor alloc] init];
  [p ensureVoice:NO];  // binds; no settings, so no create
  if (chain) {
    FakeChain *c = calloc(1, sizeof(FakeChain));
    c->g = 1.0f;
    (void)[p publishVoiceHandle:c rate:kRate];
  }
  [p audioProcessingInitializeWithSampleRate:kRate channels:1];
  return p;
}

static BOOL Same(FakeBuffer *a, FakeBuffer *b) {
  return memcmp(a->samples, b->samples, sizeof(a->samples)) == 0;
}

static BOOL Silent(FakeBuffer *a) {
  for (int i = 0; i < kFrame; i++) {
    if (a->samples[i] != 0.0f) return NO;
  }
  return YES;
}

static void OffIsUntouched(BOOL chain) {
  CaptureGainProcessor *plain = Make(chain), *off = Make(chain),
                       *wasOn = Make(chain);
  [off setInputGate:NO thresholdDb:-40.0f];
  [wasOn setInputGate:YES thresholdDb:-40.0f];
  FakeBuffer *a = [FakeBuffer new], *b = [FakeBuffer new], *c = [FakeBuffer new];
  for (int n = 0; n < 200; n++) {
    if (n == 100) [wasOn setInputGate:NO thresholdDb:-40.0f];
    const float level = (n / 10) % 2 == 0 ? -20.0f : -55.0f;
    Tone(a, level, n);
    Tone(b, level, n);
    Tone(c, level, n);
    [plain audioProcessingProcess:(id)a];
    [off audioProcessingProcess:(id)b];
    [wasOn audioProcessingProcess:(id)c];
    Expect(Same(a, b), "gate configured off changed the audio");
    if (n >= 100) Expect(Same(a, c), "gate switched off still changes the audio");
    Expect([off inputGateOpen], "an off gate reports closed");
  }
  Expect([wasOn inputGateOpen], "a gate switched off reports closed");
  Expect([wasOn inputGateLevelDb] <= -100.0f,
         "a gate switched off keeps reporting a level");
}

static void QuietIsSilence(BOOL chain) {
  CaptureGainProcessor *p = Make(chain);
  [p setInputGate:YES thresholdDb:-40.0f];
  FakeBuffer *f = [FakeBuffer new];
  for (int n = 0; n < 100; n++) {
    Tone(f, -60.0f, n);
    [p audioProcessingProcess:(id)f];
    Expect(Silent(f), "a frame under the threshold left with sound");
    Expect(![p inputGateOpen], "the gate reports open on a quiet mic");
  }
  const float level = [p inputGateLevelDb];
  Expect(level > -66.0f && level < -60.0f, "the gate level is not the raw RMS");
  NSNumber *open = [p captureLevel][@"gateOpen"];
  Expect(open != nil && ![open boolValue], "captureLevel lacks gateOpen");
  [p setInputGate:YES thresholdDb:-70.0f];
  Tone(f, -60.0f, 100);
  [p audioProcessingProcess:(id)f];
  Expect(!Silent(f), "a lowered threshold did not open the gate");

  // Switched off while shut: the readouts say off at once.
  CaptureGainProcessor *shut = Make(chain);
  [shut setInputGate:YES thresholdDb:-40.0f];
  for (int n = 0; n < 20; n++) {
    Tone(f, -60.0f, n);
    [shut audioProcessingProcess:(id)f];
  }
  Expect(![shut inputGateOpen], "the gate is not shut on a quiet mic");
  [shut setInputGate:NO thresholdDb:-40.0f];
  Tone(f, -60.0f, 20);
  [shut audioProcessingProcess:(id)f];
  Expect([shut inputGateOpen], "a gate switched off while shut reports shut");
  Expect([shut inputGateLevelDb] <= -100.0f,
         "a gate switched off keeps reporting a level");
}

static void WordPassesWhole(BOOL chain) {
  CaptureGainProcessor *gated = Make(chain), *plain = Make(chain);
  [gated setInputGate:YES thresholdDb:-40.0f];
  const int quietBefore = 20, loud = 30, quietAfter = 100;
  const int holdFrames = 400 / 10;
  const int ramp = kRate * 5 / 1000;
  FakeBuffer *g = [FakeBuffer new], *r = [FakeBuffer new];
  for (int n = 0; n < quietBefore + loud + quietAfter; n++) {
    const BOOL isLoud = n >= quietBefore && n < quietBefore + loud;
    Tone(g, isLoud ? -20.0f : -60.0f, n);
    Tone(r, isLoud ? -20.0f : -60.0f, n);
    [gated audioProcessingProcess:(id)g];
    [plain audioProcessingProcess:(id)r];
    const int after = n - (quietBefore + loud);
    if (n < quietBefore) {
      Expect(Silent(g), "the gate opened before the word");
    } else if (n == quietBefore) {
      BOOL whole = YES;
      for (int i = ramp + 1; i < kFrame; i++) whole = whole && g->samples[i] == r->samples[i];
      Expect(whole, "the first loud frame is not whole after the open ramp");
      Expect([gated inputGateOpen], "the gate reports closed on the word");
    } else if (isLoud || after < holdFrames) {
      Expect(Same(g, r), "the word or its tail was cut");
      Expect([gated inputGateOpen], "the gate reports closed during the word or hold");
    } else if (after >= holdFrames + 3) {
      Expect(Silent(g), "the gate never closed after the hold");
      Expect(![gated inputGateOpen], "the gate reports open after the hold");
    }
  }
}

// A quiet frame (-60 dBFS peak) that turns into peakDb at sample `from`.
static void LateOnset(FakeBuffer *b, float peakDb, int from, int frameIndex) {
  Tone(b, -60.0f, frameIndex);
  FakeBuffer *loud = [FakeBuffer new];
  Tone(loud, peakDb, frameIndex);
  for (int i = from; i < kFrame; i++) b->samples[i] = loud->samples[i];
}

// An onset in a frame's last 2.5 ms opens the gate there, never a frame
// later (the whole frame's level stays under the line).
static void LateOnsetOpens(BOOL chain) {
  CaptureGainProcessor *gated = Make(chain), *plain = Make(chain);
  [gated setInputGate:YES thresholdDb:-30.0f];
  FakeBuffer *g = [FakeBuffer new], *r = [FakeBuffer new];
  for (int n = 0; n < 20; n++) {
    Tone(g, -60.0f, n);
    Tone(r, -60.0f, n);
    [gated audioProcessingProcess:(id)g];
    [plain audioProcessingProcess:(id)r];
  }
  const int onset = kFrame * 3 / 4;
  LateOnset(g, -24.0f, onset, 20);
  LateOnset(r, -24.0f, onset, 20);
  [gated audioProcessingProcess:(id)g];
  [plain audioProcessingProcess:(id)r];
  Expect([gated inputGateOpen], "a late onset left the gate shut");
  BOOL beforeSilent = YES, afterHeard = NO, neverLouder = YES;
  for (int i = 0; i < kFrame; i++) {
    if (i < onset && g->samples[i] != 0.0f) beforeSilent = NO;
    if (i > onset && g->samples[i] != 0.0f) afterHeard = YES;
    if (fabsf(g->samples[i]) > fabsf(r->samples[i])) neverLouder = NO;
  }
  Expect(beforeSilent, "the gate opened before the onset");
  Expect(afterHeard, "the onset's block left as silence");
  Expect(neverLouder, "the open ramp overshoots");
  const int ramp = kRate * 5 / 1000;
  Tone(g, -24.0f, 21);
  Tone(r, -24.0f, 21);
  [gated audioProcessingProcess:(id)g];
  [plain audioProcessingProcess:(id)r];
  BOOL whole = YES;
  for (int i = ramp - (kFrame - onset) + 1; i < kFrame; i++) {
    whole = whole && g->samples[i] == r->samples[i];
  }
  Expect(whole, "the ramp did not start at the onset");
}

// Switched off while shut: the sound returns over the open ramp, never as a
// step, and is untouched from the next frame on.
static void SwitchOffRamps(BOOL chain) {
  CaptureGainProcessor *gated = Make(chain), *plain = Make(chain);
  [gated setInputGate:YES thresholdDb:-40.0f];
  FakeBuffer *g = [FakeBuffer new], *r = [FakeBuffer new];
  for (int n = 0; n < 20; n++) {
    Tone(g, -60.0f, n);
    Tone(r, -60.0f, n);
    [gated audioProcessingProcess:(id)g];
    [plain audioProcessingProcess:(id)r];
  }
  [gated setInputGate:NO thresholdDb:-40.0f];
  const int ramp = kRate * 5 / 1000;
  Tone(g, -20.0f, 20);
  Tone(r, -20.0f, 20);
  [gated audioProcessingProcess:(id)g];
  [plain audioProcessingProcess:(id)r];
  Expect([gated inputGateOpen], "a gate switched off reports shut");
  Expect([gated inputGateLevelDb] <= -100.0f,
         "a gate switched off keeps reporting a level");
  double headG = 0.0, headR = 0.0;
  BOOL neverLouder = YES, wholeAfter = YES;
  for (int i = 0; i < kFrame; i++) {
    if (fabsf(g->samples[i]) > fabsf(r->samples[i])) neverLouder = NO;
    if (i < ramp / 2) {
      headG += fabsf(g->samples[i]);
      headR += fabsf(r->samples[i]);
    }
    if (i > ramp && g->samples[i] != r->samples[i]) wholeAfter = NO;
  }
  Expect(headG < headR * 0.5, "switching off jumped straight to full sound");
  Expect(neverLouder, "the switch-off ramp overshoots");
  Expect(wholeAfter, "the switch-off ramp outlasted itself");
  for (int n = 21; n < 40; n++) {
    Tone(g, n % 2 ? -20.0f : -60.0f, n);
    Tone(r, n % 2 ? -20.0f : -60.0f, n);
    [gated audioProcessingProcess:(id)g];
    [plain audioProcessingProcess:(id)r];
    Expect(Same(g, r), "a gate switched off still changes the audio");
  }
}

// Switched on mid-stream over a quiet mic: the sound fades out, never cut
// to silence in one sample.
static void SwitchOnFades(BOOL chain) {
  CaptureGainProcessor *gated = Make(chain), *plain = Make(chain);
  FakeBuffer *g = [FakeBuffer new], *r = [FakeBuffer new];
  for (int n = 0; n < 20; n++) {
    Tone(g, -20.0f, n);
    Tone(r, -20.0f, n);
    [gated audioProcessingProcess:(id)g];
    [plain audioProcessingProcess:(id)r];
  }
  [gated setInputGate:YES thresholdDb:-40.0f];
  for (int n = 20; n < 26; n++) {
    Tone(g, -50.0f, n);
    Tone(r, -50.0f, n);
    [gated audioProcessingProcess:(id)g];
    [plain audioProcessingProcess:(id)r];
    if (n == 20) {
      double headG = 0.0, headR = 0.0;
      for (int i = 0; i < kFrame / 10; i++) {
        headG += fabsf(g->samples[i]);
        headR += fabsf(r->samples[i]);
      }
      Expect(headG > headR * 0.9, "switching on cut the sound in one step");
    }
    if (n >= 23) Expect(Silent(g), "switched on over quiet, the gate never closed");
  }
}

// No voice handle: every frame leaves exactly as it came, gate off.
static void NoHandleIsPassthrough(void) {
  CaptureGainProcessor *p = Make(NO);
  FakeBuffer *a = [FakeBuffer new], *b = [FakeBuffer new];
  for (int n = 0; n < 50; n++) {
    Tone(a, (n / 5) % 2 == 0 ? -20.0f : -55.0f, n);
    Tone(b, (n / 5) % 2 == 0 ? -20.0f : -55.0f, n);
    [p audioProcessingProcess:(id)a];
    Expect(Same(a, b), "a frame without a voice handle was changed");
  }
}

int main(void) {
  @autoreleasepool {
    NoHandleIsPassthrough();
    for (int e = 0; e < 2; e++) {
      OffIsUntouched(e == 1);
      QuietIsSilence(e == 1);
      WordPassesWhole(e == 1);
      LateOnsetOpens(e == 1);
      SwitchOffRamps(e == 1);
      SwitchOnFades(e == 1);
    }
  }
  if (gFailures != 0) {
    fprintf(stderr, "input-gate-darwin: %d check(s) failed\n", gFailures);
    return 1;
  }
  printf("input-gate-darwin: ok\n");
  return 0;
}
