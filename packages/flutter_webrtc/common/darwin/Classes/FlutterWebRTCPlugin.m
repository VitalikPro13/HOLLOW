#import "FlutterWebRTCPlugin.h"
#import "AudioUtils.h"
#import "CameraUtils.h"

#import "FlutterRTCDataChannel.h"
#import "FlutterDataPacketCryptor.h"
#import "FlutterRTCDesktopCapturer.h"
#import "FlutterRTCMediaStream.h"
#import "FlutterRTCPeerConnection.h"
#import "FlutterRTCVideoRenderer.h"
#import "FlutterRTCFrameCryptor.h"
#if TARGET_OS_IPHONE
#import "FlutterRTCMediaRecorder.h"
#endif
#if TARGET_OS_IPHONE || TARGET_OS_OSX
#import "FlutterRTCVideoPlatformViewFactory.h"
#import "FlutterRTCVideoPlatformViewController.h"
#endif
#import "AudioManager.h"

#import <AVFoundation/AVFoundation.h>
#import <WebRTC/RTCFieldTrials.h>
#import <WebRTC/WebRTC.h>

#import <WebRTC/RTCLogging.h>
#import <WebRTC/RTCCallbackLogger.h>

#if TARGET_OS_OSX || TARGET_OS_MACCATALYST
#import <CoreGraphics/CoreGraphics.h>
#endif

#import "LocalTrack.h"
#import "LocalAudioTrack.h"
#import "LocalVideoTrack.h"
#import "CameraFilter.h"
#import "VideoProcessingAdapter.h"
#import "CaptureGainProcessor.h"
#import "ScreenAudioPlayer.h"
#if TARGET_OS_OSX
#import "MacScreenShareAudioTap.h"
#import "MacScreenShareAudioCapturer.h"
#import "MacAudioDevices.h"
#import "MacAdmDevices.h"
#import "MacRecordingAudioDevice.h"
#import "MacScreenRecorder.h"
#import <objc/runtime.h>
#endif

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wprotocol"

@interface VideoEncoderFactory : RTCDefaultVideoEncoderFactory
@end

@interface VideoDecoderFactory : RTCDefaultVideoDecoderFactory
@end

@interface VideoEncoderFactorySimulcast : RTCVideoEncoderFactorySimulcast
@end

NSArray<RTC_OBJC_TYPE(RTCVideoCodecInfo) *>* motifyH264ProfileLevelId(
    NSArray<RTC_OBJC_TYPE(RTCVideoCodecInfo) *>* codecs) {
  NSMutableArray* newCodecs = [[NSMutableArray alloc] init];
  NSInteger count = codecs.count;
  for (NSInteger i = 0; i < count; i++) {
    RTC_OBJC_TYPE(RTCVideoCodecInfo)* info = [codecs objectAtIndex:i];
    if ([info.name isEqualToString:kRTCVideoCodecH264Name]) {
      NSString* hexString = info.parameters[@"profile-level-id"];
      RTCH264ProfileLevelId* profileLevelId =
          [[RTCH264ProfileLevelId alloc] initWithHexString:hexString];
      if (profileLevelId.level < RTCH264Level5_1) {
        RTCH264ProfileLevelId* newProfileLevelId =
            [[RTCH264ProfileLevelId alloc] initWithProfile:profileLevelId.profile
                                                     level:RTCH264Level5_1];
        // NSLog(@"profile-level-id: %@ => %@", hexString, [newProfileLevelId hexString]);
        NSMutableDictionary* parametersCopy = [[NSMutableDictionary alloc] init];
        [parametersCopy addEntriesFromDictionary:info.parameters];
        [parametersCopy setObject:[newProfileLevelId hexString] forKey:@"profile-level-id"];
        [newCodecs insertObject:[[RTCVideoCodecInfo alloc] initWithName:kRTCVideoCodecH264Name
                                                             parameters:parametersCopy]
                        atIndex:i];
      } else {
        [newCodecs insertObject:info atIndex:i];
      }
    } else {
      [newCodecs insertObject:info atIndex:i];
    }
  }
  return newCodecs;
}

@implementation VideoEncoderFactory
- (NSArray<RTC_OBJC_TYPE(RTCVideoCodecInfo) *>*)supportedCodecs {
  NSArray<RTC_OBJC_TYPE(RTCVideoCodecInfo)*>* codecs = [super supportedCodecs];
  return motifyH264ProfileLevelId(codecs);
}
@end

@implementation VideoDecoderFactory
- (NSArray<RTC_OBJC_TYPE(RTCVideoCodecInfo) *>*)supportedCodecs {
  NSArray<RTC_OBJC_TYPE(RTCVideoCodecInfo)*>* codecs = [super supportedCodecs];
  return motifyH264ProfileLevelId(codecs);
}
@end

@implementation VideoEncoderFactorySimulcast
- (NSArray<RTC_OBJC_TYPE(RTCVideoCodecInfo) *>*)supportedCodecs {
  NSArray<RTC_OBJC_TYPE(RTCVideoCodecInfo)*>* codecs = [super supportedCodecs];
  return motifyH264ProfileLevelId(codecs);
}
@end

#if TARGET_OS_IPHONE
// Hollow fork (#154): remote audio track ids per peer connection id, for the
// safety net. Main thread only: the RTCPeerConnectionDelegate callbacks run on
// WebRTC's signaling thread and hop here, so the net never reads a dictionary
// another thread writes.
static NSMutableDictionary<NSString*, NSMutableSet<NSString*>*>* gHollowRemoteAudio;
#endif

void hollowNoteRemoteAudio(NSString* _Nullable peerConnectionId,
                           NSString* _Nullable trackId,
                           BOOL added) {
#if TARGET_OS_IPHONE
  if (peerConnectionId == nil || trackId == nil) {
    return;
  }
  dispatch_async(dispatch_get_main_queue(), ^{
    if (gHollowRemoteAudio == nil) {
      gHollowRemoteAudio = [NSMutableDictionary new];
    }
    NSMutableSet<NSString*>* tracks = gHollowRemoteAudio[peerConnectionId];
    if (added) {
      if (tracks == nil) {
        tracks = [NSMutableSet new];
        gHollowRemoteAudio[peerConnectionId] = tracks;
      }
      [tracks addObject:trackId];
    } else if (tracks != nil) {
      [tracks removeObject:trackId];
      if (tracks.count == 0) {
        [gHollowRemoteAudio removeObjectForKey:peerConnectionId];
      }
    }
  });
#endif
}

void postEvent(FlutterEventSink _Nullable sink, id _Nullable event) {
    if (sink == nil) {
        NSLog(@"postEvent: sink is nil, skipping event dispatch");
        return;
    }
    dispatch_async(dispatch_get_main_queue(), ^{
      sink(event);
    });
}

// Dedicated stream handler for the screen-share-audio PCM EventChannel
// ("FlutterWebRTC/ScreenShareAudio"). Holds the Dart sink and forwards raw
// interleaved s16 PCM (48k stereo) chunks — from MacScreenShareAudioCapturer
// on macOS, or from the ReplayKit broadcast extension's app-audio messages
// on iOS (relayed via hollowForwardScreenShareAudioPcm:).
@interface HollowScreenAudioStreamHandler : NSObject <FlutterStreamHandler>
// Atomic: the capture thread reads it while the main thread clears it.
@property(atomic, copy, nullable) FlutterEventSink sink;
@end

@implementation HollowScreenAudioStreamHandler
- (FlutterError * _Nullable)onListenWithArguments:(id)arguments
                                        eventSink:(FlutterEventSink)events {
  self.sink = events;
  return nil;
}
- (FlutterError * _Nullable)onCancelWithArguments:(id)arguments {
  self.sink = nil;
  return nil;
}
@end

// Hollow fork: serial queue for AUDIO track enable/volume ops. Setting
// RTCMediaStreamTrack.isEnabled (and RTCAudioSource.volume / the .source
// getter) is a SYNCHRONOUS proxy hop onto WebRTC's signaling thread, and
// for the local mic this build's LiveKit core releases the microphone
// while all audio tracks are disabled (the OS mic indicator turns off on
// mute) — a full audio-unit/HAL round trip per mute/unmute. With
// Flutter's merged UI/platform thread that blocks the whole UI for the
// duration (proven on Android: 2+ s Pixel mute freeze, 2026-07-18 —
// mirror of audioTrackOpExecutor in MethodCallHandlerImpl.java, KEEP IN
// SYNC). The ObjC wrapper retains the native track, so an op queued
// across a teardown is safe — it just applies to a detached track.
static dispatch_queue_t HollowAudioTrackOpQueue(void) {
  static dispatch_queue_t queue;
  static dispatch_once_t once;
  dispatch_once(&once, ^{
    queue = dispatch_queue_create("com.cloudwebrtc.webrtc.audioTrackOp",
                                  DISPATCH_QUEUE_SERIAL);
  });
  return queue;
}

// [SENTINEL] enqueue->run latency watchdog for HollowAudioTrackOpQueue: the
// queue keeps a congested signaling thread from freezing the UI, but an op
// waiting >500 ms is still an anomaly worth ONE line per episode (the latch
// re-arms once ops run promptly again). KEEP IN SYNC with runAudioTrackOp in
// MethodCallHandlerImpl.java.
static void HollowRunAudioTrackOp(NSString* opName, dispatch_block_t block) {
  const CFAbsoluteTime enqueuedAt = CFAbsoluteTimeGetCurrent();
  dispatch_async(HollowAudioTrackOpQueue(), ^{
    // Serial queue — this static latch is only ever touched sequentially.
    static BOOL congested = NO;
    const double waitMs = (CFAbsoluteTimeGetCurrent() - enqueuedAt) * 1000.0;
    if (waitMs > 500.0) {
      if (!congested) {
        congested = YES;
        NSLog(@"[SENTINEL] audioTrackOp %@ enqueue->run %.0fms (signaling "
              @"thread congested)",
              opName, waitMs);
      }
    } else if (waitMs < 100.0) {
      congested = NO;
    }
    block();
  });
}

// A method-call argument as a string: a Dart null arrives as NSNull.
static NSString* HollowStringArg(id value) {
  return [value isKindOfClass:[NSString class]] ? (NSString*)value : nil;
}

// libwebrtc builds a new transceiver's media channel without checking that the
// connection is still open, and Close() has already freed the Call that channel
// is given, so adding a track to a closed connection crashes (EXC_BAD_ACCESS in
// WebRtcVoiceSendChannel; upstream #2253). A closed connection stays registered
// until peerConnectionDispose, so the call is rejected instead.
static BOOL FlutterWebRTCRejectClosedPeerConnection(RTCPeerConnection* peerConnection,
                                                    NSString* method,
                                                    FlutterResult result) {
  if (!peerConnection.closedByPlugin) {
    return NO;
  }
  result([FlutterError errorWithCode:[NSString stringWithFormat:@"%@Failed", method]
                             message:@"Error: peerConnection is closed!"
                             details:nil]);
  return YES;
}

@implementation FlutterWebRTCPlugin {
#pragma clang diagnostic pop
  FlutterMethodChannel* _methodChannel;
  FlutterEventSink _eventSink;
  FlutterEventChannel* _eventChannel;
  FlutterEventChannel* _screenAudioEventChannel;
  HollowScreenAudioStreamHandler* _screenAudioStreamHandler;
  id _registry;
  id _messenger;
  id _textures;
  BOOL _speakerOn;
  BOOL _speakerOnButPreferBluetooth;
  AVAudioSessionPort _preferredInput;
  AudioManager* _audioManager;
#if TARGET_OS_IPHONE || TARGET_OS_OSX
  FlutterRTCVideoPlatformViewFactory *_platformViewFactory;
#endif

  RTC_OBJC_TYPE(RTCCallbackLogger) * loggerCallback;

  // Hollow fork: post-APM voice chain glue, driven by setVoiceChain.
  // Registered on the shared capture-post-processing adapter.
  CaptureGainProcessor* _captureGainProcessor;

  // Hollow fork: media-path PCM player for received screen-share audio, driven
  // by startScreenAudioPlayer / writeScreenAudioPcm / stopScreenAudioPlayer.
  ScreenAudioPlayer* _screenAudioPlayer;

#if TARGET_OS_OSX
  // Hollow fork: restarts playout when its device changes format (AirPods
  // HFP), which the stock CoreAudio module refuses to follow.
  MacAdmFormatWatch* _admFormatWatch;
#endif

  // Hollow fork (#154): the CallKit-mode safety net's once-a-second check.
  BOOL _hollowNetArmed;
  CFAbsoluteTime _hollowNetSince;

  // Hollow fork: the event channels of each connection closed and not yet
  // disposed (Dart cancels in between), by connection id. Main thread only.
  // A registered handler holds its connection or channel for good.
  NSMutableDictionary<NSString*, NSArray<FlutterEventChannel*>*>* _closedChannels;
}

static FlutterWebRTCPlugin *sharedSingleton;

// Process-global so it can be set from native code (e.g. another plugin) before
// this plugin is even registered. Defaults to enabled. See
// +setAudioSessionManagementEnabled:.
static BOOL gAudioSessionManagementEnabled = YES;

// Process-global RTCAudioDeviceModuleDelegate, set by an embedding plugin
// (e.g. livekit_client) before the factory is created so it can own the audio
// device module's engine-lifecycle callbacks. Held weakly — the embedder
// retains it. See +setAudioDeviceModuleObserver:.
static __weak id<RTCAudioDeviceModuleDelegate> gAudioDeviceModuleObserver = nil;

+ (FlutterWebRTCPlugin *)sharedSingleton
{
  @synchronized(self)
  {
    return sharedSingleton;
  }
}

+ (void)setAudioSessionManagementEnabled:(BOOL)enabled {
  gAudioSessionManagementEnabled = enabled;
}

+ (void)setAudioDeviceModuleObserver:(id<RTCAudioDeviceModuleDelegate>)observer {
  gAudioDeviceModuleObserver = observer;
}

- (BOOL)audioSessionManagementEnabled {
  return gAudioSessionManagementEnabled;
}

@synthesize messenger = _messenger;
@synthesize eventSink = _eventSink;
@synthesize preferredInput = _preferredInput;
@synthesize audioManager = _audioManager;

+ (void)registerWithRegistrar:(NSObject<FlutterPluginRegistrar>*)registrar {
  FlutterMethodChannel* channel =
      [FlutterMethodChannel methodChannelWithName:@"FlutterWebRTC.Method"
                                  binaryMessenger:[registrar messenger]];
#if TARGET_OS_IPHONE
  UIViewController* viewController = (UIViewController*)registrar.messenger;
#endif
  FlutterWebRTCPlugin* instance =
      [[FlutterWebRTCPlugin alloc] initWithChannel:channel
                                         registrar:registrar
                                         messenger:[registrar messenger]
#if TARGET_OS_IPHONE
                                    viewController:viewController
#endif
                                      withTextures:[registrar textures]];
  [registrar addMethodCallDelegate:instance channel:channel];
}

- (instancetype)initWithChannel:(FlutterMethodChannel*)channel
                      registrar:(NSObject<FlutterPluginRegistrar>*)registrar
                      messenger:(NSObject<FlutterBinaryMessenger>*)messenger
#if TARGET_OS_IPHONE
                 viewController:(UIViewController*)viewController
#endif
                   withTextures:(NSObject<FlutterTextureRegistry>*)textures {

  self = [super init];
  sharedSingleton = self;

  FlutterEventChannel* eventChannel =
      [FlutterEventChannel eventChannelWithName:@"FlutterWebRTC.Event" binaryMessenger:messenger];
  [eventChannel setStreamHandler:self];

  if (self) {
    _methodChannel = channel;
    _registry = registrar;
    _textures = textures;
    _messenger = messenger;
    _speakerOn = NO;
    _speakerOnButPreferBluetooth = NO;
    _eventChannel = eventChannel;
    _screenAudioStreamHandler = [[HollowScreenAudioStreamHandler alloc] init];
    _screenAudioEventChannel =
        [FlutterEventChannel eventChannelWithName:@"FlutterWebRTC/ScreenShareAudio"
                                  binaryMessenger:messenger];
    [_screenAudioEventChannel setStreamHandler:_screenAudioStreamHandler];
    _audioManager = AudioManager.sharedInstance;

    // Hollow fork: install the post-APM voice chain glue (hollow_core's Rust
    // chain). The capturePostProcessingAdapter is process-global, so this
    // covers DM calls and voice channels alike. Driven via setVoiceChain.
    _captureGainProcessor = [[CaptureGainProcessor alloc] init];
    [_audioManager.capturePostProcessingAdapter addProcessing:_captureGainProcessor];

#if TARGET_OS_IPHONE
    _preferredInput = AVAudioSessionPortHeadphones;
    self.viewController = viewController;

    // Hollow fork: bake MixWithOthers into libwebrtc's own session template
    // (it re-applies webRTCConfiguration whenever its audio unit restarts,
    // which would drop the flag set by AudioUtils), by the ONE rule: on while
    // no CallKit call owns the session, off under one (#154). Without it,
    // another app's non-mixable playback INTERRUPTS a non-CallKit call session
    // and a backgrounded call collapses (device-proven 2026-07-05).
    RTCAudioSessionConfiguration* webRTCConfig =
        [RTCAudioSessionConfiguration webRTCConfiguration];
    webRTCConfig.categoryOptions = [HollowCallAudio categoryOptions:webRTCConfig.categoryOptions];
    [RTCAudioSessionConfiguration setWebRTCConfiguration:webRTCConfig];
#endif
#if TARGET_OS_IPHONE || TARGET_OS_OSX
    _platformViewFactory  = [[FlutterRTCVideoPlatformViewFactory alloc] initWithMessenger:messenger];
    [registrar registerViewFactory:_platformViewFactory withId:FlutterRTCVideoPlatformViewFactoryID];
#endif
  }

  NSDictionary* fieldTrials = @{kRTCFieldTrialUseNWPathMonitor : kRTCFieldTrialEnabledValue};
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
  RTCInitFieldTrialDictionary(fieldTrials);
#pragma clang diagnostic pop

  self.peerConnections = [NSMutableDictionary new];
  self.localStreams = [NSMutableDictionary new];
  // Locked: ensureAudioSession reads it on WebRTC's signaling thread.
  self.localTracks = [HollowLockedDictionary new];
  self.renders = [NSMutableDictionary new];
  self.frameCryptors = [NSMutableDictionary new];
  self.dataCryptors = [NSMutableDictionary new];
  self.keyProviders = [NSMutableDictionary new];
  self.videoCapturerStopHandlers = [NSMutableDictionary new];
  self.cameras = [NSMutableDictionary new];
  self.recorders = [NSMutableDictionary new];
#if TARGET_OS_IPHONE
  self.focusMode = @"locked";
  self.exposureMode = @"locked";
  AVAudioSession* session = [AVAudioSession sharedInstance];
  [[NSNotificationCenter defaultCenter] addObserver:self
                                           selector:@selector(didSessionRouteChange:)
                                               name:AVAudioSessionRouteChangeNotification
                                             object:session];
#endif

  // Observe audio device module events.
  _peerConnectionFactory.audioDeviceModule.observer = self;

  return self;
}

- (void)detachFromEngineForRegistrar:(NSObject<FlutterPluginRegistrar>*)registrar {
  for (RTCPeerConnection* peerConnection in _peerConnections.allValues) {
    for (RTCDataChannel* dataChannel in peerConnection.dataChannels.allValues) {
      dataChannel.eventSink = nil;
    }
    peerConnection.eventSink = nil;
  }
  self.eventSink = nil;
}

#pragma mark - FlutterStreamHandler methods

#pragma clang diagnostic ignored "-Wobjc-protocol-method-implementation"
- (FlutterError* _Nullable)onCancelWithArguments:(id _Nullable)arguments {
  self.eventSink = nil;
  return nil;
}

#pragma clang diagnostic ignored "-Wobjc-protocol-method-implementation"
- (FlutterError* _Nullable)onListenWithArguments:(id _Nullable)arguments
                                       eventSink:(nonnull FlutterEventSink)sink {
  self.eventSink = sink;
  return nil;
}

- (void)didSessionRouteChange:(NSNotification*)notification {
#if TARGET_OS_IPHONE
  NSDictionary* interuptionDict = notification.userInfo;
  NSInteger routeChangeReason =
      [[interuptionDict valueForKey:AVAudioSessionRouteChangeReasonKey] integerValue];
  if (self.eventSink &&
      (routeChangeReason == AVAudioSessionRouteChangeReasonNewDeviceAvailable ||
       routeChangeReason == AVAudioSessionRouteChangeReasonOldDeviceUnavailable ||
       routeChangeReason == AVAudioSessionRouteChangeReasonCategoryChange ||
       routeChangeReason == AVAudioSessionRouteChangeReasonOverride)) {
    postEvent(self.eventSink, @{@"event" : @"onDeviceChange"});
  }

  // Hollow fork: self-heal the loudspeaker route on ANY route change —
  // session reconfigurations (libwebrtc audio-unit restarts, category
  // re-sets on track churn, a screen share's PC + AudioQueue bring-up) can
  // land the output back on the RECEIVER even though the user chose
  // speaker, and iOS reports several of these with reason 'unknown', so a
  // reason filter misses them. The receiver check inside the helper is the
  // real guard. Async: never mutate the session from inside the
  // route-change notification (CoreAudio re-entrancy).
  // One exception (#154, RISK iOS-1): the person picked the receiver in the
  // system call UI (an override while the app is not in front). That is
  // their choice; speaker mode ends instead of being fought.
  const BOOL systemPick =
      routeChangeReason == AVAudioSessionRouteChangeReasonOverride &&
      [HollowCallAudio callKitCalls] > 0;
  dispatch_async(dispatch_get_main_queue(), ^{
    if (systemPick &&
        [UIApplication sharedApplication].applicationState != UIApplicationStateActive &&
        [self hollowOutputOnReceiver]) {
      self->_speakerOn = NO;
      self->_speakerOnButPreferBluetooth = NO;
      return;
    }
    [self healSpeakerRouteIfClobbered];
  });
#endif
}

#if TARGET_OS_IPHONE
- (BOOL)hollowOutputOnReceiver {
  for (AVAudioSessionPortDescription* output in
       [AVAudioSession sharedInstance].currentRoute.outputs) {
    if ([output.portType isEqualToString:AVAudioSessionPortBuiltInReceiver]) {
      return YES;
    }
  }
  return NO;
}

// Hollow fork (#154, DESIGN_OS_CALLS 2.4b): fail open natively. A call whose
// audio nobody enabled for 3 s while no CallKit call exists (none requested,
// live or held, so a pending start or a hold is never overridden) gets the
// session from HollowCallAudio, whatever Dart did or missed.
- (void)hollowArmSafetyNet {
  if (_hollowNetArmed || ![HollowCallAudio callKitMode]) {
    return;
  }
  _hollowNetArmed = YES;
  _hollowNetSince = 0;
  dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(1.0 * NSEC_PER_SEC)),
                 dispatch_get_main_queue(), ^{
                   [self hollowSafetyNetTick];
                 });
}

- (void)hollowSafetyNetTick {
  if (![self hollowNeedsCallAudio]) {
    _hollowNetArmed = NO;
    _hollowNetSince = 0;
    [HollowCallAudio setSafetyNet:NO];
    return;
  }
  const CFAbsoluteTime now = CFAbsoluteTimeGetCurrent();
  if ([HollowCallAudio callKitCalls] > 0) {
    // A CallKit call owns the audio (requested, live or held): never the net.
    _hollowNetSince = 0;
    [HollowCallAudio setSafetyNet:NO];
  } else if ([RTCAudioSession sharedInstance].isAudioEnabled) {
    _hollowNetSince = 0;
  } else if (_hollowNetSince == 0) {
    _hollowNetSince = now;
  } else if (now - _hollowNetSince >= 3.0) {
    NSLog(@"[HOLLOW-OSCALL] safety net: call audio was off for 3 s with no OS call; enabling it");
    _hollowNetSince = 0;
    [HollowCallAudio setSafetyNet:YES];
  }
  dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(1.0 * NSEC_PER_SEC)),
                 dispatch_get_main_queue(), ^{
                   [self hollowSafetyNetTick];
                 });
}

// A local audio track or a received voice: a data-channel-only connection (a
// file transfer, share data) never needs the call session.
- (BOOL)hollowNeedsCallAudio {
  if ([self hasLocalAudioTrack]) {
    return YES;
  }
  for (NSString* peerConnectionId in gHollowRemoteAudio.allKeys) {
    if (_peerConnections[peerConnectionId] == nil) {
      // Closed: its tracks went with it.
      [gHollowRemoteAudio removeObjectForKey:peerConnectionId];
    } else if (gHollowRemoteAudio[peerConnectionId].count > 0) {
      return YES;
    }
  }
  return NO;
}
#endif

#if TARGET_OS_IPHONE
// Hollow fork: keep the speaker-mode route honest across route changes. Two
// wrong states are healed, both by re-running setSpeakerphoneOn: (which picks
// the correct port override for the hardware that is attached right now):
//
//  (a) output landed on the RECEIVER despite speaker mode — a session
//      reconfiguration clobbered our override; re-assert the loudspeaker.
//  (b) output is pinned to the BUILT-IN SPEAKER while a headset/BT/USB device
//      is attached — a stale override is stranding the user in silent
//      headphones; release it so the headset takes the call.
//
// Speaker-OFF needs no healing (the receiver is the session default).
// Debounced so a misbehaving session can't loop us.
- (void)healSpeakerRouteIfClobbered {
  if (!_speakerOn || !self.audioSessionManagementEnabled) {
    return;
  }
  static CFAbsoluteTime lastHeal = 0;
  const CFAbsoluteTime now = CFAbsoluteTimeGetCurrent();
  if (now - lastHeal < 0.9) {
    return;
  }
  BOOL onReceiver = NO;
  BOOL onBuiltInSpeaker = NO;
  for (AVAudioSessionPortDescription* output in
       [AVAudioSession sharedInstance].currentRoute.outputs) {
    if ([output.portType isEqualToString:AVAudioSessionPortBuiltInReceiver]) {
      onReceiver = YES;
    } else if ([output.portType
                   isEqualToString:AVAudioSessionPortBuiltInSpeaker]) {
      onBuiltInSpeaker = YES;
    }
  }
  const BOOL strandedOnSpeaker =
      onBuiltInSpeaker && [AudioUtils hasExternalAudioRoute];
  if (onReceiver || strandedOnSpeaker) {
    lastHeal = now;
    NSLog(@"[SENTINEL] speaker route wrong (%@) — re-applying route policy",
          onReceiver ? @"output on receiver"
                     : @"loudspeaker pinned over a connected headset");
    [AudioUtils setSpeakerphoneOn:YES];
  }
}
#endif

-(void) initLoggerCallback:(RTCLoggingSeverity)severity {
  // Hollow fork: RTCCallbackLogger registers its sink at the severity it holds
  // when start: runs and ignores later changes, so the stock order (start, then
  // severity) forwarded every INFO line (ICE passwords, SFrame key derivations)
  // whatever Dart asked for. Severity goes first; a change restarts the sink.
  // Pinned by run_native_tests.sh log-sink-severity-darwin.
  if (loggerCallback != nil) {
    if (loggerCallback.severity == severity) return;
    [loggerCallback stop];
  } else {
    loggerCallback = [RTC_OBJC_TYPE(RTCCallbackLogger) new];
  }
  loggerCallback.severity = severity;
  [loggerCallback start:^(NSString *logMessage) {
    postEvent(self.eventSink, @{
      @"event" : @"onLogData",
      @"data" : logMessage
    });
  }];
}

// Hollow fork: every Dart call runs initialize first with the listener's
// severity, "none" unless someone set a logger; "none" there must not stop
// the sink setLogSeverity started, or no native line reaches the log after
// the first call (as common/cpp does). Pinned by log-sink-severity-darwin.
-(void) initializeLogSeverity:(NSString*)severityStr {
  if (severityStr.length == 0 || [@"none" isEqualToString:severityStr]) return;
  [self initLoggerCallback:[self str2LogSeverity:severityStr]];
}

-(RTCLoggingSeverity)str2LogSeverity:(NSString*)str {
  if ([@"verbose" isEqualToString:str]) {
    return RTCLoggingSeverityVerbose;
  } else if ([@"info" isEqualToString:str]) {
    return RTCLoggingSeverityInfo;
  } else if ([@"warning" isEqualToString:str]) {
    return RTCLoggingSeverityWarning;
  } else if ([@"error" isEqualToString:str]) {
    return RTCLoggingSeverityError;
  } else if ([@"none" isEqualToString:str]) {
    return RTCLoggingSeverityNone;
  }

  return RTCLoggingSeverityNone;
}

- (void)initialize:(NSArray*)networkIgnoreMask
    bypassVoiceProcessing:(BOOL)bypassVoiceProcessing {

    if (!_peerConnectionFactory) {
        VideoDecoderFactory* decoderFactory = [[VideoDecoderFactory alloc] init];
        VideoEncoderFactory* encoderFactory = [[VideoEncoderFactory alloc] init];

        VideoEncoderFactorySimulcast* simulcastFactory =
            [[VideoEncoderFactorySimulcast alloc] initWithPrimary:encoderFactory fallback:encoderFactory];

        // Audio device module selection differs per platform:
        //
        // iOS: AVAudioEngine ADM (RTCAudioDeviceModuleTypeAudioEngine) — required
        // because the CoreAudio ADM crashes when NSMicrophoneUsageDescription is
        // absent (#2007, #2009).
        //
        // macOS: CoreAudio ADM (value 0). The AudioEngine ADM null-derefs inside
        // -[AVAudioIONode setVoiceProcessingEnabled:] / AVAudioEngineImpl::
        // GetOutputNode() on WebRTC-SDK 144.7559.09 (EXC_BAD_ACCESS on a plain
        // voice call, macOS 15.x), so the 1.5.2 fork's switch to AudioEngine
        // regressed macOS. CoreAudio ADM is the proven-good path that shipped in
        // v0.5; it doesn't touch voice processing (we run our own makeup gain +
        // limiter via the audioProcessingModule anyway).
#if TARGET_OS_OSX
        RTCAudioDeviceModuleType audioDeviceModuleType = (RTCAudioDeviceModuleType)0;  // CoreAudio
#else
        RTCAudioDeviceModuleType audioDeviceModuleType = RTCAudioDeviceModuleTypeAudioEngine;
#if TARGET_OS_SIMULATOR
        // The AudioEngine ADM can expose a zero-rate input on the iOS Simulator
        // (upstream #2140).
        audioDeviceModuleType = RTCAudioDeviceModuleTypePlatformDefault;
#endif
#endif
        _peerConnectionFactory =
            [[RTCPeerConnectionFactory alloc] initWithAudioDeviceModuleType:audioDeviceModuleType
                                                      bypassVoiceProcessing:bypassVoiceProcessing
                                                             encoderFactory:simulcastFactory
                                                             decoderFactory:decoderFactory
                                                      audioProcessingModule:_audioManager.audioProcessingModule];

        // Allow an embedding plugin (e.g. livekit_client) to own the audio
        // device module's engine-lifecycle delegate. Only override the observer
        // when one is registered, leaving default behavior unchanged otherwise.
        if (gAudioDeviceModuleObserver != nil) {
            _peerConnectionFactory.audioDeviceModule.observer = gAudioDeviceModuleObserver;
        }

#if TARGET_OS_OSX
        // CoreAudio ADM requires explicit device initialization on macOS
        RTCAudioDeviceModule* audioDeviceModule = [_peerConnectionFactory audioDeviceModule];
        if (audioDeviceModule) {
            NSArray* inputDevices = [audioDeviceModule inputDevices];
            if (inputDevices.count > 0) {
                RTCIODevice* defaultInput = inputDevices[0];
                [audioDeviceModule setInputDevice:defaultInput];
                NSLog(@"CoreAudio ADM: Selected input device: %@", defaultInput.name);
            }
            NSArray* outputDevices = [audioDeviceModule outputDevices];
            if (outputDevices.count > 0) {
                RTCIODevice* defaultOutput = outputDevices[0];
                [audioDeviceModule setOutputDevice:defaultOutput];
                NSLog(@"CoreAudio ADM: Selected output device: %@", defaultOutput.name);
            }
        }
        if (audioDeviceModule) {
            _admFormatWatch = [[MacAdmFormatWatch alloc] initWithModule:audioDeviceModule];
            [_admFormatWatch start];
        }
#endif

        RTCPeerConnectionFactoryOptions *options = [[RTCPeerConnectionFactoryOptions alloc] init];
        for (NSString* adapter in networkIgnoreMask)
        {
            if ([@"adapterTypeEthernet" isEqualToString:adapter]) {
                options.ignoreEthernetNetworkAdapter = YES;
            } else if ([@"adapterTypeWifi" isEqualToString:adapter]) {
                options.ignoreWiFiNetworkAdapter = YES;
            } else if ([@"adapterTypeCellular" isEqualToString:adapter]) {
                options.ignoreCellularNetworkAdapter = YES;
            } else if ([@"adapterTypeVpn" isEqualToString:adapter]) {
                options.ignoreVPNNetworkAdapter = YES;
            } else if ([@"adapterTypeLoopback" isEqualToString:adapter]) {
                options.ignoreLoopbackNetworkAdapter = YES;
            } else if ([@"adapterTypeAny" isEqualToString:adapter]) {
                options.ignoreEthernetNetworkAdapter = YES;
                options.ignoreWiFiNetworkAdapter = YES;
                options.ignoreCellularNetworkAdapter = YES;
                options.ignoreVPNNetworkAdapter = YES;
                options.ignoreLoopbackNetworkAdapter = YES;
            }
        }

        [_peerConnectionFactory setOptions: options];
    }
}

- (void)handleMethodCall:(FlutterMethodCall*)call result:(FlutterResult)result {
#if TARGET_OS_IPHONE
  [self hollowArmSafetyNet];
#endif
  if ([@"initialize" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSDictionary* options = argsMap[@"options"];
    BOOL enableBypassVoiceProcessing = NO;
    if(options[@"bypassVoiceProcessing"] != nil){
        enableBypassVoiceProcessing = ((NSNumber*)options[@"bypassVoiceProcessing"]).boolValue;
    }
    NSArray* networkIgnoreMask = [NSArray new];
    if (options[@"networkIgnoreMask"] != nil) {
      networkIgnoreMask = ((NSArray*)options[@"networkIgnoreMask"]);
    }
    id severityStr = options[@"logSeverity"];
    [self initializeLogSeverity:[severityStr isKindOfClass:[NSString class]] ? severityStr : nil];

    [self initialize:networkIgnoreMask bypassVoiceProcessing:enableBypassVoiceProcessing];
    result(@"");
  } else if ([@"createPeerConnection" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSDictionary* configuration = argsMap[@"configuration"];
    NSDictionary* constraints = argsMap[@"constraints"];

    RTCPeerConnection* peerConnection = [self.peerConnectionFactory
        peerConnectionWithConfiguration:[self RTCConfiguration:configuration]
                            constraints:[self parseMediaConstraints:constraints]
                               delegate:self];

    peerConnection.remoteStreams = [HollowLockedDictionary new];
    peerConnection.remoteTracks = [HollowLockedDictionary new];
    peerConnection.dataChannels = [HollowLockedDictionary new];

    NSString* peerConnectionId = [[NSUUID UUID] UUIDString];
    peerConnection.flutterId = peerConnectionId;

    /*Create Event Channel.*/
    peerConnection.eventChannel = [FlutterEventChannel
        eventChannelWithName:[NSString stringWithFormat:@"FlutterWebRTC/peerConnectionEvent%@",
                                                        peerConnectionId]
             binaryMessenger:_messenger];
    [peerConnection.eventChannel setStreamHandler:peerConnection];

    self.peerConnections[peerConnectionId] = peerConnection;
#if TARGET_OS_OSX
    // Hollow fork: the module comes up with this connection on "default".
    [MacAdmDevices applyPicksLaterOn:self.peerConnectionFactory.audioDeviceModule];
#endif
    result(@{@"peerConnectionId" : peerConnectionId});
  } else if ([@"getUserMedia" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSDictionary* constraints = argsMap[@"constraints"];
    [self getUserMedia:constraints result:result];
  } else if ([@"getDisplayMedia" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSDictionary* constraints = argsMap[@"constraints"];
    [self getDisplayMedia:constraints result:result];
  } else if ([@"requestCapturePermission" isEqualToString:call.method]) {
#if TARGET_OS_OSX || TARGET_OS_MACCATALYST
    if (@available(macOS 10.15, macCatalyst 13.1, *)) {
      dispatch_async(dispatch_get_main_queue(), ^{
        if (CGPreflightScreenCaptureAccess()) {
          result(@(YES));
          return;
        }
        BOOL granted = CGRequestScreenCaptureAccess();
        result(@(granted));
      });
    } else {
      result(@(YES));
    }
#else
    result([FlutterError errorWithCode:@"ERROR"
                               message:@"Not supported on iOS"
                               details:nil]);
#endif
  } else if ([@"enableScreenShareSystemAudio" isEqualToString:call.method]) {
#if TARGET_OS_OSX
    NSError *err = nil;
    BOOL ok = [[MacScreenShareAudioTap sharedInstance] startWithError:&err];
    if (ok) {
      result(@(YES));
    } else {
      result([FlutterError errorWithCode:@"ENABLE_FAILED"
                                 message:err.localizedDescription ?: @"Failed to enable system audio tap"
                                 details:nil]);
    }
#else
    result([FlutterError errorWithCode:@"ERROR" message:@"macOS only" details:nil]);
#endif
  } else if ([@"disableScreenShareSystemAudio" isEqualToString:call.method]) {
#if TARGET_OS_OSX
    [[MacScreenShareAudioTap sharedInstance] stop];
    result(@(YES));
#else
    result([FlutterError errorWithCode:@"ERROR" message:@"macOS only" details:nil]);
#endif
  } else if ([@"startScreenShareAudioCapture" isEqualToString:call.method]) {
    // macOS 13.0–14.1 SEND path: ScreenCaptureKit audio-only capture -> PCM is
    // streamed to Dart over the FlutterWebRTC/ScreenShareAudio EventChannel,
    // where the bundled exe Opus-encodes it for the data channel.
#if TARGET_OS_OSX
    __weak HollowScreenAudioStreamHandler* handler = _screenAudioStreamHandler;
    NSError *err = nil;
    BOOL ok = [[MacScreenShareAudioCapturer sharedInstance]
        startWithCallback:^(NSData *pcm) {
          FlutterEventSink sink = handler.sink;
          if (sink == nil) return;
          FlutterStandardTypedData *data =
              [FlutterStandardTypedData typedDataWithBytes:pcm];
          dispatch_async(dispatch_get_main_queue(), ^{ sink(data); });
        }
                    error:&err];
    if (ok) {
      result(@(YES));
    } else {
      result([FlutterError errorWithCode:@"SCREEN_AUDIO_CAPTURE_FAILED"
                                 message:err.localizedDescription ?: @"Failed to start SCK audio capture"
                                 details:nil]);
    }
#elif TARGET_OS_IPHONE
    // iOS: nothing to start here — app audio arrives from the ReplayKit
    // broadcast extension over the App-Group socket whenever the user starts
    // the broadcast; FlutterRTCDesktopCapturer wires it onto the same
    // FlutterWebRTC/ScreenShareAudio EventChannel. Report success so Dart's
    // MobileScreenAudioCapturer subscribes and waits for the PCM.
    result(@(YES));
#else
    result([FlutterError errorWithCode:@"ERROR" message:@"macOS only" details:nil]);
#endif
  } else if ([@"stopScreenShareAudioCapture" isEqualToString:call.method]) {
#if TARGET_OS_OSX
    [[MacScreenShareAudioCapturer sharedInstance] stop];
    result(@(YES));
#elif TARGET_OS_IPHONE
    result(@(YES));
#else
    result([FlutterError errorWithCode:@"ERROR" message:@"macOS only" details:nil]);
#endif
  } else if ([@"hollowMacAudioDevices" isEqualToString:call.method]) {
#if TARGET_OS_OSX
    result(@{
      @"input" : [MacAudioDevices inputDevices],
      @"output" : [MacAudioDevices outputDevices],
    });
#else
    result([FlutterError errorWithCode:@"ERROR" message:@"macOS only" details:nil]);
#endif
  } else if ([@"hollowMacStartRecordingAudio" isEqualToString:call.method]) {
#if TARGET_OS_OSX
    NSError *err = nil;
    NSInteger audioIdx = [[MacRecordingAudioDevice sharedInstance] startWithError:&err];
    NSInteger screenIdx = [MacRecordingAudioDevice screenCaptureIndex];
    if (audioIdx >= 0) {
      result(@{ @"audioIndex" : @(audioIdx), @"screenIndex" : @(screenIdx), @"hasSystemAudio" : @(YES) });
    } else {
      // Fall back to plain mic without system audio mixing.
      NSInteger micIdx = [MacRecordingAudioDevice defaultMicIndex];
      if (micIdx >= 0) {
        result(@{ @"audioIndex" : @(micIdx), @"screenIndex" : @(screenIdx), @"hasSystemAudio" : @(NO) });
      } else {
        result([FlutterError errorWithCode:@"RECORDING_AUDIO_FAILED"
                                   message:err.localizedDescription ?: @"No audio input available"
                                   details:nil]);
      }
    }
#else
    result([FlutterError errorWithCode:@"ERROR" message:@"macOS only" details:nil]);
#endif
  } else if ([@"hollowMacStopRecordingAudio" isEqualToString:call.method]) {
#if TARGET_OS_OSX
    [[MacRecordingAudioDevice sharedInstance] stop];
    result(@(YES));
#else
    result([FlutterError errorWithCode:@"ERROR" message:@"macOS only" details:nil]);
#endif
  } else if ([@"hollowMacStartScreenRecord" isEqualToString:call.method]) {
#if TARGET_OS_OSX
    NSString *path = call.arguments[@"path"];
    if (![path isKindOfClass:NSString.class] || path.length == 0) {
      result([FlutterError errorWithCode:@"BAD_PATH" message:@"Output path missing" details:nil]);
      return;
    }
    // Our share's video track films what we share; none = our own window.
    RTCVideoTrack *videoTrack = nil;
    NSString *trackId = call.arguments[@"videoTrackId"];
    if ([trackId isKindOfClass:NSString.class] && trackId.length > 0) {
      videoTrack = [self hollowLocalVideoTrack:trackId];
      if (videoTrack == nil) {
        result([FlutterError errorWithCode:@"BAD_TRACK"
                                   message:@"The shared video track is gone"
                                   details:nil]);
        return;
      }
    }
    [[MacScreenRecorder sharedInstance] startWithOutputPath:path
                                                 videoTrack:videoTrack
                                                 completion:^(NSError *err) {
      if (err) {
        result([FlutterError errorWithCode:@"START_FAILED"
                                   message:err.localizedDescription ?: @"Recording start failed"
                                   details:nil]);
      } else {
        result(@{
          @"capturedSystemAudio": @([MacScreenRecorder sharedInstance].lastRecordingCapturedSystemAudio),
          @"sharesInProcess": @([MacScreenRecorder sharesInProcess]),
        });
      }
    }];
#else
    result([FlutterError errorWithCode:@"ERROR" message:@"macOS only" details:nil]);
#endif
  } else if ([@"hollowMacRecordSharePacket" isEqualToString:call.method]) {
#if TARGET_OS_OSX
    // A peer's share sound: bounded here, decoded only by the recorder.
    NSString *key = call.arguments[@"key"];
    FlutterStandardTypedData *packet = call.arguments[@"packet"];
    NSNumber *gain = call.arguments[@"gain"];
    if ([key isKindOfClass:NSString.class] && key.length > 0 && key.length <= 64 &&
        [packet isKindOfClass:FlutterStandardTypedData.class] && packet.data.length > 0 &&
        packet.data.length <= 4000 && [gain isKindOfClass:NSNumber.class]) {
      [[MacScreenRecorder sharedInstance] takeSharePacket:packet.data
                                                      key:key
                                                     gain:gain.floatValue];
    }
    result(nil);
#else
    result(nil);
#endif
  } else if ([@"hollowMacRecordShareEnded" isEqualToString:call.method]) {
#if TARGET_OS_OSX
    NSString *key = call.arguments[@"key"];
    if ([key isKindOfClass:NSString.class] && key.length > 0 && key.length <= 64) {
      [[MacScreenRecorder sharedInstance] shareEnded:key];
    }
#endif
    result(nil);
  } else if ([@"hollowMacRecordFollowTrack" isEqualToString:call.method]) {
#if TARGET_OS_OSX
    NSString *trackId = call.arguments[@"videoTrackId"];
    RTCVideoTrack *videoTrack = [trackId isKindOfClass:NSString.class]
                                    ? [self hollowLocalVideoTrack:trackId]
                                    : nil;
    if (videoTrack == nil) {
      result([FlutterError errorWithCode:@"BAD_TRACK"
                                 message:@"The shared video track is gone"
                                 details:nil]);
      return;
    }
    [[MacScreenRecorder sharedInstance] followTrack:videoTrack];
    result(@(YES));
#else
    result([FlutterError errorWithCode:@"ERROR" message:@"macOS only" details:nil]);
#endif
  } else if ([@"hollowMacStopScreenRecord" isEqualToString:call.method]) {
#if TARGET_OS_OSX
    [[MacScreenRecorder sharedInstance] stopWithCompletion:^(NSError *err, NSString *diag) {
      if (err) {
        result([FlutterError errorWithCode:@"STOP_FAILED"
                                   message:err.localizedDescription ?: @"Recording stop failed"
                                   details:nil]);
      } else {
        result(@{@"ok": @YES, @"diag": diag ?: @""});
      }
    }];
#else
    result([FlutterError errorWithCode:@"ERROR" message:@"macOS only" details:nil]);
#endif
  } else if ([@"hollowMacEnterAnnotationMode" isEqualToString:call.method]) {
#if TARGET_OS_OSX
    NSWindow *window = NSApp.mainWindow ?: NSApp.windows.firstObject;
    if (!window) {
      result([FlutterError errorWithCode:@"NO_WINDOW" message:@"main window unavailable" details:nil]);
      return;
    }
    // Save state into associated objects on the window so exit can restore.
    objc_setAssociatedObject(window, "hollowSavedFrame",
                             [NSValue valueWithRect:window.frame], OBJC_ASSOCIATION_RETAIN);
    objc_setAssociatedObject(window, "hollowSavedLevel",
                             @(window.level), OBJC_ASSOCIATION_RETAIN);
    objc_setAssociatedObject(window, "hollowSavedOpaque",
                             @(window.isOpaque), OBJC_ASSOCIATION_RETAIN);
    objc_setAssociatedObject(window, "hollowSavedBackgroundColor",
                             window.backgroundColor, OBJC_ASSOCIATION_RETAIN);
    objc_setAssociatedObject(window, "hollowSavedCollectionBehavior",
                             @(window.collectionBehavior), OBJC_ASSOCIATION_RETAIN);
    objc_setAssociatedObject(window, "hollowSavedHasShadow",
                             @(window.hasShadow), OBJC_ASSOCIATION_RETAIN);

    // The Flutter view itself is opaque by default — that's why annotation
    // mode renders as a black sheet even when NSWindow is clearColor. Drop
    // its background to clear, AND the NSView layer's background to clear
    // (FlutterView uses a CAMetalLayer that ignores `backgroundColor`).
    NSViewController *vc = window.contentViewController;
    if (vc && [vc respondsToSelector:@selector(setBackgroundColor:)]) {
      // FlutterViewController has a `backgroundColor` setter from Flutter SDK 3.13+.
      NSColor *currentBg = nil;
      if ([vc respondsToSelector:@selector(backgroundColor)]) {
        currentBg = [vc valueForKey:@"backgroundColor"];
      }
      objc_setAssociatedObject(window, "hollowSavedFlutterBg",
                               currentBg ?: NSNull.null, OBJC_ASSOCIATION_RETAIN);
      [vc setValue:NSColor.clearColor forKey:@"backgroundColor"];
    }
    NSView *contentView = vc.view;
    if (contentView) {
      objc_setAssociatedObject(window, "hollowSavedContentWantsLayer",
                               @(contentView.wantsLayer), OBJC_ASSOCIATION_RETAIN);
      contentView.wantsLayer = YES;
      if (contentView.layer) {
        objc_setAssociatedObject(window, "hollowSavedLayerBg",
                                 (__bridge id)contentView.layer.backgroundColor ?: NSNull.null,
                                 OBJC_ASSOCIATION_RETAIN);
        contentView.layer.backgroundColor = CGColorGetConstantColor(kCGColorClear);
      }
    }

    window.opaque = NO;
    window.backgroundColor = NSColor.clearColor;
    window.hasShadow = NO;
    window.level = NSStatusWindowLevel;
    window.collectionBehavior = (NSWindowCollectionBehaviorCanJoinAllSpaces |
                                 NSWindowCollectionBehaviorFullScreenAuxiliary |
                                 NSWindowCollectionBehaviorStationary |
                                 NSWindowCollectionBehaviorIgnoresCycle);
    NSScreen *screen = window.screen ?: NSScreen.mainScreen;
    if (screen) {
      [window setFrame:screen.frame display:YES animate:NO];
    }
    result(@(YES));
#else
    result([FlutterError errorWithCode:@"ERROR" message:@"macOS only" details:nil]);
#endif
  } else if ([@"hollowMacExitAnnotationMode" isEqualToString:call.method]) {
#if TARGET_OS_OSX
    NSWindow *window = NSApp.mainWindow ?: NSApp.windows.firstObject;
    if (!window) {
      result([FlutterError errorWithCode:@"NO_WINDOW" message:@"main window unavailable" details:nil]);
      return;
    }
    NSValue *frameVal = objc_getAssociatedObject(window, "hollowSavedFrame");
    NSNumber *levelVal = objc_getAssociatedObject(window, "hollowSavedLevel");
    NSNumber *opaqueVal = objc_getAssociatedObject(window, "hollowSavedOpaque");
    NSColor *bgVal = objc_getAssociatedObject(window, "hollowSavedBackgroundColor");
    NSNumber *behaviorVal = objc_getAssociatedObject(window, "hollowSavedCollectionBehavior");
    NSNumber *hasShadowVal = objc_getAssociatedObject(window, "hollowSavedHasShadow");
    id flutterBgVal = objc_getAssociatedObject(window, "hollowSavedFlutterBg");
    NSNumber *wantsLayerVal = objc_getAssociatedObject(window, "hollowSavedContentWantsLayer");
    id layerBgVal = objc_getAssociatedObject(window, "hollowSavedLayerBg");

    if (opaqueVal) window.opaque = opaqueVal.boolValue;
    if (bgVal) window.backgroundColor = bgVal;
    if (hasShadowVal) window.hasShadow = hasShadowVal.boolValue;
    if (levelVal) window.level = (NSWindowLevel)levelVal.integerValue;
    if (behaviorVal) window.collectionBehavior = (NSWindowCollectionBehavior)behaviorVal.unsignedIntegerValue;
    if (frameVal) [window setFrame:frameVal.rectValue display:YES animate:NO];

    NSViewController *vc = window.contentViewController;
    if (vc && [vc respondsToSelector:@selector(setBackgroundColor:)] && flutterBgVal) {
      NSColor *bg = (flutterBgVal == NSNull.null) ? nil : (NSColor *)flutterBgVal;
      [vc setValue:bg forKey:@"backgroundColor"];
    }
    NSView *contentView = vc.view;
    if (contentView) {
      if (wantsLayerVal) contentView.wantsLayer = wantsLayerVal.boolValue;
      if (contentView.layer && layerBgVal) {
        CGColorRef cg = (layerBgVal == NSNull.null) ? NULL : (__bridge CGColorRef)layerBgVal;
        contentView.layer.backgroundColor = cg;
      }
    }

    // Clear saved values.
    objc_setAssociatedObject(window, "hollowSavedFrame", nil, OBJC_ASSOCIATION_RETAIN);
    objc_setAssociatedObject(window, "hollowSavedLevel", nil, OBJC_ASSOCIATION_RETAIN);
    objc_setAssociatedObject(window, "hollowSavedOpaque", nil, OBJC_ASSOCIATION_RETAIN);
    objc_setAssociatedObject(window, "hollowSavedBackgroundColor", nil, OBJC_ASSOCIATION_RETAIN);
    objc_setAssociatedObject(window, "hollowSavedCollectionBehavior", nil, OBJC_ASSOCIATION_RETAIN);
    objc_setAssociatedObject(window, "hollowSavedHasShadow", nil, OBJC_ASSOCIATION_RETAIN);
    objc_setAssociatedObject(window, "hollowSavedFlutterBg", nil, OBJC_ASSOCIATION_RETAIN);
    objc_setAssociatedObject(window, "hollowSavedContentWantsLayer", nil, OBJC_ASSOCIATION_RETAIN);
    objc_setAssociatedObject(window, "hollowSavedLayerBg", nil, OBJC_ASSOCIATION_RETAIN);

    result(@(YES));
#else
    result([FlutterError errorWithCode:@"ERROR" message:@"macOS only" details:nil]);
#endif
  } else if ([@"createLocalMediaStream" isEqualToString:call.method]) {
    [self createLocalMediaStream:result];
  } else if ([@"getSources" isEqualToString:call.method]) {
    [self getSources:result];
  } else if ([@"selectAudioInput" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* deviceId = argsMap[@"deviceId"];
    [self selectAudioInput:deviceId result:result];
  } else if ([@"selectAudioOutput" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* deviceId = argsMap[@"deviceId"];
    [self selectAudioOutput:deviceId result:result];
  } else if ([@"mediaStreamGetTracks" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* streamId = argsMap[@"streamId"];
    [self mediaStreamGetTracks:streamId result:result];
  } else if ([@"createOffer" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSDictionary* constraints = argsMap[@"constraints"];
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection) {
      [self peerConnectionCreateOffer:constraints peerConnection:peerConnection result:result];
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
    }
  } else if ([@"createAnswer" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSDictionary* constraints = argsMap[@"constraints"];
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection) {
      [self peerConnectionCreateAnswer:constraints peerConnection:peerConnection result:result];
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
    }
  } else if ([@"addStream" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;

    NSString* streamId = ((NSString*)argsMap[@"streamId"]);
    RTCMediaStream* stream = self.localStreams[streamId];

    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];

    if (peerConnection && stream) {
      [peerConnection addStream:stream];
      result(@"");
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString
                            stringWithFormat:@"Error: peerConnection or mediaStream not found!"]
                details:nil]);
    }
  } else if ([@"removeStream" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;

    NSString* streamId = ((NSString*)argsMap[@"streamId"]);
    RTCMediaStream* stream = self.localStreams[streamId];

    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];

    if (peerConnection && stream) {
      [peerConnection removeStream:stream];
      result(nil);
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString
                            stringWithFormat:@"Error: peerConnection or mediaStream not found!"]
                details:nil]);
    }
  } else if ([@"captureFrame" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* path = argsMap[@"path"];
    NSString* trackId = argsMap[@"trackId"];
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];

    RTCMediaStreamTrack* track = [self trackForId:trackId peerConnectionId:peerConnectionId];
    if (track != nil && [track isKindOfClass:[RTCVideoTrack class]]) {
      RTCVideoTrack* videoTrack = (RTCVideoTrack*)track;
      [self mediaStreamTrackCaptureFrame:videoTrack toPath:path result:result];
    } else {
      if (track == nil) {
        result([FlutterError errorWithCode:@"Track is nil" message:nil details:nil]);
      } else {
        result([FlutterError errorWithCode:[@"Track is class of "
                                               stringByAppendingString:[[track class] description]]
                                   message:nil
                                   details:nil]);
      }
    }
  } else if ([@"setLocalDescription" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    NSDictionary* descriptionMap = argsMap[@"description"];
    NSString* sdp = descriptionMap[@"sdp"];
    RTCSdpType sdpType = [RTCSessionDescription typeForString:descriptionMap[@"type"]];
    RTCSessionDescription* description = [[RTCSessionDescription alloc] initWithType:sdpType
                                                                                 sdp:sdp];
    if (peerConnection) {
      [self peerConnectionSetLocalDescription:description
                               peerConnection:peerConnection
                                       result:result];
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
    }
  } else if ([@"setRemoteDescription" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    NSDictionary* descriptionMap = argsMap[@"description"];
    NSString* sdp = descriptionMap[@"sdp"];
    RTCSdpType sdpType = [RTCSessionDescription typeForString:descriptionMap[@"type"]];
    RTCSessionDescription* description = [[RTCSessionDescription alloc] initWithType:sdpType
                                                                                 sdp:sdp];

    if (peerConnection) {
      [self peerConnectionSetRemoteDescription:description
                                peerConnection:peerConnection
                                        result:result];
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
    }
  } else if ([@"sendDtmf" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSString* tone = argsMap[@"tone"];
    int duration = ((NSNumber*)argsMap[@"duration"]).intValue;
    int interToneGap = ((NSNumber*)argsMap[@"gap"]).intValue;

    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection) {
      RTCRtpSender* audioSender = nil;
      for (RTCRtpSender* rtpSender in peerConnection.senders) {
        if ([[[rtpSender track] kind] isEqualToString:@"audio"]) {
          audioSender = rtpSender;
        }
      }
      if (audioSender) {
        NSOperationQueue* queue = [[NSOperationQueue alloc] init];
        [queue addOperationWithBlock:^{
          double durationMs = duration / 1000.0;
          double interToneGapMs = interToneGap / 1000.0;
          [audioSender.dtmfSender insertDtmf:(NSString*)tone
                                    duration:(NSTimeInterval)durationMs
                                interToneGap:(NSTimeInterval)interToneGapMs];
          NSLog(@"DTMF Tone played ");
        }];
      }

      result(@{@"result" : @"success"});
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
    }
  } else if ([@"addCandidate" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSDictionary* candMap = argsMap[@"candidate"];
    NSString* sdp = candMap[@"candidate"];
    id sdpMLineIndexValue = candMap[@"sdpMLineIndex"];
    int sdpMLineIndex = 0;
    if (![sdpMLineIndexValue isKindOfClass:[NSNull class]]) {
      sdpMLineIndex = ((NSNumber*)candMap[@"sdpMLineIndex"]).intValue;
    }
    NSString* sdpMid = candMap[@"sdpMid"];

    RTCIceCandidate* candidate = [[RTCIceCandidate alloc] initWithSdp:sdp
                                                        sdpMLineIndex:sdpMLineIndex
                                                               sdpMid:sdpMid];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];

    if (peerConnection) {
      [self peerConnectionAddICECandidate:candidate peerConnection:peerConnection result:result];
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
    }
  } else if ([@"getStats" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    id trackId = argsMap[@"trackId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection) {
      if (trackId != nil && trackId != [NSNull null]) {
        return [self peerConnectionGetStatsForTrackId:trackId
                                       peerConnection:peerConnection
                                               result:result];
      } else {
        return [self peerConnectionGetStats:peerConnection result:result];
      }
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
    }
  } else if ([@"createDataChannel" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSString* label = argsMap[@"label"];
    NSDictionary* dataChannelDict = (NSDictionary*)argsMap[@"dataChannelDict"];
    [self createDataChannel:peerConnectionId
                      label:label
                     config:[self RTCDataChannelConfiguration:dataChannelDict]
                  messenger:_messenger
                     result:result];
  } else if ([@"dataChannelSend" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSString* dataChannelId = argsMap[@"dataChannelId"];
    NSString* type = argsMap[@"type"];
    id data = argsMap[@"data"];

    [self dataChannelSend:peerConnectionId dataChannelId:dataChannelId data:data type:type];
    result(nil);
  }  else if ([@"dataChannelGetBufferedAmount" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSString* dataChannelId = argsMap[@"dataChannelId"];

    [self dataChannelGetBufferedAmount:peerConnectionId dataChannelId:dataChannelId result:result];
  }
  else if ([@"dataChannelClose" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSString* dataChannelId = argsMap[@"dataChannelId"];
    [self dataChannelClose:peerConnectionId dataChannelId:dataChannelId];
    result(nil);
  } else if ([@"streamDispose" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* streamId = argsMap[@"streamId"];
    RTCMediaStream* stream = self.localStreams[streamId];
    BOOL shouldCallResult = YES;
    if (stream) {
      for (RTCVideoTrack* track in stream.videoTracks) {
        [_localTracks removeObjectForKey:track.trackId];
        RTCVideoTrack* videoTrack = (RTCVideoTrack*)track;
        FlutterRTCVideoRenderer *renderer = [self findRendererByTrackId:videoTrack.trackId];
        if(renderer != nil) {
          renderer.videoTrack = nil;
        }
        [self closeCamera:videoTrack.trackId];
        CapturerStopHandler stopHandler = self.videoCapturerStopHandlers[videoTrack.trackId];
        if (stopHandler) {
          shouldCallResult = NO;
          stopHandler(^{
            NSLog(@"video capturer stopped, trackID = %@", videoTrack.trackId);
            self.videoCapturer = nil;
            result(nil);
          });
          [self.videoCapturerStopHandlers removeObjectForKey:videoTrack.trackId];
        }
      }
      for (RTCAudioTrack* track in stream.audioTracks) {
        [_localTracks removeObjectForKey:track.trackId];
      }
      [self.localStreams removeObjectForKey:streamId];
      [self deactiveRtcAudioSession];
    }
    if (shouldCallResult) {
      // do not call if will be called in stopCapturer above.
      result(nil);
    }
  } else if ([@"mediaStreamTrackSetEnable" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* trackId = argsMap[@"trackId"];
    NSNumber* enabled = argsMap[@"enabled"];
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];

    RTCMediaStreamTrack* track = [self trackForId:trackId peerConnectionId:peerConnectionId];
    if (track != nil) {
      if ([track isKindOfClass:[RTCAudioTrack class]]) {
        // Off the UI thread — see HollowAudioTrackOpQueue. Video stays
        // synchronous (camera flows untouched).
        BOOL value = enabled.boolValue;
        HollowRunAudioTrackOp(@"setEnabled", ^{
          track.isEnabled = value;
        });
      } else {
        track.isEnabled = enabled.boolValue;
      }
    }
    result(nil);
  } else if ([@"mediaStreamAddTrack" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* streamId = argsMap[@"streamId"];
    NSString* trackId = argsMap[@"trackId"];

    RTCMediaStream* stream = self.localStreams[streamId];
    if (stream) {
      RTCMediaStreamTrack* track = [self trackForId:trackId peerConnectionId:nil];
      if (track != nil) {
        if ([track isKindOfClass:[RTCAudioTrack class]]) {
          RTCAudioTrack* audioTrack = (RTCAudioTrack*)track;
          [stream addAudioTrack:audioTrack];
        } else if ([track isKindOfClass:[RTCVideoTrack class]]) {
          RTCVideoTrack* videoTrack = (RTCVideoTrack*)track;
          [stream addVideoTrack:videoTrack];
        }
      } else {
        result([FlutterError errorWithCode:@"mediaStreamAddTrack: Track is nil"
                                   message:nil
                                   details:nil]);
      }
    } else {
      result([FlutterError errorWithCode:@"mediaStreamAddTrack: Stream is nil"
                                 message:nil
                                 details:nil]);
    }
    result(nil);
  } else if ([@"mediaStreamRemoveTrack" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* streamId = argsMap[@"streamId"];
    NSString* trackId = argsMap[@"trackId"];
    RTCMediaStream* stream = self.localStreams[streamId];
    if (stream) {
        id<LocalTrack> track = self.localTracks[trackId];
      if (track != nil) {
          if ([track isKindOfClass:[LocalAudioTrack class]]) {
          RTCAudioTrack* audioTrack = ((LocalAudioTrack*)track).audioTrack;
          [stream removeAudioTrack:audioTrack];
      } else if ([track isKindOfClass:[LocalVideoTrack class]]) {
          RTCVideoTrack* videoTrack = ((LocalVideoTrack*)track).videoTrack;
          [stream removeVideoTrack:videoTrack];
        }
      } else {
        result([FlutterError errorWithCode:@"mediaStreamRemoveTrack: Track is nil"
                                   message:nil
                                   details:nil]);
      }
    } else {
      result([FlutterError errorWithCode:@"mediaStreamRemoveTrack: Stream is nil"
                                 message:nil
                                 details:nil]);
    }
    result(nil);
  } else if ([@"trackDispose" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* trackId = argsMap[@"trackId"];
    BOOL audioTrack = NO;
    // Hollow fork: a camera is closed once it has stopped. Opening the next one while the
    // last still stops freezes an iPhone's app for seconds.
    dispatch_group_t cameraStops = self.cameras[trackId] ? dispatch_group_create() : nil;
    for (NSString* streamId in self.localStreams) {
      RTCMediaStream* stream = [self.localStreams objectForKey:streamId];
      for (RTCAudioTrack* track in stream.audioTracks) {
        if ([trackId isEqualToString:track.trackId]) {
          // removeAudioTrack is a signaling-thread hop and at hangup it can
          // carry the mic-release HAL teardown — same stall class as mute
          // (see HollowAudioTrackOpQueue), so it runs off the UI thread.
          // The block retains stream + track, so the removal stays valid
          // after localStreams lets go of the stream.
          HollowRunAudioTrackOp(@"trackDispose", ^{
            [stream removeAudioTrack:track];
          });
          audioTrack = YES;
        }
      }
      for (RTCVideoTrack* track in stream.videoTracks) {
        if ([trackId isEqualToString:track.trackId]) {
          [stream removeVideoTrack:track];
          CapturerStopHandler stopHandler = self.videoCapturerStopHandlers[track.trackId];
          if (stopHandler) {
            if (cameraStops) dispatch_group_enter(cameraStops);
            stopHandler(^{
              NSLog(@"video capturer stopped, trackID = %@", track.trackId);
              if (cameraStops) dispatch_group_leave(cameraStops);
            });
            [self.videoCapturerStopHandlers removeObjectForKey:track.trackId];
          }
        }
      }
    }
    [_localTracks removeObjectForKey:trackId];
    [self closeCamera:trackId];
    if (audioTrack) {
      // Inlined ensureAudioSession, split across threads: the recording
      // flag MUST be computed here (hasLocalAudioTrack reads _localTracks —
      // platform-thread state, and it must see the removal above), while
      // the AVAudioSession work — the slow part — rides the same serial
      // queue so it runs AFTER the queued removeAudioTrack.
#if TARGET_OS_IPHONE
      if (self.audioSessionManagementEnabled) {
        BOOL recording = [self hasLocalAudioTrack];
        HollowRunAudioTrackOp(@"ensureAudioSession", ^{
          [AudioUtils ensureAudioSessionWithRecording:recording];
        });
      }
#endif
    }
    FlutterRTCVideoRenderer *renderer = [self findRendererByTrackId:trackId];
    if(renderer != nil) {
      renderer.videoTrack = nil;
    }
    if (cameraStops) {
      __block BOOL answered = NO;
      void (^answer)(void) = ^{
        if (answered) return;
        answered = YES;
        result(nil);
      };
      dispatch_group_notify(cameraStops, dispatch_get_main_queue(), answer);
      // One that hangs must not hold its owner's lock.
      dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC), dispatch_get_main_queue(),
                     answer);
    } else {
      result(nil);
    }
  } else if ([@"restartIce" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (!peerConnection) {
      result([FlutterError errorWithCode:@"restartIce: peerConnection is nil"
                                 message:nil
                                 details:nil]);
    } else {
      [peerConnection restartIce];
      result(nil);
    }
  } else if ([@"peerConnectionClose" isEqualToString:call.method] ||
             [@"peerConnectionDispose" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];

    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection) {
      [peerConnection close];
      peerConnection.closedByPlugin = YES;
      [self.peerConnections removeObjectForKey:peerConnectionId];

      // Clean up peerConnection's streams and tracks
      [peerConnection.remoteStreams removeAllObjects];
      [peerConnection.remoteTracks removeAllObjects];

      // Clean up peerConnection's dataChannels.
      // There is no need to close them: the RTCPeerConnection owns and closes them.
      // Only after [close], as in peerConnectionClose:.
      NSMutableArray<FlutterEventChannel*>* channels = [NSMutableArray array];
      if (peerConnection.eventChannel) [channels addObject:peerConnection.eventChannel];
      for (RTCDataChannel* dataChannel in peerConnection.dataChannels.allValues) {
        if (dataChannel.eventChannel) [channels addObject:dataChannel.eventChannel];
      }
      [peerConnection.dataChannels removeAllObjects];
      peerConnection.closingDataChannels = nil;
      if (!_closedChannels) _closedChannels = [NSMutableDictionary new];
      _closedChannels[peerConnectionId] = channels;
    }
    if ([@"peerConnectionDispose" isEqualToString:call.method]) {
      // Dart cancelled its subscription before disposing, so the handlers can go.
      for (FlutterEventChannel* channel in _closedChannels[peerConnectionId]) {
        [channel setStreamHandler:nil];
      }
      [_closedChannels removeObjectForKey:peerConnectionId];
    }
    [self deactiveRtcAudioSession];
    result(nil);
  } else if ([@"createVideoRenderer" isEqualToString:call.method]) {
    FlutterRTCVideoRenderer* render = [self createWithTextureRegistry:_textures
                                                            messenger:_messenger];
    self.renders[@(render.textureId)] = render;
    result(@{@"textureId" : @(render.textureId)});
  } else if ([@"videoRendererDispose" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSNumber* textureId = argsMap[@"textureId"];
    FlutterRTCVideoRenderer* render = self.renders[textureId];
    if(render != nil) {
      render.videoTrack = nil;
      [render dispose];
      [self.renders removeObjectForKey:textureId];
    }
    result(nil);
  } else if ([@"videoRendererSetSrcObject" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSNumber* textureId = argsMap[@"textureId"];
    FlutterRTCVideoRenderer* render = self.renders[textureId];
    NSString* streamId = argsMap[@"streamId"];
    NSString* ownerTag = argsMap[@"ownerTag"];
    NSString* trackId = argsMap[@"trackId"];
    if (!render) {
      result([FlutterError errorWithCode:@"videoRendererSetSrcObject: render is nil"
                                 message:nil
                                 details:nil]);
      return;
    }
    RTCMediaStream* stream = nil;
    RTCVideoTrack* videoTrack = nil;
    if ([ownerTag isEqualToString:@"local"]) {
      stream = _localStreams[streamId];
    }
    if (!stream) {
      stream = [self streamForId:streamId peerConnectionId:ownerTag];
    }
    if (stream) {
      NSArray* videoTracks = stream ? stream.videoTracks : nil;
      videoTrack = videoTracks && videoTracks.count ? videoTracks[0] : nil;
      for (RTCVideoTrack* track in videoTracks) {
        if ([track.trackId isEqualToString:trackId]) {
          videoTrack = track;
        }
      }
      if (!videoTrack) {
        NSLog(@"Not found video track for RTCMediaStream: %@", streamId);
      }
    }
    [self rendererSetSrcObject:render stream:videoTrack];
    result(nil);
  }
#if TARGET_OS_IPHONE || TARGET_OS_OSX
  else if ([@"videoPlatformViewRendererSetSrcObject" isEqualToString:call.method]) {
      NSDictionary* argsMap = call.arguments;
      NSNumber* viewId = argsMap[@"viewId"];
      FlutterRTCVideoPlatformViewController* render = _platformViewFactory.renders[viewId];
      NSString* streamId = argsMap[@"streamId"];
      NSString* ownerTag = argsMap[@"ownerTag"];
      NSString* trackId = argsMap[@"trackId"];
      if (!render) {
        result([FlutterError errorWithCode:@"videoRendererSetSrcObject: render is nil"
                                   message:nil
                                   details:nil]);
        return;
      }
      RTCMediaStream* stream = nil;
      RTCVideoTrack* videoTrack = nil;
      if ([ownerTag isEqualToString:@"local"]) {
        stream = _localStreams[streamId];
      }
      if (!stream) {
        stream = [self streamForId:streamId peerConnectionId:ownerTag];
      }
      if (stream) {
        NSArray* videoTracks = stream ? stream.videoTracks : nil;
        videoTrack = videoTracks && videoTracks.count ? videoTracks[0] : nil;
        for (RTCVideoTrack* track in videoTracks) {
          if ([track.trackId isEqualToString:trackId]) {
            videoTrack = track;
          }
        }
        if (!videoTrack) {
          NSLog(@"Not found video track for RTCMediaStream: %@", streamId);
        }
      }
      render.videoTrack = videoTrack;
      result(nil);
  } else if ([@"videoPlatformViewRendererDispose" isEqualToString:call.method]) {
      NSDictionary* argsMap = call.arguments;
      NSNumber* viewId = argsMap[@"viewId"];
      FlutterRTCVideoPlatformViewController* render = _platformViewFactory.renders[viewId];
      if(render != nil) {
        render.videoTrack = nil;
        [_platformViewFactory.renders removeObjectForKey:viewId];
      }
      result(nil);
    }
#endif
     else if ([@"mediaStreamTrackHasTorch" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* trackId = argsMap[@"trackId"];
    id<LocalTrack> track = self.localTracks[trackId];
    if (track != nil && [track isKindOfClass:[LocalVideoTrack class]]) {
      RTCVideoTrack* videoTrack = ((LocalVideoTrack*)track).videoTrack;
      [self mediaStreamTrackHasTorch:videoTrack result:result];
    } else {
      if (track == nil) {
        result([FlutterError errorWithCode:@"Track is nil" message:nil details:nil]);
      } else {
        result([FlutterError errorWithCode:[@"Track is class of "
                                               stringByAppendingString:[[track class] description]]
                                   message:nil
                                   details:nil]);
      }
    }
  } else if ([@"mediaStreamTrackSetTorch" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* trackId = argsMap[@"trackId"];
    BOOL torch = [argsMap[@"torch"] boolValue];
    id<LocalTrack> track = self.localTracks[trackId];
    if (track != nil && [track isKindOfClass:[LocalVideoTrack class]]) {
      RTCVideoTrack* videoTrack = ((LocalVideoTrack*)track).videoTrack;
      [self mediaStreamTrackSetTorch:videoTrack torch:torch result:result];
    } else {
      if (track == nil) {
        result([FlutterError errorWithCode:@"Track is nil" message:nil details:nil]);
      } else {
        result([FlutterError errorWithCode:[@"Track is class of "
                                               stringByAppendingString:[[track class] description]]
                                   message:nil
                                   details:nil]);
      }
    }
  } else if ([@"mediaStreamTrackSetZoom" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* trackId = argsMap[@"trackId"];
    double zoomLevel = [argsMap[@"zoomLevel"] doubleValue];
    id<LocalTrack> track = self.localTracks[trackId];
    if (track != nil && [track isKindOfClass:[LocalVideoTrack class]]) {
      RTCVideoTrack* videoTrack = ((LocalVideoTrack*)track).videoTrack;
      [self mediaStreamTrackSetZoom:videoTrack zoomLevel:zoomLevel result:result];
    } else {
      if (track == nil) {
        result([FlutterError errorWithCode:@"Track is nil" message:nil details:nil]);
      } else {
        result([FlutterError errorWithCode:[@"Track is class of "
                                               stringByAppendingString:[[track class] description]]
                                   message:nil
                                   details:nil]);
      }
    }
  } else if ([@"mediaStreamTrackSetFocusMode" isEqualToString:call.method]) {
      NSDictionary* argsMap = call.arguments;
      NSString* trackId = argsMap[@"trackId"];
      NSString* focusMode = argsMap[@"focusMode"];
      id<LocalTrack> track = self.localTracks[trackId];
      if (track != nil && focusMode != nil && [track isKindOfClass:[LocalVideoTrack class]]) {
        RTCVideoTrack* videoTrack = (RTCVideoTrack*)track.track;
        [self mediaStreamTrackSetFocusMode:videoTrack focusMode:focusMode result:result];
      } else {
        if (track == nil) {
          result([FlutterError errorWithCode:@"Track is nil" message:nil details:nil]);
        } else {
          result([FlutterError errorWithCode:[@"Track is class of "
                                                 stringByAppendingString:[[track class] description]]
                                     message:nil
                                     details:nil]);
        }
      }
  } else if ([@"mediaStreamTrackSetFocusPoint" isEqualToString:call.method]) {
      NSDictionary* argsMap = call.arguments;
      NSString* trackId = argsMap[@"trackId"];
      NSDictionary* focusPoint = argsMap[@"focusPoint"];
      id<LocalTrack> track = self.localTracks[trackId];
      if (track != nil && focusPoint != nil && [track isKindOfClass:[LocalVideoTrack class]]) {
        RTCVideoTrack* videoTrack = (RTCVideoTrack*)track.track;
        [self mediaStreamTrackSetFocusPoint:videoTrack focusPoint:focusPoint result:result];
      } else {
        if (track == nil) {
          result([FlutterError errorWithCode:@"Track is nil" message:nil details:nil]);
        } else {
          result([FlutterError errorWithCode:[@"Track is class of "
                                                 stringByAppendingString:[[track class] description]]
                                     message:nil
                                     details:nil]);
        }
      }
  } else if ([@"mediaStreamTrackSetExposureMode" isEqualToString:call.method]) {
      NSDictionary* argsMap = call.arguments;
      NSString* trackId = argsMap[@"trackId"];
      NSString* exposureMode = argsMap[@"exposureMode"];
      id<LocalTrack> track = self.localTracks[trackId];
      if (track != nil && exposureMode != nil && [track isKindOfClass:[LocalVideoTrack class]]) {
        RTCVideoTrack* videoTrack = (RTCVideoTrack*)track.track;
        [self mediaStreamTrackSetExposureMode:videoTrack exposureMode:exposureMode result:result];
      } else {
        if (track == nil) {
          result([FlutterError errorWithCode:@"Track is nil" message:nil details:nil]);
        } else {
          result([FlutterError errorWithCode:[@"Track is class of "
                                                 stringByAppendingString:[[track class] description]]
                                     message:nil
                                     details:nil]);
        }
      }
  } else if ([@"mediaStreamTrackSetExposurePoint" isEqualToString:call.method]) {
      NSDictionary* argsMap = call.arguments;
      NSString* trackId = argsMap[@"trackId"];
      NSDictionary* exposurePoint = argsMap[@"exposurePoint"];
      id<LocalTrack> track = self.localTracks[trackId];
      if (track != nil && exposurePoint != nil && [track isKindOfClass:[LocalVideoTrack class]]) {
        RTCVideoTrack* videoTrack = (RTCVideoTrack*)track.track;
        [self mediaStreamTrackSetExposurePoint:videoTrack exposurePoint:exposurePoint result:result];
      } else {
        if (track == nil) {
          result([FlutterError errorWithCode:@"Track is nil" message:nil details:nil]);
        } else {
          result([FlutterError errorWithCode:[@"Track is class of "
                                                 stringByAppendingString:[[track class] description]]
                                     message:nil
                                     details:nil]);
        }
      }
  } else if ([@"cameraBlurSet" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    const BOOL on = CameraBlurWished(argsMap[@"on"]);
    CameraFilter* filter = [self cameraFilterForTrack:argsMap[@"trackId"]];
    if (filter && [filter setOn:on]) {
      result(@{@"on" : on ? @YES : @NO});
    } else {
      result([self blurUnavailable:filter ? @"the camera's filter does not work" : @"no such camera"]);
    }
  } else if ([@"cameraBlurStats" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    CameraFilter* filter = [self cameraFilterForTrack:argsMap[@"trackId"]];
    result(filter ? [filter stats] : [self blurUnavailable:@"no such camera"]);
  } else if ([@"mediaStreamTrackSwitchCamera" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* trackId = argsMap[@"trackId"];
    id<LocalTrack> track = self.localTracks[trackId];
    if (track != nil && [track isKindOfClass:[LocalVideoTrack class]]) {
      RTCVideoTrack* videoTrack = (RTCVideoTrack*)track.track;
      [self mediaStreamTrackSwitchCamera:videoTrack result:result];
    } else {
      if (track == nil) {
        result([FlutterError errorWithCode:@"Track is nil" message:nil details:nil]);
      } else {
        result([FlutterError errorWithCode:[@"Track is class of "
                                               stringByAppendingString:[[track class] description]]
                                   message:nil
                                   details:nil]);
      }
    }
  } else if ([@"setVolume" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    id volume = argsMap[@"volume"];
    if (![volume isKindOfClass:[NSNumber class]] || [volume doubleValue] < 0) {
      result([FlutterError errorWithCode:@"setVolume" message:@"no valid volume" details:nil]);
      return;
    }
    if ([self receiverSetVolume:[volume doubleValue]
               peerConnectionId:HollowStringArg(argsMap[@"peerConnectionId"])
                     receiverId:HollowStringArg(argsMap[@"receiverId"])
                        trackId:HollowStringArg(argsMap[@"trackId"])]) {
      result(nil);
    } else {
      result([FlutterError errorWithCode:@"setVolume" message:@"receiver not found" details:nil]);
    }
  } else if ([@"silenceReceivers" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    id mids = argsMap[@"mids"];
    [self silenceReceivers:[mids isKindOfClass:[NSArray class]] ? mids : @[]
          peerConnectionId:HollowStringArg(argsMap[@"peerConnectionId"])
                    result:result];
  } else if ([@"setVoiceChain" isEqualToString:call.method]) {
    // Hollow fork: the whole voice chain's settings (one versioned JSON) for
    // the capture post-processor; sent at every capture start and on every
    // change. Answers NO when Rust could not parse it (chain unchanged).
    NSDictionary* argsMap = call.arguments;
    NSString* json = argsMap[@"json"];
    if (![json isKindOfClass:[NSString class]] || json.length == 0) {
      result([FlutterError errorWithCode:@"Bad Arguments"
                                 message:@"setVoiceChain() No json provided"
                                 details:nil]);
      return;
    }
    BOOL ok = NO;
    if (_captureGainProcessor != nil) {
      ok = [_captureGainProcessor setVoiceChain:json];
    }
    result(@(ok));
  } else if ([@"setInputGate" isEqualToString:call.method]) {
    // Hollow fork (#160): the manual input threshold in the capture
    // processor. Off leaves the audio untouched.
    NSDictionary* argsMap = call.arguments;
    NSNumber* enabled = argsMap[@"enabled"];
    NSNumber* thresholdDb = argsMap[@"thresholdDb"];
    if (enabled != nil && _captureGainProcessor != nil) {
      [_captureGainProcessor
          setInputGate:[enabled boolValue]
           thresholdDb:thresholdDb != nil ? [thresholdDb floatValue] : -50.0f];
    }
    result(nil);
  } else if ([@"hollowRenderVoiceWav" isEqualToString:call.method]) {
    // Hollow fork (issue #40): the mic test's offline render through the
    // chain calls run. Same arguments, errors and result as the C++ plugin.
    NSDictionary* argsMap = call.arguments;
    NSString* inPath = HollowStringArg(argsMap[@"inPath"]);
    NSString* outPath = HollowStringArg(argsMap[@"outPath"]);
    if (inPath.length == 0 || outPath.length == 0) {
      result([FlutterError errorWithCode:@"Bad Arguments"
                                 message:@"hollowRenderVoiceWav() paths missing"
                                 details:nil]);
      return;
    }
    NSString* json = HollowStringArg(argsMap[@"json"]);
    NSNumber* inputGate = argsMap[@"inputGate"];
    NSNumber* inputGateDb = argsMap[@"inputGateDb"];
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
      NSString* why = [CaptureGainProcessor
          renderVoiceWav:inPath
                      to:outPath
                settings:json
               inputGate:[inputGate boolValue]
             thresholdDb:inputGateDb != nil ? [inputGateDb floatValue] : -50.0f];
      dispatch_async(dispatch_get_main_queue(), ^{
        result(why == nil ? @YES
                          : [FlutterError errorWithCode:@"RENDER_FAILED"
                                                message:why
                                                details:nil]);
      });
    });
  } else if ([@"setCaptureMuted" isEqualToString:call.method]) {
    // Hollow fork: mic mute state for the capture processor: the chain's
    // leveler must not adapt to non-call audio while muted.
    NSDictionary* argsMap = call.arguments;
    NSNumber* muted = argsMap[@"muted"];
    if (muted != nil && _captureGainProcessor != nil) {
      [_captureGainProcessor setMuted:[muted boolValue]];
    }
    result(nil);
  } else if ([@"setCaptureServoHold" isEqualToString:call.method]) {
    // Hollow fork: share audio active (sending or playing): the chain's
    // adaptation holds so continuous music bleed can't re-calibrate it.
    NSDictionary* argsMap = call.arguments;
    NSNumber* hold = argsMap[@"hold"];
    if (hold != nil && _captureGainProcessor != nil) {
      [_captureGainProcessor setServoHold:[hold boolValue]];
    }
    result(nil);
  } else if ([@"getCaptureLevel" isEqualToString:call.method]) {
    // Hollow fork: live mic readouts (speaking indicator, threshold bar,
    // delay meter) and the voice chain's state and stats.
    if (_captureGainProcessor != nil) {
      result([_captureGainProcessor captureLevel]);
    } else {
      result(@{});
    }
  } else if ([@"startScreenAudioPlayer" isEqualToString:call.method]) {
    // Hollow fork: media-path PCM player for received screen-share audio.
    if (_screenAudioPlayer == nil) {
      _screenAudioPlayer = [[ScreenAudioPlayer alloc] init];
    }
    [_screenAudioPlayer start];
#if TARGET_OS_IPHONE
    // A share starting mid-call nudges the session (the share PC's
    // negotiation + this AudioQueue's spin-up) and can land audio on the
    // receiver despite speaker mode — the "share audio plays from the
    // earpiece until the user double-toggles speaker" bug. Re-assert now
    // and check again once the bring-up settles.
    if (_speakerOn && self.audioSessionManagementEnabled) {
      [AudioUtils setSpeakerphoneOn:YES];
      dispatch_after(
          dispatch_time(DISPATCH_TIME_NOW, (int64_t)(1.0 * NSEC_PER_SEC)),
          dispatch_get_main_queue(), ^{
            [self healSpeakerRouteIfClobbered];
          });
    }
#endif
    result(nil);
  } else if ([@"writeScreenAudioPcm" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    FlutterStandardTypedData* pcm = argsMap[@"pcm"];
    if (pcm != nil && _screenAudioPlayer != nil) {
      [_screenAudioPlayer write:pcm.data];
    }
    result(nil);
  } else if ([@"stopScreenAudioPlayer" isEqualToString:call.method]) {
    if (_screenAudioPlayer != nil) {
      [_screenAudioPlayer stop];
      _screenAudioPlayer = nil;
    }
    result(nil);
  } else if ([@"setMicrophoneMute" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* trackId = argsMap[@"trackId"];
    NSNumber* mute = argsMap[@"mute"];
    id<LocalTrack> track = self.localTracks[trackId];
    if (track != nil && [track isKindOfClass:[LocalAudioTrack class]]) {
      RTCAudioTrack* audioTrack = ((LocalAudioTrack*)track).audioTrack;
      BOOL value = !mute.boolValue;
      // Off the UI thread — see HollowAudioTrackOpQueue.
      HollowRunAudioTrackOp(@"setMicrophoneMute", ^{
        audioTrack.isEnabled = value;
      });
    }
    result(nil);
  }
#if TARGET_OS_IPHONE
  else if ([@"enableSpeakerphone" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSNumber* enable = argsMap[@"enable"];
    _speakerOn = enable.boolValue;
    _speakerOnButPreferBluetooth = NO;
    if (self.audioSessionManagementEnabled) {
      [AudioUtils setSpeakerphoneOn:_speakerOn];
      postEvent(self.eventSink, @{@"event" : @"onDeviceChange"});
    }
    result(nil);
  }
  else if ([@"ensureAudioSession" isEqualToString:call.method]) {
    [self ensureAudioSession];
    result(nil);
  }
  else if ([@"hollowSelectedAudioOutput" isEqualToString:call.method]) {
    // Hollow fork: the portType the call is actually playing out of, for the
    // mobile route picker's checkmark (getSources only lists what EXISTS).
    AVAudioSessionPortDescription* output =
        [AVAudioSession sharedInstance].currentRoute.outputs.firstObject;
    result(output.portType);
  }
  else if ([@"enableSpeakerphoneButPreferBluetooth" isEqualToString:call.method]) {
    _speakerOn = YES;
    _speakerOnButPreferBluetooth = YES;
    if (self.audioSessionManagementEnabled) {
      [AudioUtils setSpeakerphoneOnButPreferBluetooth];
    }
    result(nil);
  }
  else if([@"setAppleAudioConfiguration" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSDictionary* configuration = argsMap[@"configuration"];
    if (self.audioSessionManagementEnabled) {
      [AudioUtils setAppleAudioConfiguration:configuration];
    }
    result(nil);
  }
#endif
  else if ([@"getLocalDescription" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection) {
      RTCSessionDescription* sdp = peerConnection.localDescription;
      if (nil == sdp) {
        result(nil);
      } else {
        NSString* type = [RTCSessionDescription stringForType:sdp.type];
        result(@{@"sdp" : sdp.sdp, @"type" : type});
      }
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
    }
  } else if ([@"getRemoteDescription" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection) {
      RTCSessionDescription* sdp = peerConnection.remoteDescription;
      if (nil == sdp) {
        result(nil);
      } else {
        NSString* type = [RTCSessionDescription stringForType:sdp.type];
        result(@{@"sdp" : sdp.sdp, @"type" : type});
      }
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
    }
  } else if ([@"setConfiguration" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSDictionary* configuration = argsMap[@"configuration"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection) {
      [self peerConnectionSetConfiguration:[self RTCConfiguration:configuration]
                            peerConnection:peerConnection];
      result(nil);
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
    }
  } else if ([@"addTrack" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSString* trackId = argsMap[@"trackId"];
    NSArray* streamIds = argsMap[@"streamIds"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
      return;
    }
    if (FlutterWebRTCRejectClosedPeerConnection(peerConnection, call.method, result)) {
      return;
    }

    RTCMediaStreamTrack* track = [self trackForId:trackId peerConnectionId:nil];
    if (track == nil) {
      result([FlutterError errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                                 message:[NSString stringWithFormat:@"Error: track not found!"]
                                 details:nil]);
      return;
    }
    RTCRtpSender* sender = [peerConnection addTrack:track streamIds:streamIds];
    if (sender == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection.addTrack failed!"]
                details:nil]);
      return;
    }

    result([self rtpSenderToMap:sender]);
  } else if ([@"removeTrack" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSString* senderId = argsMap[@"senderId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
      return;
    }
    RTCRtpSender* sender = [self getRtpSenderById:peerConnection Id:senderId];
    if (sender == nil) {
      result([FlutterError errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                                 message:[NSString stringWithFormat:@"Error: sender not found!"]
                                 details:nil]);
      return;
    }
    result(@{@"result" : @([peerConnection removeTrack:sender])});
  } else if ([@"addTransceiver" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSDictionary* transceiverInit = argsMap[@"transceiverInit"];
    NSString* trackId = argsMap[@"trackId"];
    NSString* mediaType = argsMap[@"mediaType"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
      return;
    }
    if (FlutterWebRTCRejectClosedPeerConnection(peerConnection, call.method, result)) {
      return;
    }
    RTCRtpTransceiver* transceiver = nil;
    BOOL hasAudio = NO;
    if (trackId != nil) {
      RTCMediaStreamTrack* track = [self trackForId:trackId peerConnectionId:nil];
      if (transceiverInit != nil) {
        RTCRtpTransceiverInit* init = [self mapToTransceiverInit:transceiverInit];
        transceiver = [peerConnection addTransceiverWithTrack:track init:init];
      } else {
        transceiver = [peerConnection addTransceiverWithTrack:track];
      }
      if ([track.kind isEqualToString:@"audio"]) {
        hasAudio = YES;
      }
    } else if (mediaType != nil) {
      RTCRtpMediaType rtpMediaType = [self stringToRtpMediaType:mediaType];
      if (transceiverInit != nil) {
        RTCRtpTransceiverInit* init = [self mapToTransceiverInit:transceiverInit];
        transceiver = [peerConnection addTransceiverOfType:(rtpMediaType) init:init];
      } else {
        transceiver = [peerConnection addTransceiverOfType:rtpMediaType];
      }
      if (rtpMediaType == RTCRtpMediaTypeAudio) {
        hasAudio = YES;
      }
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: Incomplete parameters!"]
                details:nil]);
      return;
    }

    if (transceiver == nil) {
      result([FlutterError errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                                 message:[NSString stringWithFormat:@"Error: can't addTransceiver!"]
                                 details:nil]);
      return;
    }

    result([self transceiverToMap:transceiver]);
  } else if ([@"rtpTransceiverSetDirection" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSString* direction = argsMap[@"direction"];
    NSString* transceiverId = argsMap[@"transceiverId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
      return;
    }
    RTCRtpTransceiver* transcevier = [self getRtpTransceiverById:peerConnection Id:transceiverId];
    if (transcevier == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: transcevier not found!"]
                details:nil]);
      return;
    }
    [transcevier setDirection:[self stringToTransceiverDirection:direction] error:nil];
    result(nil);
  } else if ([@"rtpTransceiverGetCurrentDirection" isEqualToString:call.method] ||
             [@"rtpTransceiverGetDirection" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSString* transceiverId = argsMap[@"transceiverId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
      return;
    }
    RTCRtpTransceiver* transcevier = [self getRtpTransceiverById:peerConnection Id:transceiverId];
    if (transcevier == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: transcevier not found!"]
                details:nil]);
      return;
    }

    if ([@"rtpTransceiverGetDirection" isEqualToString:call.method]) {
      result(@{@"result" : [self transceiverDirectionString:transcevier.direction]});
    } else if ([@"rtpTransceiverGetCurrentDirection" isEqualToString:call.method]) {
      RTCRtpTransceiverDirection directionOut = transcevier.direction;
      if ([transcevier currentDirection:&directionOut]) {
        result(@{@"result" : [self transceiverDirectionString:directionOut]});
      } else {
        result(nil);
      }
    }
  } else if ([@"rtpTransceiverStop" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSString* transceiverId = argsMap[@"transceiverId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
      return;
    }
    RTCRtpTransceiver* transcevier = [self getRtpTransceiverById:peerConnection Id:transceiverId];
    if (transcevier == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: transcevier not found!"]
                details:nil]);
      return;
    }
    [transcevier stopInternal];
    result(nil);
  } else if ([@"rtpSenderSetParameters" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSString* senderId = argsMap[@"rtpSenderId"];
    NSDictionary* parameters = argsMap[@"parameters"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
      return;
    }
    RTCRtpSender* sender = [self getRtpSenderById:peerConnection Id:senderId];
    if (sender == nil) {
      result([FlutterError errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                                 message:[NSString stringWithFormat:@"Error: sender not found!"]
                                 details:nil]);
      return;
    }
    [sender setParameters:[self updateRtpParameters:sender.parameters with:parameters]];

    result(@{@"result" : @(YES)});
  } else if ([@"rtpSenderReplaceTrack" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSString* senderId = argsMap[@"rtpSenderId"];
    NSString* trackId = argsMap[@"trackId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
      return;
    }
    RTCRtpSender* sender = [self getRtpSenderById:peerConnection Id:senderId];
    if (sender == nil) {
      result([FlutterError errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                                 message:[NSString stringWithFormat:@"Error: sender not found!"]
                                 details:nil]);
      return;
    }
    RTCMediaStreamTrack* track = nil;
    if ([trackId length] > 0) {
      track = [self trackForId:trackId peerConnectionId:nil];
      if (track == nil) {
        result([FlutterError errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                                   message:[NSString stringWithFormat:@"Error: track not found!"]
                                   details:nil]);
        return;
      }
    }
    [sender setTrack:track];
    result(nil);
  } else if ([@"rtpSenderSetTrack" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSString* senderId = argsMap[@"rtpSenderId"];
    NSString* trackId = argsMap[@"trackId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
      return;
    }
    RTCRtpSender* sender = [self getRtpSenderById:peerConnection Id:senderId];
    if (sender == nil) {
      result([FlutterError errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                                 message:[NSString stringWithFormat:@"Error: sender not found!"]
                                 details:nil]);
      return;
    }
    RTCMediaStreamTrack* track = nil;
    if ([trackId length] > 0) {
      track = [self trackForId:trackId peerConnectionId:nil];
      if (track == nil) {
        result([FlutterError errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                                   message:[NSString stringWithFormat:@"Error: track not found!"]
                                   details:nil]);
        return;
      }
    }
    [sender setTrack:track];
    result(nil);
  } else if ([@"rtpSenderSetStreams" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    NSString* senderId = argsMap[@"rtpSenderId"];
    NSArray* streamIds = argsMap[@"streamIds"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
      return;
    }
    RTCRtpSender* sender = [self getRtpSenderById:peerConnection Id:senderId];
    if (sender == nil) {
      result([FlutterError errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                                 message:[NSString stringWithFormat:@"Error: sender not found!"]
                                 details:nil]);
      return;
    }
    [sender setStreamIds:streamIds];
    result(nil);
  } else if ([@"getSenders" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
      return;
    }

    NSMutableArray* senders = [NSMutableArray array];
    for (RTCRtpSender* sender in peerConnection.senders) {
      [senders addObject:[self rtpSenderToMap:sender]];
    }

    result(@{@"senders" : senders});
  } else if ([@"getReceivers" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
      return;
    }

    NSMutableArray* receivers = [NSMutableArray array];
    for (RTCRtpReceiver* receiver in peerConnection.receivers) {
      [receivers addObject:[self receiverToMap:receiver]];
    }

    result(@{@"receivers" : receivers});
  } else if ([@"getTransceivers" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection == nil) {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
      return;
    }

    NSMutableArray* transceivers = [NSMutableArray array];
    for (RTCRtpTransceiver* transceiver in peerConnection.transceivers) {
      [transceivers addObject:[self transceiverToMap:transceiver]];
    }

    result(@{@"transceivers" : transceivers});
  } else if ([@"getDesktopSources" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    [self getDesktopSources:argsMap result:result];
  } else if ([@"updateDesktopSources" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    [self updateDesktopSources:argsMap result:result];
  } else if ([@"getDesktopSourceThumbnail" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    [self getDesktopSourceThumbnail:argsMap result:result];
  } else if ([@"setCodecPreferences" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    [self transceiverSetCodecPreferences:argsMap result:result];
  } else if ([@"getRtpReceiverCapabilities" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    [self peerConnectionGetRtpReceiverCapabilities:argsMap result:result];
  } else if ([@"getRtpSenderCapabilities" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    [self peerConnectionGetRtpSenderCapabilities:argsMap result:result];
  } else if ([@"getSignalingState" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection) {
      result(@{@"state" : [self stringForSignalingState:peerConnection.signalingState]});
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
    }
  } else if ([@"getIceGatheringState" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection) {
      result(@{@"state" : [self stringForICEGatheringState:peerConnection.iceGatheringState]});
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
    }
  } else if ([@"getIceConnectionState" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection) {
      result(@{@"state" : [self stringForICEConnectionState:peerConnection.iceConnectionState]});
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
    }
  } else if ([@"getConnectionState" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* peerConnectionId = argsMap[@"peerConnectionId"];
    RTCPeerConnection* peerConnection = self.peerConnections[peerConnectionId];
    if (peerConnection) {
      result(@{@"state" : [self stringForPeerConnectionState:peerConnection.connectionState]});
    } else {
      result([FlutterError
          errorWithCode:[NSString stringWithFormat:@"%@Failed", call.method]
                message:[NSString stringWithFormat:@"Error: peerConnection not found!"]
                details:nil]);
    }
  } else if ([@"setLogSeverity" isEqualToString:call.method]) {
    NSDictionary* argsMap = call.arguments;
    NSString* severityStr = argsMap[@"severity"];
    RTCLoggingSeverity severity = [self str2LogSeverity:severityStr];
    [self initLoggerCallback:severity];
#if TARGET_OS_IOS
  } else if ([@"startRecordToFile" isEqualToString:call.method]){

            NSDictionary* argsMap = call.arguments;
            NSNumber* recorderId = argsMap[@"recorderId"];
            NSString* path = argsMap[@"path"];
            NSString* trackId = argsMap[@"videoTrackId"];
            NSString* peerConnectionId = argsMap[@"peerConnectionId"];
            NSString* audioTrackId = [self audioTrackIdForVideoTrackId:trackId];

            RTCMediaStreamTrack *track = [self trackForId:trackId peerConnectionId:peerConnectionId];
            RTCMediaStreamTrack *audioTrack = [self trackForId:audioTrackId peerConnectionId:peerConnectionId];
            if (track != nil && [track isKindOfClass:[RTCVideoTrack class]]) {
                NSURL* pathUrl = [NSURL fileURLWithPath:path];
                self.recorders[recorderId] = [[FlutterRTCMediaRecorder alloc]
                        initWithVideoTrack:(RTCVideoTrack *)track
                        audioTrack:(RTCAudioTrack *)audioTrack
                        outputFile:pathUrl
                ];
            }
            result(nil);
    } else if ([@"stopRecordToFile" isEqualToString:call.method]) {
                NSDictionary* argsMap = call.arguments;
                NSNumber* recorderId = argsMap[@"recorderId"];
                FlutterRTCMediaRecorder* recorder = self.recorders[recorderId];
                if (recorder != nil) {
                    [recorder stop:result];
                    [self.recorders removeObjectForKey:recorderId];
                } else {
                    result([FlutterError errorWithCode:[NSString stringWithFormat:@"%@ failed",call.method]
                                              message:[NSString stringWithFormat:@"Error: recorder with id %@ not found!",recorderId]
                                                details:nil]);
                }
#endif
    } else if ([@"startLocalRecording" isEqualToString:call.method]) {
      RTCAudioDeviceModule* adm = _peerConnectionFactory.audioDeviceModule;
      // Run on background queue
      dispatch_async(dispatch_get_global_queue(DISPATCH_QUEUE_PRIORITY_HIGH, 0), ^{
        NSInteger admResult = [adm initAndStartRecording];

        // Return to main queue
        dispatch_async(dispatch_get_main_queue(), ^{
          if (admResult == 0) {
            result(nil);
          } else {
            result([FlutterError
                errorWithCode:[NSString stringWithFormat:@"%@ failed", call.method]
                      message:[NSString stringWithFormat:@"Error: adm api failed with code: %ld",
                                                         (long)admResult]
                      details:nil]);
          }
        });
      });
    } else if ([@"stopLocalRecording" isEqualToString:call.method]) {
      RTCAudioDeviceModule* adm = _peerConnectionFactory.audioDeviceModule;
      // Run on background queue
      dispatch_async(dispatch_get_global_queue(DISPATCH_QUEUE_PRIORITY_HIGH, 0), ^{
        NSInteger admResult = [adm stopRecording];

        // Return to main queue
        dispatch_async(dispatch_get_main_queue(), ^{
          if (admResult == 0) {
            result(nil);
          } else {
            result([FlutterError
                errorWithCode:[NSString stringWithFormat:@"%@ failed", call.method]
                      message:[NSString stringWithFormat:@"Error: adm api failed with code: %ld",
                                                         (long)admResult]
                      details:nil]);
          }
        });
      });
    } else if ([@"isVoiceProcessingEnabled" isEqualToString:call.method]) {
      RTCAudioDeviceModule* adm = _peerConnectionFactory.audioDeviceModule;
      NSNumber* admResult = [NSNumber numberWithBool:adm.isPlatformVoiceProcessingAllowed];
      result(admResult);
    } else if ([@"isVoiceProcessingBypassed" isEqualToString:call.method]) {
      RTCAudioDeviceModule* adm = _peerConnectionFactory.audioDeviceModule;
      NSNumber* admResult = [NSNumber numberWithBool:adm.isVoiceProcessingBypassed];
      result(admResult);
    } else if ([@"setIsVoiceProcessingBypassed" isEqualToString:call.method]) {
      RTCAudioDeviceModule* adm = _peerConnectionFactory.audioDeviceModule;
      NSNumber* value = call.arguments[@"value"];
      adm.voiceProcessingBypassed = value.boolValue;
      result(nil);
    } else {
      if([self handleFrameCryptorMethodCall:call result:result]) {
          return;
      } else {
          [self handleDataPacketCryptorMethodCall:call result:result];
      }
    }
}

// Hollow fork: relay screen-share-audio PCM (48 kHz stereo s16le) to Dart on
// the FlutterWebRTC/ScreenShareAudio EventChannel. Safe from any thread; on
// iOS this carries the broadcast extension's app-audio messages.
- (void)hollowForwardScreenShareAudioPcm:(NSData*)pcm {
  FlutterEventSink sink = _screenAudioStreamHandler.sink;
  if (sink == nil || pcm.length == 0) {
    return;
  }
  FlutterStandardTypedData* data = [FlutterStandardTypedData typedDataWithBytes:pcm];
  dispatch_async(dispatch_get_main_queue(), ^{
    sink(data);
  });
}

- (void)dealloc {
  [_localTracks removeAllObjects];
  _localTracks = nil;
  [_localStreams removeAllObjects];
  _localStreams = nil;

  for (NSString* peerConnectionId in _peerConnections) {
    RTCPeerConnection* peerConnection = _peerConnections[peerConnectionId];
    peerConnection.delegate = nil;
    [peerConnection close];
  }
  [_peerConnections removeAllObjects];
  _peerConnectionFactory = nil;
}

- (BOOL)hasLocalAudioTrack {
  for (id key in _localTracks.allKeys) {
      id<LocalTrack> track = [_localTracks objectForKey:key];
      if (track != nil && [track isKindOfClass:[LocalAudioTrack class]]) {
      return YES;
    }
  }
  return NO;
}

- (void)ensureAudioSession {
#if TARGET_OS_IPHONE
  if (!self.audioSessionManagementEnabled) {
    return;
  }
  [AudioUtils ensureAudioSessionWithRecording:[self hasLocalAudioTrack]];
#endif
}

- (void)deactiveRtcAudioSession {
#if TARGET_OS_IPHONE
  if (!self.audioSessionManagementEnabled) {
    return;
  }
  if (![self hasLocalAudioTrack] && self.peerConnections.count == 0) {
    [AudioUtils deactiveRtcAudioSession];
  }
#endif
}

- (CameraFilter*)cameraFilterForTrack:(NSString*)trackId {
  return [trackId isKindOfClass:[NSString class]] ? self.cameras[trackId].cameraFilter : nil;
}

- (void)closeCamera:(NSString*)trackId {
  [self.cameras[trackId].cameraFilter close];
  [self.cameras removeObjectForKey:trackId];
}

- (FlutterError*)blurUnavailable:(NSString*)why {
  // Dart's getUserMedia passes on the message only, so the code is in it too.
  return [FlutterError errorWithCode:@"blur_unavailable"
                             message:[@"blur_unavailable: " stringByAppendingString:why]
                             details:nil];
}

- (void)mediaStreamGetTracks:(NSString*)streamId result:(FlutterResult)result {
  RTCMediaStream* stream = [self streamForId:streamId peerConnectionId:@""];
  if (stream) {
    NSMutableArray* audioTracks = [NSMutableArray array];
    NSMutableArray* videoTracks = [NSMutableArray array];

    for (RTCMediaStreamTrack* track in stream.audioTracks) {
      NSString* trackId = track.trackId;
        [self.localTracks setObject:[[LocalAudioTrack alloc] initWithTrack:(RTCAudioTrack *)track] forKey:trackId];
      [audioTracks addObject:@{
        @"enabled" : @(track.isEnabled),
        @"id" : trackId,
        @"kind" : track.kind,
        @"label" : trackId,
        @"readyState" : @"live",
        @"remote" : @(NO)
      }];
    }

    for (RTCMediaStreamTrack* track in stream.videoTracks) {
      NSString* trackId = track.trackId;
      [_localTracks setObject:[[LocalVideoTrack alloc] initWithTrack:(RTCVideoTrack *)track]
                       forKey:trackId];
      [videoTracks addObject:@{
        @"enabled" : @(track.isEnabled),
        @"id" : trackId,
        @"kind" : track.kind,
        @"label" : trackId,
        @"readyState" : @"live",
        @"remote" : @(NO)
      }];
    }

    result(@{@"audioTracks" : audioTracks, @"videoTracks" : videoTracks});
  } else {
    result(nil);
  }
}

- (RTCMediaStream*)streamForId:(NSString*)streamId peerConnectionId:(NSString*)peerConnectionId {
  RTCMediaStream* stream = nil;
  if (peerConnectionId.length > 0) {
    RTCPeerConnection* peerConnection = [_peerConnections objectForKey:peerConnectionId];
    stream = peerConnection.remoteStreams[streamId];
  } else {
    for (RTCPeerConnection* peerConnection in _peerConnections.allValues) {
      stream = peerConnection.remoteStreams[streamId];
      if (stream) {
        break;
      }
    }
  }
  if (!stream) {
    stream = _localStreams[streamId];
  }
  return stream;
}

- (RTCMediaStreamTrack* _Nullable)remoteTrackForId:(NSString* _Nonnull)trackId {
    RTCMediaStreamTrack *mediaStreamTrack = nil;
      for (NSString* currentId in _peerConnections.allKeys) {
        RTCPeerConnection* peerConnection = _peerConnections[currentId];
        mediaStreamTrack = peerConnection.remoteTracks[trackId];
        if (!mediaStreamTrack) {
          for (RTCRtpTransceiver* transceiver in peerConnection.transceivers) {
            if (transceiver.receiver.track != nil &&
                [transceiver.receiver.track.trackId isEqual:trackId]) {
                mediaStreamTrack = transceiver.receiver.track;
              break;
            }
          }
        }
        if (mediaStreamTrack) {
          break;
        }
      }

    return mediaStreamTrack;
}

- (NSString *)audioTrackIdForVideoTrackId:(NSString *)videoTrackId {
    NSString *audioTrackId = nil;

    // Iterate through all peerConnections
    for (NSString *peerConnectionId in self.peerConnections) {
        RTCPeerConnection *peerConnection = self.peerConnections[peerConnectionId];

        // Iterate through the receivers to find the video track
        for (RTCRtpReceiver *receiver in peerConnection.receivers) {
            RTCMediaStreamTrack *track = [receiver valueForKey:@"track"];
            if ([track.kind isEqualToString:@"video"] && [track.trackId isEqualToString:videoTrackId]) {
                // Found the video track, now look for the audio track in the same peerConnection
                for (RTCRtpReceiver *audioReceiver in peerConnection.receivers) {
                    RTCMediaStreamTrack *audioTrack = [audioReceiver valueForKey:@"track"];
                    if ([audioTrack.kind isEqualToString:@"audio"]) {
                        audioTrackId = audioTrack.trackId;
                        break;
                    }
                }
                break;
            }
        }

        // If the audioTrackId is found, break out of the loop
        if (audioTrackId != nil) {
            break;
        }
    }

    return audioTrackId;
}

// Sets the volume of the named connection's received audio by receiver id
// (or track id without one). A track id is whatever the sending peer wrote,
// so the lookup never leaves that connection and never reaches a local
// track (HOL-SEC-190). NO when nothing matched.
- (BOOL)receiverSetVolume:(double)value
         peerConnectionId:(NSString*)peerConnectionId
               receiverId:(NSString*)receiverId
                  trackId:(NSString*)trackId {
  if (peerConnectionId == nil || (receiverId == nil && trackId == nil)) {
    return NO;
  }
  RTCPeerConnection* peerConnection = _peerConnections[peerConnectionId];
  if (peerConnection == nil) {
    return NO;
  }
  NSMutableArray<RTCAudioTrack*>* tracks = [NSMutableArray array];
  for (RTCRtpReceiver* receiver in peerConnection.receivers) {
    RTCMediaStreamTrack* track = receiver.track;
    BOOL named = receiverId != nil ? [receiver.receiverId isEqualToString:receiverId]
                                   : [track.trackId isEqualToString:trackId];
    if (named && [track isKindOfClass:[RTCAudioTrack class]]) {
      [tracks addObject:(RTCAudioTrack*)track];
    }
  }
  if (tracks.count == 0) {
    return NO;
  }
  // Off the UI thread: the .source getter and the volume setter are BOTH
  // signaling-thread hops; during mute churn they queue behind the mic
  // teardown (see HollowAudioTrackOpQueue).
  HollowRunAudioTrackOp(@"setVolume", ^{
    for (RTCAudioTrack* audioTrack in tracks) {
      audioTrack.source.volume = value;
    }
  });
  return YES;
}

// Volume 0 on the audio sections `mids`, answered only once the engine holds
// it: the caller names the sender next, and a zero landing after that leaves
// the connection's default for unnamed senders at full volume.
- (void)silenceReceivers:(NSArray*)mids
        peerConnectionId:(NSString*)peerConnectionId
                  result:(FlutterResult)result {
  RTCPeerConnection* peerConnection =
      peerConnectionId != nil ? _peerConnections[peerConnectionId] : nil;
  NSMutableArray<RTCAudioTrack*>* tracks = [NSMutableArray array];
  NSArray<RTCRtpTransceiver*>* transceivers = peerConnection.transceivers;
  for (id mid in mids) {
    for (RTCRtpTransceiver* transceiver in transceivers) {
      RTCMediaStreamTrack* track = transceiver.receiver.track;
      if ([transceiver.mid isEqual:mid] && [track isKindOfClass:[RTCAudioTrack class]]) {
        [tracks addObject:(RTCAudioTrack*)track];
        break;
      }
    }
  }
  if (peerConnection == nil || tracks.count != mids.count) {
    result([FlutterError errorWithCode:@"silenceReceivers"
                               message:@"audio section not found"
                               details:nil]);
    return;
  }
  HollowRunAudioTrackOp(@"silenceReceivers", ^{
    for (RTCAudioTrack* audioTrack in tracks) {
      audioTrack.source.volume = 0;
    }
    dispatch_async(dispatch_get_main_queue(), ^{
      result(nil);
    });
  });
}

- (RTCMediaStreamTrack*)trackForId:(NSString*)trackId peerConnectionId:(NSString*)peerConnectionId {
  id<LocalTrack> track = _localTracks[trackId];
  RTCMediaStreamTrack *mediaStreamTrack = nil;
  if (!track) {
    for (NSString* currentId in _peerConnections.allKeys) {
      if (peerConnectionId && [currentId isEqualToString:peerConnectionId] == false) {
        continue;
      }
      RTCPeerConnection* peerConnection = _peerConnections[currentId];
      mediaStreamTrack = peerConnection.remoteTracks[trackId];
      if (!mediaStreamTrack) {
        for (RTCRtpTransceiver* transceiver in peerConnection.transceivers) {
          if (transceiver.receiver.track != nil &&
              [transceiver.receiver.track.trackId isEqual:trackId]) {
              mediaStreamTrack = transceiver.receiver.track;
            break;
          }
        }
      }
      if (mediaStreamTrack) {
        break;
      }
    }
  } else {
      mediaStreamTrack = [track track];
  }
  return mediaStreamTrack;
}

- (RTCIceServer*)RTCIceServer:(id)json {
  if (!json) {
    NSLog(@"a valid iceServer value");
    return nil;
  }

  if (![json isKindOfClass:[NSDictionary class]]) {
    NSLog(@"must be an object");
    return nil;
  }

  NSArray<NSString*>* urls;
  if ([json[@"url"] isKindOfClass:[NSString class]]) {
    // TODO: 'url' is non-standard
    urls = @[ json[@"url"] ];
  } else if ([json[@"urls"] isKindOfClass:[NSString class]]) {
    urls = @[ json[@"urls"] ];
  } else {
    urls = (NSArray*)json[@"urls"];
  }

  if (json[@"username"] != nil || json[@"credential"] != nil) {
    return [[RTCIceServer alloc] initWithURLStrings:urls
                                           username:json[@"username"]
                                         credential:json[@"credential"]];
  }

  return [[RTCIceServer alloc] initWithURLStrings:urls];
}

- (nonnull RTCConfiguration*)RTCConfiguration:(id)json {
  RTCConfiguration* config = [[RTCConfiguration alloc] init];

  if (!json) {
    return config;
  }

  if (![json isKindOfClass:[NSDictionary class]]) {
    NSLog(@"must be an object");
    return config;
  }

  if (json[@"audioJitterBufferMaxPackets"] != nil &&
      [json[@"audioJitterBufferMaxPackets"] isKindOfClass:[NSNumber class]]) {
    config.audioJitterBufferMaxPackets = [json[@"audioJitterBufferMaxPackets"] intValue];
  }

  if (json[@"bundlePolicy"] != nil && [json[@"bundlePolicy"] isKindOfClass:[NSString class]]) {
    NSString* bundlePolicy = json[@"bundlePolicy"];
    if ([bundlePolicy isEqualToString:@"balanced"]) {
      config.bundlePolicy = RTCBundlePolicyBalanced;
    } else if ([bundlePolicy isEqualToString:@"max-compat"]) {
      config.bundlePolicy = RTCBundlePolicyMaxCompat;
    } else if ([bundlePolicy isEqualToString:@"max-bundle"]) {
      config.bundlePolicy = RTCBundlePolicyMaxBundle;
    }
  }

  if (json[@"iceBackupCandidatePairPingInterval"] != nil &&
      [json[@"iceBackupCandidatePairPingInterval"] isKindOfClass:[NSNumber class]]) {
    config.iceBackupCandidatePairPingInterval =
        [json[@"iceBackupCandidatePairPingInterval"] intValue];
  }

  if (json[@"iceConnectionReceivingTimeout"] != nil &&
      [json[@"iceConnectionReceivingTimeout"] isKindOfClass:[NSNumber class]]) {
    config.iceConnectionReceivingTimeout = [json[@"iceConnectionReceivingTimeout"] intValue];
  }

  if (json[@"iceServers"] != nil && [json[@"iceServers"] isKindOfClass:[NSArray class]]) {
    NSMutableArray<RTCIceServer*>* iceServers = [NSMutableArray new];
    for (id server in json[@"iceServers"]) {
      RTCIceServer* convert = [self RTCIceServer:server];
      if (convert != nil) {
        [iceServers addObject:convert];
      }
    }
    config.iceServers = iceServers;
  }

  if (json[@"iceTransportPolicy"] != nil &&
      [json[@"iceTransportPolicy"] isKindOfClass:[NSString class]]) {
    NSString* iceTransportPolicy = json[@"iceTransportPolicy"];
    if ([iceTransportPolicy isEqualToString:@"all"]) {
      config.iceTransportPolicy = RTCIceTransportPolicyAll;
    } else if ([iceTransportPolicy isEqualToString:@"none"]) {
      config.iceTransportPolicy = RTCIceTransportPolicyNone;
    } else if ([iceTransportPolicy isEqualToString:@"nohost"]) {
      config.iceTransportPolicy = RTCIceTransportPolicyNoHost;
    } else if ([iceTransportPolicy isEqualToString:@"relay"]) {
      config.iceTransportPolicy = RTCIceTransportPolicyRelay;
    }
  }

  if (json[@"enableDscp"] != nil && [json[@"enableDscp"] isKindOfClass:[NSNumber class]]) {
    config.enableDscp = [json[@"enableDscp"] boolValue];
  }

  if (json[@"rtcpMuxPolicy"] != nil && [json[@"rtcpMuxPolicy"] isKindOfClass:[NSString class]]) {
    NSString* rtcpMuxPolicy = json[@"rtcpMuxPolicy"];
    if ([rtcpMuxPolicy isEqualToString:@"negotiate"]) {
      config.rtcpMuxPolicy = RTCRtcpMuxPolicyNegotiate;
    } else if ([rtcpMuxPolicy isEqualToString:@"require"]) {
      config.rtcpMuxPolicy = RTCRtcpMuxPolicyRequire;
    }
  }

  if (json[@"sdpSemantics"] != nil && [json[@"sdpSemantics"] isKindOfClass:[NSString class]]) {
    NSString* sdpSemantics = json[@"sdpSemantics"];
    if ([sdpSemantics isEqualToString:@"plan-b"]) {
      config.sdpSemantics = RTCSdpSemanticsPlanB;
    } else if ([sdpSemantics isEqualToString:@"unified-plan"]) {
      config.sdpSemantics = RTCSdpSemanticsUnifiedPlan;
    }
  }

  if (json[@"maxIPv6Networks"] != nil && [json[@"maxIPv6Networks"] isKindOfClass:[NSNumber class]]) {
    NSNumber* maxIPv6Networks = json[@"maxIPv6Networks"];
     config.maxIPv6Networks = [maxIPv6Networks intValue];
  }

  // === below is private api in webrtc ===
  if (json[@"tcpCandidatePolicy"] != nil &&
      [json[@"tcpCandidatePolicy"] isKindOfClass:[NSString class]]) {
    NSString* tcpCandidatePolicy = json[@"tcpCandidatePolicy"];
    if ([tcpCandidatePolicy isEqualToString:@"enabled"]) {
      config.tcpCandidatePolicy = RTCTcpCandidatePolicyEnabled;
    } else if ([tcpCandidatePolicy isEqualToString:@"disabled"]) {
      config.tcpCandidatePolicy = RTCTcpCandidatePolicyDisabled;
    }
  }

  // candidateNetworkPolicy (private api)
  if (json[@"candidateNetworkPolicy"] != nil &&
      [json[@"candidateNetworkPolicy"] isKindOfClass:[NSString class]]) {
    NSString* candidateNetworkPolicy = json[@"candidateNetworkPolicy"];
    if ([candidateNetworkPolicy isEqualToString:@"all"]) {
      config.candidateNetworkPolicy = RTCCandidateNetworkPolicyAll;
    } else if ([candidateNetworkPolicy isEqualToString:@"low_cost"]) {
      config.candidateNetworkPolicy = RTCCandidateNetworkPolicyLowCost;
    }
  }

  // KeyType (private api)
  if (json[@"keyType"] != nil && [json[@"keyType"] isKindOfClass:[NSString class]]) {
    NSString* keyType = json[@"keyType"];
    if ([keyType isEqualToString:@"RSA"]) {
      config.keyType = RTCEncryptionKeyTypeRSA;
    } else if ([keyType isEqualToString:@"ECDSA"]) {
      config.keyType = RTCEncryptionKeyTypeECDSA;
    }
  }

  // continualGatheringPolicy (private api)
  if (json[@"continualGatheringPolicy"] != nil &&
      [json[@"continualGatheringPolicy"] isKindOfClass:[NSString class]]) {
    NSString* continualGatheringPolicy = json[@"continualGatheringPolicy"];
    if ([continualGatheringPolicy isEqualToString:@"gather_once"]) {
      config.continualGatheringPolicy = RTCContinualGatheringPolicyGatherOnce;
    } else if ([continualGatheringPolicy isEqualToString:@"gather_continually"]) {
      config.continualGatheringPolicy = RTCContinualGatheringPolicyGatherContinually;
    }
  }

  // audioJitterBufferMaxPackets (private api)
  if (json[@"audioJitterBufferMaxPackets"] != nil &&
      [json[@"audioJitterBufferMaxPackets"] isKindOfClass:[NSNumber class]]) {
    NSNumber* audioJitterBufferMaxPackets = json[@"audioJitterBufferMaxPackets"];
    config.audioJitterBufferMaxPackets = [audioJitterBufferMaxPackets intValue];
  }

  // iceConnectionReceivingTimeout (private api)
  if (json[@"iceConnectionReceivingTimeout"] != nil &&
      [json[@"iceConnectionReceivingTimeout"] isKindOfClass:[NSNumber class]]) {
    NSNumber* iceConnectionReceivingTimeout = json[@"iceConnectionReceivingTimeout"];
    config.iceConnectionReceivingTimeout = [iceConnectionReceivingTimeout intValue];
  }

  // iceBackupCandidatePairPingInterval (private api)
  if (json[@"iceBackupCandidatePairPingInterval"] != nil &&
      [json[@"iceBackupCandidatePairPingInterval"] isKindOfClass:[NSNumber class]]) {
    NSNumber* iceBackupCandidatePairPingInterval = json[@"iceConnectionReceivingTimeout"];
    config.iceBackupCandidatePairPingInterval = [iceBackupCandidatePairPingInterval intValue];
  }

  // audioJitterBufferFastAccelerate (private api)
  if (json[@"audioJitterBufferFastAccelerate"] != nil &&
      [json[@"audioJitterBufferFastAccelerate"] isKindOfClass:[NSNumber class]]) {
    NSNumber* audioJitterBufferFastAccelerate = json[@"audioJitterBufferFastAccelerate"];
    config.audioJitterBufferFastAccelerate = [audioJitterBufferFastAccelerate boolValue];
  }

  // pruneTurnPorts (private api)
  if (json[@"pruneTurnPorts"] != nil && [json[@"pruneTurnPorts"] isKindOfClass:[NSNumber class]]) {
    NSNumber* pruneTurnPorts = json[@"pruneTurnPorts"];
    config.shouldPruneTurnPorts = [pruneTurnPorts boolValue];
  }

  // presumeWritableWhenFullyRelayed (private api)
  if (json[@"presumeWritableWhenFullyRelayed"] != nil &&
      [json[@"presumeWritableWhenFullyRelayed"] isKindOfClass:[NSNumber class]]) {
    NSNumber* presumeWritableWhenFullyRelayed = json[@"presumeWritableWhenFullyRelayed"];
    config.shouldPresumeWritableWhenFullyRelayed = [presumeWritableWhenFullyRelayed boolValue];
  }

  // cryptoOptions (private api)
  if (json[@"cryptoOptions"] != nil &&
      [json[@"cryptoOptions"] isKindOfClass:[NSDictionary class]]) {
    id options = json[@"cryptoOptions"];
    BOOL srtpEnableGcmCryptoSuites = NO;
    BOOL sframeRequireFrameEncryption = NO;
    BOOL srtpEnableEncryptedRtpHeaderExtensions = NO;
    BOOL srtpEnableAes128Sha1_32CryptoCipher = NO;
    // Defaults from webrtc::CryptoOptions::Srtp: GCM is offered last unless
    // preferred, and AES128_CM_SHA1_80 (the mandatory-to-implement cipher) is on.
    BOOL srtpPreferGcmCryptoSuites = NO;
    BOOL srtpEnableAes128Sha1_80CryptoCipher = YES;

    if (options[@"enableGcmCryptoSuites"] != nil &&
        [options[@"enableGcmCryptoSuites"] isKindOfClass:[NSNumber class]]) {
      NSNumber* value = options[@"enableGcmCryptoSuites"];
      srtpEnableGcmCryptoSuites = [value boolValue];
    }

    if (options[@"requireFrameEncryption"] != nil &&
        [options[@"requireFrameEncryption"] isKindOfClass:[NSNumber class]]) {
      NSNumber* value = options[@"requireFrameEncryption"];
      sframeRequireFrameEncryption = [value boolValue];
    }

    if (options[@"enableEncryptedRtpHeaderExtensions"] != nil &&
        [options[@"enableEncryptedRtpHeaderExtensions"] isKindOfClass:[NSNumber class]]) {
      NSNumber* value = options[@"enableEncryptedRtpHeaderExtensions"];
      srtpEnableEncryptedRtpHeaderExtensions = [value boolValue];
    }

    if (options[@"enableAes128Sha1_32CryptoCipher"] != nil &&
        [options[@"enableAes128Sha1_32CryptoCipher"] isKindOfClass:[NSNumber class]]) {
      NSNumber* value = options[@"enableAes128Sha1_32CryptoCipher"];
      srtpEnableAes128Sha1_32CryptoCipher = [value boolValue];
    }

    if (options[@"preferGcmCryptoSuites"] != nil &&
        [options[@"preferGcmCryptoSuites"] isKindOfClass:[NSNumber class]]) {
      NSNumber* value = options[@"preferGcmCryptoSuites"];
      srtpPreferGcmCryptoSuites = [value boolValue];
    }

    if (options[@"enableAes128Sha1_80CryptoCipher"] != nil &&
        [options[@"enableAes128Sha1_80CryptoCipher"] isKindOfClass:[NSNumber class]]) {
      NSNumber* value = options[@"enableAes128Sha1_80CryptoCipher"];
      srtpEnableAes128Sha1_80CryptoCipher = [value boolValue];
    }

    config.cryptoOptions = [[RTCCryptoOptions alloc]
             initWithSrtpEnableGcmCryptoSuites:srtpEnableGcmCryptoSuites
                     srtpPreferGcmCryptoSuites:srtpPreferGcmCryptoSuites
           srtpEnableAes128Sha1_32CryptoCipher:srtpEnableAes128Sha1_32CryptoCipher
           srtpEnableAes128Sha1_80CryptoCipher:srtpEnableAes128Sha1_80CryptoCipher
        srtpEnableEncryptedRtpHeaderExtensions:srtpEnableEncryptedRtpHeaderExtensions
                  sframeRequireFrameEncryption:sframeRequireFrameEncryption];
  }

  return config;
}

- (RTCDataChannelConfiguration*)RTCDataChannelConfiguration:(id)json {
  if (!json) {
    return nil;
  }
  if ([json isKindOfClass:[NSDictionary class]]) {
    RTCDataChannelConfiguration* init = [RTCDataChannelConfiguration new];

    if (json[@"id"]) {
      [init setChannelId:(int)[json[@"id"] integerValue]];
    }
    if (json[@"ordered"]) {
      init.isOrdered = [json[@"ordered"] boolValue];
    }
    if (json[@"maxRetransmits"]) {
      init.maxRetransmits = [json[@"maxRetransmits"] intValue];
    }
    if (json[@"negotiated"]) {
      init.isNegotiated = [json[@"negotiated"] boolValue];
    }
    if (json[@"protocol"]) {
      init.protocol = json[@"protocol"];
    }
    return init;
  }
  return nil;
}

- (CGRect)parseRect:(NSDictionary*)rect {
  return CGRectMake(
      [[rect valueForKey:@"left"] doubleValue], [[rect valueForKey:@"top"] doubleValue],
      [[rect valueForKey:@"width"] doubleValue], [[rect valueForKey:@"height"] doubleValue]);
}

- (NSDictionary*)dtmfSenderToMap:(id<RTCDtmfSender>)dtmf Id:(NSString*)Id {
  return @{
    @"dtmfSenderId" : Id,
    @"interToneGap" : @(dtmf.interToneGap / 1000.0),
    @"duration" : @(dtmf.duration / 1000.0),
  };
}

- (NSDictionary*)rtpParametersToMap:(RTCRtpParameters*)parameters {
  NSDictionary* rtcp = @{
    @"cname" : parameters.rtcp.cname,
    @"reducedSize" : @(parameters.rtcp.isReducedSize),
  };

  NSMutableArray* headerExtensions = [NSMutableArray array];
  for (RTCRtpHeaderExtension* headerExtension in parameters.headerExtensions) {
    [headerExtensions addObject:@{
      @"uri" : headerExtension.uri,
      @"encrypted" : @(headerExtension.encrypted),
      @"id" : @(headerExtension.id),
    }];
  }

  NSMutableArray* encodings = [NSMutableArray array];
  for (RTCRtpEncodingParameters* encoding in parameters.encodings) {
    // non-nil values
    NSMutableDictionary* obj = [@{@"active" : @(encoding.isActive)} mutableCopy];
    // optional values
    if (encoding.rid != nil)
      [obj setObject:encoding.rid forKey:@"rid"];
    if (encoding.minBitrateBps != nil)
      [obj setObject:encoding.minBitrateBps forKey:@"minBitrate"];
    if (encoding.maxBitrateBps != nil)
      [obj setObject:encoding.maxBitrateBps forKey:@"maxBitrate"];
    if (encoding.maxFramerate != nil)
      [obj setObject:encoding.maxFramerate forKey:@"maxFramerate"];
    if (encoding.numTemporalLayers != nil)
      [obj setObject:encoding.numTemporalLayers forKey:@"numTemporalLayers"];
    if (encoding.scaleResolutionDownBy != nil)
      [obj setObject:encoding.scaleResolutionDownBy forKey:@"scaleResolutionDownBy"];
    if (encoding.ssrc != nil)
      [obj setObject:encoding.ssrc forKey:@"ssrc"];
    if (encoding.scalabilityMode != nil)
      [obj setObject:encoding.scalabilityMode forKey:@"scalabilityMode"];
    [obj setObject:[self bitratePriorityToString:encoding.bitratePriority] forKey:@"priority"];
    [obj setObject:[self rtcPriorityToString:encoding.networkPriority] forKey:@"networkPriority"];

    [encodings addObject:obj];
  }

  NSMutableArray* codecs = [NSMutableArray array];
  for (RTCRtpCodecParameters* codec in parameters.codecs) {
    [codecs addObject:@{
      @"name" : codec.name,
      @"payloadType" : @(codec.payloadType),
      @"clockRate" : codec.clockRate,
      @"numChannels" : codec.numChannels ? codec.numChannels : @(1),
      @"parameters" : codec.parameters,
      @"kind" : codec.kind
    }];
  }

  NSString *degradationPreference = @"balanced";
  if(parameters.degradationPreference != nil) {
    if ([parameters.degradationPreference intValue] == RTCDegradationPreferenceMaintainFramerate ) {
       degradationPreference = @"maintain-framerate";
    } else if ([parameters.degradationPreference intValue] == RTCDegradationPreferenceMaintainResolution) {
       degradationPreference = @"maintain-resolution";
    } else if ([parameters.degradationPreference intValue] == RTCDegradationPreferenceBalanced) {
       degradationPreference = @"balanced";
    } else if ([parameters.degradationPreference intValue] == RTCDegradationPreferenceMaintainFramerateAndResolution) {
       degradationPreference = @"maintain-framerate-and-resolution";
    }
  }

  return @{
    @"transactionId" : parameters.transactionId,
    @"rtcp" : rtcp,
    @"headerExtensions" : headerExtensions,
    @"encodings" : encodings,
    @"codecs" : codecs,
    @"degradationPreference" : degradationPreference,
  };
}

- (NSString*)streamTrackStateToString:(RTCMediaStreamTrackState)state {
  switch (state) {
    case RTCMediaStreamTrackStateLive:
      return @"live";
    case RTCMediaStreamTrackStateEnded:
      return @"ended";
    default:
      break;
  }
  return @"";
}

- (NSDictionary*)mediaStreamToMap:(RTCMediaStream*)stream ownerTag:(NSString*)ownerTag {
  NSMutableArray* audioTracks = [NSMutableArray array];
  NSMutableArray* videoTracks = [NSMutableArray array];

  for (RTCMediaStreamTrack* track in stream.audioTracks) {
    [audioTracks addObject:[self mediaTrackToMap:track]];
  }

  for (RTCMediaStreamTrack* track in stream.videoTracks) {
    [videoTracks addObject:[self mediaTrackToMap:track]];
  }

  return @{
    @"streamId" : stream.streamId,
    @"ownerTag" : ownerTag,
    @"audioTracks" : audioTracks,
    @"videoTracks" : videoTracks,

  };
}

- (NSDictionary*)mediaTrackToMap:(RTCMediaStreamTrack*)track {
  if (track == nil)
    return @{};
  NSDictionary* params = @{
    @"enabled" : @(track.isEnabled),
    @"id" : track.trackId,
    @"kind" : track.kind,
    @"label" : track.trackId,
    @"readyState" : [self streamTrackStateToString:track.readyState],
    @"remote" : @(YES)
  };
  return params;
}

- (NSDictionary*)rtpSenderToMap:(RTCRtpSender*)sender {
  NSDictionary* params = @{
    @"senderId" : sender.senderId,
    @"ownsTrack" : @(YES),
    @"rtpParameters" : [self rtpParametersToMap:sender.parameters],
    @"track" : [self mediaTrackToMap:sender.track],
    @"dtmfSender" : [self dtmfSenderToMap:sender.dtmfSender Id:sender.senderId]
  };
  return params;
}

- (NSDictionary*)receiverToMap:(RTCRtpReceiver*)receiver {
  NSDictionary* params = @{
    @"receiverId" : receiver.receiverId,
    @"rtpParameters" : [self rtpParametersToMap:receiver.parameters],
    @"track" : [self mediaTrackToMap:receiver.track],
  };
  return params;
}

- (RTCRtpTransceiver*)getRtpTransceiverById:(RTCPeerConnection*)peerConnection Id:(NSString*)Id {
  for (RTCRtpTransceiver* transceiver in peerConnection.transceivers) {
      NSString *mid = transceiver.mid ? transceiver.mid : @"";
    if ([mid isEqualToString:Id]) {
      return transceiver;
    }
  }
  return nil;
}

/// One of OUR local video tracks by id (a capture we made); nil for a remote
/// track, an audio track or an unknown id.
- (RTCVideoTrack*)hollowLocalVideoTrack:(NSString*)trackId {
  id<LocalTrack> local = self.localTracks[trackId];
  if (![local isKindOfClass:[LocalVideoTrack class]]) return nil;
  return ((LocalVideoTrack*)local).videoTrack;
}

- (RTCRtpSender*)getRtpSenderById:(RTCPeerConnection*)peerConnection Id:(NSString*)Id {
  for (RTCRtpSender* sender in peerConnection.senders) {
    if ([sender.senderId isEqualToString:Id]) {
      return sender;
    }
  }
  return nil;
}

- (RTCRtpReceiver*)getRtpReceiverById:(RTCPeerConnection*)peerConnection Id:(NSString*)Id {
  for (RTCRtpReceiver* receiver in peerConnection.receivers) {
    if ([receiver.receiverId isEqualToString:Id]) {
      return receiver;
    }
  }
  return nil;
}

- (RTCRtpEncodingParameters*)mapToEncoding:(NSDictionary*)map {
  RTCRtpEncodingParameters* encoding = [[RTCRtpEncodingParameters alloc] init];
  encoding.isActive = YES;
  encoding.scaleResolutionDownBy = [NSNumber numberWithDouble:1.0];
  encoding.numTemporalLayers = [NSNumber numberWithInt:1];
  encoding.networkPriority = RTCPriorityLow;
  encoding.bitratePriority = 1.0;
  [encoding setRid:map[@"rid"]];

  if (map[@"active"] != nil) {
    [encoding setIsActive:((NSNumber*)map[@"active"]).boolValue];
  }

  if (map[@"minBitrate"] != nil) {
    [encoding setMinBitrateBps:(NSNumber*)map[@"minBitrate"]];
  }

  if (map[@"maxBitrate"] != nil) {
    [encoding setMaxBitrateBps:(NSNumber*)map[@"maxBitrate"]];
  }

  if (map[@"maxFramerate"] != nil) {
    [encoding setMaxFramerate:(NSNumber*)map[@"maxFramerate"]];
  }

  if (map[@"numTemporalLayers"] != nil) {
    [encoding setNumTemporalLayers:(NSNumber*)map[@"numTemporalLayers"]];
  }

  if (map[@"scaleResolutionDownBy"] != nil) {
    [encoding setScaleResolutionDownBy:(NSNumber*)map[@"scaleResolutionDownBy"]];
  }

  if (map[@"scalabilityMode"] != nil) {
    [encoding setScalabilityMode:(NSString*)map[@"scalabilityMode"]];
  }

  if (map[@"priority"] != nil) {
    encoding.bitratePriority = [self stringToBitratePriority:(NSString*)map[@"priority"]];
  }
  if (map[@"networkPriority"] != nil) {
    encoding.networkPriority = [self stringToRTCPriority:(NSString*)map[@"networkPriority"]];
  }

  return encoding;
}

- (RTCRtpTransceiverInit*)mapToTransceiverInit:(NSDictionary*)map {
  NSArray<NSString*>* streamIds = map[@"streamIds"];
  NSArray<NSDictionary*>* encodingsParams = map[@"sendEncodings"];
  NSString* direction = map[@"direction"];

  RTCRtpTransceiverInit* init = [RTCRtpTransceiverInit alloc];

  if (direction != nil) {
    init.direction = [self stringToTransceiverDirection:direction];
  }

  if (streamIds != nil) {
    init.streamIds = streamIds;
  }

  if (encodingsParams != nil) {
    NSMutableArray<RTCRtpEncodingParameters*>* sendEncodings = [[NSMutableArray alloc] init];
    for (NSDictionary* map in encodingsParams) {
      [sendEncodings addObject:[self mapToEncoding:map]];
    }
    [init setSendEncodings:sendEncodings];
  }
  return init;
}

- (RTCRtpMediaType)stringToRtpMediaType:(NSString*)type {
  if ([type isEqualToString:@"audio"]) {
    return RTCRtpMediaTypeAudio;
  } else if ([type isEqualToString:@"video"]) {
    return RTCRtpMediaTypeVideo;
  } else if ([type isEqualToString:@"data"]) {
    return RTCRtpMediaTypeData;
  }
  return RTCRtpMediaTypeAudio;
}

- (RTCRtpTransceiverDirection)stringToTransceiverDirection:(NSString*)type {
  if ([type isEqualToString:@"sendrecv"]) {
    return RTCRtpTransceiverDirectionSendRecv;
  } else if ([type isEqualToString:@"sendonly"]) {
    return RTCRtpTransceiverDirectionSendOnly;
  } else if ([type isEqualToString:@"recvonly"]) {
    return RTCRtpTransceiverDirectionRecvOnly;
  } else if ([type isEqualToString:@"inactive"]) {
    return RTCRtpTransceiverDirectionInactive;
  }
  return RTCRtpTransceiverDirectionInactive;
}

- (RTCPriority)stringToRTCPriority:(NSString*)priority {
  if ([priority isEqualToString:@"very-low"]) {
    return RTCPriorityVeryLow;
  } else if ([priority isEqualToString:@"low"]) {
    return RTCPriorityLow;
  } else if ([priority isEqualToString:@"medium"]) {
    return RTCPriorityMedium;
  } else if ([priority isEqualToString:@"high"]) {
    return RTCPriorityHigh;
  }
  return RTCPriorityLow;
}

- (NSString*)rtcPriorityToString:(RTCPriority)priority {
  switch (priority) {
    case RTCPriorityVeryLow:
      return @"very-low";
    case RTCPriorityLow:
      return @"low";
    case RTCPriorityMedium:
      return @"medium";
    case RTCPriorityHigh:
      return @"high";
  }
  return @"low";
}

- (double)stringToBitratePriority:(NSString*)priority {
  if ([priority isEqualToString:@"very-low"]) {
    return 0.5;
  } else if ([priority isEqualToString:@"low"]) {
    return 1.0;
  } else if ([priority isEqualToString:@"medium"]) {
    return 2.0;
  } else if ([priority isEqualToString:@"high"]) {
    return 4.0;
  }
  return 1.0;
}

- (NSString*)bitratePriorityToString:(double)bitratePriority {
  if (bitratePriority <= 0.5) {
    return @"very-low";
  } else if (bitratePriority <= 1.0) {
    return @"low";
  } else if (bitratePriority <= 2.0) {
    return @"medium";
  }
  return @"high";
}

- (RTCRtpParameters*)updateRtpParameters:(RTCRtpParameters*)parameters
                                    with:(NSDictionary*)newParameters {
  // current encodings
  NSArray<RTCRtpEncodingParameters*>* currentEncodings = parameters.encodings;
  // new encodings
  NSArray* newEncodings = [newParameters objectForKey:@"encodings"];

  NSString *degradationPreference = [newParameters objectForKey:@"degradationPreference"];

  if( degradationPreference != nil) {
      if( [degradationPreference isEqualToString:@"maintain-framerate"]) {
          parameters.degradationPreference = [NSNumber numberWithInt:RTCDegradationPreferenceMaintainFramerate];
      } else if ([degradationPreference isEqualToString:@"maintain-resolution"]) {
          parameters.degradationPreference = [NSNumber numberWithInt:RTCDegradationPreferenceMaintainResolution];
      } else if ([degradationPreference isEqualToString:@"balanced"]) {
          parameters.degradationPreference = [NSNumber numberWithInt:RTCDegradationPreferenceBalanced];
      } else if ([degradationPreference isEqualToString:@"maintain-framerate-and-resolution"]) {
          parameters.degradationPreference = [NSNumber numberWithInt:RTCDegradationPreferenceMaintainFramerateAndResolution];
      }
  }

  for (int i = 0; i < [newEncodings count]; i++) {
    RTCRtpEncodingParameters* currentParams = nil;
    NSDictionary* newParams = [newEncodings objectAtIndex:i];
    NSString* rid = [newParams objectForKey:@"rid"];

    // update by matching RID
    if ([rid isKindOfClass:[NSString class]] && [rid length] != 0) {
      // try to find current encoding with same rid
      NSUInteger result =
          [currentEncodings indexOfObjectPassingTest:^BOOL(RTCRtpEncodingParameters* _Nonnull obj,
                                                           NSUInteger idx, BOOL* _Nonnull stop) {
            // stop if found object with matching rid
            return (*stop = ([rid isEqualToString:obj.rid]));
          }];

      if (result != NSNotFound) {
        currentParams = [currentEncodings objectAtIndex:result];
      }
    }

    // fall back to update by index
    if (currentParams == nil && i < [currentEncodings count]) {
      currentParams = [currentEncodings objectAtIndex:i];
    }

    if (currentParams != nil) {
      // update values
      NSNumber* active = [newParams objectForKey:@"active"];
      if (active != nil)
        currentParams.isActive = [active boolValue];
      NSNumber* maxBitrate = [newParams objectForKey:@"maxBitrate"];
      if (maxBitrate != nil)
        currentParams.maxBitrateBps = maxBitrate;
      NSNumber* minBitrate = [newParams objectForKey:@"minBitrate"];
      if (minBitrate != nil)
        currentParams.minBitrateBps = minBitrate;
      NSNumber* maxFramerate = [newParams objectForKey:@"maxFramerate"];
      if (maxFramerate != nil)
        currentParams.maxFramerate = maxFramerate;
      NSNumber* numTemporalLayers = [newParams objectForKey:@"numTemporalLayers"];
      if (numTemporalLayers != nil)
        currentParams.numTemporalLayers = numTemporalLayers;
      NSNumber* scaleResolutionDownBy = [newParams objectForKey:@"scaleResolutionDownBy"];
      if (scaleResolutionDownBy != nil)
        currentParams.scaleResolutionDownBy = scaleResolutionDownBy;
      NSString* scalabilityMode = [newParams objectForKey:@"scalabilityMode"];
      if (scalabilityMode != nil)
        [currentParams setScalabilityMode:scalabilityMode];
      NSString* priority = [newParams objectForKey:@"priority"];
      if (priority != nil)
        currentParams.bitratePriority = [self stringToBitratePriority:priority];
      NSString* networkPriority = [newParams objectForKey:@"networkPriority"];
      if (networkPriority != nil)
        currentParams.networkPriority = [self stringToRTCPriority:networkPriority];
    }
  }

  return parameters;
}

- (NSString*)transceiverDirectionString:(RTCRtpTransceiverDirection)direction {
  switch (direction) {
    case RTCRtpTransceiverDirectionSendRecv:
      return @"sendrecv";
    case RTCRtpTransceiverDirectionSendOnly:
      return @"sendonly";
    case RTCRtpTransceiverDirectionRecvOnly:
      return @"recvonly";
    case RTCRtpTransceiverDirectionInactive:
      return @"inactive";
    case RTCRtpTransceiverDirectionStopped:
      return @"stopped";
      break;
  }
  return nil;
}

- (NSDictionary*)transceiverToMap:(RTCRtpTransceiver*)transceiver {
  NSString* mid = transceiver.mid ? transceiver.mid : @"";
  NSDictionary* params = @{
    @"transceiverId" : mid,
    @"mid" : mid,
    @"direction" : [self transceiverDirectionString:transceiver.direction],
    @"sender" : [self rtpSenderToMap:transceiver.sender],
    @"receiver" : [self receiverToMap:transceiver.receiver]
  };
  return params;
}

- (FlutterRTCVideoRenderer *)findRendererByTrackId:(NSString *)trackId {
    for (FlutterRTCVideoRenderer *renderer in self.renders.allValues) {
        if (renderer.videoTrack != nil && [renderer.videoTrack.trackId isEqualToString:trackId]) {
            return renderer;
        }
    }
    return nil;
}

#pragma mark - RTCAudioDeviceModuleDelegate methods

- (void)audioDeviceModuleDidUpdateDevices:(RTCAudioDeviceModule *)audioDeviceModule {
    NSLog(@"audioDeviceModule did update devices");
    if (self.eventSink) {
      postEvent( self.eventSink, @{@"event" : @"onDeviceChange"});
    }
}

@end
