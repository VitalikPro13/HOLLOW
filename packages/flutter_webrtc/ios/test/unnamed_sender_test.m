// What the engine does with sound under a sender id (a=ssrc) the peer's
// description does not name, on the real WebRTC slice the iPhone app links: the
// facts Hollow's RemoteAudioGuard rests on (HOL-SEC-313). Two connections in one
// process, each with its own factory and an app-made audio device, so nothing
// is captured or played: the far end sends a 440 Hz tone, the listener's device
// measures the mix it would play.
//
//   released   receiver volume 0 does NOT reach the unnamed sender
//   late       a zero that lands after the sender is named is too late as well
//   silenced   volume 0 while no sender is named silences unnamed ones for good:
//              the named one still follows its volume, either side offering
//   section    the same for an audio section added later
//   restart    a re-offer with an ICE restart keeps both
//
// run_native_tests.sh audio-guard-ios-sim (an iPhone simulator, booted by it).
#import <AudioToolbox/AudioToolbox.h>
#import <Foundation/Foundation.h>
#import <WebRTC/WebRTC.h>
#include <mach/mach_time.h>
#include <math.h>

static const int kFrames = 480;
static int gFailures;

static double NowMs(void) {
  static mach_timebase_info_data_t tb;
  if (!tb.denom) mach_timebase_info(&tb);
  return (double)mach_absolute_time() * tb.numer / tb.denom / 1e6;
}

static BOOL WaitFor(BOOL (^done)(void), double seconds) {
  const double end = NowMs() + seconds * 1000;
  while (!done() && NowMs() < end) [NSThread sleepForTimeInterval:0.005];
  return done();
}

@interface ToneDevice : NSObject <RTCAudioDevice>
@property(atomic) BOOL tone, measuring, ended;
@property(atomic) double energy;
@property(atomic) long samples;
@end

@implementation ToneDevice {
  id<RTCAudioDeviceDelegate> _delegate;
  BOOL _playoutReady, _playing, _recordingReady, _recording, _threads;
}
- (double)deviceInputSampleRate { return 48000; }
- (NSTimeInterval)inputIOBufferDuration { return 0.01; }
- (NSInteger)inputNumberOfChannels { return 1; }
- (NSTimeInterval)inputLatency { return 0; }
- (double)deviceOutputSampleRate { return 48000; }
- (NSTimeInterval)outputIOBufferDuration { return 0.01; }
- (NSInteger)outputNumberOfChannels { return 1; }
- (NSTimeInterval)outputLatency { return 0; }
- (BOOL)isInitialized { return _delegate != nil; }
- (BOOL)initializeWithDelegate:(id<RTCAudioDeviceDelegate>)delegate {
  _delegate = delegate;
  if (!_threads) {
    _threads = YES;
    [NSThread detachNewThreadSelector:@selector(run) toTarget:self withObject:nil];
  }
  return YES;
}
- (BOOL)terminateDevice {
  _playing = _recording = NO;
  [NSThread sleepForTimeInterval:0.03];
  _delegate = nil;
  return YES;
}
- (BOOL)isPlayoutInitialized { return _playoutReady; }
- (BOOL)initializePlayout { return _playoutReady = YES; }
- (BOOL)isPlaying { return _playing; }
- (BOOL)startPlayout { return _playing = YES; }
- (BOOL)stopPlayout { _playing = NO; return YES; }
- (BOOL)isRecordingInitialized { return _recordingReady; }
- (BOOL)initializeRecording { return _recordingReady = YES; }
- (BOOL)isRecording { return _recording; }
- (BOOL)startRecording { return _recording = YES; }
- (BOOL)stopRecording { _recording = NO; return YES; }

- (void)run {
  const double start = NowMs();
  long n = 0;
  for (long slot = 1; !self.ended; ++slot) {
    @autoreleasepool {
      id<RTCAudioDeviceDelegate> delegate = _delegate;
      AudioUnitRenderActionFlags flags = 0;
      if (delegate && _recording) {
        __block int16_t mic[kFrames];
        for (int i = 0; i < kFrames; ++i, ++n) {
          mic[i] = self.tone ? (int16_t)(8000 * sin(2 * M_PI * 440 * n / 48000.0)) : 0;
        }
        const int16_t *from = mic;
        AudioTimeStamp at = {.mSampleTime = n, .mFlags = kAudioTimeStampSampleTimeValid};
        delegate.deliverRecordedData(
            &flags, &at, 1, kFrames, NULL, NULL,
            ^OSStatus(AudioUnitRenderActionFlags *f, const AudioTimeStamp *t, NSInteger bus,
                      UInt32 count, AudioBufferList *io, void *context) {
              memcpy(io->mBuffers[0].mData, from,
                     MIN((size_t)io->mBuffers[0].mDataByteSize, count * sizeof(int16_t)));
              return noErr;
            });
      }
      if (delegate && _playing) {
        int16_t mix[kFrames] = {0};
        AudioBufferList list = {.mNumberBuffers = 1};
        list.mBuffers[0] = (AudioBuffer){1, sizeof mix, mix};
        AudioTimeStamp at = {0};
        delegate.getPlayoutData(&flags, &at, 0, kFrames, &list);
        if (self.measuring) {
          double sum = 0;
          for (int i = 0; i < kFrames; ++i) sum += pow(mix[i] / 32768.0, 2);
          self.energy += sum;
          self.samples += kFrames;
        }
      }
      const double wait = start + 10.0 * slot - NowMs();
      if (wait > 0) [NSThread sleepForTimeInterval:wait / 1000];
    }
  }
}

- (double)dbfs {
  self.energy = 0;
  self.samples = 0;
  self.measuring = YES;
  [NSThread sleepForTimeInterval:0.6];
  self.measuring = NO;
  return self.samples ? 10 * log10(self.energy / self.samples + 1e-12) : -120;
}
@end

@interface Peer : NSObject <RTCPeerConnectionDelegate>
@property(strong) ToneDevice *device;
@property(strong) RTCPeerConnectionFactory *factory;
@property(strong) RTCPeerConnection *pc;
@property(atomic) BOOL gathered, connected;
@end

@implementation Peer
- (instancetype)initWithTone:(BOOL)tone {
  if ((self = [super init])) {
    _device = [ToneDevice new];
    _device.tone = tone;
    _factory = [[RTCPeerConnectionFactory alloc]
        initWithEncoderFactory:[RTCDefaultVideoEncoderFactory new]
                decoderFactory:[RTCDefaultVideoDecoderFactory new]
                   audioDevice:_device];
    RTCConfiguration *config = [RTCConfiguration new];
    config.sdpSemantics = RTCSdpSemanticsUnifiedPlan;
    _pc = [_factory peerConnectionWithConfiguration:config constraints:[Peer none] delegate:self];
    [self addMic:@"mic-1"];
  }
  return self;
}
+ (RTCMediaConstraints *)none {
  return [[RTCMediaConstraints alloc] initWithMandatoryConstraints:nil optionalConstraints:nil];
}
- (RTCRtpSender *)addMic:(NSString *)name {
  NSDictionary *plain = @{
    @"googEchoCancellation" : @"false",
    @"googAutoGainControl" : @"false",
    @"googNoiseSuppression" : @"false",
    @"googHighpassFilter" : @"false"
  };
  RTCAudioSource *source = [_factory
      audioSourceWithConstraints:[[RTCMediaConstraints alloc] initWithMandatoryConstraints:plain
                                                                       optionalConstraints:nil]];
  return [_pc addTrack:[_factory audioTrackWithSource:source trackId:name] streamIds:@[ name ]];
}
- (void)setVolume:(double)volume {
  for (RTCRtpTransceiver *t in _pc.transceivers) {
    if (t.mediaType == RTCRtpMediaTypeAudio) ((RTCAudioTrack *)t.receiver.track).source.volume = volume;
  }
}
- (void)apply:(NSString *)sdp type:(RTCSdpType)type remote:(BOOL)remote {
  dispatch_semaphore_t done = dispatch_semaphore_create(0);
  __block NSError *failed = nil;
  void (^finish)(NSError *) = ^(NSError *e) {
    failed = e;
    dispatch_semaphore_signal(done);
  };
  RTCSessionDescription *d = [[RTCSessionDescription alloc] initWithType:type sdp:sdp];
  remote ? [_pc setRemoteDescription:d completionHandler:finish]
         : [_pc setLocalDescription:d completionHandler:finish];
  if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)) || failed) {
    printf("FAIL: a description was refused: %s\n", failed.localizedDescription.UTF8String ?: "no answer");
    exit(1);
  }
}
- (NSString *)describe:(RTCSdpType)type restart:(BOOL)restart {
  dispatch_semaphore_t done = dispatch_semaphore_create(0);
  __block NSString *sdp = nil;
  void (^finish)(RTCSessionDescription *, NSError *) = ^(RTCSessionDescription *d, NSError *e) {
    sdp = d.sdp;
    dispatch_semaphore_signal(done);
  };
  RTCMediaConstraints *c = [[RTCMediaConstraints alloc]
      initWithMandatoryConstraints:restart ? @{@"IceRestart" : @"true"} : nil
               optionalConstraints:nil];
  type == RTCSdpTypeOffer ? [_pc offerForConstraints:c completionHandler:finish]
                          : [_pc answerForConstraints:c completionHandler:finish];
  dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC));
  [self apply:sdp type:type remote:NO];
  WaitFor(^{ return self.gathered; }, 3);
  return _pc.localDescription.sdp;
}
- (void)peerConnection:(RTCPeerConnection *)pc didChangeIceGatheringState:(RTCIceGatheringState)s {
  self.gathered = s == RTCIceGatheringStateComplete;
}
- (void)peerConnection:(RTCPeerConnection *)pc didChangeConnectionState:(RTCPeerConnectionState)s {
  self.connected = s == RTCPeerConnectionStateConnected;
}
- (void)peerConnection:(RTCPeerConnection *)pc didChangeSignalingState:(RTCSignalingState)s {}
- (void)peerConnection:(RTCPeerConnection *)pc didAddStream:(RTCMediaStream *)s {}
- (void)peerConnection:(RTCPeerConnection *)pc didRemoveStream:(RTCMediaStream *)s {}
- (void)peerConnectionShouldNegotiate:(RTCPeerConnection *)pc {}
- (void)peerConnection:(RTCPeerConnection *)pc didChangeIceConnectionState:(RTCIceConnectionState)s {}
- (void)peerConnection:(RTCPeerConnection *)pc didGenerateIceCandidate:(RTCIceCandidate *)c {}
- (void)peerConnection:(RTCPeerConnection *)pc didRemoveIceCandidates:(NSArray *)c {}
- (void)peerConnection:(RTCPeerConnection *)pc didOpenDataChannel:(RTCDataChannel *)d {}
@end

typedef NS_ENUM(int, Claim) { kNamesItself, kNamesAnother };
typedef NS_ENUM(int, Listener) { kReleased, kSilencesLate, kSilencesFirst };

// The audio sections of `sdp`, each sender id rewritten or (claim < 0) removed.
static NSString *Rewrite(NSString *sdp, int claim) {
  NSMutableArray *out = [NSMutableArray array];
  BOOL audio = NO;
  // One per section: the engine refuses two sections that share an id.
  static unsigned other = 123456789;
  for (NSString *line in [sdp componentsSeparatedByString:@"\r\n"]) {
    if ([line hasPrefix:@"m="]) {
      audio = [line hasPrefix:@"m=audio"];
      ++other;
    }
    if (!audio || ![line hasPrefix:@"a=ssrc"] || claim == kNamesItself) {
      [out addObject:line];
    } else if (claim == kNamesAnother) {
      const NSUInteger space = [line rangeOfString:@" "].location;
      [out addObject:[NSString stringWithFormat:@"a=ssrc:%u%@", other, [line substringFromIndex:space]]];
    }
  }
  return [out componentsJoinedByString:@"\r\n"];
}

// The far end's description, as the listener takes it.
static void Take(Peer *me, NSString *sdp, RTCSdpType type, Listener how, BOOL newSection) {
  if (how == kSilencesFirst && type == RTCSdpTypeOffer && newSection) {
    [me apply:Rewrite(sdp, -1) type:type remote:YES];
    [me setVolume:0];
  }
  [me apply:sdp type:type remote:YES];
  if (how == kSilencesLate) {
    [NSThread sleepForTimeInterval:0.03];
    [me setVolume:0];
  }
  if (how != kReleased) [me setVolume:1];
}

static void Exchange(Peer *far, Peer *me, BOOL iOffer, Claim claim, Listener how, BOOL restart, BOOL newSection) {
  if (iOffer) {
    NSString *offer = [me describe:RTCSdpTypeOffer restart:restart];
    if (how == kSilencesFirst && newSection) [me setVolume:0];
    [far apply:offer type:RTCSdpTypeOffer remote:YES];
    Take(me, Rewrite([far describe:RTCSdpTypeAnswer restart:NO], claim), RTCSdpTypeAnswer, how, newSection);
  } else {
    Take(me, Rewrite([far describe:RTCSdpTypeOffer restart:restart], claim), RTCSdpTypeOffer, how, newSection);
    [far apply:[me describe:RTCSdpTypeAnswer restart:NO] type:RTCSdpTypeAnswer remote:YES];
  }
  if (!WaitFor(^{ return (BOOL)(far.connected && me.connected); }, 10)) {
    printf("FAIL: the connection never came up\n");
    exit(1);
  }
  [NSThread sleepForTimeInterval:1.0];
}

// Heard at the volumes 1, 0 and 1 again, against what must be heard.
static void Expect(NSString *what, Peer *me, BOOL loud, BOOL deafenedLoud) {
  double got[3];
  got[0] = me.device.dbfs;
  [me setVolume:0];
  [NSThread sleepForTimeInterval:0.15];
  got[1] = me.device.dbfs;
  [me setVolume:1];
  [NSThread sleepForTimeInterval:0.15];
  got[2] = me.device.dbfs;
  const BOOL want[3] = {loud, deafenedLoud, loud};
  BOOL ok = YES;
  for (int i = 0; i < 3; ++i) ok &= want[i] ? got[i] > -40 : got[i] < -90;
  gFailures += !ok;
  printf("  %s %-52s %6.1f  deafened %6.1f  again %6.1f dBFS\n", ok ? "ok  " : "FAIL", what.UTF8String,
         got[0], got[1], got[2]);
}

static void Done(Peer *a, Peer *b) {
  [a.pc close];
  [b.pc close];
  a.device.ended = b.device.ended = YES;
}

int main(void) {
  @autoreleasepool {
    setvbuf(stdout, NULL, _IONBF, 0);
    RTCInitializeSSL();
    static NSMutableArray *keep;
    keep = [NSMutableArray array];
    for (int iOffer = 0; iOffer < 2; ++iOffer) {
      NSString *role = iOffer ? @"we offer" : @"they offer";
      const struct { const char *name; Claim claim; Listener how; BOOL loud, deafenedLoud; } cases[] = {
          {"released, names itself", kNamesItself, kReleased, YES, NO},
          {"released, names another", kNamesAnother, kReleased, YES, YES},
          {"late, names another", kNamesAnother, kSilencesLate, YES, YES},
          {"silenced, names itself", kNamesItself, kSilencesFirst, YES, NO},
          {"silenced, names another", kNamesAnother, kSilencesFirst, NO, NO},
      };
      for (size_t i = 0; i < sizeof cases / sizeof *cases; ++i) {
        @autoreleasepool {
          Peer *far = [[Peer alloc] initWithTone:YES], *me = [[Peer alloc] initWithTone:NO];
          [keep addObjectsFromArray:@[ far, me ]];
          Exchange(far, me, iOffer, cases[i].claim, cases[i].how, NO, YES);
          Expect([NSString stringWithFormat:@"%s, %@", cases[i].name, role], me, cases[i].loud,
                 cases[i].deafenedLoud);
          Done(far, me);
        }
      }
      for (int lies = 0; lies < 2; ++lies) {
        @autoreleasepool {
          Peer *far = [[Peer alloc] initWithTone:YES], *me = [[Peer alloc] initWithTone:NO];
          [keep addObjectsFromArray:@[ far, me ]];
          Exchange(far, me, iOffer, kNamesItself, kSilencesFirst, NO, YES);
          [far.pc removeTrack:far.pc.senders.firstObject];
          [far addMic:@"mic-2"];
          Exchange(far, me, NO, lies ? kNamesAnother : kNamesItself, kSilencesFirst, NO, YES);
          Expect([NSString stringWithFormat:@"section, names %@, %@", lies ? @"another" : @"itself", role],
                 me, !lies, NO);
          Exchange(far, me, iOffer, lies ? kNamesAnother : kNamesItself, kSilencesFirst, YES, NO);
          Expect([NSString stringWithFormat:@"restart, names %@, %@", lies ? @"another" : @"itself", role],
                 me, !lies, NO);
          Done(far, me);
        }
      }
    }
    printf("%s\n", gFailures ? "FAILED" : "passed");
    fflush(stdout);
    _Exit(gFailures ? 1 : 0);
  }
}
