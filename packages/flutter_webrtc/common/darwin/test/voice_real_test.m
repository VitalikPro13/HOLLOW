// The darwin capture processor against hollow_core's REAL voice chain
// (linked in, so the processor's dlsym(RTLD_DEFAULT) finds it as it does in
// the app): settings create a handle, frames run through it and change, the
// readout names a running engine, its frames and delay, and a stereo frame's
// second channel takes the processed first. Built by
// packages/flutter_webrtc/linux/test/run_native_tests.sh voice-real-darwin
// with HOLLOW_CORE_LIB=<libhollow_core.dylib>.
#import <Foundation/Foundation.h>
#import <math.h>
#import <string.h>
#import <unistd.h>
#import "CaptureGainProcessor.h"

@interface FakeBuffer : NSObject {
 @public
  float samples[2][480];
  size_t channelCount;
}
- (size_t)frames;
- (size_t)channels;
- (float *)rawBufferForChannel:(size_t)channel;
@end
@implementation FakeBuffer
- (size_t)frames { return 480; }
- (size_t)channels { return channelCount; }
- (float *)rawBufferForChannel:(size_t)channel { return samples[channel]; }
@end

static int gFailures = 0;
static void Expect(BOOL ok, const char *what) {
  if (!ok) {
    fprintf(stderr, "FAIL: %s\n", what);
    gFailures++;
  }
}

int main(void) {
  @autoreleasepool {
    CaptureGainProcessor *p = [[CaptureGainProcessor alloc] init];
    [p audioProcessingInitializeWithSampleRate:48000 channels:1];
    Expect([p setVoiceChain:@"{}"], "default settings accepted");
    for (int w = 0; w < 5000 && [p createRunning]; w++) usleep(1000);
    NSDictionary *voice = [p captureLevel][@"voice"];
    Expect([voice[@"state"] isEqualToString:@"ready"], "a handle is ready");
    FakeBuffer *b = [FakeBuffer new];
    b->channelCount = 1;
    uint32_t seed = 7;
    BOOL changed = NO;
    for (int n = 0; n < 300; n++) {
      float in[480];
      for (int k = 0; k < 480; k++) {
        seed = seed * 1664525u + 1013904223u;
        const float noise = ((float)(seed >> 8) / 16777216.0f - 0.5f) * 2000.0f;
        in[k] = b->samples[0][k] =
            6000.0f * sinf(0.0575f * (float)(n * 480 + k)) + noise;
      }
      [p audioProcessingProcess:(id)b];
      if (memcmp(in, b->samples[0], sizeof(in)) != 0) changed = YES;
    }
    Expect(changed, "the chain changed the audio");
    b->channelCount = 2;
    for (int k = 0; k < 480; k++) {
      b->samples[0][k] = 3000.0f * sinf(0.03f * (float)k);
      b->samples[1][k] = 0.0f;
    }
    [p audioProcessingProcess:(id)b];
    Expect(memcmp(b->samples[0], b->samples[1], sizeof(b->samples[0])) == 0,
           "the second channel carries the processed first");
    NSDictionary *level = [p captureLevel];
    voice = level[@"voice"];
    printf("real darwin: %s\n", voice.description.UTF8String);
    Expect([voice[@"frames"] unsignedLongLongValue] == 301, "every frame reached Rust");
    Expect([voice[@"engine"] isEqualToString:@"dpdfnet"] ||
               [voice[@"engine"] isEqualToString:@"rnnoise"],
           "a noise suppressor runs");
    Expect([voice[@"delayMs"] doubleValue] > 0.0, "the chain reports its delay");
    Expect([voice[@"rc"] intValue] == 0, "rc 0");
  }
  if (gFailures != 0) return 1;
  printf("voice-real-darwin: ok\n");
  return 0;
}
