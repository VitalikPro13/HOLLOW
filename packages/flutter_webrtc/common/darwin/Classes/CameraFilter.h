#import <Foundation/Foundation.h>
#import <WebRTC/WebRTC.h>

NS_ASSUME_NONNULL_BEGIN

/** What Dart asked for: only a clear NO is off. Anything else, the number 0 too, keeps the
 *  room private. */
BOOL CameraBlurWished(id _Nullable wish);

/**
 * Hollow fork (#31): the gate every picture of ONE camera passes before anything
 * else sees it, and the background blur behind it (hollow_core's `hollow_blur_*`).
 * It lives as long as its capture and is never put on a screen share.
 *
 * The promise: while blur is on, a picture leaves only as the filter's answer 1.
 * Whatever fails, nothing leaves, and no failure ever turns blur off. The Java twin
 * is android/.../video/CameraFilter.java: keep the two in step.
 */
@interface CameraFilter : NSObject

/** Whether blur is asked for. It stays YES when the filter is missing or dead: the
 *  camera then sends nothing. */
@property(nonatomic, readonly) BOOL on;

/** Makes the blur filter (a few ms, never on the camera's queue). NO when this app's
 *  hollow_core has none. */
- (BOOL)loadBlur;

/** Once this returned YES, no picture of the other kind leaves. NO = blur_unavailable:
 *  for on, the camera holds everything from now on; for off, a picture has hung inside
 *  the filter for over a second and blur stays on. Never waits for the filter. */
- (BOOL)setOn:(BOOL)on;

/** Another lens is coming: nothing leaves until `release:` gets this very number, and the
 *  first picture after it gets a mask of its own. A camera without a filter is not held. */
- (uint64_t)hold;
- (void)release:(uint64_t)hold;

/** Hands `deliver` the picture that may leave, or does not call it. */
- (void)passFrame:(RTCVideoFrame*)frame to:(void(NS_NOESCAPE ^)(RTCVideoFrame*))deliver;

/** The answer of `cameraBlurStats`. */
- (NSDictionary*)stats;

/** The camera is gone: nothing leaves any more, and the filter is freed once no picture
 *  is inside it. */
- (void)close;

@end

NS_ASSUME_NONNULL_END
