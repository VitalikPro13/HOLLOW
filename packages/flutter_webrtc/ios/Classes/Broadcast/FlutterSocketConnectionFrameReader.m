//
//  FlutterSocketConnectionFrameReader.m
//  RCTWebRTC
//
//  Created by Alex-Dan Bumbu on 06/01/2021.
//
//  Hollow fork: frames parse through HollowBroadcastFrameParser.h (the stock
//  CFHTTPMessage parse wedged once a read held two frames) and decode on the
//  CPU through ImageIO. The app is in the background for most of an iPhone
//  share, and iOS refuses GPU work from background apps, which the stock
//  CIContext decode depended on.
//

#include <mach/mach_time.h>

#import <ImageIO/ImageIO.h>
#import <ReplayKit/ReplayKit.h>
#import <WebRTC/RTCCVPixelBuffer.h>
#import <WebRTC/RTCLogging.h>
#import <WebRTC/RTCVideoFrameBuffer.h>

#import "FlutterSocketConnection.h"
#import "FlutterSocketConnectionFrameReader.h"
#import "HollowBroadcastFrameParser.h"

static const NSUInteger kReadChunk = 256 * 1024;
static const double kStatsEverySeconds = 5.0;

@interface FlutterSocketConnectionFrameReader () <NSStreamDelegate>

@property(nonatomic, strong) FlutterSocketConnection* connection;

@end

@implementation FlutterSocketConnectionFrameReader {
  mach_timebase_info_data_t _timebaseInfo;
  int64_t _startTimeStampNs;
  HollowFrameParser _parser;
  uint8_t* _readBuffer;
  CVPixelBufferPoolRef _pool;
  int _poolWidth;
  int _poolHeight;

  // One stats window, logged every kStatsEverySeconds while frames arrive.
  int64_t _windowStartNs;
  NSUInteger _windowFrames;
  NSUInteger _windowFailed;
  double _windowDecodeSeconds;
  size_t _windowBytes;
  int _lastWidth;
  int _lastHeight;
  NSString* _extensionStats;
}

- (instancetype)initWithDelegate:(__weak id<RTCVideoCapturerDelegate>)delegate {
  self = [super initWithDelegate:delegate];
  if (self) {
    mach_timebase_info(&_timebaseInfo);
    hfp_init(&_parser);
    _readBuffer = (uint8_t*)malloc(kReadChunk);
    _windowStartNs = -1;
  }

  return self;
}

- (void)dealloc {
  hfp_free(&_parser);
  free(_readBuffer);
  if (_pool) CVPixelBufferPoolRelease(_pool);
}

- (void)startCaptureWithConnection:(FlutterSocketConnection*)connection {
  _startTimeStampNs = -1;
  _windowStartNs = -1;
  hfp_free(&_parser);
  hfp_init(&_parser);

  self.connection = connection;

  [self.connection openWithStreamDelegate:self];
}

- (void)stopCapture {
  [self.connection close];
}

// MARK: Private Methods

- (int64_t)nowNs {
  return (int64_t)(mach_absolute_time() * _timebaseInfo.numer / _timebaseInfo.denom);
}

- (void)readBytesFromStream:(NSInputStream*)stream {
  if (!stream.hasBytesAvailable || !_readBuffer) {
    return;
  }

  NSInteger numberOfBytesRead = [stream read:_readBuffer maxLength:kReadChunk];
  if (numberOfBytesRead <= 0) {
    return;
  }

  if (hfp_append(&_parser, _readBuffer, (size_t)numberOfBytesRead) != 0) {
    RTCLogError(@"[HOLLOW-SCREEN] broadcast frame buffer over bound, dropped");
    unsigned long resyncs = _parser.resyncs + 1;
    hfp_free(&_parser);
    hfp_init(&_parser);
    _parser.resyncs = resyncs;
    return;
  }

  HollowFrame frame;
  while (hfp_next(&_parser, &frame) == 1) {
    [self handleFrame:&frame];
    hfp_consume(&_parser);
  }
}

- (void)handleFrame:(const HollowFrame*)frame {
  int64_t start = [self nowNs];
  if (_windowStartNs < 0) _windowStartNs = start;
  if (frame->stats[0]) {
    _extensionStats = [NSString stringWithUTF8String:frame->stats];
  }

  CVPixelBufferRef pixelBuffer = [self newPixelBufferFromJpeg:frame->body
                                                       length:frame->body_len
                                                        width:frame->width
                                                       height:frame->height];
  if (pixelBuffer) {
    _windowDecodeSeconds += (double)([self nowNs] - start) / 1e9;
    _windowFrames++;
    _windowBytes += frame->body_len;
    _lastWidth = frame->width;
    _lastHeight = frame->height;
    [self didCaptureVideoFrame:pixelBuffer
               withOrientation:(CGImagePropertyOrientation)frame->orientation];
    CVPixelBufferRelease(pixelBuffer);
  } else {
    _windowFailed++;
  }

  [self logStatsIfDue];
}

- (void)logStatsIfDue {
  int64_t now = [self nowNs];
  double span = (double)(now - _windowStartNs) / 1e9;
  if (span < kStatsEverySeconds) return;
  // Warning level: the app's native log sink forwards warnings and up only.
  RTCLogWarning(@"[HOLLOW-SCREEN] broadcast in: %.1f fps %dx%d decodeMs=%.1f kb=%lu "
                @"failed=%lu resyncs=%lu | extension: %@",
                _windowFrames / span, _lastWidth, _lastHeight,
                _windowFrames ? _windowDecodeSeconds * 1000 / _windowFrames : 0.0,
                (unsigned long)(_windowFrames ? _windowBytes / _windowFrames / 1024 : 0),
                (unsigned long)_windowFailed, _parser.resyncs, _extensionStats ?: @"-");
  _windowStartNs = now;
  _windowFrames = 0;
  _windowFailed = 0;
  _windowDecodeSeconds = 0;
  _windowBytes = 0;
}

- (CVPixelBufferRef)pooledBufferWithWidth:(int)width height:(int)height CF_RETURNS_RETAINED {
  if (!_pool || _poolWidth != width || _poolHeight != height) {
    if (_pool) CVPixelBufferPoolRelease(_pool);
    _pool = NULL;
    NSDictionary* attributes = @{
      (id)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_32BGRA),
      (id)kCVPixelBufferWidthKey : @(width),
      (id)kCVPixelBufferHeightKey : @(height),
      (id)kCVPixelBufferIOSurfacePropertiesKey : @{},
    };
    if (CVPixelBufferPoolCreate(kCFAllocatorDefault, NULL, (__bridge CFDictionaryRef)attributes,
                                &_pool) != kCVReturnSuccess) {
      _pool = NULL;
      return NULL;
    }
    _poolWidth = width;
    _poolHeight = height;
  }
  CVPixelBufferRef buffer = NULL;
  if (CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, _pool, &buffer) !=
      kCVReturnSuccess) {
    return NULL;
  }
  return buffer;
}

/// JPEG to a BGRA pixel buffer of the header's size, on the CPU only.
- (CVPixelBufferRef)newPixelBufferFromJpeg:(const uint8_t*)bytes
                                    length:(size_t)length
                                     width:(int)width
                                    height:(int)height CF_RETURNS_RETAINED {
  CFDataRef data = CFDataCreate(kCFAllocatorDefault, bytes, (CFIndex)length);
  if (!data) return NULL;
  CGImageSourceRef source = CGImageSourceCreateWithData(data, NULL);
  CFRelease(data);
  if (!source) return NULL;
  NSDictionary* options = @{(id)kCGImageSourceShouldCacheImmediately : @YES};
  CGImageRef image =
      CGImageSourceCreateImageAtIndex(source, 0, (__bridge CFDictionaryRef)options);
  CFRelease(source);
  if (!image) return NULL;

  CVPixelBufferRef pixelBuffer = [self pooledBufferWithWidth:width height:height];
  if (!pixelBuffer) {
    CGImageRelease(image);
    return NULL;
  }

  // Always sRGB, what the encoder takes the pixels for: a P3-tagged frame
  // is converted by the draw, never passed on as if it were sRGB.
  CGColorSpaceRef colorSpace = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);

  CVPixelBufferLockBaseAddress(pixelBuffer, 0);
  CGContextRef context = CGBitmapContextCreate(
      CVPixelBufferGetBaseAddress(pixelBuffer), (size_t)width, (size_t)height, 8,
      CVPixelBufferGetBytesPerRow(pixelBuffer), colorSpace,
      kCGImageAlphaNoneSkipFirst | kCGBitmapByteOrder32Little);
  if (context) {
    CGContextDrawImage(context, CGRectMake(0, 0, width, height), image);
    CGContextRelease(context);
  }
  CVPixelBufferUnlockBaseAddress(pixelBuffer, 0);

  CGColorSpaceRelease(colorSpace);
  CGImageRelease(image);
  if (!context) {
    CVPixelBufferRelease(pixelBuffer);
    return NULL;
  }
  return pixelBuffer;
}

- (void)didCaptureVideoFrame:(CVPixelBufferRef)pixelBuffer
             withOrientation:(CGImagePropertyOrientation)orientation {
  int64_t currentTimeStampNs = [self nowNs];

  if (_startTimeStampNs < 0) {
    _startTimeStampNs = currentTimeStampNs;
  }

  RTCCVPixelBuffer* rtcPixelBuffer = [[RTCCVPixelBuffer alloc] initWithPixelBuffer:pixelBuffer];
  int64_t frameTimeStampNs = currentTimeStampNs - _startTimeStampNs;

  RTCVideoRotation rotation;
  switch (orientation) {
    case kCGImagePropertyOrientationLeft:
      rotation = RTCVideoRotation_90;
      break;
    case kCGImagePropertyOrientationDown:
      rotation = RTCVideoRotation_180;
      break;
    case kCGImagePropertyOrientationRight:
      rotation = RTCVideoRotation_270;
      break;
    default:
      rotation = RTCVideoRotation_0;
      break;
  }

  RTCVideoFrame* videoFrame = [[RTCVideoFrame alloc] initWithBuffer:[rtcPixelBuffer toI420]
                                                           rotation:rotation
                                                        timeStampNs:frameTimeStampNs];

  [self.delegate capturer:self didCaptureVideoFrame:videoFrame];
}

@end

@implementation FlutterSocketConnectionFrameReader (NSStreamDelegate)

- (void)stream:(NSStream*)aStream handleEvent:(NSStreamEvent)eventCode {
  switch (eventCode) {
    case NSStreamEventOpenCompleted:
      NSLog(@"server stream open completed");
      break;
    case NSStreamEventHasBytesAvailable:
      [self readBytesFromStream:(NSInputStream*)aStream];
      break;
    case NSStreamEventEndEncountered:
      NSLog(@"server stream end encountered");
      [self stopCapture];
      break;
    case NSStreamEventErrorOccurred:
      NSLog(@"server stream error encountered: %@", aStream.streamError.localizedDescription);
      break;

    default:
      break;
  }
}

@end
