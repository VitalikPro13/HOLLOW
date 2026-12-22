// #176 for the voice chain handle, darwin port: a handle the processor
// replaces (the capture rate moved, so a new one is made at the new rate) is
// freed once the audio thread and every settings, mute or stats call left
// it, never under them; one handle stays alive; settings that land while a
// handle loads reach it. Built by
// packages/flutter_webrtc/linux/test/run_native_tests.sh voice-swap-darwin
// (ThreadSanitizer and AddressSanitizer) against the real CaptureGainProcessor
// and a fake voice ABI (the symbols the processor resolves with dlsym).
#import <Foundation/Foundation.h>
#import <stdatomic.h>
#import <stdlib.h>
#import <string.h>
#import <unistd.h>
#import "CaptureGainProcessor.h"

typedef struct {
  _Atomic(unsigned) magic;
  int rate;
  _Atomic(int) settings;
  _Atomic(int) muted;
} FakeVoice;

static const unsigned kAlive = 0xA11CEu;
static atomic_int gLive, gUsedAfterFree, gCreateDelayUs, gCreates, gFramesOk;
// Counts creates that have read their settings: a test waits on it to send
// newer settings while one is surely in flight.
static atomic_int gCreatesEntered;

static void Use(void *h) {
  if (atomic_load(&((FakeVoice *)h)->magic) != kAlive) {
    atomic_fetch_add(&gUsedAfterFree, 1);
  }
}

static int SettingsN(const char *json) {
  const char *p = json != NULL ? strstr(json, "\"n\":") : NULL;
  return p != NULL ? atoi(p + 4) : 0;
}

#define EXPORT __attribute__((visibility("default")))
EXPORT uint32_t hollow_voice_abi_version(void) { return 1; }
EXPORT void *hollow_voice_create(int32_t rate, const char *json) {
  atomic_fetch_add(&gCreatesEntered, 1);
  int d = atomic_load(&gCreateDelayUs);
  if (d) usleep(d);
  FakeVoice *v = calloc(1, sizeof(FakeVoice));
  atomic_store(&v->magic, kAlive);
  v->rate = rate;
  atomic_store(&v->settings, SettingsN(json));
  atomic_fetch_add(&gLive, 1);
  atomic_fetch_add(&gCreates, 1);
  return v;
}
EXPORT int32_t hollow_voice_set_settings(void *h, const char *json) {
  Use(h);
  atomic_store(&((FakeVoice *)h)->settings, SettingsN(json));
  usleep(100);  // linger: a retire that skipped the lock barrier frees here
  Use(h);
  return 0;
}
EXPORT int32_t hollow_voice_process(void *h, float *buf, int32_t len, int32_t rate) {
  Use(h);
  if (rate != ((FakeVoice *)h)->rate) return 4;
  usleep(200);  // linger inside the handle, as a real frame does
  Use(h);
  atomic_fetch_add(&gFramesOk, 1);
  return 0;
}
EXPORT void hollow_voice_set_muted(void *h, int32_t m) {
  Use(h);
  atomic_store(&((FakeVoice *)h)->muted, m);
}
EXPORT void hollow_voice_set_hold(void *h, int32_t m) { Use(h); }
EXPORT void hollow_voice_reset(void *h) { Use(h); }
EXPORT int32_t hollow_voice_stats(void *h, void *out) {
  Use(h);
  usleep(100);
  Use(h);
  return 1;
}
EXPORT void hollow_voice_free(void *h) {
  FakeVoice *v = h;
  atomic_store(&v->magic, 0);
  atomic_fetch_sub(&gLive, 1);
  free(v);
}

// What the processor reads of an RTCAudioBuffer, for the audio thread.
@interface FakeBuffer : NSObject {
 @public
  float samples[480];
  _Atomic(int) frames;
}
- (size_t)frames;
- (size_t)channels;
- (float *)rawBufferForChannel:(size_t)channel;
@end
@implementation FakeBuffer
- (size_t)frames { return (size_t)atomic_load(&frames); }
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
  Expect(![p createRunning], "the create ended");
}

static NSString *Json(int n) { return [NSString stringWithFormat:@"{\"n\":%d}", n]; }

int main(void) {
  @autoreleasepool {
    CaptureGainProcessor *p = [[CaptureGainProcessor alloc] init];
    [p audioProcessingInitializeWithSampleRate:48000 channels:1];
    static atomic_bool stop;
    FakeBuffer *buf = [FakeBuffer new];
    NSThread *audio = [[NSThread alloc] initWithBlock:^{
      int n = 0;
      while (!atomic_load(&stop)) {
        const int rate = (n / 40) % 2 == 0 ? 48000 : 16000;
        if (n % 40 == 0) {
          [p audioProcessingInitializeWithSampleRate:rate channels:1];
        }
        atomic_store(&buf->frames, rate / 100);
        for (int i = 0; i < 480; i++) buf->samples[i] = 1000.0f;
        [p audioProcessingProcess:(id)buf];
        n++;
      }
    }];
    [audio start];

    int lastN = 0;
    const double until = [NSDate timeIntervalSinceReferenceDate] + 4.0;
    while ([NSDate timeIntervalSinceReferenceDate] < until) {
      lastN++;
      Expect([p setVoiceChain:Json(lastN)], "settings parsed");
      [p setMuted:lastN % 3 == 0];
      [p setServoHold:lastN % 5 == 0];
      (void)[p captureLevel];
      usleep(300 + (lastN * 37) % 500);
    }
    atomic_store(&stop, true);
    while (![audio isFinished]) usleep(1000);
    WaitCreates(p);
    printf("darwin created %d, retired %d, live %d, used after free %d, frames %d\n",
           atomic_load(&gCreates), [p retiredVoiceHandles], atomic_load(&gLive),
           atomic_load(&gUsedAfterFree), atomic_load(&gFramesOk));
    Expect(atomic_load(&gCreates) > 2, "rate moves made new handles");
    Expect(atomic_load(&gUsedAfterFree) == 0, "nothing used a freed handle");
    Expect(atomic_load(&gLive) == 1, "one handle alive after the swaps");
    Expect([p retiredVoiceHandles] == atomic_load(&gCreates) - 1,
           "every replaced handle freed");
    Expect(atomic_load(&gFramesOk) > 0, "frames ran through the handles");
    FakeVoice *live = [p publishVoiceHandle:NULL rate:0];
    Expect(live != NULL && atomic_load(&live->settings) == lastN,
           "the live handle has the newest settings");
    Expect(live != NULL && atomic_load(&live->muted) == (lastN % 3 == 0),
           "the live handle has the mute flag");

    // Settings sent while a handle loads reach that handle.
    hollow_voice_free(live);
    atomic_store(&gCreateDelayUs, 20000);
    const int entered = atomic_load(&gCreatesEntered);
    [p setVoiceChain:Json(1000)];
    Expect([p createRunning], "a create runs");
    while (atomic_load(&gCreatesEntered) == entered) usleep(100);
    [p setVoiceChain:Json(1001)];
    WaitCreates(p);
    atomic_store(&gCreateDelayUs, 0);
    FakeVoice *after = [p publishVoiceHandle:NULL rate:0];
    Expect(after != NULL && atomic_load(&after->settings) == 1001,
           "settings sent during the create reach the new handle");
    (void)[p publishVoiceHandle:after rate:after->rate];
    p = nil;  // -dealloc frees the live handle
  }
  printf("darwin live handles after dealloc %d\n", atomic_load(&gLive));
  Expect(atomic_load(&gLive) == 0, "dealloc freed the handle");
  if (gFailures != 0) return 1;
  printf("voice-swap-darwin: ok\n");
  return 0;
}
