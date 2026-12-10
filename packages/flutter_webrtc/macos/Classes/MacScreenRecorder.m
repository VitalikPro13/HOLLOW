#import "MacScreenRecorder.h"

#import <AVFoundation/AVFoundation.h>
#import <CoreAudio/CoreAudio.h>
#import <CoreMedia/CoreMedia.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <os/log.h>

#import "AudioManager.h"
#import "MacRecordingAudio.h"

static NSString * const kDomain = @"MacScreenRecorder";

@class MacScreenRecorder;

/// Hands our share's frames to the recorder off the capture thread.
@interface MacRecorderTrackSink : NSObject <RTCVideoRenderer>
@property(nonatomic, weak) MacScreenRecorder *owner;
@end

@interface MacScreenRecorder ()
- (void)takeTrackFrame:(RTCVideoFrame *)frame;
@end

@implementation MacRecorderTrackSink
- (void)setSize:(CGSize)size {
}
- (void)renderFrame:(RTCVideoFrame *)frame {
  if (frame) [self.owner takeTrackFrame:frame];
}
@end

static CMTime HostNow(void) {
  return CMClockGetTime(CMClockGetHostTimeClock());
}

/// One of WebRTC's audio paths into the recording: the playout mix as it
/// reaches audio processing (every remote voice at the volume we hear it),
/// or our capture after processing (our voice as we send it). The recorder
/// never opens an audio device of its own: opening a Bluetooth headset's mic
/// switches it to its call profile (24 kHz), and WebRTC's macOS device module
/// then plays the call at half speed.
@interface MacRecorderAudioTap : NSObject <RTCAudioRenderer>
@property(atomic, weak) MacRecordingAudioMixer *mixer;
@property(nonatomic) BOOL capture;
@end

@implementation MacRecorderAudioTap
- (void)renderPCMBuffer:(AVAudioPCMBuffer *)pcmBuffer {
  if (self.capture) {
    [self.mixer pushMic:pcmBuffer now:HostNow()];
  } else {
    [self.mixer pushCall:pcmBuffer now:HostNow()];
  }
}
@end

@interface MacScreenRecorder () <SCStreamDelegate, SCStreamOutput>
// The call's sound (every app, Hollow and the share-audio helper included);
// its picture is never written.
@property(atomic, strong, nullable) SCStream *soundStream;
// Hollow's own window while we only watch; nil while filming our share.
@property(atomic, strong, nullable) SCStream *pictureStream;
@property(nonatomic, strong, nullable) AVAssetWriter *writer;
@property(nonatomic, strong, nullable) AVAssetWriterInput *videoInput;
// ONE audio track: the call and our mic mixed (players play only the first).
@property(nonatomic, strong, nullable) AVAssetWriterInput *audioInput;
@property(atomic, strong, nullable) MacRecordingAudioMixer *mixer;
@property(atomic, strong, nullable) dispatch_queue_t mixQueue;
@property(atomic, strong, nullable) MacRecordingShareIntake *shareIntake;
@property(nonatomic, strong, nullable) MacRecorderAudioTap *callTap;
@property(nonatomic, strong, nullable) MacRecorderAudioTap *micTap;
@property(nonatomic, strong, nullable) dispatch_source_t mixTimer;
@property(nonatomic, strong, nullable) dispatch_queue_t videoQueue;
@property(nonatomic, strong, nullable) dispatch_queue_t systemAudioQueue;
@property(nonatomic) BOOL recording;
@property(nonatomic) BOOL writerStarted;
@property(nonatomic) BOOL lastRecordingCapturedSystemAudio;
@property(nonatomic, copy, nullable) NSString *outputPath;
@property(nonatomic) uint64_t videoSamples;
// Which track's append FIRST flipped the writer to Failed, with the writer error
// captured AT THAT MOMENT (the real trigger; by stop() the message is masked).
@property(atomic, copy, nullable) NSString *firstFailTrack;
// Picture from our share's track (nil = our own window through SCK).
@property(atomic, strong, nullable) RTCVideoTrack *filmedTrack;
@property(nonatomic, strong, nullable) MacRecorderTrackSink *trackSink;
@property(nonatomic, strong, nullable) dispatch_queue_t trackQueue;
@property(nonatomic, strong, nullable) dispatch_semaphore_t trackSlot;
@property(nonatomic, strong, nullable) AVAssetWriterInputPixelBufferAdaptor *trackAdaptor;
@property(nonatomic) CMTime lastTrackPts;
@end

@implementation MacScreenRecorder

+ (instancetype)sharedInstance {
  static MacScreenRecorder *instance;
  static dispatch_once_t once;
  dispatch_once(&once, ^{ instance = [[MacScreenRecorder alloc] init]; });
  return instance;
}

#pragma mark - Public

- (void)startWithOutputPath:(NSString *)outputPath
                 videoTrack:(nullable RTCVideoTrack *)videoTrack
                 completion:(void (^)(NSError * _Nullable error))completion {
  if (self.recording) {
    completion([self errorWithCode:-100 message:@"Already recording"]);
    return;
  }
  if (@available(macOS 13.0, *)) {
    // OK
  } else {
    completion([self errorWithCode:-101 message:@"Recording requires macOS 13+"]);
    return;
  }

  self.outputPath = outputPath;
  self.writerStarted = NO;
  self.videoSamples = 0;
  self.firstFailTrack = nil;
  self.lastTrackPts = kCMTimeInvalid;
  self.filmedTrack = videoTrack;
  self.trackAdaptor = nil;
  self.lastRecordingCapturedSystemAudio = NO;

  void (^finish)(NSError *) = ^(NSError *e) {
    dispatch_async(dispatch_get_main_queue(), ^{ completion(e); });
  };
  if (@available(macOS 13.0, *)) {
    pid_t me = getpid();
    [SCShareableContent
        getShareableContentWithCompletionHandler:^(SCShareableContent *content, NSError *err) {
          if (err || content.displays.firstObject == nil) {
            finish(err ?: [self errorWithCode:-2 message:@"No display available"]);
            return;
          }
          SCWindow *own = nil;
          if (videoTrack == nil) {
            // Hollow's own window: the largest on-screen normal window we own.
            for (SCWindow *w in content.windows) {
              if (w.owningApplication.processID != me || !w.onScreen ||
                  w.windowLayer != 0) {
                continue;
              }
              if (own == nil || w.frame.size.width * w.frame.size.height >
                                    own.frame.size.width * own.frame.size.height) {
                own = w;
              }
            }
            if (own == nil) {
              finish([self errorWithCode:-8 message:@"Hollow's window was not found"]);
              return;
            }
          }
          // Never wait here for SCK: its start callback lands on this very
          // queue, so a wait held every start for its full timeout (5 s) and
          // then went on without knowing whether the capture started.
          [self beginWithDisplay:content.displays.firstObject
                       ownWindow:own
                         content:content
                      completion:finish];
        }];
  }
}

+ (BOOL)sharesInProcess {
  // macOS 26 leaves Hollow AND its helpers out of every tap (replayd maps the
  // calling app to its whole process list), so a share's sound is decoded
  // here. Earlier, `excludesCurrentProcessAudio` leaves out only Hollow's own
  // process: the tap still hears the render helper play it, and decoding it
  // too would record it twice.
  if (@available(macOS 26.0, *)) return YES;
  return NO;
}

- (void)takeSharePacket:(NSData *)opus key:(NSString *)key gain:(float)gain {
  if (!self.recording || ![MacScreenRecorder sharesInProcess]) return;
  [self.shareIntake take:opus key:key gain:gain now:HostNow()];
}

- (void)shareEnded:(NSString *)key {
  if (!self.recording) return;
  [self.shareIntake ended:key];
}

- (void)followTrack:(RTCVideoTrack *)videoTrack {
  if (!self.recording || self.filmedTrack == nil || videoTrack == nil) return;
  if (self.filmedTrack == videoTrack) return;
  [self.filmedTrack removeRenderer:self.trackSink];
  self.filmedTrack = videoTrack;
  [self.filmedTrack addRenderer:self.trackSink];
  NSLog(@"[MacScreenRecorder] following the share's new source");
}

- (void)stopWithCompletion:(void (^)(NSError * _Nullable, NSString * _Nullable))completion {
  if (!self.recording) {
    completion(nil, nil);
    return;
  }
  const CMTime stoppedAt = HostNow();
  self.recording = NO;
  if (self.filmedTrack != nil) {
    [self.filmedTrack removeRenderer:self.trackSink];
    self.filmedTrack = nil;
  }
  // A track frame still being appended lands before the writer finishes.
  dispatch_queue_t trackQueue = self.trackQueue;
  if (trackQueue != nil) dispatch_sync(trackQueue, ^{});
  [self stopCallTap];
  // Queued share packets are skipped from here; the drain runs off main.
  MacRecordingShareIntake *intake = self.shareIntake;
  [intake cancel];
  [self stopMixTimer];

  void (^finishWriter)(NSError *) = ^(NSError *streamErr) {
    AVAssetWriter *w = self.writer;
    MacRecordingAudioMixer *mixer = self.mixer;
    // The mix up to the moment Stop was pressed, on the queue that writes it.
    [intake drain];
    dispatch_queue_t mixQueue = self.mixQueue;
    if (mixQueue != nil && self.writerStarted) {
      dispatch_sync(mixQueue, ^{ [mixer finishAt:stoppedAt]; });
    }

    // Frames and peak (0..1) per sound: call = the voices we hear, share =
    // the share sound we receive, mic, system = other apps; audio = frames
    // written to the ONE track.
    NSString *sound = mixer ? [mixer summary] : @"no audio track";
    os_log(OS_LOG_DEFAULT, "[MacScreenRecorder] finishing: status=%ld started=%d video=%llu %{public}@",
           (long)w.status, self.writerStarted, self.videoSamples, sound);
    NSError *we = w.error;
    NSError *under = we.userInfo[NSUnderlyingErrorKey];
    NSString *diag = [NSString stringWithFormat:
        @"status=%ld started=%d v=%llu %@ firstFail=%@ wErr=[%@ %ld] under=[%@ %ld %@]",
        (long)w.status, self.writerStarted, self.videoSamples, sound,
        self.firstFailTrack ?: @"none", we.domain ?: @"-", (long)we.code,
        under.domain ?: @"-", (long)under.code, under.localizedDescription ?: @"-"];

    void (^cleanup)(void) = ^{
      self.writer = nil;
      self.videoInput = nil;
      self.trackAdaptor = nil;
      self.audioInput = nil;
      self.mixer = nil;
      self.shareIntake = nil;
    };
    void (^done)(NSError *) = ^(NSError *e) {
      dispatch_async(dispatch_get_main_queue(), ^{ completion(e, diag); });
    };

    // If the writer already FAILED mid-recording, finishWriting can't produce
    // a moov -> corrupt file. Surface the real writer error instead.
    if (w.status == AVAssetWriterStatusFailed) {
      NSLog(@"[MacScreenRecorder] writer FAILED before stop: %@", w.error);
      [w cancelWriting];
      done([self errorWithCode:-6
                       message:[NSString stringWithFormat:@"writer failed mid-record: %@", diag]]);
      cleanup();
      return;
    }

    // No video frames ever arrived -> nothing valid to finalize.
    if (!self.writerStarted || w.status != AVAssetWriterStatusWriting) {
      [w cancelWriting];
      done(streamErr ?: [self errorWithCode:-3
                                    message:[NSString stringWithFormat:@"no frames: %@", diag]]);
      cleanup();
      return;
    }

    // Every input added to the writer is marked finished before finishWriting
    // (else it stalls).
    if (self.videoInput) [self.videoInput markAsFinished];
    if (self.audioInput) [self.audioInput markAsFinished];

    [w finishWritingWithCompletionHandler:^{
      NSError *err = nil;
      if (w.status == AVAssetWriterStatusFailed) {
        err = [self errorWithCode:-7
            message:[NSString stringWithFormat:@"finishWriting failed: %@ | %@",
                     w.error.localizedDescription ?: @"?", diag]];
        NSLog(@"[MacScreenRecorder] finishWriting FAILED: %@", w.error);
      }
      done(err);
      cleanup();
    }];
  };

  [self stopStreamsThen:finishWriter];
}

#pragma mark - Setup

/// Stops both SCK streams, then runs [then] with the first stop error.
- (void)stopStreamsThen:(void (^)(NSError * _Nullable))then {
  dispatch_group_t group = dispatch_group_create();
  __block NSError *firstErr = nil;
  if (@available(macOS 13.0, *)) {
    NSMutableArray<SCStream *> *streams = [NSMutableArray array];
    if (self.soundStream) [streams addObject:self.soundStream];
    if (self.pictureStream) [streams addObject:self.pictureStream];
    self.soundStream = nil;
    self.pictureStream = nil;
    NSObject *errLock = [NSObject new];
    for (SCStream *s in streams) {
      dispatch_group_enter(group);
      [s stopCaptureWithCompletionHandler:^(NSError *err) {
        @synchronized(errLock) {
          if (err && firstErr == nil) firstErr = err;
        }
        dispatch_group_leave(group);
      }];
    }
  }
  dispatch_group_notify(group, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
    then(firstErr);
  });
}

- (void)beginWithDisplay:(SCDisplay *)display
               ownWindow:(nullable SCWindow *)ownWindow
                 content:(SCShareableContent *)content
              completion:(void (^)(NSError * _Nullable))completion API_AVAILABLE(macos(13.0)) {
  NSError *err = nil;
  const BOOL filmsTrack = ownWindow == nil;

  NSURL *outURL = [NSURL fileURLWithPath:self.outputPath];
  [[NSFileManager defaultManager] removeItemAtURL:outURL error:nil];
  self.writer = [AVAssetWriter assetWriterWithURL:outURL fileType:AVFileTypeMPEG4 error:&err];
  if (!self.writer) {
    completion(err);
    return;
  }

  // Filming our window: the window alone, without its sound (the sound
  // stream below hears the whole call).
  SCStreamConfiguration *pictureConfig = nil;
  if (!filmsTrack) {
    pictureConfig = [[SCStreamConfiguration alloc] init];
    CGFloat scale = NSScreen.mainScreen.backingScaleFactor ?: 2.0;
    pictureConfig.width = ((NSInteger)(ownWindow.frame.size.width * scale)) & ~1;
    pictureConfig.height = ((NSInteger)(ownWindow.frame.size.height * scale)) & ~1;
    pictureConfig.minimumFrameInterval = CMTimeMake(1, 30);
    pictureConfig.pixelFormat = kCVPixelFormatType_32BGRA;
    pictureConfig.queueDepth = 6;
    pictureConfig.showsCursor = YES;
    pictureConfig.scalesToFit = YES;
    pictureConfig.capturesAudio = NO;

    NSDictionary *videoSettings = @{
      AVVideoCodecKey: AVVideoCodecTypeH264,
      AVVideoWidthKey: @(pictureConfig.width),
      AVVideoHeightKey: @(pictureConfig.height),
      AVVideoCompressionPropertiesKey: @{
        AVVideoAverageBitRateKey: @(8 * 1000 * 1000),
        AVVideoMaxKeyFrameIntervalKey: @60,
        AVVideoProfileLevelKey: AVVideoProfileLevelH264HighAutoLevel,
      },
    };
    self.videoInput = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeVideo
                                                         outputSettings:videoSettings];
    self.videoInput.expectsMediaDataInRealTime = YES;
    if (![self.writer canAddInput:self.videoInput]) {
      completion([self errorWithCode:-4 message:@"Cannot add video input"]);
      return;
    }
    [self.writer addInput:self.videoInput];
  }
  // Filming a track, the video input waits for the first frame's size.

  AVAssetWriterInput *audioInput =
      [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeAudio
                                         outputSettings:@{
                                           AVFormatIDKey: @(kAudioFormatMPEG4AAC),
                                           AVNumberOfChannelsKey: @2,
                                           AVSampleRateKey: @48000,
                                           AVEncoderBitRateKey: @(160 * 1000),
                                         }];
  audioInput.expectsMediaDataInRealTime = YES;
  if ([self.writer canAddInput:audioInput]) {
    [self.writer addInput:audioInput];
    self.audioInput = audioInput;
    __weak MacScreenRecorder *weakSelf = self;
    self.mixer = [[MacRecordingAudioMixer alloc]
        initWithLatency:CMTimeMake(100, 1000)
                   sink:^BOOL(CMSampleBufferRef chunk) {
                     return [weakSelf appendSample:chunk toInput:audioInput track:@"audio"];
                   }];
  } else {
    self.audioInput = nil;
    self.mixer = nil;
  }

  self.videoQueue = dispatch_queue_create("com.anonlisten.hollow.rec.video", DISPATCH_QUEUE_SERIAL);
  self.systemAudioQueue = dispatch_queue_create("com.anonlisten.hollow.rec.sysaudio", DISPATCH_QUEUE_SERIAL);
  self.mixQueue = dispatch_queue_create("com.anonlisten.hollow.rec.mix", DISPATCH_QUEUE_SERIAL);
  self.shareIntake = self.mixer ? [[MacRecordingShareIntake alloc] initWithMixer:self.mixer] : nil;

  // The other apps' sound (what we share among them): the share-audio
  // capturer's own filter and stream settings, which hear sound on macOS 26
  // (MacRecordingAudio says why). Hollow's own sound is left out on every
  // macOS: the call and the shares we hear are mixed in-process, and macOS 26
  // strips Hollow from the tap anyway. SCK delivers no sound without a screen
  // output, so a tiny, rare picture rides along, never written.
  SCStreamConfiguration *soundConfig = [[SCStreamConfiguration alloc] init];
  soundConfig.width = 16;
  soundConfig.height = 16;
  soundConfig.minimumFrameInterval = CMTimeMake(1, 2);
  soundConfig.queueDepth = 5;
  soundConfig.capturesAudio = YES;
  soundConfig.excludesCurrentProcessAudio = YES;
  soundConfig.sampleRate = 48000;
  soundConfig.channelCount = 2;
  SCContentFilter *soundFilter = [MacRecordingAudio soundFilterForDisplay:display];
  self.soundStream = [[SCStream alloc] initWithFilter:soundFilter
                                        configuration:soundConfig
                                             delegate:self];
  if (![self.soundStream addStreamOutput:self type:SCStreamOutputTypeAudio
                      sampleHandlerQueue:self.systemAudioQueue error:&err] ||
      ![self.soundStream addStreamOutput:self type:SCStreamOutputTypeScreen
                      sampleHandlerQueue:self.videoQueue error:&err]) {
    [self abortStart];
    completion(err);
    return;
  }
  if (!filmsTrack) {
    SCContentFilter *windowFilter =
        [[SCContentFilter alloc] initWithDesktopIndependentWindow:ownWindow];
    self.pictureStream = [[SCStream alloc] initWithFilter:windowFilter
                                            configuration:pictureConfig
                                                 delegate:self];
    if (![self.pictureStream addStreamOutput:self type:SCStreamOutputTypeScreen
                          sampleHandlerQueue:self.videoQueue error:&err]) {
      [self abortStart];
      completion(err);
      return;
    }
  }

  NSMutableArray<SCStream *> *streams = [NSMutableArray arrayWithObject:self.soundStream];
  if (self.pictureStream) [streams addObject:self.pictureStream];
  dispatch_group_t group = dispatch_group_create();
  __block NSError *startErr = nil;
  NSObject *errLock = [NSObject new];
  for (SCStream *s in streams) {
    dispatch_group_enter(group);
    [s startCaptureWithCompletionHandler:^(NSError *e) {
      @synchronized(errLock) {
        if (e && startErr == nil) startErr = e;
      }
      dispatch_group_leave(group);
    }];
  }
  dispatch_group_notify(group, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
    if (startErr) {
      NSLog(@"[MacScreenRecorder] capture did not start: %@", startErr);
      [self abortStart];
      completion(startErr);
      return;
    }
    self.lastRecordingCapturedSystemAudio = YES;
    self.recording = YES;
    [self startMixTimer];
    [self startCallTap];
    if (filmsTrack) {
      self.trackQueue = dispatch_queue_create("com.anonlisten.hollow.rec.track",
                                              DISPATCH_QUEUE_SERIAL);
      self.trackSlot = dispatch_semaphore_create(1);
      self.trackSink = [[MacRecorderTrackSink alloc] init];
      self.trackSink.owner = self;
      [self.filmedTrack addRenderer:self.trackSink];
    }
    completion(nil);
  });
}

/// Undoes a start that failed part way: nothing keeps capturing, no file.
- (void)abortStart {
  AVAssetWriter *w = self.writer;
  [self stopStreamsThen:^(NSError *err) {
    if (w.status == AVAssetWriterStatusWriting) [w cancelWriting];
  }];
  self.writer = nil;
  self.videoInput = nil;
  self.audioInput = nil;
  [self.shareIntake cancel];
  self.shareIntake = nil;
  self.mixer = nil;
  self.filmedTrack = nil;
}

- (void)startCallTap {
  if (self.mixer == nil) return;
  MacRecorderAudioTap *call = [MacRecorderAudioTap new];
  call.mixer = self.mixer;
  self.callTap = call;
  [AudioManager.sharedInstance.renderPreProcessingAdapter addAudioRenderer:call];
  MacRecorderAudioTap *mic = [MacRecorderAudioTap new];
  mic.mixer = self.mixer;
  mic.capture = YES;
  self.micTap = mic;
  [AudioManager.sharedInstance.capturePostProcessingAdapter addAudioRenderer:mic];
}

- (void)stopCallTap {
  MacRecorderAudioTap *call = self.callTap;
  MacRecorderAudioTap *mic = self.micTap;
  self.callTap = nil;
  self.micTap = nil;
  if (call != nil) {
    [AudioManager.sharedInstance.renderPreProcessingAdapter removeAudioRenderer:call];
    call.mixer = nil;
  }
  if (mic != nil) {
    [AudioManager.sharedInstance.capturePostProcessingAdapter removeAudioRenderer:mic];
    mic.mixer = nil;
  }
}

- (void)startMixTimer {
  dispatch_queue_t q = self.mixQueue;
  if (q == nil || self.mixer == nil) return;
  dispatch_source_t t = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, q);
  dispatch_source_set_timer(t, dispatch_time(DISPATCH_TIME_NOW, 20 * NSEC_PER_MSEC),
                            20 * NSEC_PER_MSEC, 5 * NSEC_PER_MSEC);
  MacRecordingAudioMixer *mixer = self.mixer;
  dispatch_source_set_event_handler(t, ^{ [mixer writeUntil:HostNow()]; });
  self.mixTimer = t;
  dispatch_resume(t);
}

- (void)stopMixTimer {
  dispatch_source_t t = self.mixTimer;
  self.mixTimer = nil;
  if (t == nil) return;
  dispatch_source_cancel(t);
  // A tick in flight finishes before the stop writes the tail.
  if (self.mixQueue) dispatch_sync(self.mixQueue, ^{});
}

#pragma mark - Picture from our share's track

- (void)takeTrackFrame:(RTCVideoFrame *)frame {
  if (!self.recording) return;
  dispatch_semaphore_t slot = self.trackSlot;
  dispatch_queue_t queue = self.trackQueue;
  if (slot == nil || queue == nil) return;
  // Never queue behind the encoder: a busy recorder drops the frame, so it
  // can never slow the share itself.
  if (dispatch_semaphore_wait(slot, DISPATCH_TIME_NOW) != 0) return;
  dispatch_async(queue, ^{
    [self appendTrackFrame:frame];
    dispatch_semaphore_signal(slot);
  });
}

- (void)appendTrackFrame:(RTCVideoFrame *)frame {
  if (!self.recording || self.writer == nil) return;
  CMTime pts = CMClockGetTime(CMClockGetHostTimeClock());
  if (CMTIME_IS_VALID(self.lastTrackPts) &&
      CMTimeCompare(CMTimeSubtract(pts, self.lastTrackPts), CMTimeMake(1, 30)) < 0) {
    return;
  }
  CVPixelBufferRef pb = [self copyPixelBufferOf:frame];
  if (pb == NULL) return;

  if (!self.writerStarted) {
    NSInteger w = ((NSInteger)CVPixelBufferGetWidth(pb)) & ~1;
    NSInteger h = ((NSInteger)CVPixelBufferGetHeight(pb)) & ~1;
    if (w < 2 || h < 2) {
      CVPixelBufferRelease(pb);
      return;
    }
    NSDictionary *videoSettings = @{
      AVVideoCodecKey: AVVideoCodecTypeH264,
      AVVideoWidthKey: @(w),
      AVVideoHeightKey: @(h),
      // A later source of another size is fitted inside, aspect kept.
      AVVideoScalingModeKey: AVVideoScalingModeResizeAspect,
      AVVideoCompressionPropertiesKey: @{
        AVVideoAverageBitRateKey: @(8 * 1000 * 1000),
        AVVideoMaxKeyFrameIntervalKey: @60,
        AVVideoProfileLevelKey: AVVideoProfileLevelH264HighAutoLevel,
      },
    };
    AVAssetWriterInput *input =
        [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeVideo
                                           outputSettings:videoSettings];
    input.expectsMediaDataInRealTime = YES;
    if (![self.writer canAddInput:input]) {
      CVPixelBufferRelease(pb);
      return;
    }
    [self.writer addInput:input];
    self.videoInput = input;
    self.trackAdaptor = [AVAssetWriterInputPixelBufferAdaptor
        assetWriterInputPixelBufferAdaptorWithAssetWriterInput:input
                                   sourcePixelBufferAttributes:nil];
    if (![self.writer startWriting]) {
      CVPixelBufferRelease(pb);
      return;
    }
    [self.writer startSessionAtSourceTime:pts];
    [self.mixer startAt:pts];
    self.writerStarted = YES;
  }

  if (self.writer.status == AVAssetWriterStatusWriting &&
      self.videoInput.readyForMoreMediaData &&
      [self.trackAdaptor appendPixelBuffer:pb withPresentationTime:pts]) {
    self.videoSamples++;
    self.lastTrackPts = pts;
  }
  CVPixelBufferRelease(pb);
}

/// A retained pixel buffer holding [frame]'s picture.
- (CVPixelBufferRef)copyPixelBufferOf:(RTCVideoFrame *)frame CF_RETURNS_RETAINED {
  id<RTCVideoFrameBuffer> buffer = frame.buffer;
  if ([buffer isKindOfClass:[RTCCVPixelBuffer class]]) {
    RTCCVPixelBuffer *cv = (RTCCVPixelBuffer *)buffer;
    if (![cv requiresCropping]) return CVPixelBufferRetain(cv.pixelBuffer);
  }
  id<RTCI420Buffer> i420 = [buffer toI420];
  const int w = i420.width;
  const int h = i420.height;
  if (w <= 0 || h <= 0 || w > 16384 || h > 16384) return NULL;
  CVPixelBufferRef out = NULL;
  NSDictionary *attrs = @{(id)kCVPixelBufferIOSurfacePropertiesKey: @{}};
  if (CVPixelBufferCreate(kCFAllocatorDefault, w, h,
                          kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                          (__bridge CFDictionaryRef)attrs, &out) != kCVReturnSuccess) {
    return NULL;
  }
  CVPixelBufferLockBaseAddress(out, 0);
  uint8_t *dstY = CVPixelBufferGetBaseAddressOfPlane(out, 0);
  const size_t strideY = CVPixelBufferGetBytesPerRowOfPlane(out, 0);
  for (int y = 0; y < h; ++y) {
    memcpy(dstY + y * strideY, i420.dataY + y * i420.strideY, (size_t)w);
  }
  uint8_t *dstUV = CVPixelBufferGetBaseAddressOfPlane(out, 1);
  const size_t strideUV = CVPixelBufferGetBytesPerRowOfPlane(out, 1);
  const int cw = i420.chromaWidth;
  const int ch = i420.chromaHeight;
  for (int y = 0; y < ch; ++y) {
    uint8_t *row = dstUV + y * strideUV;
    const uint8_t *u = i420.dataU + y * i420.strideU;
    const uint8_t *v = i420.dataV + y * i420.strideV;
    for (int x = 0; x < cw; ++x) {
      row[2 * x] = u[x];
      row[2 * x + 1] = v[x];
    }
  }
  CVPixelBufferUnlockBaseAddress(out, 0);
  return out;
}

#pragma mark - SCStreamOutput

- (void)stream:(SCStream *)stream
    didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
                   ofType:(SCStreamOutputType)type API_AVAILABLE(macos(13.0)) {
  if (!self.recording) return;
  if (!CMSampleBufferIsValid(sampleBuffer)) return;
  if (!CMSampleBufferDataIsReady(sampleBuffer)) return;

  if (type == SCStreamOutputTypeAudio) {
    [self.mixer pushSystem:sampleBuffer now:HostNow()];
    return;
  }
  if (type != SCStreamOutputTypeScreen) return;
  // Only our window's stream is ever filmed; the sound stream's picture never.
  if (stream != self.pictureStream) return;
  // Inspect frame status. Skip only frames we genuinely can't write:
  // suspended (3) or stopped (5). Accept complete (0), idle (1), blank (2)
  // and started (4), so a still window records from its first frame.
  int status = 0;
  CFArrayRef attachmentsArray = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, NO);
  if (attachmentsArray && CFArrayGetCount(attachmentsArray) > 0) {
    CFDictionaryRef attachments = (CFDictionaryRef)CFArrayGetValueAtIndex(attachmentsArray, 0);
    CFNumberRef statusRef = CFDictionaryGetValue(attachments, (__bridge CFStringRef)@"SCStreamFrameInfoStatus");
    if (statusRef) {
      CFNumberGetValue(statusRef, kCFNumberIntType, &status);
    }
  }
  if (status == 3 || status == 5) return;

  if (!self.writerStarted) {
    CMTime pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer);
    if (![self.writer startWriting]) return;
    [self.writer startSessionAtSourceTime:pts];
    [self.mixer startAt:pts];
    self.writerStarted = YES;
  }
  if ([self appendSample:sampleBuffer toInput:self.videoInput track:@"video"]) {
    self.videoSamples++;
  }
}

#pragma mark - Writing

/// Appends [sampleBuffer] to [input] only while the writer is Writing: once
/// one append flips it to Failed, appending on the other input keeps it dead
/// and finishWriting writes no moov. The first track to fail records the
/// trigger with the writer error at that instant. YES = appended.
- (BOOL)appendSample:(CMSampleBufferRef)sampleBuffer
             toInput:(AVAssetWriterInput *)input
               track:(NSString *)track {
  AVAssetWriter *w = self.writer;
  if (!w || w.status != AVAssetWriterStatusWriting) {
    if (w && w.status == AVAssetWriterStatusFailed && self.firstFailTrack == nil) {
      self.firstFailTrack = [NSString stringWithFormat:@"%@(after)", track];
    }
    return NO;
  }
  if (!input.readyForMoreMediaData) return NO;
  if ([input appendSampleBuffer:sampleBuffer]) return YES;

  if (self.firstFailTrack == nil) {
    NSError *e = w.error;
    NSError *u = e.userInfo[NSUnderlyingErrorKey];
    self.firstFailTrack = [NSString stringWithFormat:@"%@ [%@ %ld / %@ %ld %@]",
        track, e.domain ?: @"-", (long)e.code,
        u.domain ?: @"-", (long)u.code, u.localizedDescription ?: @"-"];
    NSLog(@"[MacScreenRecorder] FIRST append fail on %@: %@", track, self.firstFailTrack);
  }
  return NO;
}

#pragma mark - SCStreamDelegate

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
  NSLog(@"[MacScreenRecorder] stream stopped: %@", error);
}

#pragma mark - Helpers

- (NSError *)errorWithCode:(NSInteger)code message:(NSString *)message {
  return [NSError errorWithDomain:kDomain code:code
                         userInfo:@{NSLocalizedDescriptionKey: message}];
}

@end
