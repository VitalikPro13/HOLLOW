#import <AVFoundation/AVFoundation.h>
#import <CoreMedia/CoreMedia.h>
#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>

NS_ASSUME_NONNULL_BEGIN

/// Where a call recording's sound comes from (#171).
API_AVAILABLE(macos(13.0))
@interface MacRecordingAudio : NSObject

/// The ScreenCaptureKit filter for the OTHER apps' sound in a recording:
/// the whole display, nothing excluded or excepted, the system-wide tap. It
/// is the share-audio capturer's filter, which hears other apps on macOS 26.
/// Its picture is never written. Hollow's own sound never comes from it
/// (macOS 26 strips the calling app and its helpers from every tap), so the
/// call and a share's sound are taken in-process.
///
/// Never an app-list or window filter (replayd taps those per process and
/// macOS 26 refuses, "Failed to create audio tap"), and never a filter that
/// excepts windows: the round-3 build excepted every window and its tap
/// delivered exact zeros while the share capturer heard sound that minute.
+ (SCContentFilter *)soundFilterForDisplay:(SCDisplay *)display;

@end

/// Shares heard at once in one recording; a further share is not recorded.
extern const NSUInteger kMacRecordingMaxShares;

/// Samples per channel at 48 kHz that the Opus packet [data] decodes to, from
/// its table-of-contents byte (RFC 6716 3.1); 0 for a packet that is not
/// valid Opus or lasts over 120 ms.
NSUInteger MacRecordingOpusSamples(const uint8_t *data, NSUInteger length);

/// Mixes every sound of a call recording into ONE interleaved 16-bit stereo
/// 48 kHz timeline for the recording's single audio track (players play only
/// the first audio track, so a second one would lose a voice, #53):
/// - `system`: the other apps, from ScreenCaptureKit (host-stamped);
/// - `mic`: our voice as WebRTC sends it (its capture after processing; a
///   muted mic is silent here as it is to the peers);
/// - `call`: the call's playout mix as WebRTC hands it to audio processing;
/// - `share:<key>`: a share's sound we receive, as Opus packets.
///
/// Stamped lanes land at their presentation time on the host clock; the
/// others land where they arrive and stay contiguous while they keep time.
/// Any rate is resampled to 48 kHz. The mix is read `latency` behind real
/// time, silence fills what never arrived, so the track never stalls.
/// Thread safe: sources push from their own threads, one queue writes.
@interface MacRecordingAudioMixer : NSObject

/// [sink] receives each mixed chunk; it returns NO when the chunk was not
/// written (the timeline moves on regardless).
- (instancetype)initWithLatency:(CMTime)latency
                           sink:(BOOL (^)(CMSampleBufferRef chunk))sink NS_DESIGNATED_INITIALIZER;
- (instancetype)init NS_UNAVAILABLE;

/// The writer's session started at [hostTime]: the timeline begins there.
/// Sound pushed before this is dropped.
- (void)startAt:(CMTime)hostTime;

- (void)pushSystem:(CMSampleBufferRef)sampleBuffer now:(CMTime)now;

/// One playout buffer (pushCall) or captured buffer after processing
/// (pushMic) as AudioManager's adapters hand them out: int16 or float, planar
/// or interleaved, 1 or 2 channels, at the rate the buffer itself reports.
/// Both run on WebRTC's real-time audio threads and never wait: a busy mixer
/// drops the buffer (`busyDrops`).
- (void)pushCall:(AVAudioPCMBuffer *)buffer now:(CMTime)now;
- (void)pushMic:(AVAudioPCMBuffer *)buffer now:(CMTime)now;

/// One received share packet (bare Opus, its sequence prefix stripped) for
/// the share named [key], at the [gain] we play it with (0..1). A packet that
/// is not Opus is counted and dropped.
- (void)pushSharePacket:(NSData *)opus key:(NSString *)key gain:(float)gain now:(CMTime)now;

/// The share named [key] stopped: its decoder and lane go.
- (void)shareEnded:(NSString *)key;

/// Writes the mix up to [now] minus the latency.
- (void)writeUntil:(CMTime)now;

/// Writes the mix up to [now] itself, at stop.
- (void)finishAt:(CMTime)now;

/// One line for the log: frames and peak per lane, frames written.
- (NSString *)summary;

@property(atomic, readonly) uint64_t framesWritten;
@property(atomic, readonly) uint64_t chunksRefused;
/// Buffers or packets no lane could read.
@property(atomic, readonly) uint64_t unreadable;

/// Share packets not decoded because their share ran over half a second
/// ahead of real time (a flood), call buffers dropped because the mixer was
/// busy (the render thread never waits), converters built for shares.
@property(atomic, readonly) uint64_t shareAhead;
@property(atomic, readonly) uint64_t busyDrops;
@property(atomic, readonly) uint64_t shareDecoderBuilds;

/// Frames (at 48 kHz) and peak (0..1) a lane delivered; 0 for one never heard.
- (uint64_t)framesOfLane:(NSString *)lane;
- (float)peakOfLane:(NSString *)lane;

@end

/// Share packets one recording holds undecoded; more are dropped (a peer
/// sending faster than it plays never grows the queue or Stop's wait).
extern const NSUInteger kMacRecordingMaxPendingShare;

/// Takes received share packets from the main thread to the mixer on one
/// serial queue, bounded: at most kMacRecordingMaxPendingShare wait, the
/// rest are dropped and counted. Stop cancels (queued packets are skipped)
/// and drains off the main thread.
@interface MacRecordingShareIntake : NSObject
- (instancetype)initWithMixer:(MacRecordingAudioMixer *)mixer NS_DESIGNATED_INITIALIZER;
- (instancetype)init NS_UNAVAILABLE;
/// NO = dropped (cancelled, or the queue is full).
- (BOOL)take:(NSData *)opus key:(NSString *)key gain:(float)gain now:(CMTime)now;
- (void)ended:(NSString *)key;
/// From now on queued and new packets are skipped; returns at once.
- (void)cancel;
/// Waits for the queue; never call it on the main thread.
- (void)drain;
@property(atomic, readonly) uint64_t dropped;
@property(atomic, readonly) int maxPending;
@end

NS_ASSUME_NONNULL_END
