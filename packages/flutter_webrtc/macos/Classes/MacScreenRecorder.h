#import <Foundation/Foundation.h>
#import <WebRTC/WebRTC.h>

NS_ASSUME_NONNULL_BEGIN

/// Records a call to an MP4 (H.264 + AAC) via ScreenCaptureKit and
/// AVAssetWriter, no ffmpeg involved. The picture is our share's own video
/// track (exactly what we share, following a change of source), or Hollow's
/// own window while we only watch; never the whole screen (#171). Audio is
/// the system audio from ScreenCaptureKit plus the microphone, two tracks.
///
/// Singleton. One recording at a time.
@interface MacScreenRecorder : NSObject

+ (instancetype)sharedInstance;

/// Begin recording to [outputPath]. Returns an error via [completion] if
/// setup fails; otherwise the recorder is running and [completion] gets nil.
- (void)startWithOutputPath:(NSString *)outputPath
                 videoTrack:(nullable RTCVideoTrack *)videoTrack
                 completion:(void (^)(NSError * _Nullable error))completion;

/// Our share moved to a new source (#172): film its new track from now on.
- (void)followTrack:(RTCVideoTrack *)videoTrack;

/// Stop the current recording. [completion] fires once the MP4 has been
/// finalized (moov atom written). Safe to call when not recording — runs
/// the completion with `nil` error.
- (void)stopWithCompletion:(void (^)(NSError * _Nullable error))completion;

@property(nonatomic, readonly, getter=isRecording) BOOL recording;

/// Whether the last recording captured system audio (the Process Tap path).
/// Set after [startWithOutputPath:completion:] succeeds.
@property(nonatomic, readonly) BOOL lastRecordingCapturedSystemAudio;

@end

NS_ASSUME_NONNULL_END
