// The darwin port's glue rules around the voice handle (review of v2-glue,
// Dec 13), read through captureLevel as the app reads them: a frame Rust never
// saw is reported (rc 4, counted), a frame runs at its own 10 ms rate, a
// refused settings JSON never becomes the next create's, a failed create is
// not retried by every level poll, and a panic latch belongs to the handle
// that panicked. Built by run_native_tests.sh voice-glue-darwin (ASan) against
// the real CaptureGainProcessor and a fake voice ABI.
#import <Foundation/Foundation.h>
#import <stdatomic.h>
#import <stdlib.h>
#import <string.h>
#import <unistd.h>
#import "CaptureGainProcessor.h"
#import "take_wav.h"

typedef struct {
  int rate;
  _Atomic(int) lastRate;
  _Atomic(uint64_t) frames;
} FakeVoice;

static atomic_int gCreates, gFailedCreates;
static atomic_bool gCreateFails, gPanic;
static void *_Atomic gPublishMidFrame;
static CaptureGainProcessor *gProc;

static BOOL Bad(const char *j) { return j != NULL && strstr(j, "\"bad\"") != NULL; }

#define EXPORT __attribute__((visibility("default")))
EXPORT uint32_t hollow_voice_abi_version(void) { return 1; }
EXPORT void *hollow_voice_create(int32_t rate, const char *json) {
  atomic_fetch_add(&gCreates, 1);
  if (atomic_load(&gCreateFails) || Bad(json)) {
    atomic_fetch_add(&gFailedCreates, 1);
    return NULL;
  }
  FakeVoice *v = calloc(1, sizeof(FakeVoice));
  v->rate = rate;
  return v;
}
EXPORT int32_t hollow_voice_set_settings(void *h, const char *json) {
  return Bad(json) ? 1 : 0;
}
// The real chain's contract: any supported rate on any handle, len = rate/100.
EXPORT int32_t hollow_voice_process(void *h, float *buf, int32_t len, int32_t rate) {
  void *next = atomic_exchange(&gPublishMidFrame, NULL);
  if (next != NULL) {
    (void)[gProc publishVoiceHandle:next rate:rate];
    return 3;
  }
  if (atomic_load(&gPanic)) return 3;
  if (len != rate / 100) return 1;
  FakeVoice *v = h;
  atomic_store(&v->lastRate, rate);
  atomic_fetch_add(&v->frames, 1);
  return 0;
}
EXPORT void hollow_voice_set_muted(void *h, int32_t m) {}
EXPORT void hollow_voice_set_hold(void *h, int32_t m) {}
EXPORT void hollow_voice_reset(void *h) {}
typedef struct {
  uint32_t size;
  int32_t engine, fallback;
  float f[11];
  uint64_t frames;
} Stats;
EXPORT int32_t hollow_voice_stats(void *h, Stats *out) {
  out->engine = 1;
  out->frames = atomic_load(&((FakeVoice *)h)->frames);
  return 0;
}
EXPORT void hollow_voice_free(void *h) { free(h); }

@interface FakeBuffer : NSObject {
 @public
  float samples[480];
  int frames;
}
- (size_t)frames;
- (size_t)channels;
- (float *)rawBufferForChannel:(size_t)channel;
@end
@implementation FakeBuffer
- (size_t)frames { return (size_t)frames; }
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

static void WaitCreates(CaptureGainProcessor *p) {
  for (int w = 0; w < 5000 && [p createRunning]; w++) usleep(1000);
}

static void Feed(CaptureGainProcessor *p, int len, int n) {
  FakeBuffer *b = [FakeBuffer new];
  b->frames = len;
  for (int k = 0; k < n; k++) {
    for (int i = 0; i < 480; i++) b->samples[i] = 1000.0f;
    [p audioProcessingProcess:(id)b];
  }
}

static NSDictionary *Voice(CaptureGainProcessor *p) { return [p captureLevel][@"voice"]; }

static CaptureGainProcessor *Ready(void) {
  CaptureGainProcessor *p = [[CaptureGainProcessor alloc] init];
  [p audioProcessingInitializeWithSampleRate:48000 channels:1];
  Expect([p setVoiceChain:@"{}"], "settings accepted");
  WaitCreates(p);
  Expect([Voice(p)[@"state"] isEqual:@"ready"], "ready");
  return p;
}

int main(int argc, char **argv) {
  const char *only = argc > 1 ? argv[1] : NULL;
  @autoreleasepool {
    if (only == NULL || strcmp(only, "shape") == 0) {
      CaptureGainProcessor *early = [[CaptureGainProcessor alloc] init];
      [early audioProcessingInitializeWithSampleRate:48000 channels:1];
      Feed(early, 480, 5);
      Expect([Voice(early)[@"raw"] intValue] == 5, "frames with no handle yet are counted raw");
      CaptureGainProcessor *p = Ready();
      FakeVoice *v = [p publishVoiceHandle:NULL rate:0];
      (void)[p publishVoiceHandle:v rate:48000];
      Feed(p, 160, 50);
      NSDictionary *m = Voice(p);
      Expect([m[@"rc"] intValue] == 0, "a 10 ms frame at 16 kHz runs");
      Expect([m[@"raw"] intValue] == 0, "frames through the handle are not raw");
      Expect(atomic_load(&v->frames) == 50, "every 16 kHz frame reached Rust");
      Expect(atomic_load(&v->lastRate) == 16000, "at the frame's own rate");
      Feed(p, 7, 3);
      m = Voice(p);
      Expect([m[@"rc"] intValue] == 4, "an unknown shape reads rc 4");
      Expect([m[@"skipped"] intValue] == 3, "each skipped frame counted");
      Expect([m[@"seen"] intValue] == 53, "frames the handle was offered");
      Expect(atomic_load(&v->frames) == 50, "the skipped frames never reached Rust");
      [p audioProcessingInitializeWithSampleRate:48000 channels:1];
      Feed(p, 480, 2);
      m = Voice(p);
      Expect([m[@"rc"] intValue] == 0, "a new stream clears the rc");
      Expect([m[@"seen"] intValue] == 2, "offered frames count from the restart");
      printf("  shape: done\n");
    }
    if (only == NULL || strcmp(only, "json") == 0) {
      atomic_store(&gCreates, 0);
      atomic_store(&gFailedCreates, 0);
      CaptureGainProcessor *p = Ready();
      Expect(![p setVoiceChain:@"{\"bad\""], "a refused JSON returns false");
      WaitCreates(p);
      [p audioProcessingInitializeWithSampleRate:16000 channels:1];
      for (int i = 0; i < 25; i++) {
        (void)[p captureLevel];
        WaitCreates(p);
      }
      Expect(atomic_load(&gFailedCreates) == 0, "the refused JSON never fed a create");
      Expect(atomic_load(&gCreates) == 2, "one create, then one for the moved rate");
      printf("  json: done\n");
    }
    if (only == NULL || strcmp(only, "latch") == 0) {
      atomic_store(&gCreates, 0);
      CaptureGainProcessor *p = Ready();
      atomic_store(&gCreateFails, true);
      [p audioProcessingInitializeWithSampleRate:16000 channels:1];
      for (int i = 0; i < 25; i++) {
        (void)[p captureLevel];
        WaitCreates(p);
      }
      Expect(atomic_load(&gCreates) == 2, "a failed rate-move create is not retried per poll");
      Expect([Voice(p)[@"state"] isEqual:@"ready"], "the old handle keeps running");
      atomic_store(&gCreateFails, false);
      [p setVoiceChain:@"{}"];
      WaitCreates(p);
      Expect(atomic_load(&gCreates) == 3, "a capture start retries");
      printf("  latch: done\n");
    }
    if (only == NULL || strcmp(only, "bypass") == 0) {
      CaptureGainProcessor *p = Ready();
      gProc = p;
      FakeVoice *fresh = hollow_voice_create(48000, "{}");
      FakeVoice *old = [p publishVoiceHandle:NULL rate:0];
      (void)[p publishVoiceHandle:old rate:48000];
      atomic_store(&gPublishMidFrame, fresh);
      Feed(p, 480, 1);
      Expect([Voice(p)[@"state"] isEqual:@"ready"], "the new handle is not bypassed");
      Feed(p, 480, 4);
      Expect(atomic_load(&fresh->frames) == 4, "frames run through the new handle");
      hollow_voice_free(old);
      atomic_store(&gPanic, true);
      Feed(p, 480, 2);
      Expect([Voice(p)[@"state"] isEqual:@"bypassed"], "the panicked handle reads bypassed");
      atomic_store(&gPanic, false);
      Feed(p, 480, 2);
      Expect(atomic_load(&fresh->frames) == 4, "a bypassed handle is not called again");
      gProc = nil;
      printf("  bypass: done\n");
    }
    if (only == NULL || strcmp(only, "render") == 0) {
      // The mic test's offline render: a chain that could not run is a reason,
      // never the raw take written out as "processed".
      int16_t pcm[4800 + 100];
      for (int i = 0; i < 4900; i++) pcm[i] = (int16_t)(i % 2 ? 1000 : -1000);
      NSString *in = TakePath(@"glue_in"), *out = TakePath(@"glue_out");
      [TakeBytes(pcm, 4900, 48000) writeToFile:in atomically:NO];
      NSString * (^render)(NSString *, BOOL, float) = ^(NSString *json, BOOL gate, float db) {
        return [CaptureGainProcessor renderVoiceWav:in to:out settings:json inputGate:gate thresholdDb:db];
      };
      NSFileManager *fm = NSFileManager.defaultManager;
      atomic_store(&gCreates, 0);
      atomic_store(&gCreateFails, true);
      Expect(render(@"{}", NO, -50).length > 0, "a create that fails fails the render with a reason");
      Expect(![fm fileExistsAtPath:out], "and writes nothing");
      atomic_store(&gCreateFails, false);
      Expect(render(@"{}", NO, -50) == nil, "a working chain renders");
      Expect(TakeSamples(out, 48000).length == 4800 * 2, "whole frames only, at the take's rate");
      Expect([TakeSamples(out, 48000) isEqual:[NSData dataWithBytes:pcm length:4800 * 2]],
             "every sample comes back through a chain that changes nothing");
      Expect(render(@"{}", NO, -50) == nil && atomic_load(&gCreates) == 2, "the second render reuses the handle");
      Expect(render(@"{\"bad\"", NO, -50).length > 0, "settings Rust refuses fail the render");
      [fm removeItemAtPath:out error:nil];
      atomic_store(&gPanic, true);
      Expect(render(@"{}", NO, -50).length > 0, "a panic mid-render fails it");
      Expect(![fm fileExistsAtPath:out], "and writes nothing");
      atomic_store(&gPanic, false);
      Expect(render(@"{}", NO, -50) == nil && atomic_load(&gCreates) == 3, "the next render gets a fresh handle");
      Expect(render(@"{}", YES, -10) == nil, "the input gate renders too");
      NSData *gated = TakeSamples(out, 48000);
      Expect([gated isEqual:[NSMutableData dataWithLength:4800 * 2]], "a take under the threshold is silent");
      Expect(render(@"{}", YES, -60) == nil, "a lower threshold renders");
      Expect(![TakeSamples(out, 48000) isEqual:gated], "a take over it is not");
      [TakeBytes(pcm, 4900, 22050) writeToFile:in atomically:NO];
      Expect(render(@"{}", NO, -50).length > 0, "a rate the chain does not run is a reason");
      [[NSData dataWithBytes:pcm length:200] writeToFile:in atomically:NO];
      Expect(render(@"{}", NO, -50).length > 0, "so is a file that is no WAV");
      [fm removeItemAtPath:in error:nil];
      Expect(render(@"{}", NO, -50).length > 0, "and a missing one");
      [fm removeItemAtPath:out error:nil];
      printf("  render: done\n");
    }
  }
  if (gFailures != 0) return 1;
  printf("voice-glue-darwin: ok\n");
  return 0;
}
