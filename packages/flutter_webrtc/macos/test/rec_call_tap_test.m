// #171, macOS: the call's sound for a recording is taken INSIDE Hollow, from
// the playout mix WebRTC hands its audio processing module (the render
// pre-processing delegate of AudioManager's adapter): macOS 26 strips Hollow
// and its helpers from every ScreenCaptureKit tap. This proves it with SIGNAL:
// a sender factory whose audio engine renders offline (manual rendering, no
// microphone, no permission) sends a 1 kHz tone over a real peer connection;
// the receiver is set up as the plugin sets it up (AudioManager's processing
// module), and the tone must come out of MacRecordingAudioMixer's call lane.
//   receiver "engine" (default): an offline audio engine, nothing plays; tone
//     at 0.3, checked for level and pitch.
//   receiver "coreaudio": the app's CoreAudio device module on the speakers;
//     tone at 0.001 (-60 dBFS, inaudible), checked for level only.
//   "mic": the SENDER is built on AudioManager's processing module instead,
//     and the tone must come out of the recording's mic lane, taken from the
//     capture post-processing adapter (what we send), never from a device.
// Built by packages/flutter_webrtc/linux/test/run_native_tests.sh
// rec-call-tap-darwin (needs the WebRTC pod in macos/Pods).
#import <AVFoundation/AVFoundation.h>
#import <Foundation/Foundation.h>
#import <WebRTC/WebRTC.h>
#import "AudioManager.h"
#import "MacRecordingAudio.h"

static double gToneAmp = 0.3;

@interface Tap : NSObject <RTCAudioRenderer>
@property(atomic, strong) MacRecordingAudioMixer *mixer;
@property(nonatomic) BOOL capture;
@property(atomic) int buffers;
@property(atomic) double peak;
@property(atomic) double rate;
@end
@implementation Tap
- (void)renderPCMBuffer:(AVAudioPCMBuffer *)b {
  self.buffers++;
  self.rate = b.format.sampleRate;
  double p = self.peak;
  if (b.format.commonFormat == AVAudioPCMFormatInt16) {
    for (AVAudioFrameCount i = 0; i < b.frameLength; i++) {
      p = MAX(p, fabs(b.int16ChannelData[0][i] / 32768.0));
    }
  }
  self.peak = p;
  if (self.capture) {
    [self.mixer pushMic:b now:CMClockGetTime(CMClockGetHostTimeClock())];
  } else {
    [self.mixer pushCall:b now:CMClockGetTime(CMClockGetHostTimeClock())];
  }
}
@end

/// Feeds the sender's offline engine a sine where the microphone would be.
@interface ToneInjector : NSObject <RTCAudioDeviceModuleDelegate>
@property(nonatomic, strong) AVAudioSourceNode *tone;
@end
@implementation ToneInjector
- (void)audioDeviceModule:(RTCAudioDeviceModule *)m
    didReceiveSpeechActivityEvent:(RTCSpeechActivityEvent)e {
}
- (NSInteger)audioDeviceModule:(RTCAudioDeviceModule *)m didCreateEngine:(AVAudioEngine *)e {
  return 0;
}
- (NSInteger)audioDeviceModule:(RTCAudioDeviceModule *)m
              willEnableEngine:(AVAudioEngine *)e
              isPlayoutEnabled:(BOOL)p
            isRecordingEnabled:(BOOL)r {
  return 0;
}
- (NSInteger)audioDeviceModule:(RTCAudioDeviceModule *)m
               willStartEngine:(AVAudioEngine *)e
              isPlayoutEnabled:(BOOL)p
            isRecordingEnabled:(BOOL)r {
  return 0;
}
- (NSInteger)audioDeviceModule:(RTCAudioDeviceModule *)m
                 didStopEngine:(AVAudioEngine *)e
              isPlayoutEnabled:(BOOL)p
            isRecordingEnabled:(BOOL)r {
  return 0;
}
- (NSInteger)audioDeviceModule:(RTCAudioDeviceModule *)m
              didDisableEngine:(AVAudioEngine *)e
              isPlayoutEnabled:(BOOL)p
            isRecordingEnabled:(BOOL)r {
  return 0;
}
- (NSInteger)audioDeviceModule:(RTCAudioDeviceModule *)m willReleaseEngine:(AVAudioEngine *)e {
  return 0;
}
- (NSInteger)audioDeviceModule:(RTCAudioDeviceModule *)m
                        engine:(AVAudioEngine *)engine
      configureInputFromSource:(AVAudioNode *)source
                 toDestination:(AVAudioNode *)destination
                    withFormat:(AVAudioFormat *)format
                       context:(NSDictionary *)context {
  AVAudioFormat *f32 = [[AVAudioFormat alloc] initStandardFormatWithSampleRate:format.sampleRate
                                                                      channels:format.channelCount];
  __block double phase = 0;
  const double step = 2 * M_PI * 1000.0 / format.sampleRate;
  self.tone = [[AVAudioSourceNode alloc]
      initWithFormat:f32
         renderBlock:^OSStatus(BOOL *silence, const AudioTimeStamp *ts, AVAudioFrameCount n,
                               AudioBufferList *abl) {
           for (AVAudioFrameCount i = 0; i < n; i++) {
             const float v = (float)(gToneAmp * sin(phase));
             phase += step;
             for (UInt32 b = 0; b < abl->mNumberBuffers; b++) ((float *)abl->mBuffers[b].mData)[i] = v;
           }
           return noErr;
         }];
  [engine attachNode:self.tone];
  [engine connect:self.tone to:destination format:f32];
  return 0;
}
- (NSInteger)audioDeviceModule:(RTCAudioDeviceModule *)m
                        engine:(AVAudioEngine *)engine
     configureOutputFromSource:(AVAudioNode *)source
                 toDestination:(AVAudioNode *)destination
                    withFormat:(AVAudioFormat *)format
                       context:(NSDictionary *)context {
  return 0;
}
- (void)audioDeviceModuleDidUpdateDevices:(RTCAudioDeviceModule *)m {
}
@end

@interface Leg : NSObject <RTCPeerConnectionDelegate>
@property(nonatomic, weak) RTCPeerConnection *other;
@property(atomic) RTCIceConnectionState ice;
@end
@implementation Leg
- (void)peerConnection:(RTCPeerConnection *)pc didChangeSignalingState:(RTCSignalingState)s {}
- (void)peerConnection:(RTCPeerConnection *)pc didAddStream:(RTCMediaStream *)s {}
- (void)peerConnection:(RTCPeerConnection *)pc didRemoveStream:(RTCMediaStream *)s {}
- (void)peerConnectionShouldNegotiate:(RTCPeerConnection *)pc {}
- (void)peerConnection:(RTCPeerConnection *)pc didChangeIceConnectionState:(RTCIceConnectionState)s {
  self.ice = s;
}
- (void)peerConnection:(RTCPeerConnection *)pc didChangeIceGatheringState:(RTCIceGatheringState)s {}
- (void)peerConnection:(RTCPeerConnection *)pc didGenerateIceCandidate:(RTCIceCandidate *)c {
  // Two factories, two signaling threads: never call across them in place.
  RTCPeerConnection *o = self.other;
  dispatch_async(dispatch_get_main_queue(), ^{
    [o addIceCandidate:c completionHandler:^(NSError *e) {}];
  });
}
- (void)peerConnection:(RTCPeerConnection *)pc didRemoveIceCandidates:(NSArray<RTCIceCandidate *> *)c {}
- (void)peerConnection:(RTCPeerConnection *)pc didOpenDataChannel:(RTCDataChannel *)d {}
@end

static BOOL Wait(BOOL (^done)(void), double seconds) {
  NSDate *until = [NSDate dateWithTimeIntervalSinceNow:seconds];
  while (!done() && [until timeIntervalSinceNow] > 0) {
    [[NSRunLoop currentRunLoop] runMode:NSDefaultRunLoopMode
                             beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.05]];
  }
  return done();
}

static void OnMain(void (^block)(void)) {
  dispatch_async(dispatch_get_main_queue(), block);
}

int main(int argc, char **argv) {
  setvbuf(stdout, NULL, _IONBF, 0);
  @autoreleasepool {
    const BOOL speakers = argc > 1 && strcmp(argv[1], "coreaudio") == 0;
    const BOOL mic = argc > 1 && strcmp(argv[1], "mic") == 0;
    gToneAmp = speakers ? 0.001 : 0.3;
    AudioManager *am = AudioManager.sharedInstance;
    Tap *tap = [Tap new];
    NSMutableData *out = [NSMutableData data];
    tap.mixer = [[MacRecordingAudioMixer alloc]
        initWithLatency:CMTimeMake(100, 1000)
                   sink:^BOOL(CMSampleBufferRef sb) {
                     CMBlockBufferRef b = CMSampleBufferGetDataBuffer(sb);
                     size_t len = CMBlockBufferGetDataLength(b);
                     NSMutableData *d = [NSMutableData dataWithLength:len];
                     CMBlockBufferCopyDataBytes(b, 0, len, d.mutableBytes);
                     @synchronized(out) { [out appendData:d]; }
                     return YES;
                   }];
    tap.capture = mic;
    AudioProcessingAdapter *adapter =
        mic ? am.capturePostProcessingAdapter : am.renderPreProcessingAdapter;
    [adapter addAudioRenderer:tap];

    // The sender: an offline engine (manual rendering) fed a sine; its own
    // processing off so the tone arrives as sent.
    RTCAudioProcessingConfig *off = [RTCAudioProcessingConfig new];
    off.isEchoCancellationEnabled = NO;
    off.isNoiseSuppressionEnabled = NO;
    off.isHighpassFilterEnabled = NO;
    off.isAutoGainControl1Enabled = NO;
    off.isAutoGainControl2Enabled = NO;
    RTCDefaultAudioProcessingModule *sendApm =
        [[RTCDefaultAudioProcessingModule alloc] initWithConfig:off
                                  capturePostProcessingDelegate:nil
                                    renderPreProcessingDelegate:nil];
    RTCPeerConnectionFactory *send = [[RTCPeerConnectionFactory alloc]
        initWithAudioDeviceModuleType:RTCAudioDeviceModuleTypeAudioEngine
                bypassVoiceProcessing:YES
                       encoderFactory:nil
                       decoderFactory:nil
                audioProcessingModule:mic ? am.audioProcessingModule : sendApm];
    ToneInjector *inject = [ToneInjector new];
    [send.audioDeviceModule setManualRenderingMode:YES];
    send.audioDeviceModule.observer = inject;
    if (!send.audioDeviceModule.isManualRenderingMode) {
      printf("rec-call-tap-darwin: FAILED (no offline sender engine; refusing to open a mic)\n");
      return 1;
    }
    // The receiver, as the plugin builds it.
    RTCPeerConnectionFactory *recv = [[RTCPeerConnectionFactory alloc]
        initWithAudioDeviceModuleType:speakers ? (RTCAudioDeviceModuleType)0
                                               : RTCAudioDeviceModuleTypeAudioEngine
                bypassVoiceProcessing:YES
                       encoderFactory:nil
                       decoderFactory:nil
                audioProcessingModule:mic ? sendApm : am.audioProcessingModule];
    if (!speakers) [recv.audioDeviceModule setManualRenderingMode:YES];

    RTCConfiguration *cfg = [RTCConfiguration new];
    cfg.sdpSemantics = RTCSdpSemanticsUnifiedPlan;
    RTCMediaConstraints *mc = [[RTCMediaConstraints alloc] initWithMandatoryConstraints:nil
                                                                  optionalConstraints:nil];
    Leg *la = [Leg new], *lb = [Leg new];
    RTCPeerConnection *a = [send peerConnectionWithConfiguration:cfg constraints:mc delegate:la];
    RTCPeerConnection *b = [recv peerConnectionWithConfiguration:cfg constraints:mc delegate:lb];
    la.other = b;
    lb.other = a;
    RTCAudioTrack *track = [send audioTrackWithSource:[send audioSourceWithConstraints:mc]
                                              trackId:@"tone"];
    [track setAudioProcessingOptions:[RTCAudioProcessingOptions rawOptions]];
    [a addTrack:track streamIds:@[ @"s" ]];

    __block BOOL negotiated = NO;
    [a offerForConstraints:mc completionHandler:^(RTCSessionDescription *offer, NSError *e0) {
      OnMain(^{
        [a setLocalDescription:offer completionHandler:^(NSError *e1) {
          OnMain(^{
            [b setRemoteDescription:offer completionHandler:^(NSError *e2) {
              OnMain(^{
                [b answerForConstraints:mc completionHandler:^(RTCSessionDescription *ans, NSError *e3) {
                  OnMain(^{
                    [b setLocalDescription:ans completionHandler:^(NSError *e4) {
                      OnMain(^{
                        [a setRemoteDescription:ans completionHandler:^(NSError *e5) {
                          negotiated = e5 == nil;
                        }];
                      });
                    }];
                  });
                }];
              });
            }];
          });
        }];
      });
    }];
    BOOL ok = Wait(^{ return negotiated; }, 10);
    BOOL connected = Wait(^{
      return (BOOL)(lb.ice == RTCIceConnectionStateConnected ||
                    lb.ice == RTCIceConnectionStateCompleted);
    }, 15);
    // The recording starts once the tone flows.
    Wait(^{ return (BOOL)(tap.peak > gToneAmp / 4); }, 5);
    [tap.mixer startAt:CMClockGetTime(CMClockGetHostTimeClock())];
    for (int i = 0; i < 40; i++) {
      Wait(^{ return NO; }, 0.1);
      [tap.mixer writeUntil:CMClockGetTime(CMClockGetHostTimeClock())];
    }
    [adapter removeAudioRenderer:tap];
    [tap.mixer finishAt:CMClockGetTime(CMClockGetHostTimeClock())];
    [a close];
    [b close];

    // What the recording got: level and pitch of its call lane.
    const int16_t *pcm = out.bytes;
    const int64_t frames = (int64_t)out.length / 4;
    const int64_t from = 9600, to = frames - 9600;
    double acc = 0, peak = 0;
    int64_t crossings = 0;
    for (int64_t i = from; i < to; i++) {
      const double v = pcm[i * 2] / 32768.0;
      acc += v * v;
      peak = MAX(peak, fabs(v));
      if (i > from && (pcm[(i - 1) * 2] < 0) != (pcm[i * 2] < 0)) crossings++;
    }
    const double secs = (double)(to - from) / 48000.0;
    const double rms = to > from ? sqrt(acc / (double)(to - from)) : 0;
    const double hz = secs > 0 ? crossings / 2.0 / secs : 0;
    printf("%s: negotiated=%d connected=%d, %d buffers at %.0f Hz, "
           "tap peak %.4f; recording %s lane %.2f s: peak %.4f rms %.4f ~%.0f Hz "
           "(tone %.4f at 1000 Hz)\n",
           mic ? "sender on AudioManager (capture)"
               : (speakers ? "receiver CoreAudio (speakers)" : "receiver offline engine"),
           ok, connected, tap.buffers,
           tap.rate, tap.peak, mic ? "mic" : "call", secs, peak, rms, hz, gToneAmp);
    BOOL heard = peak > gToneAmp * 0.5 && peak < gToneAmp * 1.6;
    if (!speakers) {
      heard = heard && fabs(rms - gToneAmp / sqrt(2)) < gToneAmp * 0.15 && fabs(hz - 1000) < 30;
    }
    if (!ok || !connected || secs < 2 || !heard) {
      printf("rec-call-tap-darwin: FAILED (the tone did not reach the recording's %s lane)\n",
             mic ? "mic" : "call");
      return 1;
    }
    printf("rec-call-tap-darwin: passed\n");
    return 0;
  }
}
