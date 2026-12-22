// The darwin capture processor against hollow_core's REAL voice chain
// (linked in, so the processor's dlsym(RTLD_DEFAULT) finds it as it does in
// the app): settings create a handle, frames run through it and change, the
// readout names a running engine, its frames and delay, and a stereo frame's
// second channel takes the processed first; and the mic test's offline render
// (renderVoiceWav) turns a generated take into a different one of the same rate
// and length, differently for other settings. Built by
// packages/flutter_webrtc/linux/test/run_native_tests.sh voice-real-darwin
// with HOLLOW_CORE_LIB=<libhollow_core.dylib>.
#import <Foundation/Foundation.h>
#import <math.h>
#import <string.h>
#import <unistd.h>
#import "CaptureGainProcessor.h"
#import "take_wav.h"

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

// Two seconds of a buzzy tone in noise, off the 10 ms grid at the end.
static void RenderTake(void) {
  enum { kCount = 96000 + 123 };
  static int16_t pcm[kCount];
  uint32_t seed = 7;
  for (int i = 0; i < kCount; i++) {
    seed = seed * 1664525u + 1013904223u;
    const float noise = ((float)(seed >> 8) / 16777216.0f - 0.5f) * 1500.0f;
    const float t = (float)i / 48000.0f;
    pcm[i] = (int16_t)(noise + 3000.0f * sinf(1100.0f * t) + 2000.0f * sinf(3300.0f * t));
  }
  NSString *in = TakePath(@"real_in"), *out = TakePath(@"real_out");
  NSData *raw = TakeBytes(pcm, kCount, 48000);
  [raw writeToFile:in atomically:NO];
  NSString *why = [CaptureGainProcessor renderVoiceWav:in to:out settings:@"{}" inputGate:NO thresholdDb:-50];
  if (why != nil) fprintf(stderr, "render: %s\n", why.UTF8String);
  Expect(why == nil, "the real chain renders a take");
  NSData *done = TakeSamples(out, 48000);
  Expect(done.length == 96000 * 2, "same rate, every whole 10 ms of it");
  Expect(done != nil && ![done isEqual:[NSData dataWithBytes:pcm length:96000 * 2]], "and the audio changed");
  Expect([[NSData dataWithContentsOfFile:in] isEqual:raw], "the raw take is left alone");
  double sumsq = 0;
  const int16_t *x = done.bytes;
  for (NSUInteger i = 0; i < done.length / 2; i++) sumsq += (double)x[i] * x[i];
  Expect(sumsq > 0, "it is not silence");
  why = [CaptureGainProcessor renderVoiceWav:in to:out
                                    settings:@"{\"ns\":{\"on\":false},\"leveler\":{\"on\":false}}"
                                   inputGate:NO thresholdDb:-50];
  Expect(why == nil && ![TakeSamples(out, 48000) isEqual:done], "other settings sound different");
  [NSFileManager.defaultManager removeItemAtPath:in error:nil];
  [NSFileManager.defaultManager removeItemAtPath:out error:nil];
}

int main(void) {
  @autoreleasepool {
    RenderTake();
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
