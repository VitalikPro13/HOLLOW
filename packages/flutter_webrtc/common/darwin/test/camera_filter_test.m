// The background blur's gate on Apple (#31), through the REAL plugin and WebRTC over a fake
// messenger: with blur on, a picture leaves the camera only as hollow_blur's answer 1. The
// blur library is a fake (exported from this program, found by dlsym as in the app) that
// answers whatever a check asks for, hangs, and notes every misuse of a handle. No camera is
// opened and no permission asked: capture start, stop, the device list and the permission
// call are replaced before the plugin exists.
//
// Built and run by run_camera_filter_test.sh. Modes: none = every check; "refused" = the
// library speaks another ABI (or, built with -DNO_BLUR, is missing); "real" = the real
// library, linked in, blurs a striped wall.
#import <AVFoundation/AVFoundation.h>
#import <FlutterMacOS/FlutterMacOS.h>
#import <WebRTC/WebRTC.h>
#import <objc/runtime.h>
#import <stdatomic.h>
#import "CameraFilter.h"
#import "FlutterWebRTCPlugin.h"
#import "VideoProcessingAdapter.h"

static int failures = 0;
static void check(BOOL ok, NSString* what) {
  printf("%s %s\n", ok ? "ok  " : "FAIL", what.UTF8String);
  if (!ok) failures++;
}

#pragma mark - The fake hollow_blur

enum { kClear = 50, kBlurred = 200 };

typedef struct {
  uint32_t size, format;
  int32_t width, height, rotation;
  uint32_t fullRange;
  const uint8_t *y, *u, *v;
  uint64_t lenY, lenU, lenV;
  int32_t strideY, strideU, strideV;
  uint32_t reserved;
} FakeInput;
typedef struct {
  uint32_t size;
  int32_t width, height;
  uint32_t reserved;
  uint8_t *y, *u, *v;
  uint64_t lenY, lenU, lenV;
  int32_t strideY, strideU, strideV;
  uint32_t reserved2;
} FakeOutput;

static uint32_t gAbi = 1;
static _Atomic int gCreates, gFrees, gProcessed, gResets, gMisused, gAnswer = 1, gShrink = 1;
static _Atomic BOOL gCreateFails, gHang, gInside;
// Creates and capture starts, in the order they came.
static NSMutableArray<NSString*>* gOrder;
static _Atomic uint64_t gLive;
static _Atomic BOOL gResetPending;
// For every processed picture: whether a reset came right before it.
static NSMutableArray<NSNumber*>* gFresh;
static FakeInput gLastInput;

static void note(NSString* what) {
  @synchronized(gOrder) {
    [gOrder addObject:what];
  }
}
static BOOL alive(void* h) {
  const BOOL ok = h && (gLive >> ((uintptr_t)h % 64) & 1);
  if (!ok) gMisused++;
  return ok;
}

#ifndef NO_BLUR
#define EXPORT __attribute__((visibility("default")))
EXPORT uint32_t hollow_blur_abi_version(void) { return gAbi; }
EXPORT void* hollow_blur_create(uint32_t abi) {
  if (gCreateFails || abi != 1) return NULL;
  note(@"create");
  const uintptr_t h = ++gCreates;
  gLive |= 1ull << (h % 64);
  return (void*)h;
}
EXPORT int32_t hollow_blur_output_size(void* h, int32_t w, int32_t hh, int32_t* ow, int32_t* oh) {
  if (!alive(h)) return -1;
  *ow = w / gShrink;
  *oh = hh / gShrink;
  return 1;
}
EXPORT int32_t hollow_blur_process(void* h, const FakeInput* in, const FakeOutput* out) {
  if (!alive(h) || in->size != 88 || out->size != 80) return -1;
  if (atomic_exchange(&gInside, YES)) gMisused++;
  gProcessed++;
  gLastInput = *in;
  @synchronized(gFresh) {
    [gFresh addObject:@(atomic_exchange(&gResetPending, NO))];
  }
  // Every byte the port names must exist: AddressSanitizer looks on.
  volatile uint8_t sum = in->y[in->lenY - 1] + in->u[in->lenU - 1] + (in->v ? in->v[in->lenV - 1] : 0);
  (void)sum;
  memset(out->y, kBlurred, out->lenY);
  memset(out->u, 128, out->lenU);
  memset(out->v, 128, out->lenV);
  while (gHang) usleep(1000);
  gInside = NO;
  if (!alive(h)) return -1;
  return gAnswer;
}
EXPORT void hollow_blur_reset(void* h) {
  if (!alive(h)) return;
  gResets++;
  gResetPending = YES;
}
EXPORT int32_t hollow_blur_stats(void* h, uint32_t* out) {
  if (!alive(h) || out[0] != 80) return 1;
  out[1] = 2;  // level
  out[2] = 1;  // trouble
  out[3] = 1;  // wants_30
  ((float*)out)[6] = 7.5f;
  return 0;
}
EXPORT void hollow_blur_free(void* h) {
  if (!alive(h)) return;
  if (gInside) gMisused++;
  gFrees++;
  gLive &= ~(1ull << ((uintptr_t)h % 64));
}
#endif

#pragma mark - The fake camera

@interface FakeFormat : NSObject
@end
@implementation FakeFormat
- (CMFormatDescriptionRef)formatDescription {
  static CMVideoFormatDescriptionRef description;
  if (!description) {
    CMVideoFormatDescriptionCreate(NULL, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, 64, 48,
                                   NULL, &description);
  }
  return description;
}
- (NSArray*)videoSupportedFrameRateRanges { return @[]; }
@end

@interface FakeCamera : NSObject
@property(nonatomic) NSString* uniqueID;
@property(nonatomic) AVCaptureDevicePosition position;
@end
// How often a rate was set on a device whose format is still the old one.
static _Atomic int gRatesTooEarly;
@implementation FakeCamera
- (BOOL)lockForConfiguration:(NSError**)error { return YES; }
- (void)unlockForConfiguration {}
- (void)setActiveVideoMaxFrameDuration:(CMTime)duration { gRatesTooEarly++; }
- (void)setActiveVideoMinFrameDuration:(CMTime)duration { gRatesTooEarly++; }
@end

static FakeCamera *gFront, *gBack;
static dispatch_queue_t gSession;
static _Atomic int gStarts, gStops;
static _Atomic BOOL gStartFails;
// Closed = a capture start does not finish until the check says so.
static dispatch_semaphore_t gStartGate;
// The same for a stop.
static dispatch_semaphore_t gStopGate;
static NSString* gStartedOn;
// The size and rate the format picker was asked for.
static NSString* gAskedFormat;

static void replace(Class owner, SEL name, id block) {
  Method method = class_getInstanceMethod(owner, name);
  if (!method) {
    printf("FAIL no %s to replace\n", sel_getName(name));
    _exit(2);
  }
  // Every category's copy: which one a call finds is up to the loader.
  method_setImplementation(method, imp_implementationWithBlock(block));
}

static void replaceTheCamera(void) {
  gFront = [FakeCamera new];
  gFront.uniqueID = @"front";
  gFront.position = AVCaptureDevicePositionFront;
  gBack = [FakeCamera new];
  gBack.uniqueID = @"back";
  gBack.position = AVCaptureDevicePositionBack;
  gSession = dispatch_queue_create("fake.capture.session", DISPATCH_QUEUE_SERIAL);
  replace(object_getClass([AVCaptureDevice class]),
          @selector(requestAccessForMediaType:completionHandler:),
          ^(id self, NSString* type, void (^done)(BOOL)) {
            done(YES);
          });
  replace([FlutterWebRTCPlugin class], NSSelectorFromString(@"captureDevices"), ^(id self) {
    return @[ gFront, gBack ];
  });
  replace([FlutterWebRTCPlugin class], NSSelectorFromString(@"findDeviceForPosition:"),
          ^(id self, AVCaptureDevicePosition position) {
            return position == AVCaptureDevicePositionBack ? gBack : gFront;
          });
  replace([FlutterWebRTCPlugin class],
          NSSelectorFromString(@"selectFormatForDevice:targetWidth:targetHeight:targetFps:"),
          ^(id self, id device, NSInteger w, NSInteger h, NSInteger fps) {
            gAskedFormat = [NSString stringWithFormat:@"%ldx%ld@%ld", (long)w, (long)h, (long)fps];
            return [FakeFormat new];
          });
  Class capturer = [RTCCameraVideoCapturer class];
  replace(capturer, @selector(startCaptureWithDevice:format:fps:completionHandler:),
          ^(id self, FakeCamera* device, id format, NSInteger fps, void (^done)(NSError*)) {
            note(@"start");
            gStarts++;
            gStartedOn = device.uniqueID;
            dispatch_async(gSession, ^{
              dispatch_semaphore_t gate = gStartGate;
              if (gate) dispatch_semaphore_wait(gate, DISPATCH_TIME_FOREVER);
              if (done) done(gStartFails ? [NSError errorWithDomain:@"x" code:1 userInfo:nil] : nil);
            });
          });
  replace(capturer, @selector(stopCaptureWithCompletionHandler:), ^(id self, void (^done)(void)) {
    gStops++;
    dispatch_async(gSession, ^{
      dispatch_semaphore_t gate = gStopGate;
      if (gate) dispatch_semaphore_wait(gate, DISPATCH_TIME_FOREVER);
      if (done) done();
    });
  });
  replace(capturer, @selector(stopCapture), ^(id self) {
    gStops++;
  });
}

static CVPixelBufferRef pixels(OSType type, int width, int height) CF_RETURNS_RETAINED {
  CVPixelBufferRef made = NULL;
  CVPixelBufferCreate(NULL, width, height, type,
                      (__bridge CFDictionaryRef)
                          @{(id)kCVPixelBufferIOSurfacePropertiesKey : @{}},
                      &made);
  CVPixelBufferLockBaseAddress(made, 0);
  if (CVPixelBufferIsPlanar(made)) {
    memset(CVPixelBufferGetBaseAddressOfPlane(made, 0), kClear,
           CVPixelBufferGetBytesPerRowOfPlane(made, 0) * height);
    memset(CVPixelBufferGetBaseAddressOfPlane(made, 1), 128,
           CVPixelBufferGetBytesPerRowOfPlane(made, 1) * ((height + 1) / 2));
  } else {
    memset(CVPixelBufferGetBaseAddress(made), 40, CVPixelBufferGetBytesPerRow(made) * height);
  }
  CVPixelBufferUnlockBaseAddress(made, 0);
  return made;
}

static RTCVideoFrame* frameOf(id<RTCVideoFrameBuffer> buffer, int rotation) {
  return [[RTCVideoFrame alloc] initWithBuffer:buffer
                                      rotation:rotation
                                   timeStampNs:clock_gettime_nsec_np(CLOCK_UPTIME_RAW)];
}
static RTCVideoFrame* picture(OSType type, int width, int height, int rotation) {
  CVPixelBufferRef made = pixels(type, width, height);
  RTCVideoFrame* frame = frameOf([[RTCCVPixelBuffer alloc] initWithPixelBuffer:made], rotation);
  CVPixelBufferRelease(made);
  return frame;
}
static RTCVideoFrame* plain(void) {
  return picture(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, 64, 48, 0);
}

/** What everybody after the source sees: the self view and every sender. */
@interface Viewer : NSObject <RTCVideoRenderer>
@property(nonatomic) NSMutableArray<NSNumber*>* seen;
@property(nonatomic) int width, height, rotation;
@property(atomic) dispatch_semaphore_t block, blocked;
@end
@implementation Viewer
- (instancetype)init {
  self = [super init];
  _seen = [NSMutableArray new];
  return self;
}
- (void)setSize:(CGSize)size {}
- (void)renderFrame:(RTCVideoFrame*)frame {
  if (self.block) {
    dispatch_semaphore_signal(self.blocked);
    dispatch_semaphore_wait(self.block, DISPATCH_TIME_FOREVER);
  }
  id<RTCI420Buffer> i420 = [frame.buffer toI420];
  @synchronized(self) {
    [_seen addObject:@(i420.dataY[0])];
    _width = i420.width;
    _height = i420.height;
    _rotation = (int)frame.rotation;
  }
}
- (NSUInteger)count {
  @synchronized(self) {
    return _seen.count;
  }
}
/** The pictures from `from` on that are not of this kind. */
- (NSUInteger)wrongFrom:(NSUInteger)from kind:(int)kind {
  @synchronized(self) {
    NSUInteger wrong = 0;
    for (NSUInteger i = from; i < _seen.count; i++) wrong += _seen[i].intValue != kind;
    return wrong;
  }
}
@end

#pragma mark - Talking to the plugin

@interface FakeMessenger : NSObject <FlutterBinaryMessenger>
@property(nonatomic) NSMutableDictionary<NSString*, FlutterBinaryMessageHandler>* handlers;
@end
@implementation FakeMessenger
- (instancetype)init {
  self = [super init];
  _handlers = [NSMutableDictionary new];
  return self;
}
- (void)sendOnChannel:(NSString*)channel message:(NSData*)message {}
- (void)sendOnChannel:(NSString*)channel
              message:(NSData*)message
          binaryReply:(FlutterBinaryReply)reply {}
- (FlutterBinaryMessengerConnection)setMessageHandlerOnChannel:(NSString*)channel
                                          binaryMessageHandler:(FlutterBinaryMessageHandler)handler {
  @synchronized(self) {
    _handlers[channel] = handler;
  }
  return 1;
}
- (void)cleanUpConnection:(FlutterBinaryMessengerConnection)connection {}
@end

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wprotocol"
@interface FakeRegistrar : NSObject <FlutterPluginRegistrar, FlutterTextureRegistry>
@property(nonatomic) FakeMessenger* fake;
@end
@implementation FakeRegistrar
- (id<FlutterBinaryMessenger>)messenger { return _fake; }
- (id<FlutterTextureRegistry>)textures { return self; }
- (void)addMethodCallDelegate:(id<FlutterPlugin>)delegate channel:(FlutterMethodChannel*)channel {
  [channel setMethodCallHandler:^(FlutterMethodCall* call, FlutterResult result) {
    [delegate handleMethodCall:call result:result];
  }];
}
- (void)registerViewFactory:(NSObject<FlutterPlatformViewFactory>*)factory withId:(NSString*)id {}
- (int64_t)registerTexture:(id<FlutterTexture>)texture { return 1; }
- (void)textureFrameAvailable:(int64_t)textureId {}
- (void)unregisterTexture:(int64_t)textureId {}
@end
#pragma clang diagnostic pop

static FakeMessenger* messenger;
static NSString* const kNoReply = @"no reply";

/** One call as Dart sends it, answered through the codec; `within` seconds or kNoReply. */
static id ask(NSString* method, id args, double within) {
  __block id answer = kNoReply;
  dispatch_semaphore_t done = dispatch_semaphore_create(0);
  dispatch_async(dispatch_get_main_queue(), ^{
    FlutterBinaryMessageHandler handler = messenger.handlers[@"FlutterWebRTC.Method"];
    FlutterMethodCall* call = [FlutterMethodCall methodCallWithMethodName:method arguments:args];
    handler([[FlutterStandardMethodCodec sharedInstance] encodeMethodCall:call], ^(NSData* data) {
      answer = data ? [[FlutterStandardMethodCodec sharedInstance] decodeEnvelope:data] : nil;
      dispatch_semaphore_signal(done);
    });
  });
  dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, within * NSEC_PER_SEC));
  return answer;
}
static BOOL unavailable(id answer) {
  return [answer isKindOfClass:[FlutterError class]] &&
         [((FlutterError*)answer).code isEqual:@"blur_unavailable"] &&
         [((FlutterError*)answer).message containsString:@"blur_unavailable"];
}
static BOOL isOn(id answer, BOOL on) {
  return [answer isKindOfClass:[NSDictionary class]] && [answer[@"on"] isEqual:on ? @YES : @NO];
}

@interface Camera : NSObject
@property(nonatomic) NSString *stream, *track;
@property(nonatomic) NSDictionary* settings;
@property(nonatomic) RTCCameraVideoCapturer* capturer;
@property(nonatomic) dispatch_queue_t queue;
@property(nonatomic) Viewer* viewer;
@property(nonatomic) id error;
@end
@implementation Camera
+ (Camera*)open:(id)blur {
  NSMutableDictionary* video = [@{@"facingMode" : @"user"} mutableCopy];
  if (blur) video[@"backgroundBlur"] = blur;
  id answer = ask(@"getUserMedia", @{@"constraints" : @{@"audio" : @NO, @"video" : video}}, 10);
  Camera* camera = [Camera new];
  if (![answer isKindOfClass:[NSDictionary class]]) {
    camera.error = answer;
    return camera;
  }
  camera.stream = answer[@"streamId"];
  camera.track = answer[@"videoTracks"][0][@"id"];
  camera.settings = answer[@"videoTracks"][0][@"settings"];
  camera.viewer = [Viewer new];
  dispatch_sync(dispatch_get_main_queue(), ^{
    FlutterWebRTCPlugin* plugin = [FlutterWebRTCPlugin sharedSingleton];
    camera.capturer = plugin.videoCapturer;
    [plugin.localStreams[camera.stream].videoTracks[0] addRenderer:camera.viewer];
  });
  for (AVCaptureVideoDataOutput* output in camera.capturer.captureSession.outputs) {
    camera.queue = output.sampleBufferCallbackQueue;
  }
  return camera;
}
/** A picture from the lens, on the camera's own queue. */
- (void)shoot:(RTCVideoFrame*)frame {
  dispatch_sync(_queue, ^{
    [self.capturer.delegate capturer:self.capturer didCaptureVideoFrame:frame];
  });
}
- (void)shootLater:(RTCVideoFrame*)frame {
  dispatch_async(_queue, ^{
    [self.capturer.delegate capturer:self.capturer didCaptureVideoFrame:frame];
  });
}
/** What leaves for one plain picture: its brightness, or -1 for nothing. */
- (int)shot {
  const NSUInteger before = _viewer.count;
  [self shoot:plain()];
  return _viewer.count == before ? -1 : _viewer.seen.lastObject.intValue;
}
- (id)set:(BOOL)on {
  return ask(@"cameraBlurSet", @{@"trackId" : _track, @"on" : @(on)}, 5);
}
- (NSDictionary*)stats {
  id stats = ask(@"cameraBlurStats", @{@"trackId" : _track}, 5);
  return [stats isKindOfClass:[NSDictionary class]] ? stats : nil;
}
- (void)close {
  ask(@"trackDispose", @{@"trackId" : _track}, 10);
  ask(@"streamDispose", @{@"streamId" : _stream}, 10);
}
@end

static BOOL lastWasFresh(void) {
  @synchronized(gFresh) {
    return gFresh.lastObject.boolValue;
  }
}
static BOOL waitFor(BOOL (^done)(void)) {
  for (int i = 0; i < 3000 && !done(); i++) usleep(1000);
  return done();
}

#pragma mark - Checks

static void withoutTheKeyNothingChanges(void) {
  const int creates = gCreates;
  Camera* camera = [Camera open:nil];
  check(gCreates == creates && camera.settings[@"backgroundBlur"] == nil,
        @"no key: no filter, no answer about one");
  check([camera shot] == kClear, @"no key: the camera's picture leaves as it is");
  check(unavailable([camera set:YES]) && [camera shot] == -1,
        @"no key, blur asked later: an error, and nothing leaves");
  check([camera.stats[@"on"] isEqual:@YES] && [camera.stats[@"level"] isEqual:@0],
        @"no key: the numbers say so");
  check(isOn([camera set:NO], NO) && [camera shot] == kClear, @"no key: off lets it go on");
  [camera close];
}

/** Dart sends {ideal: 1280} with a number; text and a bare number are the older ways. */
static void theChosenSizeReachesTheCamera(void) {
  NSArray* asked = @[
    @[ @1280, @720, @60, @"1280x720@60" ],
    @[ @1920, @1080, @29.97, @"1920x1080@29" ],
    @[ @"640", @"480", @"30", @"640x480@30" ],
    @[ [NSNull null], @"x", @[], @"0x0@0" ],
  ];
  for (NSArray* one in asked) {
    for (id wrapped in @[ @YES, @NO ]) {
      id (^as)(int) = ^id(int i) {
        return [wrapped boolValue] ? @{@"ideal" : one[i]} : one[i];
      };
      gAskedFormat = nil;
      id answer = ask(@"getUserMedia", @{@"constraints" : @{
        @"audio" : @NO,
        @"video" : @{@"facingMode" : @"user", @"width" : as(0), @"height" : as(1), @"frameRate" : as(2)}
      }}, 10);
      NSString* how = [wrapped boolValue] ? @"as ideal" : @"bare";
      check([gAskedFormat isEqual:one[3]],
            [NSString stringWithFormat:@"%@, %@: the camera is asked for %@", one[3], how, gAskedFormat]);
      ask(@"streamDispose", @{@"streamId" : answer[@"streamId"]}, 5);
    }
  }
}

static void blurIsThereBeforeTheCamera(void) {
  [gOrder removeAllObjects];
  Camera* camera = [Camera open:@YES];
  check([gOrder isEqual:(@[ @"create", @"start" ])], @"the filter is made before the capture starts");
  check([camera.settings[@"backgroundBlur"] isEqual:@YES], @"the answer says blur is on");
  check([camera.stats[@"msSinceSent"] isEqual:@-1], @"-1 before the first picture");
  check([camera shot] == kBlurred && lastWasFresh(), @"the first picture is filtered, with a fresh mask");
  Viewer* other = [Viewer new];
  dispatch_sync(dispatch_get_main_queue(), ^{
    [[FlutterWebRTCPlugin sharedSingleton].localStreams[camera.stream].videoTracks[0] addRenderer:other];
  });
  [camera shot];
  check([other.seen isEqual:@[ @(kBlurred) ]] && !lastWasFresh(),
        @"everybody sees the same filtered picture, and the mask is kept");
  NSDictionary* stats = camera.stats;
  check([stats[@"on"] isEqual:@YES] && [stats[@"level"] isEqual:@2] &&
            [stats[@"trouble"] isEqual:@1] && [stats[@"wants30"] isEqual:@1] &&
            [stats[@"width"] isEqual:@64] && [stats[@"height"] isEqual:@48] &&
            [stats[@"msAverage"] isEqual:@7.5] && [stats[@"sent"] isEqual:@2] &&
            [stats[@"held"] isEqual:@0] && [stats[@"msSinceSent"] intValue] >= 0,
        @"the numbers");
  __block BOOL discards = NO;
  for (AVCaptureVideoDataOutput* output in camera.capturer.captureSession.outputs) {
    discards = output.alwaysDiscardsLateVideoFrames;
  }
  check(discards, @"late pictures are thrown away, not queued");
  [camera close];

  camera = [Camera open:[NSNull null]];
  check([camera.settings[@"backgroundBlur"] isEqual:@YES], @"a wish nobody can read means on");
  [camera close];

  // NSNumber compares by value, so a plain comparison takes the number 0 for NO.
  for (NSNumber* zero in @[ @0, @0.0 ]) {
    camera = [Camera open:zero];
    check([camera.settings[@"backgroundBlur"] isEqual:@YES] && [camera shot] == kBlurred,
          @"the number 0 is no clear off");
    id answer = ask(@"cameraBlurSet", @{@"trackId" : camera.track, @"on" : zero}, 5);
    check(isOn(answer, YES) && [camera shot] == kBlurred, @"nor does it switch blur off");
    [camera close];
  }
}

static void onlyTheAnswerOneSends(void) {
  Camera* camera = [Camera open:@YES];
  [camera shot];
  int held = 0;
  for (NSNumber* answer in @[ @0, @2, @-1, @-2, @-4, @3 ]) {
    gAnswer = answer.intValue;
    check([camera shot] == -1, [NSString stringWithFormat:@"answer %@ sends nothing", answer]);
    held++;
  }
  gAnswer = 1;
  check([camera shot] == kBlurred && lastWasFresh() == NO, @"and the camera goes on at the next 1");
  check([camera.stats[@"held"] isEqual:@(held)] && [camera.stats[@"sent"] isEqual:@2],
        @"held pictures are counted");
  gAnswer = -3;
  check([camera shot] == -1, @"a broken filter sends nothing");
  gAnswer = 1;
  const int processed = gProcessed;
  check([camera shot] == -1 && gProcessed == processed, @"and is dead for good");
  check([camera.stats[@"held"] isEqual:@(held + 2)], @"dead: held pictures are still counted");
  check([camera.stats[@"level"] isEqual:@0] && [camera.stats[@"on"] isEqual:@YES],
        @"dead: level 0, still on");
  check(unavailable([camera set:YES]) && [camera shot] == -1, @"dead: on is refused, nothing leaves");
  check(isOn([camera set:NO], NO) && [camera shot] == kClear,
        @"dead: off is the person's own press and works");
  check(unavailable([camera set:YES]) && [camera shot] == -1, @"dead: on again holds everything");
  [camera close];
}

static void nobodyWithoutAFilterGetsACamera(void) {
  Camera* running = [Camera open:@YES];
  gCreateFails = YES;
  const int starts = gStarts, stops = gStops;
  Camera* refused = [Camera open:@YES];
  check(unavailable(refused.error) && gStarts == starts && gStops == stops,
        @"no filter: blur_unavailable, and no camera is touched");
  check([running shot] == kBlurred, @"the running camera goes on");
  [running close];
  Camera* camera = [Camera open:@NO];
  check([camera.settings[@"backgroundBlur"] isEqual:@NO] && [camera shot] == kClear,
        @"no filter, blur not asked: the camera opens and says off");
  check(unavailable([camera set:YES]) && [camera shot] == -1, @"asked later: refused, nothing leaves");
  check(isOn([camera set:NO], NO) && [camera shot] == kClear, @"off again: it goes on");
  [camera close];
  gCreateFails = NO;
}

static void theSwitchUnderRunningPictures(void) {
  Camera* camera = [Camera open:@NO];
  check([camera.settings[@"backgroundBlur"] isEqual:@NO] && [camera shot] == kClear, @"opened off");
  __block _Atomic BOOL stop = NO;
  dispatch_group_t feeder = dispatch_group_create();
  dispatch_group_async(feeder, dispatch_get_global_queue(0, 0), ^{
    while (!stop) [camera shoot:plain()];
  });
  NSUInteger wrong = 0, unanswered = 0;
  BOOL fresh = YES;
  for (int i = 0; i < 300; i++) {
    const BOOL on = i % 2 == 0;
    const NSUInteger processed = gProcessed;
    if (!isOn([camera set:on], on)) unanswered++;
    const NSUInteger from = camera.viewer.count;
    waitFor(^BOOL { return camera.viewer.count > from + 2; });
    wrong += [camera.viewer wrongFrom:from kind:on ? kBlurred : kClear];
    if (on) {
      @synchronized(gFresh) {
        fresh = fresh && gFresh.count > processed && gFresh[processed].boolValue;
      }
    }
  }
  stop = YES;
  dispatch_group_wait(feeder, DISPATCH_TIME_FOREVER);
  check(unanswered == 0 && wrong == 0,
        @"300 switches: after the answer no picture of the other kind leaves");
  check(fresh, @"every switch to on starts with a fresh mask");

  // A clear picture is on its way out while blur is switched on: the answer waits for it.
  [camera set:NO];
  camera.viewer.blocked = dispatch_semaphore_create(0);
  dispatch_semaphore_t block = dispatch_semaphore_create(0);
  camera.viewer.block = block;
  [camera shootLater:plain()];
  dispatch_semaphore_wait(camera.viewer.blocked, DISPATCH_TIME_FOREVER);
  camera.viewer.block = nil;
  __block _Atomic BOOL answered = NO;
  __block NSUInteger after = 0;
  dispatch_group_async(feeder, dispatch_get_global_queue(0, 0), ^{
    [camera set:YES];
    after = camera.viewer.count;
    answered = YES;
  });
  usleep(150000);
  const BOOL early = answered;
  dispatch_semaphore_signal(block);
  dispatch_group_wait(feeder, DISPATCH_TIME_FOREVER);
  dispatch_sync(camera.queue, ^{});
  check(!early && camera.viewer.count == after, @"on is not answered over a clear picture on its way");

  // A picture inside the filter while blur is switched off.
  gHang = YES;
  const NSUInteger before = camera.viewer.count;
  const int processed = gProcessed;
  [camera shootLater:plain()];
  waitFor(^BOOL { return gProcessed > processed; });
  check(isOn(ask(@"cameraBlurSet", @{@"trackId" : camera.track, @"on" : @NO}, 0.5), NO),
        @"off does not wait for the filter");
  usleep(1100000);
  check(isOn(ask(@"cameraBlurSet", @{@"trackId" : camera.track, @"on" : @NO}, 0.5), NO) &&
            [camera.stats[@"on"] isEqual:@NO],
        @"off again says off, although that picture hangs by now");
  gHang = NO;
  dispatch_sync(camera.queue, ^{});
  check(camera.viewer.count == before, @"and the picture that was inside does not leave after it");
  check([camera shot] == kClear, @"the next one does");
  [camera close];
}

static void aHangHoldsNobodyUp(void) {
  Camera* camera = [Camera open:@YES];
  [camera shot];
  gHang = YES;
  const NSUInteger before = camera.viewer.count;
  const int processed = gProcessed, frees = gFrees;
  [camera shootLater:plain()];
  waitFor(^BOOL { return gProcessed > processed; });
  usleep(1100000);
  // Somebody else may still hold the camera when it closes.
  CameraFilter* kept = ((VideoProcessingAdapter*)camera.capturer.delegate).cameraFilter;
  check(unavailable(ask(@"cameraBlurSet", @{@"trackId" : camera.track, @"on" : @NO}, 0.5)) &&
            kept.on &&
            unavailable(ask(@"cameraBlurSet", @{@"trackId" : camera.track, @"on" : @YES}, 0.5)),
        @"hung: neither switch is promised, at once");
  id stats = ask(@"cameraBlurStats", @{@"trackId" : camera.track}, 0.5);
  check(stats != kNoReply && [stats[@"on"] isEqual:@YES] && [stats[@"msSinceSent"] intValue] > 1000,
        @"hung: the numbers still come, and show it");
  check(ask(@"trackDispose", @{@"trackId" : camera.track}, 0.5) != kNoReply &&
            ask(@"streamDispose", @{@"streamId" : camera.stream}, 0.5) != kNoReply,
        @"hung: the camera can be closed");
  check(gFrees == frees, @"the filter is not freed under a picture");
  gHang = NO;
  dispatch_sync(camera.queue, ^{});
  check(gFrees == frees + 1 && camera.viewer.count == before,
        @"it is freed when the picture is done, and that picture does not leave");
  check(kept.on, @"and nothing turned blur off");
}

static void aFlipKeepsTheFilter(void) {
  Camera* camera = [Camera open:@YES];
  [camera shot];
  // Replaces the plugin's track object by one that knows no camera.
  ask(@"mediaStreamGetTracks", @{@"streamId" : camera.stream}, 5);
  check([camera shot] == kBlurred, @"the camera survives mediaStreamGetTracks");
  const int creates = gCreates;
  NSDictionary* flip = @{@"trackId" : camera.track};

  // One picture is inside the filter when the flip is pressed; the old lens sends more.
  dispatch_semaphore_t gate = dispatch_semaphore_create(0);
  gStartGate = gate;
  gHang = YES;
  NSUInteger before = camera.viewer.count;
  int processed = gProcessed;
  [camera shootLater:plain()];
  waitFor(^BOOL { return gProcessed > processed; });
  dispatch_group_t flips = dispatch_group_create();
  __block id answer;
  dispatch_group_async(flips, dispatch_get_global_queue(0, 0), ^{
    answer = ask(@"mediaStreamTrackSwitchCamera", flip, 10);
  });
  const int starts = gStarts;
  waitFor(^BOOL { return [gStartedOn isEqual:@"back"] || gStarts > starts; });
  gHang = NO;
  processed = gProcessed;
  [camera shot];
  check(camera.viewer.count == before && gProcessed == processed,
        @"flip: nothing of the old lens leaves or reaches the filter");
  // Late pictures of the old lens wait in the queue when the new one starts.
  dispatch_suspend(camera.queue);
  [camera shootLater:plain()];
  [camera shootLater:plain()];
  dispatch_semaphore_signal(gate);
  dispatch_group_wait(flips, DISPATCH_TIME_FOREVER);
  dispatch_resume(camera.queue);
  dispatch_sync(camera.queue, ^{});
  check(camera.viewer.count == before && gProcessed == processed,
        @"flip: nor do its late pictures, once the new lens runs");
  check([answer isKindOfClass:[NSNumber class]] && [gStartedOn isEqual:@"back"], @"the lens changed");
  check([camera shot] == kBlurred && lastWasFresh() && gCreates == creates,
        @"flip: the new lens has the same filter and a fresh mask");
  check(isOn([camera set:NO], NO) && [camera shot] == kClear && isOn([camera set:YES], YES) &&
            [camera shot] == kBlurred,
        @"flip: the switch still works");

  // Pressed twice: the first flip's end is not the second one's.
  gate = dispatch_semaphore_create(0);
  gStartGate = gate;
  dispatch_group_async(flips, dispatch_get_global_queue(0, 0), ^{
    ask(@"mediaStreamTrackSwitchCamera", flip, 10);
  });
  const int first = gStarts;
  waitFor(^BOOL { return gStarts > first - 1 && gStops > 0; });
  dispatch_group_async(flips, dispatch_get_global_queue(0, 0), ^{
    ask(@"mediaStreamTrackSwitchCamera", flip, 10);
  });
  waitFor(^BOOL { return gStarts >= first + 2; });
  dispatch_semaphore_signal(gate);
  usleep(50000);
  check([camera shot] == -1, @"two flips: held until the second lens runs");
  dispatch_semaphore_signal(gate);
  dispatch_group_wait(flips, DISPATCH_TIME_FOREVER);
  dispatch_sync(camera.queue, ^{});
  check([camera shot] == kBlurred, @"two flips: then it goes on");
  gStartGate = nil;
  [camera close];
}

static void aSecondCameraHasItsOwn(void) {
  Camera* first = [Camera open:@YES];
  Camera* second = [Camera open:@NO];
  check([first shot] == kBlurred && [second shot] == kClear, @"two cameras: each its own wish");
  check(isOn([second set:YES], YES) && [second shot] == kBlurred && isOn([first set:NO], NO) &&
            [first shot] == kClear && [second shot] == kBlurred,
        @"two cameras: each its own switch");
  [first close];
  check([second shot] == kBlurred, @"closing one leaves the other");
  [second close];
}

static void aChangedPictureGetsAFreshMask(void) {
  const OSType type = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
  Camera* camera = [Camera open:@YES];
  [camera shot];
  [camera shot];
  check(!lastWasFresh(), @"a steady camera keeps its mask");
  [camera shoot:picture(type, 32, 48, 0)];
  check(lastWasFresh() && camera.viewer.width == 32, @"another size: a fresh mask");
  [camera shoot:picture(type, 32, 48, 90)];
  check(lastWasFresh() && camera.viewer.rotation == 90, @"turned: a fresh mask, and the turn goes along");
  usleep(600000);
  [camera shoot:picture(type, 32, 48, 90)];
  check(lastWasFresh(), @"back from a pause: a fresh mask");
  gAnswer = -2;
  [camera shot];
  gAnswer = 1;
  [camera shot];
  check(lastWasFresh(), @"a refused picture does not use the fresh mask up");
  gShrink = 2;
  [camera shot];
  check(camera.viewer.width == 32 && camera.viewer.height == 24 && [camera.stats[@"width"] isEqual:@32],
        @"a smaller output, from this very picture on");
  gShrink = 1;
  [camera shot];
  check(camera.viewer.width == 64, @"and back");
  [camera close];
}

static void everyPictureTheCameraCanGive(void) {
  Camera* camera = [Camera open:@YES];
  [camera shoot:picture(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, 63, 47, 0)];
  check(gLastInput.format == 2 && !gLastInput.fullRange && gLastInput.width == 63 &&
            gLastInput.lenY == (uint64_t)gLastInput.strideY * 46 + 63 &&
            gLastInput.lenU == (uint64_t)gLastInput.strideU * 23 + 64,
        @"NV12 goes in as it is, its real length named");
  [camera shoot:picture(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange, 64, 48, 0)];
  check(gLastInput.format == 2 && gLastInput.fullRange, @"full range is named");
  [camera shoot:picture(kCVPixelFormatType_32BGRA, 64, 48, 0)];
  check(gLastInput.format == 1 && !gLastInput.fullRange, @"BGRA is converted");
  CVPixelBufferRef whole = pixels(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange, 64, 48);
  [camera shoot:frameOf([[RTCCVPixelBuffer alloc] initWithPixelBuffer:whole
                                                         adaptedWidth:32
                                                        adaptedHeight:24
                                                            cropWidth:32
                                                           cropHeight:24
                                                                cropX:16
                                                                cropY:12],
                        0)];
  CVPixelBufferRelease(whole);
  check(gLastInput.format == 1 && gLastInput.width == 32 && gLastInput.fullRange,
        @"a cropped picture is only its crop");
  check([camera.viewer wrongFrom:0 kind:kBlurred] == 0 && camera.viewer.count == 4,
        @"all of them left filtered");
  [camera close];
}

@interface Dropper : NSObject <ExternalVideoProcessingDelegate>
@property(nonatomic) int asked;
@end
@implementation Dropper
- (RTCVideoFrame*)onFrame:(RTCVideoFrame*)frame {
  _asked++;
  return nil;
}
@end
@interface FakeSource : NSObject
@property(nonatomic) int pictures, nils;
@end
@implementation FakeSource
- (void)capturer:(id)capturer didCaptureVideoFrame:(RTCVideoFrame*)frame {
  if (frame) _pictures++;
  else _nils++;
}
@end

static void nothingIsReallyNothing(void) {
  FakeSource* source = [FakeSource new];
  VideoProcessingAdapter* share = [[VideoProcessingAdapter alloc] initWithRTCVideoSource:(id)source];
  RTCVideoCapturer* capturer = [[RTCVideoCapturer alloc] initWithDelegate:share];
  [share capturer:capturer didCaptureVideoFrame:plain()];
  check(share.cameraFilter == nil && source.pictures == 1, @"a screen share has no filter");
  Dropper *first = [Dropper new], *second = [Dropper new];
  [share addProcessing:first];
  [share addProcessing:second];
  [share capturer:capturer didCaptureVideoFrame:plain()];
  check(source.pictures == 1 && source.nils == 0 && first.asked == 1 && second.asked == 0,
        @"a processor's nil is a dropped picture, not one for the source");
  check(unavailable(ask(@"cameraBlurSet", @{@"trackId" : @"share", @"on" : @YES}, 5)) &&
            unavailable(ask(@"cameraBlurStats", @{@"trackId" : @"share"}, 5)) &&
            unavailable(ask(@"cameraBlurSet", @{}, 5)),
        @"a track that is no camera is an error");
}

/** An iPhone's app froze for seconds when a camera was opened while the last one still stopped. */
static void aCameraIsClosedOnlyOnceItStopped(void) {
  for (NSNumber* stops in @[ @YES, @NO ]) {
    Camera* camera = [Camera open:@NO];
    dispatch_semaphore_t gate = dispatch_semaphore_create(0);
    gStopGate = gate;
    dispatch_group_t closing = dispatch_group_create();
    __block BOOL answered = NO;
    dispatch_group_async(closing, dispatch_get_global_queue(0, 0), ^{
      answered = ask(@"trackDispose", @{@"trackId" : camera.track}, 10) != kNoReply;
    });
    usleep(400000);
    check(!answered, @"closing: no answer while the camera still stops");
    if (stops.boolValue) dispatch_semaphore_signal(gate);
    const dispatch_time_t limit =
        dispatch_time(DISPATCH_TIME_NOW, (stops.boolValue ? 0.5 : 2.5) * NSEC_PER_SEC);
    check(dispatch_group_wait(closing, limit) == 0 && answered,
          stops.boolValue ? @"closing: answered as it has stopped"
                          : @"closing: one that never stops holds nobody for long");
    gStopGate = nil;
    if (!stops.boolValue) dispatch_semaphore_signal(gate);
    ask(@"streamDispose", @{@"streamId" : camera.stream}, 10);
  }
}

static void aClosedCameraSendsNothing(void) {
  Camera* camera = [Camera open:@YES];
  [camera shot];
  id<RTCVideoCapturerDelegate> held = camera.capturer.delegate;
  const NSUInteger before = camera.viewer.count;
  const int frees = gFrees, processed = gProcessed;
  ask(@"trackDispose", @{@"trackId" : camera.track}, 10);
  check(gFrees == frees + 1, @"closed: the filter is freed");
  [held capturer:camera.capturer didCaptureVideoFrame:plain()];
  check(camera.viewer.count == before && gProcessed == processed, @"closed: a late picture goes nowhere");
  check(unavailable([camera set:NO]) && unavailable([camera set:YES]), @"closed: no such camera");
  Camera* clear = [Camera open:nil];
  [clear shot];
  id<RTCVideoCapturerDelegate> clearHeld = clear.capturer.delegate;
  // A sender keeps the track alive, and with it everybody who watches.
  __block RTCVideoTrack* sending;
  dispatch_sync(dispatch_get_main_queue(), ^{
    sending = [FlutterWebRTCPlugin sharedSingleton].localStreams[clear.stream].videoTracks[0];
  });
  ask(@"trackDispose", @{@"trackId" : clear.track}, 10);
  [clearHeld capturer:clear.capturer didCaptureVideoFrame:plain()];
  check(sending && clear.viewer.count == 1, @"closed: nor does a late clear one");
  ask(@"streamDispose", @{@"streamId" : camera.stream}, 10);
  camera = [Camera open:@YES];
  ask(@"streamDispose", @{@"streamId" : camera.stream}, 10);
  check(gFrees == frees + 2, @"closed with its stream: freed too");
}

static void refused(void) {
  const int starts = gStarts;
  Camera* camera = [Camera open:@YES];
  check(unavailable(camera.error) && gStarts == starts && gCreates == 0,
        @"no usable library: blur_unavailable, no camera");
  camera = [Camera open:@NO];
  check([camera.settings[@"backgroundBlur"] isEqual:@NO] && [camera shot] == kClear,
        @"no usable library: everything else works");
  check(unavailable([camera set:YES]) && [camera shot] == -1 && isOn([camera set:NO], NO),
        @"no usable library: the switch says so");
  [camera close];
}

/** Brightest minus darkest point of the last picture everybody saw. */
@interface Contrast : NSObject <RTCVideoRenderer>
@property(nonatomic) int swing, width;
@end
@implementation Contrast
- (void)setSize:(CGSize)size {}
- (void)renderFrame:(RTCVideoFrame*)frame {
  id<RTCI420Buffer> i420 = [frame.buffer toI420];
  int low = 255, high = 0;
  for (int y = 0; y < i420.height; y++) {
    for (int x = 0; x < i420.width; x++) {
      const int luma = i420.dataY[y * i420.strideY + x];
      low = MIN(low, luma);
      high = MAX(high, luma);
    }
  }
  _swing = high - low;
  _width = i420.width;
}
@end

static void theRealLibraryBlurs(void) {
  Camera* camera = [Camera open:@YES];
  Contrast* seen = [Contrast new];
  dispatch_sync(dispatch_get_main_queue(), ^{
    [[FlutterWebRTCPlugin sharedSingleton].localStreams[camera.stream].videoTracks[0] addRenderer:seen];
  });
  for (NSNumber* type in @[ @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
                            @(kCVPixelFormatType_32BGRA) ]) {
    CVPixelBufferRef wall = pixels(type.unsignedIntValue, 1280, 720);
    CVPixelBufferLockBaseAddress(wall, 0);
    const BOOL planar = CVPixelBufferIsPlanar(wall);
    uint8_t* base = planar ? CVPixelBufferGetBaseAddressOfPlane(wall, 0) : CVPixelBufferGetBaseAddress(wall);
    const size_t stride = planar ? CVPixelBufferGetBytesPerRowOfPlane(wall, 0) : CVPixelBufferGetBytesPerRow(wall);
    const int step = planar ? 1 : 4;
    for (int y = 0; y < 720; y++) {
      for (int x = 0; x < 1280; x++) memset(base + y * stride + x * step, (x / 4 + y / 4) % 2 ? 40 : 210, step);
    }
    CVPixelBufferUnlockBaseAddress(wall, 0);
    RTCVideoFrame* frame = frameOf([[RTCCVPixelBuffer alloc] initWithPixelBuffer:wall], 0);
    CVPixelBufferRelease(wall);
    seen.swing = -1;
    [camera shoot:frame];
    check(seen.swing >= 0 && seen.swing < 60, [NSString stringWithFormat:@"the wall is blurred: %d of 170", seen.swing]);
    [camera set:NO];
    [camera shoot:frame];
    check(seen.swing > 130, [NSString stringWithFormat:@"off, it is sharp: %d", seen.swing]);
    check(isOn([camera set:YES], YES), @"and on again");
  }
  NSDictionary* stats = camera.stats;
  check([stats[@"level"] intValue] >= 1 && [stats[@"msAverage"] doubleValue] > 0 &&
            [stats[@"held"] isEqual:@0] && [stats[@"sent"] isEqual:@4],
        [NSString stringWithFormat:@"the real numbers: %@", stats]);
  [camera close];
  check([Camera open:@YES].settings != nil, @"and a second camera opens");
}

int main(int argc, char** argv) {
  setvbuf(stdout, NULL, _IOLBF, 0);
  const BOOL noLibrary = argc > 1 && strcmp(argv[1], "refused") == 0;
  gAbi = noLibrary ? 2 : 1;
  gOrder = [NSMutableArray new];
  gFresh = [NSMutableArray new];
  replaceTheCamera();
  messenger = [FakeMessenger new];
  FakeRegistrar* registrar = [FakeRegistrar new];
  registrar.fake = messenger;
  [FlutterWebRTCPlugin registerWithRegistrar:registrar];
  dispatch_async(dispatch_get_global_queue(0, 0), ^{
    @autoreleasepool {
      ask(@"initialize", @{@"options" : @{}}, 30);
      if (argc > 1 && strcmp(argv[1], "real") == 0) {
        theRealLibraryBlurs();
      } else if (noLibrary) {
        refused();
      } else {
        withoutTheKeyNothingChanges();
        theChosenSizeReachesTheCamera();
        blurIsThereBeforeTheCamera();
        onlyTheAnswerOneSends();
        nobodyWithoutAFilterGetsACamera();
        theSwitchUnderRunningPictures();
        aHangHoldsNobodyUp();
        aFlipKeepsTheFilter();
        aSecondCameraHasItsOwn();
        aChangedPictureGetsAFreshMask();
        everyPictureTheCameraCanGive();
        nothingIsReallyNothing();
        aCameraIsClosedOnlyOnceItStopped();
        aClosedCameraSendsNothing();
        check(gRatesTooEarly == 0, @"no rate is set before the camera has its format");
        check(gCreates == gFrees, @"every filter was freed once");
        check(gMisused == 0, @"no handle was misused");
      }
    }
    printf("%d failed\n", failures);
    _exit(failures ? 1 : 0);
  });
  dispatch_main();
}
