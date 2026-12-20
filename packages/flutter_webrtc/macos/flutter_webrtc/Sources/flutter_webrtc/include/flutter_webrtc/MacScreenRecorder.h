#import <Foundation/Foundation.h>
#import <WebRTC/WebRTC.h>

NS_ASSUME_NONNULL_BEGIN

/// Records a call to an MP4 (H.264 + AAC) via ScreenCaptureKit and
/// AVAssetWriter, no ffmpeg involved. The picture is our share's own video
/// track (exactly what we share, following a change of source), or Hollow's
/// own window while we only watch; never the whole screen (#171). The sound
/// is ONE track: the call's voices (WebRTC's playout mix), the share sound we
/// receive (decoded here), our voice as WebRTC sends it, and the other apps
/// (a system-wide ScreenCaptureKit tap that leaves Hollow out).
///
/// Singleton. One recording at a time.
@interface MacScreenRecorder : NSObject

+ (instancetype)sharedInstance;

/// Begin recording to [outputPath]. Returns an error via [completion] if
/// setup fails; otherwise the recorder is running and [completion] gets nil.
- (void)startWithOutputPath:(NSString *)outputPath
                 videoTrack:(nullable RTCVideoTrack *)videoTrack
                 completion:(void (^)(NSError * _Nullable error))completion;

/// Whether this macOS takes a watched share's sound from its packets (26 and
/// later: no tap hears Hollow's playback helper there). Earlier the system
/// tap hears the helper, and the packets are not wanted.
+ (BOOL)sharesInProcess;

/// One packet of a share's sound we receive (bare Opus, sequence prefix
/// stripped), played at [gain]; mixed into the recording while one runs, at
/// most kMacRecordingMaxPendingShare waiting (more are dropped).
/// The share is named by [key] for as long as we watch it.
- (void)takeSharePacket:(NSData *)opus key:(NSString *)key gain:(float)gain;

/// We stopped hearing the share named [key].
- (void)shareEnded:(NSString *)key;

/// Our share moved to a new source (#172): film its new track from now on.
- (void)followTrack:(RTCVideoTrack *)videoTrack;

/// Stop the current recording. [completion] fires once the MP4 has been
/// finalized (moov atom written), with the writer's counts for the log.
/// Safe to call when not recording: runs the completion with nil, nil.
- (void)stopWithCompletion:(void (^)(NSError * _Nullable error,
                                     NSString * _Nullable diag))completion;

@property(nonatomic, readonly, getter=isRecording) BOOL recording;

/// Whether the last recording captures the call's sound (its system-wide
/// stream started). Set before [startWithOutputPath:...] completes.
@property(nonatomic, readonly) BOOL lastRecordingCapturedSystemAudio;

@end

NS_ASSUME_NONNULL_END
