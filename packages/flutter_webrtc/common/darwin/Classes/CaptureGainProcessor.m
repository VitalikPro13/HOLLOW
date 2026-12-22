#import "CaptureGainProcessor.h"

#import <WebRTC/WebRTC.h>
#import <dlfcn.h>
#import <math.h>
#import <pthread.h>
#import <stdatomic.h>
#import <string.h>
#import <time.h>
#import <unistd.h>
#import "hollow_voice_wav.h"

// The darwin twin of common/cpp/src/flutter_capture_gain_processor.cc. The
// capture arrives as float PCM in int16 scale (~ +/-32768), the scale the
// voice ABI takes too; every dBFS figure here is relative to 32768. The
// darwin wrapper hands each channel as its own FULLBAND buffer.
static const float kFullScale = 32768.0f;
static const float kLogFloor = 1e-9f;
static const int kDefaultRate = 48000;

// --- Voice chain runtime binding (rust/hollow_core/src/voice_ffi.rs) --------
// hollow_core is a DYNAMIC framework on both darwin platforms (its podspec
// force-loads libhollow_core.a), so the exported `hollow_voice_*` C symbols
// are strip roots, visible to dlsym(RTLD_DEFAULT) once the app is loaded. A
// version handshake guards drift; any resolution failure leaves the chain
// unavailable and frames untouched.
typedef struct {
  uint32_t size;
  int32_t engine;    // 0 off, 1 dpdfnet, 2 rnnoise
  int32_t fallback;  // 0 none, 1 narrowband, 2 too slow, 3 engine error,
                     // 4 few CPU threads
  float ns_ms_ema;
  float ns_ms_p99;
  float vad;
  float input_db;
  float output_db;
  float leveler_db;
  float upward_db;
  float comp_gr_db;
  float limiter_gr_db;
  float deess_gr_db;
  float delay_ms;
  uint64_t frames;
} HollowVoiceStats;
_Static_assert(sizeof(HollowVoiceStats) == 64, "HollowVoiceStats must match voice_ffi.rs");

typedef uint32_t (*HollowVoiceAbiFn)(void);
typedef void *(*HollowVoiceCreateFn)(int32_t, const char *);
typedef int32_t (*HollowVoiceSetSettingsFn)(void *, const char *);
typedef int32_t (*HollowVoiceProcessFn)(void *, float *, int32_t, int32_t);
typedef void (*HollowVoiceFlagFn)(void *, int32_t);
typedef void (*HollowVoiceHandleFn)(void *);
typedef int32_t (*HollowVoiceStatsFn)(void *, HollowVoiceStats *);

static const uint32_t kHollowVoiceAbi = 1;
enum { kVoiceOk = 0, kVoiceEngineError = 2, kVoicePanic = 3 };

// Written once inside dispatch_once before gVoiceBound flips (release).
static HollowVoiceCreateFn gVoiceCreate;
static HollowVoiceSetSettingsFn gVoiceSetSettings;
static HollowVoiceProcessFn gVoiceProcess;
static HollowVoiceFlagFn gVoiceSetMuted;
static HollowVoiceFlagFn gVoiceSetHold;
static HollowVoiceHandleFn gVoiceReset;
static HollowVoiceStatsFn gVoiceStats;
static HollowVoiceHandleFn gVoiceFree;
static _Atomic(BOOL) gVoiceBound;

static BOOL HollowVoiceBind(void) {
  static dispatch_once_t once;
  dispatch_once(&once, ^{
    HollowVoiceAbiFn abi =
        (HollowVoiceAbiFn)dlsym(RTLD_DEFAULT, "hollow_voice_abi_version");
    if (abi == NULL) {
      NSLog(@"[hollow_voice] hollow_core symbols not found; voice chain "
            @"unavailable");
      return;
    }
    if (abi() != kHollowVoiceAbi) {
      NSLog(@"[hollow_voice] ABI mismatch (core %u, plugin expects %u); voice "
            @"chain unavailable",
            abi(), kHollowVoiceAbi);
      return;
    }
    HollowVoiceCreateFn create =
        (HollowVoiceCreateFn)dlsym(RTLD_DEFAULT, "hollow_voice_create");
    HollowVoiceSetSettingsFn setSettings = (HollowVoiceSetSettingsFn)dlsym(
        RTLD_DEFAULT, "hollow_voice_set_settings");
    HollowVoiceProcessFn process =
        (HollowVoiceProcessFn)dlsym(RTLD_DEFAULT, "hollow_voice_process");
    HollowVoiceFlagFn setMuted =
        (HollowVoiceFlagFn)dlsym(RTLD_DEFAULT, "hollow_voice_set_muted");
    HollowVoiceFlagFn setHold =
        (HollowVoiceFlagFn)dlsym(RTLD_DEFAULT, "hollow_voice_set_hold");
    HollowVoiceHandleFn reset =
        (HollowVoiceHandleFn)dlsym(RTLD_DEFAULT, "hollow_voice_reset");
    HollowVoiceStatsFn stats =
        (HollowVoiceStatsFn)dlsym(RTLD_DEFAULT, "hollow_voice_stats");
    HollowVoiceHandleFn freeFn =
        (HollowVoiceHandleFn)dlsym(RTLD_DEFAULT, "hollow_voice_free");
    if (create == NULL || setSettings == NULL || process == NULL ||
        setMuted == NULL || setHold == NULL || reset == NULL ||
        stats == NULL || freeFn == NULL) {
      NSLog(@"[hollow_voice] incomplete symbol set; voice chain unavailable");
      return;
    }
    gVoiceCreate = create;
    gVoiceSetSettings = setSettings;
    gVoiceProcess = process;
    gVoiceSetMuted = setMuted;
    gVoiceSetHold = setHold;
    gVoiceReset = reset;
    gVoiceStats = stats;
    gVoiceFree = freeFn;
    atomic_store_explicit(&gVoiceBound, YES, memory_order_release);
  });
  return atomic_load_explicit(&gVoiceBound, memory_order_acquire);
}

static BOOL HollowVoiceIsBound(void) {
  return atomic_load_explicit(&gVoiceBound, memory_order_acquire);
}

// Leaves the audio thread's handle bracket (see processVoice:).
static void HollowVoiceSeqExit(_Atomic(uint64_t) **seq) {
  atomic_fetch_add_explicit(*seq, 1, memory_order_release);
}

static double HollowVoiceNowMs(void) {
  struct timespec ts;
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return (double)ts.tv_sec * 1000.0 + (double)ts.tv_nsec / 1e6;
}

// The rate of a 10 ms frame of `samples`, or 0 when it names no rate the
// chain runs.
static int HollowVoiceFrameRate(int samples) {
  switch (samples) {
    case 80:
    case 160:
    case 240:
    case 320:
    case 441:
    case 480:
      return samples * 100;
    default:
      return 0;
  }
}

static NSString *const kVoiceEngines[] = {@"off", @"dpdfnet", @"rnnoise"};
static NSString *const kVoiceFallbacks[] = {@"none", @"narrowband", @"slow",
                                            @"error", @"few_cores"};

@interface CaptureGainProcessor ()
- (int)lastProcessRc;
@end

// One frame of a take in the shape the processor reads a live one:
// RTCAudioBuffer cannot be made outside WebRTC.
@interface HollowTakeBuffer : NSObject {
 @public
  float *samples;
  size_t frameCount;
}
- (size_t)frames;
- (size_t)channels;
- (float *)rawBufferForChannel:(size_t)channel;
@end
@implementation HollowTakeBuffer
- (size_t)frames {
  return frameCount;
}
- (size_t)channels {
  return 1;
}
- (float *)rawBufferForChannel:(size_t)channel {
  return samples;
}
@end

typedef struct {
  __unsafe_unretained CaptureGainProcessor *processor;
  __unsafe_unretained HollowTakeBuffer *buffer;
} HollowTakeRun;

static int HollowTakeFrame(void *ctx, float *buf, int frames) {
  HollowTakeRun *run = ctx;
  run->buffer->samples = buf;
  run->buffer->frameCount = (size_t)frames;
  [run->processor audioProcessingProcess:(id)run->buffer];
  const int rc = [run->processor lastProcessRc];
  return rc == kVoiceOk || rc == kVoiceEngineError;
}

@implementation CaptureGainProcessor {
  _Atomic(BOOL) _muted;
  _Atomic(BOOL) _hold;
  // The voice handle and its rate; the audio thread only loads it inside the
  // seq bracket (odd while inside a frame).
  _Atomic(void *) _voice;
  _Atomic(int) _voiceRate;
  _Atomic(uint64_t) _voiceSeq;
  _Atomic(int) _retired;
  // Serializes every platform-thread call into the live handle (settings,
  // flags, stats) against a retire freeing it. Never on the audio thread.
  pthread_mutex_t _voiceLock;
  // Settings and the create request, guarded by _wantLock: the JSON with
  // its version (a create that raced a change applies the newer one) and
  // the rate to create at.
  pthread_mutex_t _wantLock;
  NSString *_json;
  uint64_t _jsonVersion;
  int _wantRate;
  _Atomic(BOOL) _createInFlight;
  _Atomic(BOOL) _createFailed;
  // The handle that answered rc 3 (a Rust panic), set on the audio thread:
  // that handle is left alone for good. Keyed to the handle so a swap racing
  // the panicking frame never marks its successor.
  void *_Atomic _bypassed;
  _Atomic(int) _lastRc;
  // Frames whose size named no supported rate, and frames offered to the
  // live handle since its publish or the last stream restart.
  _Atomic(int) _shapeSkips;
  _Atomic(int) _handleFrames;
  // Frames that left with no voice handle (none created yet, or no binding).
  _Atomic(int) _rawFrames;
  BOOL _rcLogged;  // audio thread only
  // Live stream shape: audio thread writes, ensureVoice and the status read.
  _Atomic(int) _liveRate;
  _Atomic(int) _lastFrames;
  _Atomic(int) _lastChannels;
  int _sampleRate;      // audio thread only
  BOOL _resetPending;   // audio thread only: reset the handle before its next frame
  // Capture loudness for the speaking indicator (issue #37). KEEP IN SYNC
  // with the C++ and Java ports.
  _Atomic(float) _levelDb;
  // Input gate (#160): settings from the platform thread, readouts from the
  // audio thread, the rest audio-thread state (where this frame first
  // crossed the line, frames of hold left, the gain ramp, whether the gate
  // ran last frame, whether the stream has run a frame yet). KEEP IN SYNC
  // with the C++ and Java ports.
  _Atomic(BOOL) _inputGate;
  _Atomic(float) _inputGateDb;
  _Atomic(BOOL) _inputGateOpen;
  _Atomic(float) _inputGateLevelDb;
  int _inputGateOnset;
  int _inputGateHoldLeft;
  float _inputGateGain;
  BOOL _inputGateRan;
  BOOL _inputGateFresh;
  // Sentinels: each anomaly logs once; counters ride the status map. Single
  // audio-thread writer.
  _Atomic(float) _chainMsEma;
  _Atomic(int) _chainFrames;
  _Atomic(int) _captureGaps;
  _Atomic(int) _worstGapMs;
  BOOL _chainOverrunLogged;
  BOOL _captureGapLogged;
  // Last process entry (ms clock; 0 = fresh stream so idle time between
  // capture sessions never counts as a gap).
  double _lastProcessMs;
}

- (instancetype)init {
  self = [super init];
  if (self) {
    atomic_init(&_muted, NO);
    atomic_init(&_hold, NO);
    atomic_init(&_voice, NULL);
    atomic_init(&_voiceRate, 0);
    atomic_init(&_voiceSeq, 0);
    atomic_init(&_retired, 0);
    pthread_mutex_init(&_voiceLock, NULL);
    pthread_mutex_init(&_wantLock, NULL);
    _json = nil;
    _jsonVersion = 0;
    _wantRate = 0;
    atomic_init(&_createInFlight, NO);
    atomic_init(&_createFailed, NO);
    atomic_init(&_bypassed, NULL);
    atomic_init(&_lastRc, 0);
    atomic_init(&_shapeSkips, 0);
    atomic_init(&_handleFrames, 0);
    atomic_init(&_rawFrames, 0);
    _rcLogged = NO;
    atomic_init(&_liveRate, 0);
    atomic_init(&_lastFrames, 0);
    atomic_init(&_lastChannels, 0);
    _sampleRate = kDefaultRate;
    _resetPending = NO;
    atomic_init(&_levelDb, -100.0f);
    atomic_init(&_inputGate, NO);
    atomic_init(&_inputGateDb, -50.0f);
    atomic_init(&_inputGateOpen, YES);
    atomic_init(&_inputGateLevelDb, -100.0f);
    _inputGateOnset = -1;
    _inputGateHoldLeft = 0;
    _inputGateGain = 0.0f;
    _inputGateRan = NO;
    _inputGateFresh = YES;
    atomic_init(&_chainMsEma, 0.0f);
    atomic_init(&_chainFrames, 0);
    atomic_init(&_captureGaps, 0);
    atomic_init(&_worstGapMs, 0);
    _chainOverrunLogged = NO;
    _captureGapLogged = NO;
    _lastProcessMs = 0.0;
  }
  return self;
}

// Plugin-lifetime in the app; a test (or a new owner) drops its handle with
// it. No create runs here: each holds a strong reference until it ends.
- (void)dealloc {
  void *h = atomic_exchange_explicit(&_voice, NULL, memory_order_seq_cst);
  if (h != NULL && HollowVoiceIsBound()) gVoiceFree(h);
  pthread_mutex_destroy(&_voiceLock);
  pthread_mutex_destroy(&_wantLock);
}

// Kept for the next create only once Rust took it (with no handle yet the
// create judges it): a refused JSON leaves the chain and the kept settings.
- (BOOL)setVoiceChain:(NSString *)json {
  NSString *copy = [json copy];
  int rc = kVoiceOk;
  // Lock order as in createLoop: _wantLock, then _voiceLock.
  pthread_mutex_lock(&_wantLock);
  pthread_mutex_lock(&_voiceLock);
  void *h = atomic_load_explicit(&_voice, memory_order_seq_cst);
  if (h != NULL && HollowVoiceIsBound()) {
    rc = gVoiceSetSettings(h, copy.UTF8String);
  }
  if (rc == kVoiceOk) {
    _json = copy;
    _jsonVersion++;
  }
  pthread_mutex_unlock(&_voiceLock);
  pthread_mutex_unlock(&_wantLock);
  // A capture start sends the settings: that is when a failed create gets
  // another try.
  [self ensureVoice:YES];
  return rc == kVoiceOk;
}

- (void)ensureVoice:(BOOL)retryFailed {
  if (!HollowVoiceBind()) return;
  const int live = atomic_load_explicit(&_liveRate, memory_order_relaxed);
  const int rate = live > 0 ? live : kDefaultRate;
  pthread_mutex_lock(&_wantLock);
  BOOL start = NO;
  if (_json != nil) {
    _wantRate = rate;
    const BOOL have =
        atomic_load_explicit(&_voice, memory_order_seq_cst) != NULL;
    const BOOL rateMoved =
        have && live > 0 &&
        atomic_load_explicit(&_voiceRate, memory_order_relaxed) != live;
    // After a failed create only a capture start tries again, never the
    // level poll (a rate-move create included).
    const BOOL failedNoRetry =
        !retryFailed &&
        atomic_load_explicit(&_createFailed, memory_order_relaxed);
    if ((!have || rateMoved) && !failedNoRetry) {
      // A create already running picks up _wantRate when it ends.
      start = !atomic_exchange_explicit(&_createInFlight, YES,
                                        memory_order_seq_cst);
    }
  }
  pthread_mutex_unlock(&_wantLock);
  if (!start) return;
  // A strong self: the create ends before the processor can go.
  CaptureGainProcessor *strongSelf = self;
  dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
    [strongSelf createLoop];
  });
}

- (void)createLoop {
  for (;;) {
    pthread_mutex_lock(&_wantLock);
    const int rate = _wantRate > 0 ? _wantRate : kDefaultRate;
    NSString *json = _json;
    const uint64_t version = _jsonVersion;
    pthread_mutex_unlock(&_wantLock);
    void *h = gVoiceCreate(rate, json.UTF8String);
    if (h != NULL) {
      gVoiceSetMuted(h, atomic_load_explicit(&_muted, memory_order_relaxed));
      gVoiceSetHold(h, atomic_load_explicit(&_hold, memory_order_relaxed));
      [self retireVoiceHandle:[self publishVoiceHandle:h rate:rate]];
      NSLog(@"[hollow_voice] chain ready at %d Hz", rate);
    } else {
      NSLog(@"[hollow_voice] create failed at %d Hz; frames pass through",
            rate);
    }
    atomic_store_explicit(&_createFailed, h == NULL, memory_order_relaxed);
    pthread_mutex_lock(&_wantLock);
    if (h != NULL) {
      // A settings, mute or hold change that landed while the handle loaded
      // went to the old handle (or none): hand the newest to this one.
      pthread_mutex_lock(&_voiceLock);
      void *live = atomic_load_explicit(&_voice, memory_order_seq_cst);
      if (live != NULL) {
        // Settings sent while no handle existed were never judged: a
        // refusal keeps the ones this handle was made with.
        if (_jsonVersion != version &&
            gVoiceSetSettings(live, _json.UTF8String) != kVoiceOk) {
          _json = json;
        }
        gVoiceSetMuted(live, atomic_load_explicit(&_muted, memory_order_relaxed));
        gVoiceSetHold(live, atomic_load_explicit(&_hold, memory_order_relaxed));
      }
      pthread_mutex_unlock(&_voiceLock);
    }
    const BOOL again = h != NULL && _wantRate > 0 && _wantRate != rate;
    if (!again) {
      atomic_store_explicit(&_createInFlight, NO, memory_order_seq_cst);
    }
    pthread_mutex_unlock(&_wantLock);
    if (!again) return;
  }
}

- (void)setMuted:(BOOL)muted {
  atomic_store_explicit(&_muted, muted, memory_order_relaxed);
  pthread_mutex_lock(&_voiceLock);
  void *h = atomic_load_explicit(&_voice, memory_order_seq_cst);
  if (h != NULL && HollowVoiceIsBound()) gVoiceSetMuted(h, muted);
  pthread_mutex_unlock(&_voiceLock);
}

- (void)setServoHold:(BOOL)hold {
  atomic_store_explicit(&_hold, hold, memory_order_relaxed);
  pthread_mutex_lock(&_voiceLock);
  void *h = atomic_load_explicit(&_voice, memory_order_seq_cst);
  if (h != NULL && HollowVoiceIsBound()) gVoiceSetHold(h, hold);
  pthread_mutex_unlock(&_voiceLock);
}

- (void *)publishVoiceHandle:(void *)handle rate:(int)rate {
  atomic_store_explicit(&_voiceRate, rate, memory_order_relaxed);
  atomic_store_explicit(&_handleFrames, 0, memory_order_relaxed);
  return atomic_exchange_explicit(&_voice, handle, memory_order_seq_cst);
}

// Frees a replaced handle once no frame can still be inside it: an even use
// count read after the swap means every later frame loads the new handle. A
// frame stuck for 2 s keeps the old one (leaked, never freed under it).
- (void)retireVoiceHandle:(void *)old {
  if (old == NULL || !HollowVoiceIsBound()) return;
  const uint64_t seen = atomic_load_explicit(&_voiceSeq, memory_order_seq_cst);
  if (seen & 1u) {
    BOOL left = NO;
    for (int i = 0; i < 200; i++) {
      if (atomic_load_explicit(&_voiceSeq, memory_order_acquire) != seen) {
        left = YES;
        break;
      }
      usleep(10000);
    }
    if (!left) {
      NSLog(@"[hollow_voice] audio frame stuck for 2 s; old handle kept");
      return;
    }
  }
  // A barrier, not held across the free: a settings or stats call still
  // inside `old` ends first, and every later one loads the new handle.
  pthread_mutex_lock(&_voiceLock);
  pthread_mutex_unlock(&_voiceLock);
  // No frame can mark `old` any more; a later handle at its address must not
  // read as bypassed.
  void *expected = old;
  atomic_compare_exchange_strong_explicit(&_bypassed, &expected, NULL,
                                          memory_order_relaxed,
                                          memory_order_relaxed);
  gVoiceFree(old);
  atomic_fetch_add_explicit(&_retired, 1, memory_order_relaxed);
}

- (BOOL)createRunning {
  return atomic_load_explicit(&_createInFlight, memory_order_seq_cst);
}

- (int)retiredVoiceHandles {
  return atomic_load_explicit(&_retired, memory_order_relaxed);
}

- (int)lastProcessRc {
  return atomic_load_explicit(&_lastRc, memory_order_relaxed);
}

+ (NSString *)renderVoiceWav:(NSString *)inPath
                          to:(NSString *)outPath
                    settings:(NSString *)json
                   inputGate:(BOOL)inputGate
                 thresholdDb:(float)thresholdDb {
  HollowWavTake take;
  const char *why =
      HollowWavRead(fopen(inPath.fileSystemRepresentation, "rb"), &take);
  if (why == NULL) {
    why = [self renderTake:&take
                  settings:json.length > 0 ? json : @"{}"
                 inputGate:inputGate
               thresholdDb:thresholdDb];
  }
  if (why == NULL) {
    why = HollowWavWrite(fopen(outPath.fileSystemRepresentation, "wb"), &take);
  }
  if (why == NULL) {
    NSLog(@"[hollow_voice] offline render: %zu samples at %d Hz", take.count,
          take.rate);
  }
  HollowWavFree(&take);
  return why != NULL ? @(why) : nil;
}

+ (const char *)renderTake:(HollowWavTake *)take
                  settings:(NSString *)json
                 inputGate:(BOOL)inputGate
               thresholdDb:(float)thresholdDb {
  if (!HollowVoiceBind()) return "voice chain unavailable";
  const int rate = take->rate;
  if (HollowVoiceFrameRate(rate / 100) == 0) return "unsupported sample rate";
  // ONE cached offline handle per process, as in the C++ port: a create loads
  // the weights and calibrates. Only these serialized renders touch it.
  static void *offlineVoice;
  static int offlineRate;
  @synchronized(self) {
    if (offlineVoice == NULL || offlineRate != rate) {
      gVoiceFree(offlineVoice);
      offlineVoice = gVoiceCreate(rate, json.UTF8String);
      offlineRate = offlineVoice != NULL ? rate : 0;
    }
    if (offlineVoice == NULL) return "voice chain could not start";
    if (gVoiceSetSettings(offlineVoice, json.UTF8String) != kVoiceOk) {
      return "voice settings did not parse";
    }
    CaptureGainProcessor *processor = [[CaptureGainProcessor alloc] init];
    [processor setInputGate:inputGate thresholdDb:thresholdDb];
    (void)[processor publishVoiceHandle:offlineVoice rate:rate];
    [processor audioProcessingInitializeWithSampleRate:(size_t)rate channels:1];
    HollowTakeBuffer *buffer = [[HollowTakeBuffer alloc] init];
    HollowTakeRun run = {processor, buffer};
    const int ran = HollowWavProcess(take, HollowTakeFrame, &run);
    // The cache owns the handle: taken back before the processor goes.
    (void)[processor publishVoiceHandle:NULL rate:0];
    if (!ran) {
      // A handle that panicked answers 3 for good: the next render makes a
      // fresh one.
      gVoiceFree(offlineVoice);
      offlineVoice = NULL;
      offlineRate = 0;
      return "voice chain could not process this take";
    }
  }
  return NULL;
}

- (NSString *)voiceState {
  if (!HollowVoiceIsBound()) return @"unavailable";
  void *h = atomic_load_explicit(&_voice, memory_order_acquire);
  if (h != NULL) {
    return atomic_load_explicit(&_bypassed, memory_order_relaxed) == h
               ? @"bypassed"
               : @"ready";
  }
  if (atomic_load_explicit(&_createInFlight, memory_order_relaxed)) {
    return @"loading";
  }
  return atomic_load_explicit(&_createFailed, memory_order_relaxed)
             ? @"failed"
             : @"loading";
}

// getCaptureLevel's `voice` map (seam 3). The numbers appear only with a live
// handle: a missing delayMs means "unknown", never zero.
- (NSDictionary<NSString *, id> *)voiceMap:(const HollowVoiceStats *)st {
  NSString *state = [self voiceState];
  const int rc = atomic_load_explicit(&_lastRc, memory_order_relaxed);
  const int skipped = atomic_load_explicit(&_shapeSkips, memory_order_relaxed);
  const int seen = atomic_load_explicit(&_handleFrames, memory_order_relaxed);
  const int raw = atomic_load_explicit(&_rawFrames, memory_order_relaxed);
  if (st == NULL) {
    return @{
      @"state" : state,
      @"rc" : @(rc),
      @"engine" : @"off",
      @"fallback" : [state isEqualToString:@"loading"] ? @"none" : @"error",
      @"frames" : @0,
      @"skipped" : @(skipped),
      @"seen" : @(seen),
      @"raw" : @(raw),
    };
  }
  const int e = st->engine >= 0 && st->engine <= 2 ? st->engine : 0;
  const int f = st->fallback >= 0 && st->fallback <= 4 ? st->fallback : 3;
  return @{
    @"state" : state,
    @"rc" : @(rc),
    @"engine" : kVoiceEngines[e],
    @"fallback" : kVoiceFallbacks[f],
    @"nsMs" : @((double)st->ns_ms_ema),
    @"nsMsP99" : @((double)st->ns_ms_p99),
    @"vad" : @((double)st->vad),
    @"inputDb" : @((double)st->input_db),
    @"outputDb" : @((double)st->output_db),
    @"levelerDb" : @((double)st->leveler_db),
    @"upwardDb" : @((double)st->upward_db),
    @"compGrDb" : @((double)st->comp_gr_db),
    @"limiterGrDb" : @((double)st->limiter_gr_db),
    @"deessGrDb" : @((double)st->deess_gr_db),
    @"delayMs" : @((double)st->delay_ms),
    @"frames" : @(st->frames),
    @"skipped" : @(skipped),
    @"seen" : @(seen),
    @"raw" : @(raw),
  };
}

- (NSDictionary<NSString *, id> *)captureLevel {
  [self ensureVoice:NO];
  HollowVoiceStats st;
  memset(&st, 0, sizeof(st));
  st.size = sizeof(st);
  BOOL haveStats = NO;
  pthread_mutex_lock(&_voiceLock);
  void *h = atomic_load_explicit(&_voice, memory_order_seq_cst);
  if (h != NULL && HollowVoiceIsBound()) {
    haveStats = gVoiceStats(h, &st) == kVoiceOk;
  }
  pthread_mutex_unlock(&_voiceLock);
  return @{
    @"levelDb" : @((double)atomic_load_explicit(&_levelDb,
                                                memory_order_relaxed)),
    @"vad" : @(haveStats ? (double)st.vad : -1.0),
    @"gateOpen" : @(atomic_load_explicit(&_inputGateOpen,
                                         memory_order_relaxed)),
    @"inputDb" : @((double)atomic_load_explicit(&_inputGateLevelDb,
                                                memory_order_relaxed)),
    @"voice" : [self voiceMap:haveStats ? &st : NULL],
    @"rate" : @(atomic_load_explicit(&_liveRate, memory_order_relaxed)),
    @"channels" : @(atomic_load_explicit(&_lastChannels, memory_order_relaxed)),
    @"bufferSize" : @(atomic_load_explicit(&_lastFrames, memory_order_relaxed)),
    @"chainEmaMs" : @((double)atomic_load_explicit(&_chainMsEma,
                                                   memory_order_relaxed)),
    @"captureGaps" : @(atomic_load_explicit(&_captureGaps,
                                            memory_order_relaxed)),
    @"worstGapMs" : @(atomic_load_explicit(&_worstGapMs,
                                           memory_order_relaxed)),
  };
}

- (void)setInputGate:(BOOL)enabled thresholdDb:(float)thresholdDb {
  atomic_store_explicit(&_inputGateDb, thresholdDb, memory_order_relaxed);
  // Release: the audio thread that sees the switch sees its threshold.
  atomic_store_explicit(&_inputGate, enabled, memory_order_release);
}

- (BOOL)inputGateOpen {
  return atomic_load_explicit(&_inputGateOpen, memory_order_relaxed);
}

- (float)inputGateLevelDb {
  return atomic_load_explicit(&_inputGateLevelDb, memory_order_relaxed);
}

#pragma mark - ExternalAudioProcessingDelegate

- (void)audioProcessingInitializeWithSampleRate:(size_t)sampleRateHz
                                       channels:(size_t)channels {
  (void)channels;
  if ((int)sampleRateHz > 0) _sampleRate = (int)sampleRateHz;
  atomic_store_explicit(&_liveRate, _sampleRate, memory_order_relaxed);
  // Fresh stream: idle time since the last capture session is not a capture
  // gap, and the chain starts from clean state with its settings.
  _lastProcessMs = 0.0;
  _inputGateRan = NO;
  _inputGateFresh = YES;
  _resetPending = YES;
  // The readings describe this stream from here on.
  atomic_store_explicit(&_lastRc, kVoiceOk, memory_order_relaxed);
}

// One frame of channel 0 through the voice handle, inside the seq bracket;
// a second channel (voice capture stereo is duplicated mono) takes a copy.
// The frame runs at its own 10 ms rate; a size that names no rate passes
// through, reported as rc 4 and counted, so the app never reads a chain that
// does not run as one that does.
- (void)processVoice:(RTC_OBJC_TYPE(RTCAudioBuffer) *)audioBuffer
              frames:(int)frames
            channels:(int)channels {
  // Odd while this frame may hold the handle: retireVoiceHandle: frees a
  // replaced handle only once it reads an even count after the swap.
  atomic_fetch_add_explicit(&_voiceSeq, 1, memory_order_seq_cst);
  _Atomic(uint64_t) *seqExit __attribute__((cleanup(HollowVoiceSeqExit))) =
      &_voiceSeq;
  (void)seqExit;
  void *h = atomic_load_explicit(&_voice, memory_order_seq_cst);
  if (h == NULL || !HollowVoiceIsBound()) {
    atomic_store_explicit(
        &_rawFrames, atomic_load_explicit(&_rawFrames, memory_order_relaxed) + 1,
        memory_order_relaxed);
    return;
  }
  // A panicked handle stays alone until a new one is published.
  if (atomic_load_explicit(&_bypassed, memory_order_relaxed) == h) return;
  if (_resetPending) {
    _resetPending = NO;
    gVoiceReset(h);
    atomic_store_explicit(&_handleFrames, 0, memory_order_relaxed);
  }
  atomic_store_explicit(
      &_handleFrames,
      atomic_load_explicit(&_handleFrames, memory_order_relaxed) + 1,
      memory_order_relaxed);
  float *ch0 = [audioBuffer rawBufferForChannel:0];
  const int rate = HollowVoiceFrameRate(frames);
  int rc = 4;
  if (ch0 == NULL || rate == 0) {
    atomic_store_explicit(
        &_shapeSkips,
        atomic_load_explicit(&_shapeSkips, memory_order_relaxed) + 1,
        memory_order_relaxed);
  } else {
    rc = gVoiceProcess(h, ch0, frames, rate);
  }
  atomic_store_explicit(&_lastRc, rc, memory_order_relaxed);
  if (rc == kVoiceOk || rc == kVoiceEngineError) {
    if (rc == kVoiceOk && channels >= 2) {
      float *ch1 = [audioBuffer rawBufferForChannel:1];
      if (ch1 != NULL) memcpy(ch1, ch0, (size_t)frames * sizeof(float));
    }
    return;
  }
  // A panic would repeat every frame: pass through until a new handle.
  if (rc == kVoicePanic) {
    atomic_store_explicit(&_bypassed, h, memory_order_relaxed);
  }
  if (!_rcLogged) {
    _rcLogged = YES;
    NSLog(@"[hollow_voice] process rc=%d (rate=%d frames=%d); frame untouched",
          rc, _sampleRate, frames);
  }
}

- (void)audioProcessingProcess:(RTC_OBJC_TYPE(RTCAudioBuffer) *)audioBuffer {
  // [SENTINEL] capture-gap detector: >30 ms between process calls (3 lost
  // 10 ms frames) = a HAL stall (the mute-churn signature) seen from the
  // audio side. Log-once; counter + worst ride the status map. KEEP IN SYNC
  // with the C++ and Java ports.
  const double chainT0 = HollowVoiceNowMs();
  if (_lastProcessMs > 0) {
    const double gapMs = chainT0 - _lastProcessMs;
    if (gapMs > 30.0) {
      atomic_store_explicit(
          &_captureGaps,
          atomic_load_explicit(&_captureGaps, memory_order_relaxed) + 1,
          memory_order_relaxed);
      if ((int)gapMs >
          atomic_load_explicit(&_worstGapMs, memory_order_relaxed)) {
        atomic_store_explicit(&_worstGapMs, (int)gapMs,
                              memory_order_relaxed);
      }
      if (!_captureGapLogged) {
        _captureGapLogged = YES;
        NSLog(@"[SENTINEL] capture gap %.0fms (first this session; "
              @"counting further gaps in status)",
              gapMs);
      }
    }
  }
  _lastProcessMs = chainT0;
  const int frames = (int)audioBuffer.frames;
  const int channels = (int)audioBuffer.channels;
  atomic_store_explicit(&_lastFrames, frames, memory_order_relaxed);
  atomic_store_explicit(&_lastChannels, channels, memory_order_relaxed);

  // Read once per frame: a toggle mid-frame must not judge one half and
  // scale the other.
  const BOOL inputGate =
      atomic_load_explicit(&_inputGate, memory_order_acquire);
  if (inputGate) [self measureInputGate:audioBuffer];
  [self measureCaptureLevel:audioBuffer frames:frames];
  [self processVoice:audioBuffer frames:frames channels:channels];
  if (inputGate) {
    [self applyInputGate:audioBuffer];
  } else if (_inputGateRan) {
    [self releaseInputGate:audioBuffer];
  }
  _inputGateFresh = NO;

  // [SENTINEL] whole-process cost EMA, 100-frame warmup grace. Budget is
  // 10 ms/frame; sustained >2 ms is an anomaly worth one line. Never bails.
  const float chainMs = (float)(HollowVoiceNowMs() - chainT0);
  const int chainFrames =
      atomic_load_explicit(&_chainFrames, memory_order_relaxed) + 1;
  atomic_store_explicit(&_chainFrames, chainFrames, memory_order_relaxed);
  const float chainEma =
      chainFrames == 1
          ? chainMs
          : 0.98f * atomic_load_explicit(&_chainMsEma,
                                         memory_order_relaxed) +
                0.02f * chainMs;
  atomic_store_explicit(&_chainMsEma, chainEma, memory_order_relaxed);
  if (!_chainOverrunLogged && chainFrames > 100 && chainEma > 2.0f) {
    _chainOverrunLogged = YES;
    NSLog(@"[SENTINEL] audio chain sustained %.2f ms/frame (10 ms budget)",
          chainEma);
  }
}

// Frame RMS of channel 0 as it reaches the processor (before the chain),
// into a decaying peak-hold, dBFS. Keep the constants in sync with the C++
// port.
- (void)measureCaptureLevel:(RTC_OBJC_TYPE(RTCAudioBuffer) *)audioBuffer
                     frames:(int)frames {
  static const float kLevelDecayDbPerFrame = 0.4f;  // 40 dB/s at 10 ms
  static const float kLevelFloorDb = -100.0f;
  float held = atomic_load_explicit(&_levelDb, memory_order_relaxed);
  held -= kLevelDecayDbPerFrame;
  const float *samples = [audioBuffer rawBufferForChannel:0];
  if (samples != NULL && frames > 0) {
    double sumsq = 0.0;
    for (int i = 0; i < frames; i++) {
      const double v = (double)samples[i];
      sumsq += v * v;
    }
    const float rms = (float)sqrt(sumsq / (double)frames);
    const float rmsDb = 20.0f * log10f(fmaxf(rms, kLogFloor) / kFullScale);
    if (rmsDb > held) held = rmsDb;  // instant attack
  }
  if (held < kLevelFloorDb) held = kLevelFloorDb;
  atomic_store_explicit(&_levelDb, held, memory_order_relaxed);
}

// Input gate (#160) timing, as in the C++ port: the hold carries a word's
// quiet tail and the gaps between words, the open ramp keeps the onset
// without a click, the close fade runs once the hold is over, and a frame is
// judged in 2.5 ms blocks so a late onset opens where it starts.
static const int kInputGateHoldFrames = 40;  // 400 ms
static const float kInputGateOpenMs = 5.0f;
static const float kInputGateCloseMs = 25.0f;
static const float kInputGateBlockMs = 2.5f;

// Port of the C++ RampInputGate: scales n samples by a gain moving toward
// `before` until sample `from`, then toward `after`; returns the end gain.
static float RampInputGate(float *x, int n, float g, float before, int from,
                           float after, float up, float down) {
  for (int i = 0; i < n; i++) {
    const float target = i < from ? before : after;
    if (g < target) {
      g = fminf(target, g + up);
    } else if (g > target) {
      g = fmaxf(target, g - down);
    }
    x[i] *= g;
  }
  return g;
}

- (float)inputGateSamplesPerMs {
  const float perMs = (float)_sampleRate / 1000.0f;
  return perMs < 1.0f ? 1.0f : perMs;
}

// Port of FlutterCaptureGainProcessor::MeasureInputGate: channel 0 as it
// reaches the processor (before the denoiser and the chain), judged in
// blocks, into this frame's onset and the meter's decaying peak-hold.
- (void)measureInputGate:(RTC_OBJC_TYPE(RTCAudioBuffer) *)audioBuffer {
  if (!_inputGateRan) {
    // Switched on: a stream that just started is closed until something is
    // loud; one already sending fades out from full sound, never a click.
    _inputGateRan = YES;
    _inputGateHoldLeft = 0;
    _inputGateGain = _inputGateFresh ? 0.0f : 1.0f;
  }
  const float threshold =
      atomic_load_explicit(&_inputGateDb, memory_order_relaxed);
  const int frames = (int)audioBuffer.frames;
  const float *samples = [audioBuffer rawBufferForChannel:0];
  int block = (int)([self inputGateSamplesPerMs] * kInputGateBlockMs + 0.5f);
  if (block < 1) block = 1;
  double total = 0.0;
  int onset = -1;
  if (samples != NULL) {
    for (int start = 0; start < frames; start += block) {
      const int stop = start + block < frames ? start + block : frames;
      double sumsq = 0.0;
      for (int i = start; i < stop; i++) {
        const double v = (double)samples[i];
        sumsq += v * v;
      }
      total += sumsq;
      if (onset < 0) {
        const float rms = (float)sqrt(sumsq / (double)(stop - start));
        const float db = 20.0f * log10f(fmaxf(rms, kLogFloor) / kFullScale);
        if (db >= threshold) onset = start;
      }
    }
  }
  _inputGateOnset = onset;
  const float rms =
      (samples != NULL && frames > 0) ? (float)sqrt(total / (double)frames)
                                      : 0.0f;
  const float db = 20.0f * log10f(fmaxf(rms, kLogFloor) / kFullScale);
  float held =
      atomic_load_explicit(&_inputGateLevelDb, memory_order_relaxed) - 0.4f;
  if (db > held) held = db;
  if (held < -100.0f) held = -100.0f;
  atomic_store_explicit(&_inputGateLevelDb, held, memory_order_relaxed);
}

// Port of FlutterCaptureGainProcessor::ApplyInputGate: the same ramp run
// over every channel from the same start.
- (void)applyInputGate:(RTC_OBJC_TYPE(RTCAudioBuffer) *)audioBuffer {
  const float before = _inputGateHoldLeft > 0 ? 1.0f : 0.0f;
  float after;
  int from = 0;
  BOOL open;
  if (_inputGateOnset >= 0) {
    from = _inputGateOnset;
    after = 1.0f;
    _inputGateHoldLeft = kInputGateHoldFrames;
    open = YES;
  } else if (_inputGateHoldLeft > 0) {
    _inputGateHoldLeft--;
    after = 1.0f;
    open = YES;
  } else {
    after = 0.0f;
    open = NO;
  }
  atomic_store_explicit(&_inputGateOpen, open, memory_order_relaxed);
  const float perMs = [self inputGateSamplesPerMs];
  [self rampInputGate:audioBuffer
               before:before
                 from:from
                after:after
                   up:1.0f / (kInputGateOpenMs * perMs)
                 down:1.0f / (kInputGateCloseMs * perMs)];
}

// Port of FlutterCaptureGainProcessor::ReleaseInputGate.
- (void)releaseInputGate:(RTC_OBJC_TYPE(RTCAudioBuffer) *)audioBuffer {
  atomic_store_explicit(&_inputGateOpen, YES, memory_order_relaxed);
  atomic_store_explicit(&_inputGateLevelDb, -100.0f, memory_order_relaxed);
  if (_inputGateGain < 1.0f) {
    const float up = 1.0f / (kInputGateOpenMs * [self inputGateSamplesPerMs]);
    [self rampInputGate:audioBuffer before:1.0f from:0 after:1.0f up:up down:up];
  }
  // Pure pass-through from here on: the buffer is not touched again.
  if (_inputGateGain >= 1.0f) _inputGateRan = NO;
}

- (void)rampInputGate:(RTC_OBJC_TYPE(RTCAudioBuffer) *)audioBuffer
               before:(float)before
                 from:(int)from
                after:(float)after
                   up:(float)up
                 down:(float)down {
  const int frames = (int)audioBuffer.frames;
  const int channels = (int)audioBuffer.channels;
  const float g = _inputGateGain;
  float end = g;
  for (int ch = 0; ch < channels; ch++) {
    float *samples = [audioBuffer rawBufferForChannel:ch];
    if (samples == NULL) continue;
    end = RampInputGate(samples, frames, g, before, from, after, up, down);
  }
  _inputGateGain = end;
}

- (void)audioProcessingRelease {
}

@end
