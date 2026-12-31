#import "CameraFilter.h"

#import <dlfcn.h>
#import <os/lock.h>
#import <time.h>

// --- Runtime binding (rust/hollow_core/src/blur_ffi.rs), as the voice chain's in
// CaptureGainProcessor.m: hollow_core is a dynamic framework, its C symbols are strip roots.
typedef struct {
  uint32_t size;
  uint32_t format;
  int32_t width;
  int32_t height;
  int32_t rotation;
  uint32_t full_range;
  const uint8_t* y;
  const uint8_t* u;
  const uint8_t* v;
  uint64_t len_y;
  uint64_t len_u;
  uint64_t len_v;
  int32_t stride_y;
  int32_t stride_u;
  int32_t stride_v;
  uint32_t reserved;
} HollowBlurInput;

typedef struct {
  uint32_t size;
  int32_t width;
  int32_t height;
  uint32_t reserved;
  uint8_t* y;
  uint8_t* u;
  uint8_t* v;
  uint64_t len_y;
  uint64_t len_u;
  uint64_t len_v;
  int32_t stride_y;
  int32_t stride_u;
  int32_t stride_v;
  uint32_t reserved2;
} HollowBlurOutput;

typedef struct {
  uint32_t size;
  uint32_t level;
  uint32_t trouble;
  uint32_t wants_30;
  uint32_t out_width;
  uint32_t out_height;
  float ms_avg;
  float ms_p95;
  float ms_stage[5];
  uint32_t reserved;
  uint64_t sent;
  uint64_t whole;
  uint64_t refused;
} HollowBlurStats;

_Static_assert(sizeof(HollowBlurInput) == 88, "HollowBlurInput must match blur_ffi.rs");
_Static_assert(sizeof(HollowBlurOutput) == 80, "HollowBlurOutput must match blur_ffi.rs");
_Static_assert(sizeof(HollowBlurStats) == 80, "HollowBlurStats must match blur_ffi.rs");

static const uint32_t kHollowBlurAbi = 1;
static const int32_t kBlurSend = 1;
static const int32_t kBlurDead = -3;
enum { kBlurI420 = 1, kBlurNv12 = 2 };

typedef struct {
  uint32_t (*abi)(void);
  void* (*create)(uint32_t);
  int32_t (*outputSize)(void*, int32_t, int32_t, int32_t*, int32_t*);
  int32_t (*process)(void*, const HollowBlurInput*, const HollowBlurOutput*);
  void (*reset)(void*);
  int32_t (*stats)(void*, HollowBlurStats*);
  void (*free)(void*);
} HollowBlurApi;

/** Nil when this app's hollow_core has no blur, or one of another version. */
static const HollowBlurApi* HollowBlurBind(void) {
  static HollowBlurApi api;
  static BOOL bound;
  static dispatch_once_t once;
  dispatch_once(&once, ^{
    api.abi = dlsym(RTLD_DEFAULT, "hollow_blur_abi_version");
    api.create = dlsym(RTLD_DEFAULT, "hollow_blur_create");
    api.outputSize = dlsym(RTLD_DEFAULT, "hollow_blur_output_size");
    api.process = dlsym(RTLD_DEFAULT, "hollow_blur_process");
    api.reset = dlsym(RTLD_DEFAULT, "hollow_blur_reset");
    api.stats = dlsym(RTLD_DEFAULT, "hollow_blur_stats");
    api.free = dlsym(RTLD_DEFAULT, "hollow_blur_free");
    if (!api.abi || !api.create || !api.outputSize || !api.process || !api.reset || !api.stats ||
        !api.free) {
      NSLog(@"[hollow_blur] hollow_core symbols not found; background blur unavailable");
      return;
    }
    if (api.abi() != kHollowBlurAbi) {
      NSLog(@"[hollow_blur] ABI mismatch (core %u, plugin expects %u); background blur unavailable",
            api.abi(), kHollowBlurAbi);
      return;
    }
    bound = YES;
  });
  return bound ? &api : NULL;
}

BOOL CameraBlurWished(id wish) {
  // Not isEqual: an NSNumber 0 is equal to NO.
  return wish != (__bridge id)kCFBooleanFalse;
}

static uint64_t NowMs(void) {
  return clock_gettime_nsec_np(CLOCK_UPTIME_RAW) / 1000000;
}

/** Longer inside the filter than this is a hang, not a slow picture. */
static const uint64_t kHungMs = 1000;
/** A camera silent for this long was interrupted (iOS takes it away in the background). */
static const uint64_t kGapMs = 500;

/** Bytes of a plane that surely exist: the last row may end with its last point. */
static uint64_t PlaneLength(int stride, int row, int rows) {
  return rows < 1 || stride < row ? 0 : (uint64_t)stride * (rows - 1) + row;
}

/** The filtered picture, or nil: then nothing may leave. */
static RTCVideoFrame* Blurred(const HollowBlurApi* api, void* blur, RTCVideoFrame* frame,
                              int32_t* answer) {
  *answer = 0;
  id<RTCVideoFrameBuffer> buffer = frame.buffer;
  const int width = buffer.width, height = buffer.height;
  int32_t outWidth = 0, outHeight = 0;
  if (api->outputSize(blur, width, height, &outWidth, &outHeight) != 1 || outWidth < 1 ||
      outHeight < 1) {
    return nil;
  }
  RTCMutableI420Buffer* made = [[RTCMutableI420Buffer alloc] initWithWidth:outWidth
                                                                    height:outHeight];
  if (!made) return nil;

  HollowBlurInput in = {.size = sizeof(in),
                        .width = width,
                        .height = height,
                        .rotation = (int32_t)frame.rotation};
  const int half = (width + 1) / 2, halfRows = (height + 1) / 2;
  CVPixelBufferRef pixels = NULL;
  // ARC may let go of it after its last use here, while the filter still reads its planes.
  __attribute__((objc_precise_lifetime)) id<RTCI420Buffer> i420 = nil;
  if ([buffer isKindOfClass:[RTCCVPixelBuffer class]]) {
    RTCCVPixelBuffer* camera = (RTCCVPixelBuffer*)buffer;
    const OSType type = CVPixelBufferGetPixelFormatType(camera.pixelBuffer);
    in.full_range = type == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange;
    if ((in.full_range || type == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange) &&
        !camera.requiresCropping && CVPixelBufferGetWidth(camera.pixelBuffer) == (size_t)width &&
        CVPixelBufferGetHeight(camera.pixelBuffer) == (size_t)height &&
        CVPixelBufferLockBaseAddress(camera.pixelBuffer, kCVPixelBufferLock_ReadOnly) ==
            kCVReturnSuccess) {
      pixels = camera.pixelBuffer;
      in.format = kBlurNv12;
      in.y = CVPixelBufferGetBaseAddressOfPlane(pixels, 0);
      in.u = CVPixelBufferGetBaseAddressOfPlane(pixels, 1);
      in.stride_y = (int32_t)CVPixelBufferGetBytesPerRowOfPlane(pixels, 0);
      in.stride_u = (int32_t)CVPixelBufferGetBytesPerRowOfPlane(pixels, 1);
      in.len_y = PlaneLength(in.stride_y, width, height);
      in.len_u = PlaneLength(in.stride_u, 2 * half, halfRows);
    }
  }
  if (!pixels) {
    i420 = [buffer toI420];
    if (!i420 || i420.width != width || i420.height != height) return nil;
    in.format = kBlurI420;
    in.y = i420.dataY;
    in.u = i420.dataU;
    in.v = i420.dataV;
    in.stride_y = i420.strideY;
    in.stride_u = i420.strideU;
    in.stride_v = i420.strideV;
    in.len_y = PlaneLength(in.stride_y, width, height);
    in.len_u = PlaneLength(in.stride_u, half, halfRows);
    in.len_v = PlaneLength(in.stride_v, half, halfRows);
  }
  const int outHalf = (outWidth + 1) / 2, outHalfRows = (outHeight + 1) / 2;
  HollowBlurOutput out = {.size = sizeof(out),
                          .width = outWidth,
                          .height = outHeight,
                          .y = made.mutableDataY,
                          .u = made.mutableDataU,
                          .v = made.mutableDataV,
                          .len_y = PlaneLength(made.strideY, outWidth, outHeight),
                          .len_u = PlaneLength(made.strideU, outHalf, outHalfRows),
                          .len_v = PlaneLength(made.strideV, outHalf, outHalfRows),
                          .stride_y = made.strideY,
                          .stride_u = made.strideU,
                          .stride_v = made.strideV};
  *answer = api->process(blur, &in, &out);
  if (pixels) CVPixelBufferUnlockBaseAddress(pixels, kCVPixelBufferLock_ReadOnly);
  if (*answer != kBlurSend) return nil;
  RTCVideoFrame* blurred = [[RTCVideoFrame alloc] initWithBuffer:made
                                                        rotation:frame.rotation
                                                     timeStampNs:frame.timeStampNs];
  blurred.timeStamp = frame.timeStamp;
  return blurred;
}

@implementation CameraFilter {
  // Guards everything below. Held while a picture is handed on, so an answer to Dart is
  // never overtaken by an older picture, and never while the filter works.
  os_unfair_lock _lock;
  const HollowBlurApi* _api;
  void* _blur;
  BOOL _on, _dead, _closed, _holding;
  // Bumped by every change that makes a picture already on its way worthless.
  uint64_t _turn;
  // The turn the last hold began: only its own release ends it.
  uint64_t _holdTurn;
  // The next blurred picture needs a mask of its own.
  BOOL _fresh;
  BOOL _inside;
  uint64_t _insideSince;
  uint64_t _lastSeen, _lastSent, _sent, _held;
  int _seenWidth, _seenHeight, _seenRotation;
  int _sentWidth, _sentHeight;
}

- (instancetype)init {
  self = [super init];
  if (self) {
    _lock = OS_UNFAIR_LOCK_INIT;
    _fresh = YES;
  }
  return self;
}

- (void)dealloc {
  [self close];
}

- (BOOL)loadBlur {
  const HollowBlurApi* api = HollowBlurBind();
  void* blur = api ? api->create(kHollowBlurAbi) : NULL;
  if (!blur) return NO;
  os_unfair_lock_lock(&_lock);
  const BOOL taken = _blur == NULL && !_closed;
  if (taken) {
    _api = api;
    _blur = blur;
  }
  os_unfair_lock_unlock(&_lock);
  if (!taken) api->free(blur);
  return taken;
}

- (BOOL)on {
  os_unfair_lock_lock(&_lock);
  const BOOL on = _on;
  os_unfair_lock_unlock(&_lock);
  return on;
}

- (BOOL)setOn:(BOOL)on {
  os_unfair_lock_lock(&_lock);
  const BOOL hung = _inside && NowMs() - _insideSince > kHungMs;
  BOOL done = YES;
  if (on) {
    done = !hung && _blur && !_dead && !_closed;
    if (!_on) {
      _on = YES;
      _fresh = YES;
    }
  } else if (_on) {
    done = !hung;
    if (done) {
      _on = NO;
      _turn++;
    }
  }
  os_unfair_lock_unlock(&_lock);
  return done;
}

- (uint64_t)hold {
  os_unfair_lock_lock(&_lock);
  uint64_t hold = 0;
  if (_blur) {
    _holding = YES;
    hold = _holdTurn = ++_turn;
  }
  os_unfair_lock_unlock(&_lock);
  return hold;
}

- (void)release:(uint64_t)hold {
  os_unfair_lock_lock(&_lock);
  // A flip pressed after this one holds for its own lens.
  if (_holding && hold == _holdTurn) {
    _holding = NO;
    _fresh = YES;
  }
  os_unfair_lock_unlock(&_lock);
}

- (void)close {
  os_unfair_lock_lock(&_lock);
  _closed = YES;
  _turn++;
  void* blur = [self takeUnusedBlur];
  const HollowBlurApi* api = _api;
  os_unfair_lock_unlock(&_lock);
  if (blur) api->free(blur);
}

/** Under the lock: the filter of a closed camera, once no picture is inside it. */
- (void*)takeUnusedBlur {
  if (!_closed || _inside) return NULL;
  void* blur = _blur;
  _blur = NULL;
  return blur;
}

/** Under the lock. */
- (void)send:(RTCVideoFrame*)frame to:(void(NS_NOESCAPE ^)(RTCVideoFrame*))deliver {
  deliver(frame);
  _sent++;
  _lastSent = NowMs();
  _sentWidth = frame.width;
  _sentHeight = frame.height;
}

- (void)passFrame:(RTCVideoFrame*)frame to:(void(NS_NOESCAPE ^)(RTCVideoFrame*))deliver {
  if (!frame) return;
  const uint64_t seen = NowMs();
  os_unfair_lock_lock(&_lock);
  if (seen - _lastSeen > kGapMs || frame.width != _seenWidth || frame.height != _seenHeight ||
      (int)frame.rotation != _seenRotation) {
    _fresh = YES;
  }
  _lastSeen = seen;
  _seenWidth = frame.width;
  _seenHeight = frame.height;
  _seenRotation = (int)frame.rotation;
  if (_closed || _holding || (_on && (!_blur || _dead || _inside))) {
    _held++;
    os_unfair_lock_unlock(&_lock);
    return;
  }
  if (!_on) {
    [self send:frame to:deliver];
    os_unfair_lock_unlock(&_lock);
    return;
  }
  const uint64_t turn = _turn;
  const BOOL fresh = _fresh;
  const HollowBlurApi* api = _api;
  void* blur = _blur;
  _inside = YES;
  _insideSince = seen;
  os_unfair_lock_unlock(&_lock);

  if (fresh) api->reset(blur);
  int32_t answer = 0;
  RTCVideoFrame* out = Blurred(api, blur, frame, &answer);

  os_unfair_lock_lock(&_lock);
  _inside = NO;
  if (answer == kBlurDead) _dead = YES;
  if (out && turn == _turn) {
    _fresh = NO;
    [self send:out to:deliver];
  } else {
    _held++;
  }
  blur = [self takeUnusedBlur];
  os_unfair_lock_unlock(&_lock);
  if (blur) api->free(blur);
}

- (NSDictionary*)stats {
  HollowBlurStats blur = {.size = sizeof(blur)};
  os_unfair_lock_lock(&_lock);
  if (!_blur || _dead || _api->stats(_blur, &blur) != 0) blur = (HollowBlurStats){0};
  NSDictionary* stats = @{
    @"on" : _on ? @YES : @NO,
    @"level" : @(blur.level),
    @"trouble" : @(blur.trouble),
    @"wants30" : @(blur.wants_30),
    @"width" : @(_sentWidth),
    @"height" : @(_sentHeight),
    @"msAverage" : @((double)blur.ms_avg),
    @"sent" : @(_sent),
    @"held" : @(_held),
    @"msSinceSent" : @(_sent ? (int64_t)(NowMs() - _lastSent) : -1),
  };
  os_unfair_lock_unlock(&_lock);
  return stats;
}

@end
