// #171, macOS: a call recording's sound. The sound filter must be the
// system-wide tap family (replayd refuses a per-process tap on macOS 26, and
// the recording came out with no call audio at all), and the mixer must put
// the call's sound and our microphone into ONE audible track.
// Built by packages/flutter_webrtc/linux/test/run_native_tests.sh
// rec-audio-darwin (AddressSanitizer) against the real MacRecordingAudio.m.
// Needs no screen recording or microphone permission: it never starts a
// capture, and the SCK objects are made locally.
#import <AVFoundation/AVFoundation.h>
#import <Foundation/Foundation.h>
#import <AudioToolbox/AudioToolbox.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import "MacRecordingAudio.h"

static int gFailures = 0;
#define CHECK(cond, ...)                         \
  do {                                           \
    if (!(cond)) {                               \
      gFailures++;                               \
      printf("FAIL %s:%d ", __FILE__, __LINE__); \
      printf(__VA_ARGS__);                       \
      printf("\n");                              \
    }                                            \
  } while (0)

static const double kRate = 48000.0;

static CMTime HostSeconds(double s) {
  return CMTimeMakeWithSeconds(1000.0 + s, 1000000000);
}

/// A buffer shaped as SCK delivers system audio: float32, planar, stereo.
static CMSampleBufferRef SystemBuffer(const float *mono, int64_t frames, CMTime pts) {
  AudioStreamBasicDescription a = {0};
  a.mSampleRate = kRate;
  a.mFormatID = kAudioFormatLinearPCM;
  a.mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked |
                   kAudioFormatFlagIsNonInterleaved;
  a.mBytesPerPacket = 4;
  a.mFramesPerPacket = 1;
  a.mBytesPerFrame = 4;
  a.mChannelsPerFrame = 2;
  a.mBitsPerChannel = 32;
  CMAudioFormatDescriptionRef fmt = NULL;
  CMAudioFormatDescriptionCreate(NULL, &a, 0, NULL, 0, NULL, NULL, &fmt);
  CMSampleBufferRef sb = NULL;
  CMAudioSampleBufferCreateWithPacketDescriptions(NULL, NULL, false, NULL, NULL, fmt,
                                                  (CMItemCount)frames, pts, NULL, &sb);
  size_t ablSize = offsetof(AudioBufferList, mBuffers) + 2 * sizeof(AudioBuffer);
  AudioBufferList *abl = calloc(1, ablSize);
  abl->mNumberBuffers = 2;
  for (int c = 0; c < 2; c++) {
    abl->mBuffers[c].mNumberChannels = 1;
    abl->mBuffers[c].mDataByteSize = (UInt32)(frames * 4);
    abl->mBuffers[c].mData = (void *)mono;
  }
  OSStatus s = CMSampleBufferSetDataBufferFromAudioBufferList(sb, NULL, NULL, 0, abl);
  if (s != noErr) printf("system buffer: %d\n", (int)s);
  free(abl);
  CFRelease(fmt);
  return sb;
}

static float Sine(double hz, double amp, int64_t frame) {
  return (float)(amp * sin(2.0 * M_PI * hz * (double)frame / kRate));
}

/// A playout buffer exactly as AudioManager's adapter makes it: int16,
/// planar, mono, at the processing rate (32 kHz on macOS, rec-call-tap).
static AVAudioPCMBuffer *PlayoutBuffer(double hz, double amp, int64_t first, int frames,
                                       double rate) {
  AVAudioFormat *f = [[AVAudioFormat alloc] initWithCommonFormat:AVAudioPCMFormatInt16
                                                      sampleRate:rate
                                                        channels:1
                                                     interleaved:NO];
  AVAudioPCMBuffer *b = [[AVAudioPCMBuffer alloc] initWithPCMFormat:f
                                                      frameCapacity:(AVAudioFrameCount)frames];
  b.frameLength = (AVAudioFrameCount)frames;
  for (int i = 0; i < frames; i++) {
    b.int16ChannelData[0][i] =
        (int16_t)lrint(amp * 32767.0 * sin(2.0 * M_PI * hz * (double)(first + i) / rate));
  }
  return b;
}

/// What a run produced: the int16 stereo timeline and its chunk stamps.
@interface Capture : NSObject
@property(nonatomic) NSMutableData *pcm;
@property(nonatomic) int64_t gaps;
@property(nonatomic) CMTime firstPts;
@property(nonatomic) CMTime nextPts;
@end
@implementation Capture
@end

static Capture *NewCapture(void) {
  Capture *c = [Capture new];
  c.pcm = [NSMutableData data];
  c.firstPts = kCMTimeInvalid;
  c.nextPts = kCMTimeInvalid;
  return c;
}

static BOOL TakeChunk(Capture *c, CMSampleBufferRef sb) {
  CMTime pts = CMSampleBufferGetPresentationTimeStamp(sb);
  int64_t frames = (int64_t)CMSampleBufferGetNumSamples(sb);
  if (CMTIME_IS_INVALID(c.firstPts)) c.firstPts = pts;
  if (CMTIME_IS_VALID(c.nextPts) &&
      llabs((int64_t)llround(CMTimeGetSeconds(CMTimeSubtract(pts, c.nextPts)) * kRate)) > 0) {
    c.gaps++;
  }
  c.nextPts = CMTimeAdd(pts, CMTimeMake(frames, (int32_t)kRate));
  CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sb);
  size_t len = CMBlockBufferGetDataLength(block);
  NSMutableData *d = [NSMutableData dataWithLength:len];
  CMBlockBufferCopyDataBytes(block, 0, len, d.mutableBytes);
  [c.pcm appendData:d];
  return YES;
}

typedef struct {
  double sysHz, sysAmp;   // 0 amp = no system sound pushed
  double micHz, micAmp;   // 0 amp = no microphone pushed
  double micRate;
  double seconds;
} Scenario;

/// Drives the mixer on a simulated host clock: SCK buffers of 1024 frames and
/// mic buffers of 480 frames each arrive 20 ms after their stamp, the
/// writer ticks every 20 ms, and the stop flushes.
static Capture *Run(Scenario sc, MacRecordingAudioMixer **outMixer) {
  Capture *cap = NewCapture();
  MacRecordingAudioMixer *mixer =
      [[MacRecordingAudioMixer alloc] initWithLatency:CMTimeMake(100, 1000)
                                                 sink:^BOOL(CMSampleBufferRef sb) {
                                                   return TakeChunk(cap, sb);
                                                 }];
  [mixer startAt:HostSeconds(0)];
  const int64_t total = (int64_t)(sc.seconds * kRate);
  int64_t sysAt = 0, micAt = 0;
  float *buf = malloc(4096 * sizeof(float));
  for (int64_t tick = 0; tick * 480 <= total + 4800; tick++) {
    const double now = (double)(tick * 480) / kRate;
    while (sc.sysAmp > 0 && sysAt + 1024 <= total && (double)(sysAt + 1024) / kRate + 0.02 <= now) {
      for (int i = 0; i < 1024; i++) buf[i] = Sine(sc.sysHz, sc.sysAmp, sysAt + i);
      CMSampleBufferRef sb = SystemBuffer(buf, 1024, HostSeconds((double)sysAt / kRate));
      [mixer pushSystem:sb now:HostSeconds(now)];
      CFRelease(sb);
      sysAt += 1024;
    }
    // Our capture as WebRTC hands it on: 10 ms buffers, each 20 ms after
    // it was recorded, placed where it arrives.
    while (sc.micAmp > 0 && micAt + 480 <= total && (double)(micAt + 480) / kRate + 0.02 <= now) {
      [mixer pushMic:PlayoutBuffer(sc.micHz, sc.micAmp, micAt, 480, kRate) now:HostSeconds(now)];
      micAt += 480;
    }
    if (tick % 2 == 0 && now <= sc.seconds) [mixer writeUntil:HostSeconds(now)];
  }
  [mixer finishAt:HostSeconds(sc.seconds)];
  free(buf);
  if (outMixer) *outMixer = mixer;
  return cap;
}

static double Rms(const int16_t *pcm, int64_t from, int64_t to) {
  double acc = 0;
  for (int64_t i = from; i < to; i++) {
    double l = pcm[i * 2] / 32768.0, r = pcm[i * 2 + 1] / 32768.0;
    acc += (l * l + r * r) / 2;
  }
  return to > from ? sqrt(acc / (double)(to - from)) : 0;
}

static void TestSoundFilterIsSystemWide(void) {
  if (@available(macOS 13.0, *)) {
    SCDisplay *display = [SCDisplay alloc];
    [display setValue:@(CGMainDisplayID()) forKey:@"displayID"];
    SCContentFilter *f = [MacRecordingAudio soundFilterForDisplay:display];
    id filterType = nil, shareAll = nil;
    NSArray *exceptedWindows = nil, *excludedApps = nil;
    @try {
      filterType = [f valueForKey:@"filterType"];
      shareAll = [f valueForKey:@"shareAll"];
      exceptedWindows = [f valueForKey:@"excludedWindows"];
      excludedApps = [f valueForKey:@"excludedApplications"];
    } @catch (id e) {
      printf("skip: this macOS does not name filterType (%s)\n", [[e description] UTF8String]);
      return;
    }
    // 1 = a display share replayd taps system-wide (what the share-audio
    // capturer uses, and it hears); 2 (app list) and 3 (one window) tap
    // processes one by one, refused on macOS 26.
    CHECK([filterType integerValue] == 1, "sound filter type %ld, want the system-wide 1",
          (long)[filterType integerValue]);
    CHECK([shareAll boolValue], "sound filter must share the whole display (system tap)");
    // A filter that excepts windows taps nothing of their apps: the round-3
    // build excepted every window and recorded exact zeros.
    CHECK(exceptedWindows.count == 0, "no window excepted, got %lu",
          (unsigned long)exceptedWindows.count);
    CHECK(excludedApps.count == 0, "no app excluded, got %lu", (unsigned long)excludedApps.count);
  }
}

static void TestCallAndMicMixIntoOneTimeline(void) {
  Scenario sc = {.sysHz = 1000, .sysAmp = 0.25, .micHz = 440, .micAmp = 0.1,
                 .micRate = kRate, .seconds = 3};
  MacRecordingAudioMixer *mixer = nil;
  Capture *cap = Run(sc, &mixer);
  const int16_t *pcm = cap.pcm.bytes;
  const int64_t frames = (int64_t)cap.pcm.length / 4;
  CHECK(frames == (int64_t)(3 * kRate), "timeline covers the recording: %lld frames", frames);
  CHECK(cap.gaps == 0, "chunks are contiguous, %lld gaps", cap.gaps);
  CHECK(CMTimeCompare(cap.firstPts, HostSeconds(0)) == 0, "the track starts at the session");
  // Every frame past the first buffers is exactly call + mic.
  int64_t off = 0;
  int maxErr = 0;
  for (int64_t i = 1024; i < frames - 1024; i++) {
    // The mic lands where it arrives, 20 ms (960 frames) after it was
    // recorded; the stamped system sound lands at its stamp.
    float want = Sine(1000, 0.25, i) + Sine(440, 0.1, i - 960);
    int w = (int)lrintf(want * 32767.0f);
    int e = abs(pcm[i * 2] - w);
    if (e > maxErr) maxErr = e;
    if (e > 3) off++;
  }
  CHECK(off == 0, "%lld frames are not call + mic (max error %d LSB)", off, maxErr);
  double rms = Rms(pcm, 0, frames);
  CHECK(rms > 0.15, "mixed level %.3f too low", rms);
  CHECK([mixer framesOfLane:@"system"] > 0 && [mixer framesOfLane:@"mic"] > 0, "both sources counted");
  CHECK(mixer.chunksRefused == 0, "no chunk refused");
}

static void TestMicAloneIsHeard(void) {
  Scenario sc = {.micHz = 440, .micAmp = 0.1, .micRate = kRate, .seconds = 1};
  Capture *cap = Run(sc, NULL);
  const int64_t frames = (int64_t)cap.pcm.length / 4;
  double rms = Rms(cap.pcm.bytes, 2400, frames - 2400);
  CHECK(fabs(rms - 0.1 / sqrt(2)) < 0.01, "mic alone rms %.4f, want %.4f", rms, 0.1 / sqrt(2));
}

static void TestSilenceFillsWhenNothingArrives(void) {
  Scenario sc = {.seconds = 1};
  Capture *cap = Run(sc, NULL);
  CHECK((int64_t)cap.pcm.length / 4 == (int64_t)kRate, "a silent call still covers the timeline");
  CHECK(Rms(cap.pcm.bytes, 0, (int64_t)cap.pcm.length / 4) == 0, "silence is silent");
}


static MacRecordingAudioMixer *NewMixer(Capture *cap) {
  MacRecordingAudioMixer *m =
      [[MacRecordingAudioMixer alloc] initWithLatency:CMTimeMake(100, 1000)
                                                 sink:^BOOL(CMSampleBufferRef sb) {
                                                   return TakeChunk(cap, sb);
                                                 }];
  [m startAt:HostSeconds(0)];
  return m;
}

/// Zero crossings per second of the left channel between [from] and [to].
static double Crossings(const int16_t *pcm, int64_t from, int64_t to) {
  int64_t c = 0;
  for (int64_t i = from + 1; i < to; i++) {
    if ((pcm[(i - 1) * 2] < 0) != (pcm[i * 2] < 0)) c++;
  }
  return (double)c / ((double)(to - from) / kRate);
}

static void TestOtherRatesAreResampled(void) {
  // A 44.1 kHz mic keeps its pitch and level.
  Capture *cap = NewCapture();
  MacRecordingAudioMixer *m = NewMixer(cap);
  for (int64_t at = 0; at + 441 <= 88200; at += 441) {
    double t = (double)at / 44100.0;
    [m pushMic:PlayoutBuffer(440, 0.2, at, 441, 44100) now:HostSeconds(t + 0.03)];
    [m writeUntil:HostSeconds(t + 0.03)];
  }
  [m finishAt:HostSeconds(2)];
  const int16_t *pcm = cap.pcm.bytes;
  const int64_t frames = (int64_t)cap.pcm.length / 4;
  double rms = Rms(pcm, 4800, frames - 9600);
  double hz = Crossings(pcm, 4800, frames - 9600) / 2;
  CHECK(fabs(rms - 0.2 / sqrt(2)) < 0.01, "44.1 kHz mic rms %.4f, want %.4f", rms, 0.2 / sqrt(2));
  CHECK(fabs(hz - 440) < 5, "44.1 kHz mic plays at %.1f Hz, want 440", hz);
  CHECK(m.unreadable == 0, "nothing unreadable");
}

static void TestCallPlayoutIsHeard(void) {
  Capture *cap = NewCapture();
  MacRecordingAudioMixer *m = NewMixer(cap);
  // 10 ms buffers, asked for in bursts of two the way a device pulls them.
  for (int64_t k = 0; k < 300; k += 2) {
    for (int j = 0; j < 2; j++) {
      [m pushCall:PlayoutBuffer(1000, 0.3, (k + j) * 320, 320, 32000)
              now:HostSeconds((double)(k + 2) / 100.0)];
    }
    [m writeUntil:HostSeconds((double)(k + 2) / 100.0)];
  }
  [m finishAt:HostSeconds(3)];
  const int16_t *pcm = cap.pcm.bytes;
  const int64_t frames = (int64_t)cap.pcm.length / 4;
  double rms = Rms(pcm, 9600, frames - 9600);
  double hz = Crossings(pcm, 9600, frames - 9600) / 2;
  CHECK(fabs(rms - 0.3 / sqrt(2)) < 0.015, "call playout rms %.4f, want %.4f", rms,
        0.3 / sqrt(2));
  CHECK(fabs(hz - 1000) < 10, "call playout at %.1f Hz, want 1000", hz);
  // Both channels carry the mono call.
  CHECK(pcm[20000 * 2] == pcm[20000 * 2 + 1], "mono call on both channels");
  CHECK([m framesOfLane:@"call"] > (uint64_t)(2.9 * kRate), "call frames counted");
}

typedef struct {
  int16_t *src;
  int64_t total;
  int64_t fed;
} EncFeed;

static OSStatus FeedPcm(AudioConverterRef c, UInt32 *ioPackets, AudioBufferList *io,
                        AudioStreamPacketDescription **d, void *user) {
  EncFeed *f = user;
  int64_t left = f->total - f->fed;
  if (left <= 0) {
    *ioPackets = 0;
    return 1;
  }
  UInt32 n = (UInt32)MIN((int64_t)*ioPackets, left);
  io->mNumberBuffers = 1;
  io->mBuffers[0].mNumberChannels = 2;
  io->mBuffers[0].mData = f->src + f->fed * 2;
  io->mBuffers[0].mDataByteSize = n * 4;
  *ioPackets = n;
  f->fed += n;
  return noErr;
}

/// Opus packets of [frames] samples each from Apple's encoder: a 440 Hz sine.
static NSArray<NSData *> *OpusPackets(double seconds, UInt32 frames, double amp) {
  AudioStreamBasicDescription pcm = {0};
  pcm.mSampleRate = kRate;
  pcm.mFormatID = kAudioFormatLinearPCM;
  pcm.mFormatFlags = kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked;
  pcm.mBytesPerPacket = 4;
  pcm.mFramesPerPacket = 1;
  pcm.mBytesPerFrame = 4;
  pcm.mChannelsPerFrame = 2;
  pcm.mBitsPerChannel = 16;
  AudioStreamBasicDescription opus = {0};
  opus.mSampleRate = kRate;
  opus.mFormatID = kAudioFormatOpus;
  opus.mChannelsPerFrame = 2;
  opus.mFramesPerPacket = frames;
  AudioConverterRef enc = NULL;
  if (AudioConverterNew(&pcm, &opus, &enc) != noErr) {
    printf("no Opus encoder\n");
    return @[];
  }
  UInt32 bitrate = 128000;
  AudioConverterSetProperty(enc, kAudioConverterEncodeBitRate, sizeof(bitrate), &bitrate);
  EncFeed feed = {0};
  feed.total = (int64_t)(seconds * kRate);
  feed.src = malloc((size_t)feed.total * 4);
  for (int64_t i = 0; i < feed.total; i++) {
    feed.src[i * 2] = feed.src[i * 2 + 1] =
        (int16_t)lrint(amp * 32767.0 * sin(2 * M_PI * 440 * (double)i / kRate));
  }
  NSMutableArray *out = [NSMutableArray array];
  for (;;) {
    uint8_t packet[4000];
    AudioStreamPacketDescription desc = {0};
    AudioBufferList abl;
    abl.mNumberBuffers = 1;
    abl.mBuffers[0].mNumberChannels = 2;
    abl.mBuffers[0].mDataByteSize = sizeof(packet);
    abl.mBuffers[0].mData = packet;
    UInt32 packets = 1;
    OSStatus s = AudioConverterFillComplexBuffer(enc, FeedPcm, &feed, &packets, &abl, &desc);
    if (packets == 0) break;
    [out addObject:[NSData dataWithBytes:packet + desc.mStartOffset length:desc.mDataByteSize]];
    if (s != noErr) break;
  }
  free(feed.src);
  AudioConverterDispose(enc);
  return out;
}

/// Pushes [packets] in real time as they would arrive (one per its length),
/// and returns the timeline.
static Capture *RunShare(NSArray<NSData *> *packets, UInt32 frames, float gain,
                         MacRecordingAudioMixer **outMixer) {
  Capture *cap = NewCapture();
  MacRecordingAudioMixer *m = NewMixer(cap);
  double t = 0;
  for (NSData *p in packets) {
    t += (double)frames / kRate;
    [m pushSharePacket:p key:@"7" gain:gain now:HostSeconds(t)];
    [m writeUntil:HostSeconds(t)];
  }
  [m finishAt:HostSeconds(t)];
  if (outMixer) *outMixer = m;
  return cap;
}

static void TestShareSoundIsDecodedAndHeard(void) {
  NSArray<NSData *> *packets = OpusPackets(2.0, 480, 0.3);
  CHECK(packets.count > 150, "encoded %lu packets", (unsigned long)packets.count);
  CHECK(MacRecordingOpusSamples(packets.firstObject.bytes, packets.firstObject.length) == 480,
        "a 10 ms packet reads as 480 samples");
  MacRecordingAudioMixer *m = nil;
  Capture *cap = RunShare(packets, 480, 1.0f, &m);
  const int16_t *pcm = cap.pcm.bytes;
  const int64_t frames = (int64_t)cap.pcm.length / 4;
  double rms = Rms(pcm, 9600, frames - 9600);
  double hz = Crossings(pcm, 9600, frames - 9600) / 2;
  CHECK(rms > 0.17 && rms < 0.25, "share sound rms %.4f, want about 0.21", rms);
  CHECK(fabs(hz - 440) < 10, "share sound at %.1f Hz, want 440", hz);
  CHECK(m.unreadable == 0, "every packet decoded (%llu unreadable)", m.unreadable);
  CHECK([m framesOfLane:@"share"] > (uint64_t)(1.8 * kRate), "share frames counted");
  [m shareEnded:@"7"];
  CHECK([m framesOfLane:@"share"] > (uint64_t)(1.8 * kRate), "an ended share stays counted");

  // The viewer's share volume is what the recording hears.
  Capture *half = RunShare(packets, 480, 0.5f, NULL);
  double halfRms = Rms(half.pcm.bytes, 9600, (int64_t)half.pcm.length / 4 - 9600);
  CHECK(fabs(halfRms / rms - 0.5) < 0.05, "half volume rms ratio %.3f", halfRms / rms);

  // 20 ms packets (another sender) decode too.
  NSArray<NSData *> *longer = OpusPackets(1.0, 960, 0.3);
  Capture *cap20 = RunShare(longer, 960, 1.0f, NULL);
  double rms20 = Rms(cap20.pcm.bytes, 9600, (int64_t)cap20.pcm.length / 4 - 9600);
  CHECK(rms20 > 0.17, "20 ms packets rms %.4f", rms20);
}

static void TestHostileSharePacketsAreDropped(void) {
  CHECK(MacRecordingOpusSamples((const uint8_t *)"", 0) == 0, "empty");
  uint8_t celt20 = (31 << 3) | 0;
  CHECK(MacRecordingOpusSamples(&celt20, 1) == 960, "CELT 20 ms");
  uint8_t code3[2] = {(31 << 3) | 3, 3};
  CHECK(MacRecordingOpusSamples(code3, 2) == 2880, "three 20 ms frames");
  uint8_t tooLong[2] = {(31 << 3) | 3, 7};
  CHECK(MacRecordingOpusSamples(tooLong, 2) == 0, "over 120 ms refused");
  uint8_t noCount = (31 << 3) | 3;
  CHECK(MacRecordingOpusSamples(&noCount, 1) == 0, "code 3 without its count");
  uint8_t zero[2] = {(31 << 3) | 3, 0};
  CHECK(MacRecordingOpusSamples(zero, 2) == 0, "zero frames");
  uint8_t silk60[1] = {(3 << 3) | 1};
  CHECK(MacRecordingOpusSamples(silk60, 1) == 5760, "two 60 ms SILK frames");
  NSMutableData *huge = [NSMutableData dataWithLength:4001];
  ((uint8_t *)huge.mutableBytes)[0] = celt20;
  CHECK(MacRecordingOpusSamples(huge.bytes, huge.length) == 0, "over 4000 bytes refused");

  Capture *cap = NewCapture();
  MacRecordingAudioMixer *m = NewMixer(cap);
  srand(7);
  for (int i = 0; i < 500; i++) {
    NSMutableData *junk = [NSMutableData dataWithLength:(NSUInteger)(1 + rand() % 1500)];
    for (NSUInteger j = 0; j < junk.length; j++) ((uint8_t *)junk.mutableBytes)[j] = rand();
    [m pushSharePacket:junk key:@"junk" gain:1 now:HostSeconds(i * 0.01)];
  }
  [m pushSharePacket:huge key:@"junk" gain:1 now:HostSeconds(5)];
  [m pushSharePacket:[NSData data] key:@"junk" gain:1 now:HostSeconds(5)];
  CHECK(m.unreadable >= 2, "refused packets are counted (%llu)", m.unreadable);

  // Shares past the cap are not recorded.
  NSArray<NSData *> *packets = OpusPackets(0.2, 480, 0.3);
  for (NSUInteger k = 0; k < kMacRecordingMaxShares + 4; k++) {
    for (NSData *p in packets) {
      [m pushSharePacket:p key:[NSString stringWithFormat:@"s%lu", (unsigned long)k] gain:1
                     now:HostSeconds(6)];
    }
  }
  NSString *pastCap =
      [NSString stringWithFormat:@"share:s%lu", (unsigned long)kMacRecordingMaxShares];
  CHECK([m framesOfLane:pastCap] == 0, "a share past the cap is not mixed");
  CHECK([m framesOfLane:@"share:s0"] > 0, "a share within the cap is mixed");
}

static void TestShareFloodIsBounded(void) {
  // A peer sending empty six-frame packets (cheap to send, ~0.2 ms of
  // concealment each to decode) in alternating lengths, as fast as it can.
  Capture *cap = NewCapture();
  MacRecordingAudioMixer *m = NewMixer(cap);
  MacRecordingShareIntake *intake = [[MacRecordingShareIntake alloc] initWithMixer:m];
  uint8_t a[2] = {(31 << 3) | 3, 6}, b[2] = {(30 << 3) | 3, 6};
  NSData *pa = [NSData dataWithBytes:a length:2], *pb = [NSData dataWithBytes:b length:2];
  NSUInteger taken = 0;
  const CFAbsoluteTime t0 = CFAbsoluteTimeGetCurrent();
  for (int i = 0; i < 60000; i++) {
    if ([intake take:(i & 1) ? pa : pb key:@"flood" gain:1 now:HostSeconds(0.5)]) taken++;
  }
  const double sendSecs = CFAbsoluteTimeGetCurrent() - t0;
  CHECK(intake.maxPending <= (int)kMacRecordingMaxPendingShare, "pending peaked at %d",
        intake.maxPending);
  CHECK(intake.dropped > 0 && taken < 60000, "a flood is dropped (%llu dropped)", intake.dropped);
  // Stop: cancel, then the drain must not wait out the backlog.
  const CFAbsoluteTime s0 = CFAbsoluteTimeGetCurrent();
  [intake cancel];
  [intake drain];
  const double drainSecs = CFAbsoluteTimeGetCurrent() - s0;
  printf("  flood: 60000 packets in %.2f s, %lu taken, %llu dropped, peak pending %d, "
         "drain %.3f s, %llu converter builds\n",
         sendSecs, (unsigned long)taken, intake.dropped, intake.maxPending, drainSecs,
         m.shareDecoderBuilds);
  CHECK(drainSecs < 0.25, "stop waited %.3f s for queued share packets", drainSecs);
  CHECK(![intake take:pa key:@"flood" gain:1 now:HostSeconds(1)], "nothing is taken after stop");
  CHECK(m.shareDecoderBuilds <= 2, "alternating lengths built %llu converters",
        m.shareDecoderBuilds);
}

static void TestShareAheadIsNotDecoded(void) {
  // Ten seconds of real packets arriving at one instant: only about half a
  // second is decoded, the rest is refused before the decoder.
  NSArray<NSData *> *packets = OpusPackets(10.0, 480, 0.3);
  Capture *cap = NewCapture();
  MacRecordingAudioMixer *m = NewMixer(cap);
  for (NSData *p in packets) [m pushSharePacket:p key:@"burst" gain:1 now:HostSeconds(0.2)];
  const uint64_t decoded = [m framesOfLane:@"share:burst"];
  CHECK(m.shareAhead > 800, "%llu packets refused as ahead", m.shareAhead);
  CHECK(decoded <= (uint64_t)(0.75 * kRate), "decoded %llu frames of a burst", decoded);
}

static void TestShareLengthsAreBounded(void) {
  Capture *cap = NewCapture();
  MacRecordingAudioMixer *m = NewMixer(cap);
  // Five CELT lengths (2.5, 5, 10, 20 ms and two 20 ms frames): the fifth is
  // never built.
  const uint8_t tocs[5][2] = {{(28 << 3), 0}, {(29 << 3), 0}, {(30 << 3), 0}, {(31 << 3), 0},
                              {(31 << 3) | 1, 0}};
  for (int round = 0; round < 50; round++) {
    for (int k = 0; k < 5; k++) {
      [m pushSharePacket:[NSData dataWithBytes:tocs[k] length:1]
                     key:@"lengths"
                    gain:1
                     now:HostSeconds(0.01 * round)];
    }
  }
  CHECK(m.shareDecoderBuilds <= 4, "%llu converters for one share", m.shareDecoderBuilds);
}

static void TestNanGainIsSilent(void) {
  NSArray<NSData *> *packets = OpusPackets(1.0, 480, 0.3);
  Capture *cap = NewCapture();
  MacRecordingAudioMixer *m = NewMixer(cap);
  double t = 0;
  for (NSUInteger i = 0; i < packets.count; i++) {
    t += 0.01;
    [m pushSharePacket:packets[i] key:@"nan" gain:NAN now:HostSeconds(t)];
    [m pushCall:PlayoutBuffer(1000, 0.3, (int64_t)i * 320, 320, 32000) now:HostSeconds(t)];
    [m writeUntil:HostSeconds(t)];
  }
  [m finishAt:HostSeconds(t)];
  const int64_t frames = (int64_t)cap.pcm.length / 4;
  double rms = Rms(cap.pcm.bytes, 9600, frames - 9600);
  CHECK(fabs(rms - 0.3 / sqrt(2)) < 0.02, "a NaN share gain leaves the call alone: rms %.4f",
        rms);
}

/// Pushes [seconds] of a 1 kHz tone into the call lane as 10 ms buffers at
/// [rate], paced in real time from [t0]; returns the time after.
static double PushCallTone(MacRecordingAudioMixer *m, double rate, double t0, double seconds,
                           int64_t *phaseFrames48k) {
  const int frames = (int)lrint(rate / 100);
  double t = t0;
  for (int k = 0; k < (int)lrint(seconds * 100); k++) {
    // The tone's phase continues across a rate change, as a voice would.
    AVAudioFormat *f = [[AVAudioFormat alloc] initWithCommonFormat:AVAudioPCMFormatInt16
                                                        sampleRate:rate
                                                          channels:1
                                                       interleaved:NO];
    AVAudioPCMBuffer *b = [[AVAudioPCMBuffer alloc] initWithPCMFormat:f
                                                        frameCapacity:(AVAudioFrameCount)frames];
    b.frameLength = (AVAudioFrameCount)frames;
    for (int i = 0; i < frames; i++) {
      const double secs = (double)*phaseFrames48k / kRate + (double)i / rate;
      b.int16ChannelData[0][i] = (int16_t)lrint(0.3 * 32767.0 * sin(2 * M_PI * 1000 * secs));
    }
    *phaseFrames48k += 480;
    t += 0.01;
    [m pushCall:b now:HostSeconds(t)];
    if (k % 2) [m writeUntil:HostSeconds(t)];
  }
  return t;
}

/// The shortest 5 ms window's rms and the pitch between [from] and [to].
static void Segment(const int16_t *pcm, int64_t from, int64_t to, double *minRms, double *hz) {
  double low = 1;
  for (int64_t w = from; w + 240 <= to; w += 240) low = MIN(low, Rms(pcm, w, w + 240));
  *minRms = low;
  *hz = Crossings(pcm, from, to) / 2;
}

static void TestPlayoutRatesAndAChangeKeepPitch(void) {
  // WebRTC hands playout at its processing rate (16, 24, 32 or 48 kHz, and
  // it changes when the device or the processing changes): every rate keeps
  // the tone's pitch, and a change mid-recording leaves no gap.
  const double rates[4] = {16000, 24000, 32000, 48000};
  Capture *cap = NewCapture();
  MacRecordingAudioMixer *m = NewMixer(cap);
  int64_t phase = 0;
  double t = 0;
  for (int r = 0; r < 4; r++) t = PushCallTone(m, rates[r], t, 1.0, &phase);
  [m finishAt:HostSeconds(t)];
  const int16_t *pcm = cap.pcm.bytes;
  for (int r = 0; r < 4; r++) {
    // Each second of the timeline, trimmed by the arrival delay at its edges.
    const int64_t from = (int64_t)(r * kRate) + 2400, to = (int64_t)((r + 1) * kRate) - 2400;
    double minRms = 0, hz = 0;
    Segment(pcm, from, to, &minRms, &hz);
    CHECK(fabs(hz - 1000) < 15, "call at %.0f Hz plays at %.0f Hz", rates[r], hz);
    CHECK(minRms > 0.18, "call at %.0f Hz has a gap (5 ms rms %.3f)", rates[r], minRms);
  }
  // Across every change: no 5 ms window falls silent.
  double minRms = 0, hz = 0;
  Segment(pcm, 4800, (int64_t)(4 * kRate) - 4800, &minRms, &hz);
  CHECK(minRms > 0.15, "a rate change left a gap (5 ms rms %.3f)", minRms);
  CHECK(m.busyDrops == 0, "nothing dropped busy");
  // Every rate turns 10 ms into exactly 480 frames: none gained or lost at
  // buffer edges, so the call never drifts from the other lanes.
  const int64_t callFrames = (int64_t)[m framesOfLane:@"call"];
  CHECK(llabs(callFrames - (int64_t)(4 * kRate)) <= 4, "4 s of call became %lld frames",
        callFrames);
}

static void TestSlightlySlowPlayoutNeverGaps(void) {
  // A device clock 0.5 % slow over 10 s: the lane drifts 50 ms behind real
  // time, inside the 100 ms read latency, so it never jumps or gaps.
  Capture *cap = NewCapture();
  MacRecordingAudioMixer *m = NewMixer(cap);
  int64_t phase = 0;
  double t = 0;
  for (int k = 0; k < 1000; k++) {
    AVAudioPCMBuffer *b = PlayoutBuffer(1000, 0.3, phase, 480, kRate);
    phase += 480;
    t += 0.01 * 1.005;
    [m pushCall:b now:HostSeconds(t)];
    [m writeUntil:HostSeconds(t)];
  }
  [m finishAt:HostSeconds(t)];
  double minRms = 0, hz = 0;
  Segment(cap.pcm.bytes, 4800, (int64_t)(9.9 * kRate), &minRms, &hz);
  CHECK(minRms > 0.18, "a slow playout clock gapped (5 ms rms %.3f)", minRms);
  CHECK(fabs(hz - 1000) < 15, "a slow playout clock plays at %.0f Hz", hz);
}

/// The recorder's writer settings: the mixed timeline written to a real
/// MP4 through AAC reads back audible, in ONE audio track.
static void TestWrittenFileIsAudible(NSString *dir, BOOL withCall, double *outDb) {
  NSString *path = [dir stringByAppendingPathComponent:withCall ? @"call.mp4" : @"quiet.mp4"];
  [[NSFileManager defaultManager] removeItemAtPath:path error:nil];
  NSURL *url = [NSURL fileURLWithPath:path];
  NSError *err = nil;
  AVAssetWriter *w = [AVAssetWriter assetWriterWithURL:url fileType:AVFileTypeMPEG4 error:&err];
  AVAssetWriterInput *in = [AVAssetWriterInput
      assetWriterInputWithMediaType:AVMediaTypeAudio
                     outputSettings:@{
                       AVFormatIDKey : @(kAudioFormatMPEG4AAC),
                       AVNumberOfChannelsKey : @2,
                       AVSampleRateKey : @48000,
                       AVEncoderBitRateKey : @(160 * 1000),
                     }];
  in.expectsMediaDataInRealTime = NO;
  [w addInput:in];
  [w startWriting];
  [w startSessionAtSourceTime:HostSeconds(0)];
  Scenario sc = {.sysHz = 1000, .sysAmp = withCall ? 0.25 : 0, .micHz = 440, .micAmp = 0,
                 .micRate = kRate, .seconds = 2};
  Capture *cap = Run(sc, NULL);
  // Replay the captured timeline through a mixer-shaped append.
  const int64_t frames = (int64_t)cap.pcm.length / 4;
  MacRecordingAudioMixer *m = [[MacRecordingAudioMixer alloc]
      initWithLatency:kCMTimeZero
                 sink:^BOOL(CMSampleBufferRef sb) {
                   while (!in.readyForMoreMediaData) usleep(1000);
                   return [in appendSampleBuffer:sb];
                 }];
  [m startAt:HostSeconds(0)];
  for (int64_t at = 0; at < frames; at += 960) {
    int64_t n = MIN(960, frames - at);
    float *mono = malloc((size_t)n * sizeof(float));
    const int16_t *src = cap.pcm.bytes;
    for (int64_t i = 0; i < n; i++) mono[i] = src[(at + i) * 2] / 32768.0f;
    CMSampleBufferRef sb = SystemBuffer(mono, n, HostSeconds((double)at / kRate));
    [m pushSystem:sb now:HostSeconds((double)(at + n) / kRate)];
    CFRelease(sb);
    free(mono);
    [m writeUntil:HostSeconds((double)(at + n) / kRate)];
  }
  [m finishAt:HostSeconds((double)frames / kRate)];
  [in markAsFinished];
  dispatch_semaphore_t done = dispatch_semaphore_create(0);
  [w finishWritingWithCompletionHandler:^{ dispatch_semaphore_signal(done); }];
  dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
  CHECK(w.status == AVAssetWriterStatusCompleted, "writer completed (%ld %s)", (long)w.status,
        [[w.error description] UTF8String]);

  AVURLAsset *asset = [AVURLAsset URLAssetWithURL:url options:nil];
  __block NSArray<AVAssetTrack *> *tracks = nil;
  dispatch_semaphore_t loaded = dispatch_semaphore_create(0);
  [asset loadTracksWithMediaType:AVMediaTypeAudio
               completionHandler:^(NSArray<AVAssetTrack *> *t, NSError *e) {
                 tracks = t;
                 dispatch_semaphore_signal(loaded);
               }];
  dispatch_semaphore_wait(loaded, DISPATCH_TIME_FOREVER);
  CHECK(tracks.count == 1, "one audio track, got %lu", (unsigned long)tracks.count);
  AVAssetReader *r = [AVAssetReader assetReaderWithAsset:asset error:&err];
  AVAssetReaderTrackOutput *out = [AVAssetReaderTrackOutput
      assetReaderTrackOutputWithTrack:tracks.firstObject
                       outputSettings:@{
                         AVFormatIDKey : @(kAudioFormatLinearPCM),
                         AVLinearPCMBitDepthKey : @16,
                         AVLinearPCMIsFloatKey : @NO,
                         AVLinearPCMIsNonInterleaved : @NO,
                         AVLinearPCMIsBigEndianKey : @NO,
                       }];
  [r addOutput:out];
  [r startReading];
  double acc = 0;
  int64_t count = 0;
  CMSampleBufferRef sb;
  while ((sb = [out copyNextSampleBuffer])) {
    CMBlockBufferRef b = CMSampleBufferGetDataBuffer(sb);
    size_t len = CMBlockBufferGetDataLength(b);
    int16_t *d = malloc(len);
    CMBlockBufferCopyDataBytes(b, 0, len, d);
    for (size_t i = 0; i < len / 2; i++) {
      double v = d[i] / 32768.0;
      acc += v * v;
    }
    count += (int64_t)(len / 2);
    free(d);
    CFRelease(sb);
  }
  double rms = count ? sqrt(acc / (double)count) : 0;
  *outDb = rms > 0 ? 20 * log10(rms) : -200;
  printf("  %s: %lld samples decoded, %.1f dBFS\n", withCall ? "call" : "quiet", count, *outDb);
  CHECK(count > (int64_t)(1.5 * kRate * 2), "decoded %lld samples, want ~2 s", count);
}

int main(int argc, const char **argv) {
  @autoreleasepool {
    TestSoundFilterIsSystemWide();
    TestCallAndMicMixIntoOneTimeline();
    TestMicAloneIsHeard();
    TestSilenceFillsWhenNothingArrives();
    TestOtherRatesAreResampled();
    TestPlayoutRatesAndAChangeKeepPitch();
    TestSlightlySlowPlayoutNeverGaps();
    TestCallPlayoutIsHeard();
    TestShareSoundIsDecodedAndHeard();
    TestHostileSharePacketsAreDropped();
    TestShareFloodIsBounded();
    TestShareAheadIsNotDecoded();
    TestShareLengthsAreBounded();
    TestNanGainIsSilent();
    NSString *dir = argc > 1 ? @(argv[1]) : NSTemporaryDirectory();
    double callDb = -200, quietDb = -200;
    TestWrittenFileIsAudible(dir, YES, &callDb);
    TestWrittenFileIsAudible(dir, NO, &quietDb);
    // A 0.25 sine reads about -15 dBFS; the evidence files read -64..-69.
    CHECK(callDb > -20, "the call is audible in the file: %.1f dBFS", callDb);
    CHECK(quietDb < -60, "a quiet call stays quiet: %.1f dBFS", quietDb);
  }
  if (gFailures) {
    printf("rec-audio-darwin: %d FAILED\n", gFailures);
    return 1;
  }
  printf("rec-audio-darwin: all passed\n");
  return 0;
}
