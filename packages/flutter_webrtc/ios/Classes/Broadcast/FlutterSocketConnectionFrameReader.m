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
//  CIContext decode depended on. Frames are stamped with their capture time
//  (Hollow-Capture-Us, the extension's host clock, which is this process's
//  too), so the encoder sees the capture's spacing rather than the jitter of
//  the JPEG, socket and decode steps in between.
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
#import "HollowBroadcastGaps.h"

static const NSUInteger kReadChunk = 256 * 1024;
static const double kStatsEverySeconds = 5.0;
// A capture time older than this, or ahead of now, is not trusted.
static const int64_t kMaxCaptureAgeNs = 1000000000LL;

@interface FlutterSocketConnectionFrameReader () <NSStreamDelegate>

@property(nonatomic, strong) FlutterSocketConnection* connection;

@end

@implementation FlutterSocketConnectionFrameReader {
  mach_timebase_info_data_t _timebaseInfo;
  int64_t _startTimeStampNs;
  int64_t _lastTimeStampNs;
  int64_t _recentLagNs;  // capture to here, smoothed; -1 = none yet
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
  NSUInteger _windowCaptureClock;
  double _windowLagSeconds;
  double _windowLagMax;
  NSUInteger _windowLagCount;
  HollowGaps _arrivalGaps;
  HollowGaps _stampGaps;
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
  _lastTimeStampNs = -1;
  _recentLagNs = -1;
  _windowStartNs = -1;
  memset(&_arrivalGaps, 0, sizeof(_arrivalGaps));
  memset(&_stampGaps, 0, sizeof(_stampGaps));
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
  hg_note(&_arrivalGaps, start / 1e6);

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
               withOrientation:(CGImagePropertyOrientation)frame->orientation
                   timeStampNs:[self timeStampForCaptureUs:frame->capture_us]];
    CVPixelBufferRelease(pixelBuffer);
  } else {
    _windowFailed++;
  }

  [self logStatsIfDue];
}

/// The frame's timestamp: its capture time when the extension sent a
/// plausible one, else now less the usual lag (a plain "now" after a stall
/// would run ahead of the capture clock, and the next frames would crowd at
/// 1 ms steps behind it); never at or before the last one.
- (int64_t)timeStampForCaptureUs:(long long)captureUs {
  int64_t now = [self nowNs];
  int64_t stamp = _recentLagNs >= 0 ? now - _recentLagNs : now;
  if (captureUs >= 0) {
    // The parser caps the value at INT64_MAX / 1000.
    int64_t capture = (int64_t)captureUs * 1000;
    int64_t age = now - capture;
    if (age >= 0 && age <= kMaxCaptureAgeNs) {
      stamp = capture;
      _recentLagNs = _recentLagNs < 0 ? age : (_recentLagNs * 7 + age) / 8;
      _windowCaptureClock++;
      _windowLagSeconds += age / 1e9;
      _windowLagMax = MAX(_windowLagMax, age / 1e9);
      _windowLagCount++;
    }
  }
  if (_lastTimeStampNs >= 0 && stamp <= _lastTimeStampNs) {
    stamp = _lastTimeStampNs + 1000000;
  }
  _lastTimeStampNs = stamp;
  hg_note(&_stampGaps, stamp / 1e6);
  return stamp;
}

- (void)logStatsIfDue {
  int64_t now = [self nowNs];
  double span = (double)(now - _windowStartNs) / 1e9;
  if (span < kStatsEverySeconds) return;
  [self logStatsOver:span];
  _windowStartNs = now;
}

- (void)logStatsOver:(double)span {
  char arrival[64], stamps[64];
  hg_take(&_arrivalGaps, arrival, sizeof(arrival));
  hg_take(&_stampGaps, stamps, sizeof(stamps));
  // Warning level: the app's native log sink forwards warnings and up only.
  // gapMs = arrival here, tsGapMs = the timestamps the encoder gets, lagMs =
  // capture to decoded (avg/max).
  RTCLogWarning(@"[HOLLOW-SCREEN] broadcast in: %.1f fps %dx%d decodeMs=%.1f kb=%lu "
                @"failed=%lu resyncs=%lu capture=%lu/%lu lagMs=%.0f/%.0f gapMs=%s "
                @"tsGapMs=%s | extension: %@",
                _windowFrames / span, _lastWidth, _lastHeight,
                _windowFrames ? _windowDecodeSeconds * 1000 / _windowFrames : 0.0,
                (unsigned long)(_windowFrames ? _windowBytes / _windowFrames / 1024 : 0),
                (unsigned long)_windowFailed, _parser.resyncs,
                (unsigned long)_windowCaptureClock, (unsigned long)_windowFrames,
                _windowLagCount ? _windowLagSeconds * 1000 / _windowLagCount : 0.0,
                _windowLagMax * 1000, arrival, stamps, _extensionStats ?: @"-");
  _extensionStats = nil;
  _windowFrames = 0;
  _windowFailed = 0;
  _windowDecodeSeconds = 0;
  _windowBytes = 0;
  _windowCaptureClock = 0;
  _windowLagSeconds = 0;
  _windowLagMax = 0;
  _windowLagCount = 0;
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
             withOrientation:(CGImagePropertyOrientation)orientation
                 timeStampNs:(int64_t)timeStampNs {
  if (_startTimeStampNs < 0) {
    _startTimeStampNs = timeStampNs;
  }

  RTCCVPixelBuffer* rtcPixelBuffer = [[RTCCVPixelBuffer alloc] initWithPixelBuffer:pixelBuffer];
  int64_t frameTimeStampNs = timeStampNs - _startTimeStampNs;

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
      RTCLogWarning(@"[HOLLOW-SCREEN] broadcast video socket open");
      break;
    case NSStreamEventHasBytesAvailable:
      [self readBytesFromStream:(NSInputStream*)aStream];
      break;
    case NSStreamEventEndEncountered:
      // The extension closed its end: the broadcast ended (stopped from the
      // status bar or Control Center) or the extension process died.
      if (_windowStartNs >= 0) {
        [self logStatsOver:MAX((double)([self nowNs] - _windowStartNs) / 1e9, 0.001)];
      }
      RTCLogWarning(@"[HOLLOW-SCREEN] broadcast video socket ended by the extension");
      [self stopCapture];
      if (self.onEnded) self.onEnded();
      break;
    case NSStreamEventErrorOccurred:
      RTCLogError(@"[HOLLOW-SCREEN] broadcast video socket error: %@",
                  aStream.streamError.localizedDescription);
      break;

    default:
      break;
  }
}

@end
