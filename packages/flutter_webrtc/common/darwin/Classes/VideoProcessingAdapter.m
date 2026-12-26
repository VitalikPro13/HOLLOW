#import "VideoProcessingAdapter.h"
#import <os/lock.h>
#import "CameraFilter.h"

@implementation VideoProcessingAdapter {
  RTCVideoSource* _videoSource;
  CGSize _frameSize;
  NSArray<id<ExternalVideoProcessingDelegate>>* _processors;
  os_unfair_lock _lock;
}

- (instancetype)initWithRTCVideoSource:(RTCVideoSource*)source {
  return [self initWithRTCVideoSource:source cameraFilter:nil];
}

- (instancetype)initWithRTCVideoSource:(RTCVideoSource*)source
                          cameraFilter:(CameraFilter*)filter {
  self = [super init];
  if (self) {
    _cameraFilter = filter;
    _lock = OS_UNFAIR_LOCK_INIT;
    _videoSource = source;
    _processors = [NSArray<id<ExternalVideoProcessingDelegate>> new];
  }
  return self;
}

- (RTCVideoSource* _Nonnull) source {
    return _videoSource;
}

- (void)addProcessing:(id<ExternalVideoProcessingDelegate>)processor {
  os_unfair_lock_lock(&_lock);
  _processors = [_processors arrayByAddingObject:processor];
  os_unfair_lock_unlock(&_lock);
}

- (void)removeProcessing:(id<ExternalVideoProcessingDelegate>)processor {
  os_unfair_lock_lock(&_lock);
  _processors = [_processors
      filteredArrayUsingPredicate:[NSPredicate predicateWithBlock:^BOOL(id evaluatedObject,
                                                                        NSDictionary* bindings) {
        return evaluatedObject != processor;
      }]];
  os_unfair_lock_unlock(&_lock);
}

- (void)setSize:(CGSize)size {
  _frameSize = size;
}

- (void)capturer:(RTC_OBJC_TYPE(RTCVideoCapturer) *)capturer
    didCaptureVideoFrame:(RTC_OBJC_TYPE(RTCVideoFrame) *)frame {
  if (_cameraFilter) {
    [_cameraFilter passFrame:frame
                          to:^(RTCVideoFrame* passed) {
                            [self send:passed from:capturer];
                          }];
  } else {
    [self send:frame from:capturer];
  }
}

- (void)send:(RTCVideoFrame*)frame from:(RTCVideoCapturer*)capturer {
  os_unfair_lock_lock(&_lock);
  for (id<ExternalVideoProcessingDelegate> processor in _processors) {
    if (!frame) break;
    frame = [processor onFrame:frame];
  }
  // The source takes nil for a picture.
  if (frame) [_videoSource capturer:capturer didCaptureVideoFrame:frame];
  os_unfair_lock_unlock(&_lock);
}

@end
