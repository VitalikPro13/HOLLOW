// macOS, WebRTC-SDK's stock CoreAudio device module (`AudioDeviceMac`).
//   "rate" (default): the module refuses a stream format change on a stereo
//     output ("Changing channels not supported"), so after the device's rate
//     moves it keeps converting for the old one: playout pulls at the new
//     rate's share of real time (AirPods in HFP: half speed). MacAdmFormatWatch
//     must restart playout so it pulls real time again. Measured as seconds of
//     audio the render adapter (AudioManager's processing module) sees per
//     second, on the "Odyssey G40B" monitor output (nobody listens; silence),
//     moved 48000 -> 32000 -> 48000 Hz. Every exit path puts it back at 48000.
//   "restore": puts the G40B back at 48000 Hz (the runner's trap).
//   "devices": a Dart device id (CoreAudio UID) maps to the module's own entry,
//     and a device change restarts a side that is initialized or running (the
//     module refuses SetRecordingDevice/SetPlayoutDevice then); the restart
//     order is checked on a model of that refusal, so no microphone opens.
// No microphone, no permission. Built by
// packages/flutter_webrtc/linux/test/run_native_tests.sh adm-rate-darwin /
// adm-device-darwin (needs the WebRTC pod in macos/Pods).
#import <AVFoundation/AVFoundation.h>
#import <CoreAudio/CoreAudio.h>
#import <Foundation/Foundation.h>
#import <WebRTC/WebRTC.h>
#import <signal.h>
#import <stdatomic.h>
#import "AudioManager.h"
#import "MacAdmDevices.h"

static AudioObjectID gMonitor = kAudioObjectUnknown;
static int gFailures = 0;

static void Check(BOOL ok, NSString *what) {
  printf("  %s %s\n", ok ? "ok  " : "FAIL", what.UTF8String);
  if (!ok) gFailures++;
}

static NSString *StringProp(AudioObjectID dev, AudioObjectPropertySelector sel) {
  AudioObjectPropertyAddress a = {sel, kAudioObjectPropertyScopeGlobal,
                                  kAudioObjectPropertyElementMain};
  CFStringRef cf = NULL;
  UInt32 size = sizeof(cf);
  if (AudioObjectGetPropertyData(dev, &a, 0, NULL, &size, &cf) != noErr || cf == NULL) return nil;
  return (__bridge_transfer NSString *)cf;
}

static BOOL HasStreams(AudioObjectID dev, AudioObjectPropertyScope scope) {
  AudioObjectPropertyAddress a = {kAudioDevicePropertyStreams, scope,
                                  kAudioObjectPropertyElementMain};
  UInt32 size = 0;
  return AudioObjectGetPropertyDataSize(dev, &a, 0, NULL, &size) == noErr && size > 0;
}

static NSArray<NSNumber *> *AllDevices(void) {
  AudioObjectPropertyAddress a = {kAudioHardwarePropertyDevices, kAudioObjectPropertyScopeGlobal,
                                  kAudioObjectPropertyElementMain};
  UInt32 size = 0;
  AudioObjectGetPropertyDataSize(kAudioObjectSystemObject, &a, 0, NULL, &size);
  NSMutableData *d = [NSMutableData dataWithLength:size];
  AudioObjectGetPropertyData(kAudioObjectSystemObject, &a, 0, NULL, &size, d.mutableBytes);
  NSMutableArray *out = [NSMutableArray array];
  const AudioObjectID *ids = d.bytes;
  for (UInt32 i = 0; i < size / sizeof(AudioObjectID); i++) [out addObject:@(ids[i])];
  return out;
}

static UInt32 InputChannels(AudioObjectID dev) {
  AudioObjectPropertyAddress a = {kAudioDevicePropertyStreamConfiguration,
                                  kAudioDevicePropertyScopeInput, kAudioObjectPropertyElementMain};
  UInt32 size = 0;
  if (AudioObjectGetPropertyDataSize(dev, &a, 0, NULL, &size) != noErr || size == 0) return 0;
  NSMutableData *d = [NSMutableData dataWithLength:size];
  if (AudioObjectGetPropertyData(dev, &a, 0, NULL, &size, d.mutableBytes) != noErr) return 0;
  const AudioBufferList *l = d.bytes;
  UInt32 n = 0;
  for (UInt32 i = 0; i < l->mNumberBuffers; i++) n += l->mBuffers[i].mNumberChannels;
  return n;
}

/// A one-channel mic (an AirPods mic in HFP is one): recording on it puts the
/// module in mono, the state in which it refuses a stereo output's change.
static AudioObjectID FindMonoMic(void) {
  for (NSNumber *n in AllDevices()) {
    if (InputChannels(n.unsignedIntValue) == 1) return n.unsignedIntValue;
  }
  return kAudioObjectUnknown;
}

static AudioObjectID FindMonitor(void) {
  for (NSNumber *n in AllDevices()) {
    const AudioObjectID dev = n.unsignedIntValue;
    if ([StringProp(dev, kAudioObjectPropertyName) containsString:@"Odyssey G40B"] &&
        HasStreams(dev, kAudioDevicePropertyScopeOutput) &&
        !HasStreams(dev, kAudioDevicePropertyScopeInput)) {
      return dev;
    }
  }
  return kAudioObjectUnknown;
}

static double NominalRate(AudioObjectID dev) {
  AudioObjectPropertyAddress a = {kAudioDevicePropertyNominalSampleRate,
                                  kAudioObjectPropertyScopeGlobal,
                                  kAudioObjectPropertyElementMain};
  Float64 r = 0;
  UInt32 size = sizeof(r);
  AudioObjectGetPropertyData(dev, &a, 0, NULL, &size, &r);
  return r;
}

static void SetNominalRate(AudioObjectID dev, double rate) {
  AudioObjectPropertyAddress a = {kAudioDevicePropertyNominalSampleRate,
                                  kAudioObjectPropertyScopeGlobal,
                                  kAudioObjectPropertyElementMain};
  Float64 r = rate;
  AudioObjectSetPropertyData(dev, &a, 0, NULL, sizeof(r), &r);
}

static BOOL SupportsRate(AudioObjectID dev, double rate) {
  AudioObjectPropertyAddress a = {kAudioDevicePropertyAvailableNominalSampleRates,
                                  kAudioObjectPropertyScopeGlobal,
                                  kAudioObjectPropertyElementMain};
  UInt32 size = 0;
  if (AudioObjectGetPropertyDataSize(dev, &a, 0, NULL, &size) != noErr) return NO;
  NSMutableData *d = [NSMutableData dataWithLength:size];
  AudioObjectGetPropertyData(dev, &a, 0, NULL, &size, d.mutableBytes);
  const AudioValueRange *r = d.bytes;
  for (UInt32 i = 0; i < size / sizeof(AudioValueRange); i++) {
    if (rate >= r[i].mMinimum && rate <= r[i].mMaximum) return YES;
  }
  return NO;
}

static void RestoreMonitor(void) {
  if (gMonitor != kAudioObjectUnknown && NominalRate(gMonitor) != 48000) {
    SetNominalRate(gMonitor, 48000);
  }
}

static void OnSignal(int sig) {
  RestoreMonitor();
  _exit(128 + sig);
}

static BOOL Wait(BOOL (^done)(void), double seconds) {
  NSDate *until = [NSDate dateWithTimeIntervalSinceNow:seconds];
  while (!done() && [until timeIntervalSinceNow] > 0) {
    [[NSRunLoop currentRunLoop] runMode:NSDefaultRunLoopMode
                             beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.02]];
  }
  return done();
}

/// Counts the audio WebRTC pulls for playout, in nanoseconds of audio.
@interface PullMeter : NSObject <RTCAudioRenderer>
@end
@implementation PullMeter {
  _Atomic int64_t _ns;
}
- (void)renderPCMBuffer:(AVAudioPCMBuffer *)b {
  if (b.format.sampleRate > 0) {
    atomic_fetch_add(&_ns, (int64_t)(b.frameLength * 1e9 / b.format.sampleRate));
  }
}
- (int64_t)ns {
  return atomic_load(&_ns);
}
/// Seconds of audio pulled per second of real time, over `seconds`.
- (double)ratioOver:(double)seconds {
  const int64_t a = self.ns;
  const uint64_t t0 = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
  Wait(^{ return NO; }, seconds);
  const uint64_t t1 = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
  return (double)(self.ns - a) / (double)(t1 - t0);
}
@end

/// The module lists devices and takes a device only while a peer connection
/// exists; it comes up on "default" with the first one.
static RTCPeerConnection *OpenConnection(RTCPeerConnectionFactory *factory) {
  RTCConfiguration *cfg = [RTCConfiguration new];
  cfg.sdpSemantics = RTCSdpSemanticsUnifiedPlan;
  RTCMediaConstraints *mc = [[RTCMediaConstraints alloc] initWithMandatoryConstraints:nil
                                                                optionalConstraints:nil];
  return [factory peerConnectionWithConfiguration:cfg constraints:mc delegate:nil];
}

static int RunRate(void) {
  if (!SupportsRate(gMonitor, 32000) || !SupportsRate(gMonitor, 44100) ||
      !SupportsRate(gMonitor, 48000)) {
    printf("adm-rate-darwin: skipped (the G40B offers no 32000/44100/48000 Hz)\n");
    return 0;
  }
  const AudioObjectID mic = FindMonoMic();
  if (mic == kAudioObjectUnknown) {
    printf("adm-rate-darwin: skipped (no one-channel mic for the module's mono state)\n");
    return 0;
  }
  atexit(RestoreMonitor);
  const int sigs[] = {SIGINT, SIGTERM, SIGHUP, SIGABRT, SIGSEGV, SIGBUS, SIGILL, SIGFPE};
  for (size_t i = 0; i < sizeof(sigs) / sizeof(sigs[0]); i++) signal(sigs[i], OnSignal);

  SetNominalRate(gMonitor, 48000);
  Wait(^{ return (BOOL)(NominalRate(gMonitor) == 48000); }, 3);

  __block _Atomic int refused = 0;
  RTCCallbackLogger *logger = [RTCCallbackLogger new];
  logger.severity = RTCLoggingSeverityWarning;
  [logger start:^(NSString *m) {
    if ([m containsString:@"Changing channels not supported"]) atomic_fetch_add(&refused, 1);
  }];

  AudioManager *am = AudioManager.sharedInstance;
  PullMeter *meter = [PullMeter new];
  [am.renderPreProcessingAdapter addAudioRenderer:meter];
  RTCPeerConnectionFactory *factory = [[RTCPeerConnectionFactory alloc]
      initWithAudioDeviceModuleType:(RTCAudioDeviceModuleType)0
              bypassVoiceProcessing:YES
                     encoderFactory:nil
                     decoderFactory:nil
              audioProcessingModule:am.audioProcessingModule];
  RTCAudioDeviceModule *adm = factory.audioDeviceModule;
  // As the plugin does: the watch from the factory's start, the pick on a
  // connection.
  MacAdmFormatWatch *watch = [[MacAdmFormatWatch alloc] initWithModule:adm];
  [watch start];
  RTCPeerConnection *pc = OpenConnection(factory);
  NSString *uid = StringProp(gMonitor, kAudioDevicePropertyDeviceUID);
  Check([MacAdmDevices pickOutput:uid on:adm] &&
            [adm.outputDevice.deviceId isEqualToString:@(gMonitor).stringValue],
        @"the module plays on the G40B, picked by its UID");
  Check(Wait(^{ return (BOOL)(watch.watchedDevice == gMonitor); }, 2),
        @"the watch follows the picked output");
  // Recording initialized (never started: no audio is captured, no
  // permission) on the mono mic, as in a call on AirPods.
  Check([MacAdmDevices pickInput:StringProp(mic, kAudioDevicePropertyDeviceUID) on:adm] &&
            [adm initRecording] == 0,
        [NSString stringWithFormat:@"recording initialized on the one-channel %@",
                                   StringProp(mic, kAudioObjectPropertyName)]);
  if (watch.watchedDevice != gMonitor) {
    printf("adm-rate-darwin: FAILED (setup)\n");
    return 1;
  }
  [adm initPlayout];
  [adm startPlayout];
  Wait(^{ return (BOOL)(meter.ns > 0); }, 3);
  Wait(^{ return NO; }, 0.5);

  const double before = [meter ratioOver:2];
  SetNominalRate(gMonitor, 32000);
  Wait(^{ return (BOOL)(NominalRate(gMonitor) == 32000); }, 3);
  Wait(^{ return NO; }, 1.5);
  const double at32 = [meter ratioOver:2];
  const NSUInteger restartsAt32 = watch.restarts;
  SetNominalRate(gMonitor, 48000);
  Wait(^{ return (BOOL)(NominalRate(gMonitor) == 48000); }, 3);
  Wait(^{ return NO; }, 1.5);
  const double back = [meter ratioOver:2];
  const NSUInteger restarts = watch.restarts;
  // A burst (a Bluetooth profile flip passes through formats): one restart,
  // once it settled.
  SetNominalRate(gMonitor, 32000);
  Wait(^{ return (BOOL)(NominalRate(gMonitor) == 32000); }, 3);
  Wait(^{ return NO; }, 0.15);
  SetNominalRate(gMonitor, 44100);
  Wait(^{ return (BOOL)(NominalRate(gMonitor) == 44100); }, 3);
  Wait(^{ return NO; }, 1.5);
  const double burst = [meter ratioOver:2];
  const NSUInteger afterBurst = watch.restarts;

  [adm stopPlayout];
  [adm stopRecording];
  [watch stop];
  [pc close];
  [am.renderPreProcessingAdapter removeAudioRenderer:meter];
  [logger stop];
  RestoreMonitor();

  printf("playout pull (audio s per s): 48000 Hz %.3f, after 32000 Hz %.3f, back at 48000 Hz %.3f, "
         "after a 32000/44100 Hz burst %.3f; restarts %lu, %lu, %lu; module refused %d format "
         "changes\n",
         before, at32, back, burst, (unsigned long)restartsAt32, (unsigned long)restarts,
         (unsigned long)afterBurst, atomic_load(&refused));
  Check(atomic_load(&refused) > 0, @"the module refused the change itself (the bug's state)");
  Check(fabs(before - 1) < 0.08, @"playout pulls real time at 48000 Hz");
  Check(fabs(at32 - 1) < 0.08, @"playout pulls real time after the device went to 32000 Hz");
  Check(fabs(back - 1) < 0.08, @"playout pulls real time after it came back to 48000 Hz");
  Check(restartsAt32 == 1 && restarts == 2, @"the watch restarted playout once per change");
  Check(fabs(burst - 1) < 0.08, @"playout pulls real time after a burst of changes");
  Check(afterBurst == 3, @"a burst of changes restarts playout once");
  Check(NominalRate(gMonitor) == 48000, @"the G40B is back at 48000 Hz");
  if (gFailures) {
    printf("adm-rate-darwin: FAILED\n");
    return 1;
  }
  printf("adm-rate-darwin: passed\n");
  return 0;
}

/// AudioDeviceMac's rule: a device change is refused while that side is
/// initialized (SetRecordingDevice/SetPlayoutDevice return -1).
/// Knobs: a device whose init fails, and initPlayout failing N times.
@interface ModelAdm : NSObject
@property(nonatomic, strong) RTCIODevice *inputDevice;
@property(nonatomic, strong) RTCIODevice *outputDevice;
@property(atomic) BOOL isRecordingInitialized, isRecording, isPlayoutInitialized, isPlaying;
@property(atomic, strong) NSMutableArray<NSString *> *calls;
@property(atomic, strong) RTCIODevice *recordingOn, *playingOn;
@property(atomic, copy) NSString *badDevice;
@property(atomic) int failInitPlayout;
@end
@implementation ModelAdm
- (instancetype)init {
  if ((self = [super init])) _calls = [NSMutableArray array];
  return self;
}
- (void)setInputDevice:(RTCIODevice *)d {
  [_calls addObject:@"setInput"];
  if (!_isRecordingInitialized) _inputDevice = d;
}
- (void)setOutputDevice:(RTCIODevice *)d {
  [_calls addObject:@"setOutput"];
  if (!_isPlayoutInitialized) _outputDevice = d;
}
- (NSInteger)stopRecording {
  [_calls addObject:@"stopRecording"];
  _isRecording = _isRecordingInitialized = NO;
  return 0;
}
- (NSInteger)initRecording {
  [_calls addObject:@"initRecording"];
  if ([_inputDevice.deviceId isEqualToString:_badDevice]) return -1;
  if (!_isRecording) _isRecordingInitialized = YES;
  return 0;
}
- (NSInteger)startRecording {
  [_calls addObject:@"startRecording"];
  if (!_isRecordingInitialized) return -1;
  _isRecording = YES;
  _recordingOn = _inputDevice;
  return 0;
}
- (NSInteger)stopPlayout {
  [_calls addObject:@"stopPlayout"];
  _isPlaying = _isPlayoutInitialized = NO;
  return 0;
}
- (NSInteger)initPlayout {
  @synchronized(self) {
    [_calls addObject:@"initPlayout"];
  }
  if ([_outputDevice.deviceId isEqualToString:_badDevice]) return -1;
  if (_failInitPlayout > 0) {
    _failInitPlayout--;
    return -1;
  }
  if (!_isPlaying) _isPlayoutInitialized = YES;
  return 0;
}
- (NSInteger)startPlayout {
  [_calls addObject:@"startPlayout"];
  if (!_isPlayoutInitialized) return -1;
  _isPlaying = YES;
  _playingOn = _outputDevice;
  return 0;
}
@end

// The SDK's own initializer (RTCIODevice+Private.h), not in the public header.
@interface RTCIODevice (Test)
- (instancetype)initWithType:(RTCIODeviceType)type deviceId:(NSString *)deviceId name:(NSString *)name;
@end

static RTCIODevice *Dev(NSString *id, BOOL input) {
  return [[RTCIODevice alloc] initWithType:input ? RTCIODeviceTypeInput : RTCIODeviceTypeOutput
                                  deviceId:id
                                      name:id];
}

static NSUInteger Count(NSArray<NSString *> *calls, NSString *what) {
  NSUInteger n = 0;
  for (NSString *c in [calls copy]) n += [c isEqualToString:what];
  return n;
}

/// The watch on the model, its device format fed by the test (the system
/// default output is only listened to, never changed).
static void RunWatchModel(void) {
  __block double fakeRate = 48000;
  BOOL (^reader)(AudioObjectID, double *, UInt32 *) = ^BOOL(AudioObjectID d, double *r, UInt32 *c) {
    *r = fakeRate;
    *c = 2;
    return YES;
  };
  ModelAdm *(^playing)(void) = ^ModelAdm * {
    ModelAdm *m = [ModelAdm new];
    m.outputDevice = Dev(@"default", NO);
    [m initPlayout];
    [m startPlayout];
    [m.calls removeAllObjects];
    return m;
  };
  MacAdmFormatWatch * (^watching)(ModelAdm *) = ^MacAdmFormatWatch *(ModelAdm *m) {
    MacAdmFormatWatch *w = [[MacAdmFormatWatch alloc] initWithModule:(RTCAudioDeviceModule *)(id)m];
    w.formatReader = reader;
    [w start];
    Wait(^{ return (BOOL)(w.watchedDevice != kAudioObjectUnknown); }, 2);
    return w;
  };

  // A Bluetooth flip passes through formats: one restart, at the end.
  fakeRate = 48000;
  ModelAdm *m = playing();
  MacAdmFormatWatch *w = watching(m);
  for (NSNumber *r in @[ @32000, @44100, @24000 ]) {
    fakeRate = r.doubleValue;
    [w formatMayHaveChanged];
    Wait(^{ return NO; }, 0.06);
  }
  Wait(^{ return NO; }, 1);
  Check(w.restarts == 1 && Count(m.calls, @"initPlayout") == 1 && m.isPlaying,
        [NSString stringWithFormat:@"a burst of formats restarts playout once, settled (%lu, %lu)",
                                   (unsigned long)w.restarts,
                                   (unsigned long)Count(m.calls, @"initPlayout")]);
  [w stop];

  // The same output picked again while a change settles must not swallow it.
  fakeRate = 48000;
  m = playing();
  w = watching(m);
  fakeRate = 24000;
  [w formatMayHaveChanged];
  for (int i = 0; i < 3; i++) {
    Wait(^{ return NO; }, 0.1);
    [MacAdmDevices useOutput:m.outputDevice on:(RTCAudioDeviceModule *)(id)m];
  }
  Wait(^{ return NO; }, 1);
  Check(w.restarts == 1 && m.isPlaying, @"re-picking the same output keeps the pending restart");
  [w stop];

  // A restart that fails is tried again, and only a success counts.
  fakeRate = 48000;
  m = playing();
  w = watching(m);
  m.failInitPlayout = 1;
  fakeRate = 24000;
  [w formatMayHaveChanged];
  Wait(^{ return NO; }, 0.6);
  const BOOL downAfterFailure = !m.isPlaying && w.restarts == 0;
  Wait(^{ return (BOOL)m.isPlaying; }, 2.5);
  Check(downAfterFailure && m.isPlaying && w.restarts == 1,
        @"a failed restart is retried until playout runs again");
  [w stop];

  // Still failing: bounded tries, then the next change tries again.
  fakeRate = 48000;
  m = playing();
  w = watching(m);
  m.failInitPlayout = 100;
  fakeRate = 24000;
  [w formatMayHaveChanged];
  Wait(^{ return NO; }, 5);
  const NSUInteger tries = Count(m.calls, @"initPlayout");
  m.failInitPlayout = 0;
  [w formatMayHaveChanged];
  Wait(^{ return (BOOL)m.isPlaying; }, 2);
  Check(tries == 4 && m.isPlaying && w.restarts == 1,
        [NSString stringWithFormat:@"retries stop after 4 (%lu) and a later change restarts",
                                   (unsigned long)tries]);
  [w stop];
  Wait(^{ return NO; }, 0.2);
}

static int RunDevices(void) {
  RTCPeerConnectionFactory *factory = [[RTCPeerConnectionFactory alloc]
      initWithAudioDeviceModuleType:(RTCAudioDeviceModuleType)0
              bypassVoiceProcessing:YES
                     encoderFactory:nil
                     decoderFactory:nil
              audioProcessingModule:AudioManager.sharedInstance.audioProcessingModule];
  RTCAudioDeviceModule *adm = factory.audioDeviceModule;

  // A pick while the module is down waits for the next connection, and comes
  // back after the module forgot it with its last connection.
  NSString *lastUid = nil, *lastId = nil;
  for (NSNumber *n in AllDevices()) {
    if (!HasStreams(n.unsignedIntValue, kAudioDevicePropertyScopeInput)) continue;
    lastUid = StringProp(n.unsignedIntValue, kAudioDevicePropertyDeviceUID);
    lastId = n.stringValue;
  }
  // The m144 module listed nothing before its first connection; WebRTC-SDK
  // 150.7871.10 lists the devices at once. Either way the pick is kept.
  const BOOL listedEarly = adm.inputDevices.count > 0;
  Check([MacAdmDevices pickInput:lastUid on:adm], @"a pick before any connection is kept");
  RTCPeerConnection *pc = OpenConnection(factory);
  if (!listedEarly) {
    Check([adm.inputDevice.deviceId isEqualToString:@"default"], @"the module comes up on default");
  }
  [MacAdmDevices applyPicksOn:adm];
  Check([adm.inputDevice.deviceId isEqualToString:lastId] && !adm.isRecordingInitialized,
        [NSString stringWithFormat:@"the kept pick lands once a connection exists (%@)",
                                   adm.inputDevice.name]);
  [pc close];
  pc = OpenConnection(factory);
  [MacAdmDevices applyPicksOn:adm];
  Check([adm.inputDevice.deviceId isEqualToString:lastId],
        @"the pick lands again after the module forgot it");
  adm.inputDevice = adm.inputDevices.firstObject;
  Check([MacAdmDevices pickInput:lastUid on:adm] &&
            [adm.inputDevice.deviceId isEqualToString:lastId],
        @"a pick while the module is up lands at once");
  Check(![MacAdmDevices pickInput:@"no-such-device" on:adm], @"an unknown mic is refused");

  // Dart's ids are CoreAudio UIDs; the module's are "default" or the decimal id.
  for (int input = 0; input < 2; input++) {
    NSArray<RTCIODevice *> *list = input ? adm.inputDevices : adm.outputDevices;
    const AudioObjectPropertyScope scope =
        input ? kAudioDevicePropertyScopeInput : kAudioDevicePropertyScopeOutput;
    int mapped = 0, devices = 0;
    for (NSNumber *n in AllDevices()) {
      if (!HasStreams(n.unsignedIntValue, scope)) continue;
      NSString *uid = StringProp(n.unsignedIntValue, kAudioDevicePropertyDeviceUID);
      if (uid.length == 0) continue;
      devices++;
      RTCIODevice *d = [MacAdmDevices device:uid among:list];
      if ([d.deviceId isEqualToString:n.stringValue]) mapped++;
    }
    Check(devices > 0 && mapped == devices,
          [NSString stringWithFormat:@"every %@ UID maps to the module's own entry (%d of %d)",
                                     input ? @"input" : @"output", mapped, devices]);
    Check([[MacAdmDevices device:@"default" among:list].deviceId isEqualToString:@"default"],
          @"the module's own id still resolves");
    Check([MacAdmDevices device:@"no-such-device" among:list] == nil &&
              [MacAdmDevices device:@"" among:list] == nil,
          @"an unknown or empty id resolves to nothing");
  }

  [pc close];

  // Running sides move by stop, set, init, start; an idle side only by set.
  RTCIODevice *a = Dev(@"11", YES), *b = Dev(@"12", YES);
  ModelAdm *m = [ModelAdm new];
  m.inputDevice = a;
  [m initRecording];
  [m startRecording];
  [m.calls removeAllObjects];
  BOOL ok = [MacAdmDevices useInput:b on:(RTCAudioDeviceModule *)(id)m];
  Check(ok && m.isRecording && m.recordingOn == b &&
            [m.calls isEqualToArray:@[ @"stopRecording", @"setInput", @"initRecording",
                                       @"startRecording" ]],
        [NSString stringWithFormat:@"a running recording moves to the new mic (%@)",
                                   [m.calls componentsJoinedByString:@","]]);
  [m stopRecording];
  m.inputDevice = a;
  [m initRecording];
  [m.calls removeAllObjects];
  ok = [MacAdmDevices useInput:b on:(RTCAudioDeviceModule *)(id)m];
  Check(ok && m.isRecordingInitialized && !m.isRecording && m.inputDevice == b &&
            [m.calls isEqualToArray:@[ @"stopRecording", @"setInput", @"initRecording" ]],
        @"an initialized recording moves and stays unstarted");
  [m.calls removeAllObjects];
  ok = [MacAdmDevices useInput:b on:(RTCAudioDeviceModule *)(id)m];
  Check(ok && m.calls.count == 0, @"the mic in use already is left alone");

  RTCIODevice *x = Dev(@"21", NO), *y = Dev(@"22", NO);
  m.outputDevice = x;
  [m initPlayout];
  [m startPlayout];
  [m.calls removeAllObjects];
  ok = [MacAdmDevices useOutput:y on:(RTCAudioDeviceModule *)(id)m];
  Check(ok && m.isPlaying && m.playingOn == y &&
            [m.calls isEqualToArray:@[ @"stopPlayout", @"setOutput", @"initPlayout",
                                       @"startPlayout" ]],
        [NSString stringWithFormat:@"running playout moves to the new output (%@)",
                                   [m.calls componentsJoinedByString:@","]]);
  [m.calls removeAllObjects];
  ok = [MacAdmDevices useOutput:y on:(RTCAudioDeviceModule *)(id)m];
  Check(ok && m.calls.count == 0, @"the output in use already is left alone");

  // A device that will not run: the side goes back to where it was, NO.
  m.badDevice = @"13";
  ok = [MacAdmDevices useInput:Dev(@"13", YES) on:(RTCAudioDeviceModule *)(id)m];
  Check(!ok && m.isRecording == NO && m.isRecordingInitialized && m.inputDevice == b,
        @"an initialized recording whose new mic fails stays on the old one");
  [m startRecording];
  ok = [MacAdmDevices useInput:Dev(@"13", YES) on:(RTCAudioDeviceModule *)(id)m];
  Check(!ok && m.isRecording && m.recordingOn == b,
        @"a running recording whose new mic fails keeps running on the old one");
  m.badDevice = @"23";
  ok = [MacAdmDevices useOutput:Dev(@"23", NO) on:(RTCAudioDeviceModule *)(id)m];
  Check(!ok && m.isPlaying && m.playingOn == y,
        @"running playout whose new output fails keeps playing on the old one");
  m.badDevice = nil;

  RunWatchModel();

  if (gFailures) {
    printf("adm-device-darwin: FAILED\n");
    return 1;
  }
  printf("adm-device-darwin: passed\n");
  return 0;
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  @autoreleasepool {
    const char *mode = argc > 1 ? argv[1] : "rate";
    if (strcmp(mode, "devices") == 0) return RunDevices();
    gMonitor = FindMonitor();
    if (gMonitor == kAudioObjectUnknown) {
      printf("adm-rate-darwin: skipped (no Odyssey G40B output on this Mac)\n");
      return 0;
    }
    if (strcmp(mode, "restore") == 0) {
      RestoreMonitor();
      return NominalRate(gMonitor) == 48000 ? 0 : 1;
    }
    return RunRate();
  }
}
