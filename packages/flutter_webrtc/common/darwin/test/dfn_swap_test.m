// #176, darwin port: swapping AI noise suppression engines (RNNoise <-> DFN3)
// leaves ONE engine alive (every swap used to leak the old one), never frees
// one under a frame the audio thread is still running through it, and an
// engine Dart asks for while another loads starts with its own parameters.
// Built by packages/flutter_webrtc/linux/test/run_native_tests.sh
// dfn-swap-darwin (AddressSanitizer) against the real CaptureGainProcessor
// and a fake engine ABI (the symbols the processor resolves with dlsym).
#import <Foundation/Foundation.h>
#import <stdatomic.h>
#import "CaptureGainProcessor.h"

typedef struct {
  _Atomic(unsigned) magic;
  _Atomic(float) atten;
  int kind;
} FakeEngine;

static const unsigned kAlive = 0xA11CEu;
static atomic_int gLive, gUsedAfterFree, gCreateDelayUs, gCreates;
static FakeEngine *_Atomic gLastCreated;

__attribute__((visibility("default"))) uint32_t hollow_dfn_abi_version(void) { return 3; }
__attribute__((visibility("default"))) void *hollow_dfn_create_engine(int32_t e) {
  int d = atomic_load(&gCreateDelayUs);
  if (d) usleep(d);
  FakeEngine *f = calloc(1, sizeof(FakeEngine));
  atomic_store(&f->magic, kAlive);
  f->kind = e;
  atomic_fetch_add(&gLive, 1);
  atomic_fetch_add(&gCreates, 1);
  atomic_store(&gLastCreated, f);
  return f;
}
__attribute__((visibility("default"))) void hollow_dfn_free(void *h) {
  FakeEngine *f = h;
  atomic_store(&f->magic, 0);
  atomic_fetch_sub(&gLive, 1);
  free(f);
}
static void Use(void *h) {
  if (atomic_load(&((FakeEngine *)h)->magic) != kAlive) atomic_fetch_add(&gUsedAfterFree, 1);
}
__attribute__((visibility("default"))) int32_t hollow_dfn_process_ex(void *h, float *b, int32_t l, int32_t n, int32_t r, int32_t c) {
  Use(h);
  usleep(200);  // linger inside the engine, as a real denoise does
  Use(h);
  return 0;
}
__attribute__((visibility("default"))) float hollow_dfn_last_vad(void *h) { Use(h); return -1; }
__attribute__((visibility("default"))) void hollow_dfn_set_atten_lim(void *h, float v) {
  Use(h);
  atomic_store(&((FakeEngine *)h)->atten, v);
}
__attribute__((visibility("default"))) void hollow_dfn_set_post_filter_beta(void *h, float v) { Use(h); }

// What the processor reads of an RTCAudioBuffer, for the audio thread.
@interface FakeBuffer : NSObject {
 @public
  float samples[480];
}
- (size_t)frames;
- (size_t)channels;
- (float *)rawBufferForChannel:(size_t)channel;
@end
@implementation FakeBuffer
- (size_t)frames { return 480; }
- (size_t)channels { return 1; }
- (float *)rawBufferForChannel:(size_t)channel { return samples; }
@end

static int Engine(CaptureGainProcessor *p) {
  return [[p noiseSuppressAiStatus][@"engine"] intValue];
}

static void WaitFor(CaptureGainProcessor *p, int engine) {
  for (int w = 0; w < 400 && Engine(p) != engine; w++) usleep(2000);
}

int main(void) {
  int ok = 0;
  @autoreleasepool {
    CaptureGainProcessor *p = [[CaptureGainProcessor alloc] init];
    [p audioProcessingInitializeWithSampleRate:48000 channels:1];
    static atomic_bool stop;
    FakeBuffer *buf = [FakeBuffer new];
    NSThread *audio = [[NSThread alloc] initWithBlock:^{
      while (!atomic_load(&stop)) {
        for (int i = 0; i < 480; i++) buf->samples[i] = 0.1f;
        [p audioProcessingProcess:(id)buf];
      }
    }];
    [audio start];

    // Spaced swaps, each landing while a frame is inside an engine.
    for (int i = 0; i < 200; i++) {
      [p setNoiseSuppressAi:YES engine:(i % 2) attenLimDb:100 postFilterBeta:0];
      WaitFor(p, i % 2);
      usleep(150 + (i * 37) % 200);
    }

    // Another engine asked for, with its own parameters, while one loads.
    usleep(100000);  // the last swap's create has ended
    const int creates = atomic_load(&gCreates);
    atomic_store(&gCreateDelayUs, 20000);
    const int first = 1 - Engine(p);
    [p setNoiseSuppressAi:YES engine:first attenLimDb:10 postFilterBeta:0];
    usleep(2000);
    [p setNoiseSuppressAi:YES engine:1 - first attenLimDb:40 postFilterBeta:0];
    usleep(200000);
    atomic_store(&gCreateDelayUs, 0);
    WaitFor(p, 1 - first);

    atomic_store(&stop, true);
    while (![audio isFinished]) usleep(1000);
    const int live = atomic_load(&gLive);
    const int uaf = atomic_load(&gUsedAfterFree);
    FakeEngine *last = atomic_load(&gLastCreated);
    printf("darwin live engines %d, used after free %d, last engine %d atten %.0f "
           "(wanted %d atten 40)\n",
           live, uaf, last->kind, (double)atomic_load(&last->atten), 1 - first);
    ok = live == 1 && uaf == 0 && Engine(p) == 1 - first &&
         atomic_load(&gCreates) == creates + 2 &&
         last->kind == 1 - first && atomic_load(&last->atten) == 40.0f;
    p = nil;  // -dealloc frees the last engine
  }
  printf("darwin live engines after dealloc %d\n", atomic_load(&gLive));
  return ok && atomic_load(&gLive) == 0 ? 0 : 1;
}
