#import <CoreAudio/CoreAudio.h>
#import <Foundation/Foundation.h>
#import <WebRTC/WebRTC.h>

NS_ASSUME_NONNULL_BEGIN

/// Device choice for WebRTC-SDK's stock macOS device module (`AudioDeviceMac`).
/// Dart names devices by the CoreAudio UID `MacAudioDevices` lists, the module
/// by its own ids ("default", or the decimal AudioDeviceID), and the module
/// refuses a device change while that side is initialized.
@interface MacAdmDevices : NSObject

/// The one serial queue every device change and playout restart runs on: each
/// step blocks on the module's worker thread (a stop waits up to 2 s for the
/// device), so never on the Flutter platform thread.
@property(class, nonatomic, readonly) dispatch_queue_t queue;

/// The module's entry for `wanted` (a CoreAudio UID or one of the module's own
/// ids), never the "default" entry for a UID; nil when none matches.
+ (nullable RTCIODevice *)device:(NSString *)wanted among:(NSArray<RTCIODevice *> *)devices;

/// Remembers `wanted` (a Dart device id) as the mic to record from and moves
/// the module to it. The module only lists devices while a peer connection
/// exists, and forgets its choice when the last one closes; a pick made then is
/// applied by `applyPicksOn:`. NO when the module is up and lacks the device.
+ (BOOL)pickInput:(NSString *)wanted on:(RTCAudioDeviceModule *)adm;

/// The same for the output.
+ (BOOL)pickOutput:(NSString *)wanted on:(RTCAudioDeviceModule *)adm;

/// The picks on `queue`; `completion` runs on the main queue.
+ (void)pickInput:(NSString *)wanted
               on:(RTCAudioDeviceModule *)adm
       completion:(nullable void (^)(BOOL ok))completion;
+ (void)pickOutput:(NSString *)wanted
                on:(RTCAudioDeviceModule *)adm
        completion:(nullable void (^)(BOOL ok))completion;

/// Applies the remembered picks (after a peer connection was made).
+ (void)applyPicksOn:(RTCAudioDeviceModule *)adm;
/// The same on `queue`.
+ (void)applyPicksLaterOn:(RTCAudioDeviceModule *)adm;

/// Moves the module's recording to `device`, restarting a recording that is
/// initialized or running. YES once it runs there as before; NO after moving
/// back to the previous device when the new one would not run.
+ (BOOL)useInput:(RTCIODevice *)device on:(RTCAudioDeviceModule *)adm;

/// The same for playout; also re-targets every format watch on `adm`.
+ (BOOL)useOutput:(RTCIODevice *)device on:(RTCAudioDeviceModule *)adm;

/// The CoreAudio device the module plays on: the system default output for its
/// "default" entry and while it is down (it comes up on "default").
+ (AudioObjectID)playoutDeviceOf:(RTCAudioDeviceModule *)adm;

@end

/// Restarts the module's playout when the device it plays on changes its
/// stream format (sample rate or channels). `AudioDeviceMac` refuses such a
/// change for any device whose channel count differs from its recording
/// channels (every stereo output), so playout kept converting for the old rate:
/// AirPods flipping to their call profile (HFP, 24 kHz) when their mic opened
/// played the call at half speed. CoreAudio notifications are only forwarded;
/// the module is called from a private serial queue, after the burst of
/// notifications one flip sends has settled. A restart that fails is tried
/// again (bounded) and the old format kept, so the next change retries too.
@interface MacAdmFormatWatch : NSObject

- (instancetype)initWithModule:(RTCAudioDeviceModule *)adm;
- (instancetype)init NS_UNAVAILABLE;

- (void)start;
- (void)stop;
/// Reads the module's playout device again (after a device choice).
- (void)retarget;
/// What CoreAudio's listeners call; restarts once the changes settled.
- (void)formatMayHaveChanged;

/// Replaces the device format read; for tests.
@property(atomic, copy, nullable) BOOL (^formatReader)
    (AudioObjectID device, double *rate, UInt32 *channels);

/// Playout restarts this watch made; for tests.
@property(atomic, readonly) NSUInteger restarts;
/// The device watched now; for tests.
@property(atomic, readonly) AudioObjectID watchedDevice;

@end

NS_ASSUME_NONNULL_END
