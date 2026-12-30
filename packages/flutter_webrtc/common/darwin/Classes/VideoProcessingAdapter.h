#import <Foundation/Foundation.h>
#import <WebRTC/WebRTC.h>

@class CameraFilter;

@protocol ExternalVideoProcessingDelegate
/** Nil = nothing is sent. */
- (RTC_OBJC_TYPE(RTCVideoFrame) * _Nullable)onFrame:(RTC_OBJC_TYPE(RTCVideoFrame) * _Nonnull)frame;
@end

@interface VideoProcessingAdapter : NSObject <RTCVideoCapturerDelegate>

- (_Nonnull instancetype)initWithRTCVideoSource:(RTCVideoSource* _Nonnull)source;

/** Hollow fork: a camera's adapter, with the gate every picture passes before the
 *  processors and the source see it. */
- (_Nonnull instancetype)initWithRTCVideoSource:(RTCVideoSource* _Nonnull)source
                                   cameraFilter:(CameraFilter* _Nullable)filter;

/** Nil for a screen share. */
@property(nonatomic, readonly) CameraFilter* _Nullable cameraFilter;

- (void)addProcessing:(_Nonnull id<ExternalVideoProcessingDelegate>)processor;

- (void)removeProcessing:(_Nonnull id<ExternalVideoProcessingDelegate>)processor;

- (RTCVideoSource* _Nonnull) source;

@end
