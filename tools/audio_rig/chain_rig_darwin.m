// Offline chain rig (tmp6 rig A, darwin port): runs a WAV through the REAL
// CaptureGainProcessor in 10 ms frames, as the app would see it after APM,
// and writes the result plus a per-frame CSV (input level, VAD).
// The denoiser resolves hollow_core's hollow_dfn_* symbols with dlsym, so the
// build links the hollow_core framework with -export_dynamic (build.sh).
#import <AudioToolbox/AudioToolbox.h>
#import <Foundation/Foundation.h>
#import <stdio.h>
#import <stdlib.h>
#import <string.h>
#import <unistd.h>

#import "CaptureGainProcessor.h"

enum { kRate = 48000, kFrame = 480 };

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

static AudioStreamBasicDescription MonoFloat(void) {
  AudioStreamBasicDescription f = {0};
  f.mSampleRate = kRate;
  f.mFormatID = kAudioFormatLinearPCM;
  f.mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked;
  f.mChannelsPerFrame = 1;
  f.mBitsPerChannel = 32;
  f.mBytesPerFrame = 4;
  f.mFramesPerPacket = 1;
  f.mBytesPerPacket = 4;
  return f;
}

// Reads channel 0 of any WAV, converted to 48 kHz float mono.
static float *ReadWav(const char *path, long *outFrames) {
  ExtAudioFileRef f = NULL;
  CFURLRef url = CFURLCreateFromFileSystemRepresentation(
      NULL, (const UInt8 *)path, (CFIndex)strlen(path), false);
  if (ExtAudioFileOpenURL(url, &f) != noErr) return NULL;
  CFRelease(url);
  AudioStreamBasicDescription file;
  UInt32 sz = sizeof(file);
  ExtAudioFileGetProperty(f, kExtAudioFileProperty_FileDataFormat, &sz, &file);
  if (file.mChannelsPerFrame != 1) {
    fprintf(stderr, "note: %u channels in, using the mixdown the converter makes\n",
            (unsigned)file.mChannelsPerFrame);
  }
  AudioStreamBasicDescription client = MonoFloat();
  ExtAudioFileSetProperty(f, kExtAudioFileProperty_ClientDataFormat,
                          sizeof(client), &client);
  long cap = 48000 * 60, n = 0;
  float *buf = malloc(sizeof(float) * cap);
  for (;;) {
    if (n + 4096 > cap) {
      cap *= 2;
      buf = realloc(buf, sizeof(float) * cap);
    }
    AudioBufferList bl;
    bl.mNumberBuffers = 1;
    bl.mBuffers[0].mNumberChannels = 1;
    bl.mBuffers[0].mDataByteSize = 4096 * 4;
    bl.mBuffers[0].mData = buf + n;
    UInt32 frames = 4096;
    if (ExtAudioFileRead(f, &frames, &bl) != noErr || frames == 0) break;
    n += frames;
  }
  ExtAudioFileDispose(f);
  *outFrames = n;
  return buf;
}

static BOOL WriteWav(const char *path, const float *x, long n) {
  CFURLRef url = CFURLCreateFromFileSystemRepresentation(
      NULL, (const UInt8 *)path, (CFIndex)strlen(path), false);
  AudioStreamBasicDescription fmt = MonoFloat();
  ExtAudioFileRef f = NULL;
  OSStatus st = ExtAudioFileCreateWithURL(url, kAudioFileWAVEType, &fmt, NULL,
                                          kAudioFileFlags_EraseFile, &f);
  CFRelease(url);
  if (st != noErr) return NO;
  AudioBufferList bl;
  bl.mNumberBuffers = 1;
  bl.mBuffers[0].mNumberChannels = 1;
  bl.mBuffers[0].mDataByteSize = (UInt32)(n * 4);
  bl.mBuffers[0].mData = (void *)x;
  st = ExtAudioFileWrite(f, (UInt32)n, &bl);
  ExtAudioFileDispose(f);
  return st == noErr;
}

static void Usage(void) {
  fprintf(stderr,
          "usage: chain_rig in.wav out.wav [--ns 0|1] [--engine 0|1]\n"
          "  [--enhance 0|1] [--dynamic 0|1] [--gain G] [--makeup DB]\n"
          "  [--gate DB] [--csv out.csv]\n"
          "defaults = the app's: ns 1 (RNNoise), enhance 1, dynamic 1,\n"
          "gain 1.0 (\"50%%\"), makeup 3.6 dB (strength 30%%), gate off\n");
}

int main(int argc, const char **argv) {
  @autoreleasepool {
    if (argc < 3) {
      Usage();
      return 2;
    }
    int ns = 1, engine = 0, enhance = 1, dynamic = 1, gateOn = 0;
    float gain = 1.0f, makeup = 3.6f, gateDb = -50.0f;
    const char *csvPath = NULL;
    for (int i = 3; i < argc; i += 2) {
      if (i + 1 >= argc) {
        Usage();
        return 2;
      }
      const char *k = argv[i], *v = argv[i + 1];
      if (!strcmp(k, "--ns")) ns = atoi(v);
      else if (!strcmp(k, "--engine")) engine = atoi(v);
      else if (!strcmp(k, "--enhance")) enhance = atoi(v);
      else if (!strcmp(k, "--dynamic")) dynamic = atoi(v);
      else if (!strcmp(k, "--gain")) gain = (float)atof(v);
      else if (!strcmp(k, "--makeup")) makeup = (float)atof(v);
      else if (!strcmp(k, "--gate")) { gateOn = 1; gateDb = (float)atof(v); }
      else if (!strcmp(k, "--csv")) csvPath = v;
      else { Usage(); return 2; }
    }
    long n = 0;
    float *x = ReadWav(argv[1], &n);
    if (x == NULL || n < kFrame) {
      fprintf(stderr, "cannot read %s\n", argv[1]);
      return 1;
    }

    CaptureGainProcessor *p = [[CaptureGainProcessor alloc] init];
    [p setGain:gain];
    [p setEnhance:enhance];
    [p setEnhanceMakeup:makeup];
    [p setEnhanceDynamic:dynamic];
    [p setInputGate:gateOn thresholdDb:gateDb];
    [p audioProcessingInitializeWithSampleRate:kRate channels:1];
    if (ns) {
      [p setNoiseSuppressAi:YES engine:engine attenLimDb:100.0f postFilterBeta:0.0f];
      // The engine is created in the background; the app passes frames
      // through until then, the rig waits so frame 0 is denoised.
      FakeBuffer *warm = [FakeBuffer new];
      for (int t = 0; t < 1000; t++) {
        NSDictionary *s = [p noiseSuppressAiStatus];
        if ([s[@"ready"] boolValue] || [s[@"bailed"] boolValue]) break;
        memset(warm->samples, 0, sizeof(warm->samples));
        usleep(10000);
      }
      NSDictionary *s = [p noiseSuppressAiStatus];
      if (![s[@"ready"] boolValue]) {
        fprintf(stderr, "denoiser not ready: %s\n", [[s description] UTF8String]);
        return 1;
      }
    }

    FILE *csv = csvPath ? fopen(csvPath, "w") : NULL;
    if (csv) fprintf(csv, "t_s,level_db,vad\n");
    FakeBuffer *b = [FakeBuffer new];
    const long frames = n / kFrame;
    float *y = calloc((size_t)(frames * kFrame), sizeof(float));
    for (long fi = 0; fi < frames; fi++) {
      for (int i = 0; i < kFrame; i++) b->samples[i] = x[fi * kFrame + i] * 32768.0f;
      [p audioProcessingProcess:(id)b];
      for (int i = 0; i < kFrame; i++) y[fi * kFrame + i] = b->samples[i] / 32768.0f;
      if (csv) {
        NSDictionary *lv = [p captureLevel];
        fprintf(csv, "%.2f,%.2f,%.3f\n", (double)fi * kFrame / kRate,
                [lv[@"levelDb"] doubleValue], [lv[@"vad"] doubleValue]);
      }
    }
    if (csv) fclose(csv);
    NSDictionary *s = [p noiseSuppressAiStatus];
    [p audioProcessingRelease];
    if (!WriteWav(argv[2], y, frames * kFrame)) {
      fprintf(stderr, "cannot write %s\n", argv[2]);
      return 1;
    }
    fprintf(stderr, "ok: %ld frames, ns=%d engine=%d enhance=%d dynamic=%d status=%s\n",
            frames, ns, engine, enhance, dynamic,
            [[[s description] stringByReplacingOccurrencesOfString:@"\n" withString:@" "] UTF8String]);
    free(x);
    free(y);
  }
  return 0;
}
