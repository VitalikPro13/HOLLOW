#import "MacRecordingAudio.h"

#import <AudioToolbox/AudioToolbox.h>
#import <os/lock.h>
#import <stdatomic.h>

static const double kRate = 48000.0;
// Two seconds of stereo timeline; a source further ahead of the reader drops.
static const int64_t kRingFrames = 96000;
static const int64_t kChunkFrames = 4800;
// A stamped source whose stamps leave its contiguous position by more than
// this re-anchors on its stamp (a gap in delivery, a restarted source).
static const int64_t kReanchorFrames = 2400;
// An unstamped source running this far ahead of real time starts again from
// its arrival (its clock outran ours).
static const int64_t kAheadFrames = 24000;
static const NSUInteger kMaxOpusBytes = 4000;
static const NSUInteger kMaxOpusSamples = 5760;

const NSUInteger kMacRecordingMaxShares = 16;

static NSString *const kSystem = @"system";
static NSString *const kMic = @"mic";
static NSString *const kCall = @"call";
static NSString *const kShare = @"share";

NSUInteger MacRecordingOpusSamples(const uint8_t *data, NSUInteger length) {
  if (data == NULL || length < 1 || length > kMaxOpusBytes) return 0;
  const unsigned config = data[0] >> 3;
  // Frame length in 1/400 s (2.5 ms) units, per configuration (RFC 6716 3.1).
  unsigned quarterMs;
  if (config < 12) {
    static const unsigned silk[4] = {4, 8, 16, 24};  // 10, 20, 40, 60 ms
    quarterMs = silk[config & 3];
  } else if (config < 16) {
    quarterMs = (config & 1) ? 8 : 4;  // 20 or 10 ms
  } else {
    static const unsigned celt[4] = {1, 2, 4, 8};  // 2.5, 5, 10, 20 ms
    quarterMs = celt[config & 3];
  }
  unsigned frames;
  switch (data[0] & 3) {
    case 0: frames = 1; break;
    case 1:
    case 2: frames = 2; break;
    default:
      if (length < 2) return 0;
      frames = data[1] & 0x3F;
      break;
  }
  const NSUInteger samples = (NSUInteger)frames * quarterMs * 120;
  return (samples == 0 || samples > kMaxOpusSamples) ? 0 : samples;
}

@implementation MacRecordingAudio

+ (SCContentFilter *)soundFilterForDisplay:(SCDisplay *)display {
  return [[SCContentFilter alloc] initWithDisplay:display
                            excludingApplications:@[]
                                 exceptingWindows:@[]];
}

@end

#pragma mark - Opus

/// Decodes one share's Opus packets to interleaved int16 stereo at 48 kHz.
@interface MacRecordingOpusDecoder : NSObject {
 @public
  uint64_t _builds;
}
- (nullable NSData *)decode:(NSData *)packet samples:(NSUInteger)samples;
@end

typedef struct {
  const void *data;
  UInt32 length;
  BOOL given;
  AudioStreamPacketDescription desc;
} OpusFeed;

static OSStatus FeedOnePacket(AudioConverterRef converter, UInt32 *ioPackets,
                              AudioBufferList *ioData,
                              AudioStreamPacketDescription **outDesc, void *user) {
  OpusFeed *feed = user;
  if (feed->given) {
    *ioPackets = 0;
    return 1;  // nothing more this call; the converter stays usable
  }
  feed->given = YES;
  ioData->mNumberBuffers = 1;
  ioData->mBuffers[0].mData = (void *)feed->data;
  ioData->mBuffers[0].mDataByteSize = feed->length;
  ioData->mBuffers[0].mNumberChannels = 2;
  feed->desc.mStartOffset = 0;
  feed->desc.mVariableFramesInPacket = 0;
  feed->desc.mDataByteSize = feed->length;
  if (outDesc) *outDesc = &feed->desc;
  *ioPackets = 1;
  return noErr;
}

// Packet lengths one share may use; a share that keeps switching never
// costs a converter build per packet.
static const NSUInteger kMaxOpusLengthsPerShare = 4;

@implementation MacRecordingOpusDecoder {
  // One converter per packet length (Apple's decoder takes one duration).
  NSMutableDictionary<NSNumber *, NSValue *> *_converters;
}

- (instancetype)init {
  self = [super init];
  if (self) _converters = [NSMutableDictionary dictionary];
  return self;
}

- (void)dealloc {
  for (NSValue *v in _converters.allValues) {
    AudioConverterDispose((AudioConverterRef)v.pointerValue);
  }
}

/// The converter for packets of [samples], built once per length; NULL past
/// kMaxOpusLengthsPerShare lengths or when the system has no decoder.
- (AudioConverterRef)converterFor:(NSUInteger)samples {
  NSValue *held = _converters[@(samples)];
  if (held != nil) return (AudioConverterRef)held.pointerValue;
  if (_converters.count >= kMaxOpusLengthsPerShare) return NULL;
  AudioStreamBasicDescription opus = {0};
  opus.mSampleRate = kRate;
  opus.mFormatID = kAudioFormatOpus;
  opus.mChannelsPerFrame = 2;
  opus.mFramesPerPacket = (UInt32)samples;
  AudioStreamBasicDescription pcm = {0};
  pcm.mSampleRate = kRate;
  pcm.mFormatID = kAudioFormatLinearPCM;
  pcm.mFormatFlags = kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked;
  pcm.mBytesPerPacket = 4;
  pcm.mFramesPerPacket = 1;
  pcm.mBytesPerFrame = 4;
  pcm.mChannelsPerFrame = 2;
  pcm.mBitsPerChannel = 16;
  AudioConverterRef converter = NULL;
  if (AudioConverterNew(&opus, &pcm, &converter) != noErr) return NULL;
  _converters[@(samples)] = [NSValue valueWithPointer:converter];
  _builds++;
  return converter;
}

- (nullable NSData *)decode:(NSData *)packet samples:(NSUInteger)samples {
  AudioConverterRef converter = [self converterFor:samples];
  if (converter == NULL) return nil;
  NSMutableData *out = [NSMutableData dataWithLength:samples * 4];
  AudioBufferList abl;
  abl.mNumberBuffers = 1;
  abl.mBuffers[0].mNumberChannels = 2;
  abl.mBuffers[0].mDataByteSize = (UInt32)(samples * 4);
  abl.mBuffers[0].mData = out.mutableBytes;
  OpusFeed feed = {packet.bytes, (UInt32)packet.length, NO, {0}};
  UInt32 frames = (UInt32)samples;
  OSStatus s = AudioConverterFillComplexBuffer(converter, FeedOnePacket, &feed, &frames, &abl,
                                               NULL);
  if ((s != noErr && s != 1) || frames == 0) return nil;
  out.length = (NSUInteger)frames * 4;
  return out;
}

@end

#pragma mark - Mixer

@interface MixLane : NSObject {
 @public
  int64_t next;  // absolute frame its next sample lands on; -1 = unanchored
  double pos;    // resampler position in input frames, relative to `last`
  float last[2];
  BOOL haveLast;
  uint64_t frames;
  float peak;
}
@end
@implementation MixLane
- (instancetype)init {
  self = [super init];
  if (self) next = -1;
  return self;
}
@end

@implementation MacRecordingAudioMixer {
  os_unfair_lock _lock;
  float *_ring;  // interleaved stereo, kRingFrames frames
  BOOL _started;
  CMTime _base;
  int64_t _readPos;
  int64_t _latencyFrames;
  NSMutableDictionary<NSString *, MixLane *> *_lanes;
  NSMutableDictionary<NSString *, MacRecordingOpusDecoder *> *_decoders;  // under _shareLock
  os_unfair_lock _shareLock;
  uint64_t _unreadable;  // under _lock
  uint64_t _endedShareFrames;
  uint64_t _endedBuilds;  // under _shareLock
  _Atomic uint64_t _busyDrops;
  _Atomic uint64_t _shareAhead;
  _Atomic uint64_t _rtUnreadable;
  float _endedSharePeak;
  CMAudioFormatDescriptionRef _outFormat;
  BOOL (^_sink)(CMSampleBufferRef);
}

@synthesize framesWritten = _framesWritten;
@synthesize chunksRefused = _chunksRefused;

- (instancetype)initWithLatency:(CMTime)latency sink:(BOOL (^)(CMSampleBufferRef))sink {
  self = [super init];
  if (self) {
    _lock = OS_UNFAIR_LOCK_INIT;
    _shareLock = OS_UNFAIR_LOCK_INIT;
    _ring = calloc((size_t)kRingFrames * 2, sizeof(float));
    _latencyFrames = (int64_t)llround(CMTimeGetSeconds(latency) * kRate);
    if (_latencyFrames < 0) _latencyFrames = 0;
    _lanes = [NSMutableDictionary dictionary];
    _decoders = [NSMutableDictionary dictionary];
    _sink = [sink copy];
    AudioStreamBasicDescription asbd = {0};
    asbd.mSampleRate = kRate;
    asbd.mFormatID = kAudioFormatLinearPCM;
    asbd.mFormatFlags = kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked;
    asbd.mBytesPerPacket = 4;
    asbd.mFramesPerPacket = 1;
    asbd.mBytesPerFrame = 4;
    asbd.mChannelsPerFrame = 2;
    asbd.mBitsPerChannel = 16;
    AudioChannelLayout layout = {0};
    layout.mChannelLayoutTag = kAudioChannelLayoutTag_Stereo;
    CMAudioFormatDescriptionCreate(kCFAllocatorDefault, &asbd, sizeof(layout), &layout, 0,
                                   NULL, NULL, &_outFormat);
  }
  return self;
}

- (void)dealloc {
  free(_ring);
  if (_outFormat) CFRelease(_outFormat);
}

- (void)startAt:(CMTime)hostTime {
  os_unfair_lock_lock(&_lock);
  memset(_ring, 0, (size_t)kRingFrames * 2 * sizeof(float));
  _base = hostTime;
  _readPos = 0;
  for (MixLane *lane in _lanes.allValues) {
    lane->next = -1;
  }
  _started = CMTIME_IS_VALID(hostTime);
  os_unfair_lock_unlock(&_lock);
}

/// Frames from the timeline's start to [t]; meaningful only once started.
- (int64_t)indexOf:(CMTime)t {
  return (int64_t)llround(CMTimeGetSeconds(CMTimeSubtract(t, _base)) * kRate);
}

- (void)countUnreadable {
  os_unfair_lock_lock(&_lock);
  _unreadable++;
  os_unfair_lock_unlock(&_lock);
}

/// [sampleBuffer] as interleaved float stereo (malloc'd, caller frees), or
/// NULL for a format we do not read.
static float *CopyStereo(CMSampleBufferRef sampleBuffer, int64_t *outFrames, double *outRate) {
  CMFormatDescriptionRef fmt = CMSampleBufferGetFormatDescription(sampleBuffer);
  const AudioStreamBasicDescription *a =
      fmt ? CMAudioFormatDescriptionGetStreamBasicDescription(fmt) : NULL;
  if (a == NULL || a->mFormatID != kAudioFormatLinearPCM || a->mSampleRate < 8000 ||
      a->mSampleRate > 192000 || a->mChannelsPerFrame == 0 ||
      (a->mFormatFlags & kAudioFormatFlagIsBigEndian)) {
    return NULL;
  }
  const BOOL isFloat = (a->mFormatFlags & kAudioFormatFlagIsFloat) != 0;
  const BOOL isInt16 = !isFloat && (a->mFormatFlags & kAudioFormatFlagIsSignedInteger) &&
                       a->mBitsPerChannel == 16;
  if (!(isFloat && a->mBitsPerChannel == 32) && !isInt16) return NULL;
  const BOOL planar = (a->mFormatFlags & kAudioFormatFlagIsNonInterleaved) != 0;
  const UInt32 channels = a->mChannelsPerFrame;
  const size_t sampleBytes = isFloat ? 4 : 2;

  size_t ablSize = 0;
  CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(sampleBuffer, &ablSize, NULL, 0, NULL,
                                                          NULL, 0, NULL);
  if (ablSize < sizeof(AudioBufferList)) ablSize = sizeof(AudioBufferList);
  AudioBufferList *abl = malloc(ablSize);
  if (abl == NULL) return NULL;
  CMBlockBufferRef block = NULL;
  OSStatus s = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
      sampleBuffer, NULL, abl, ablSize, kCFAllocatorDefault, kCFAllocatorDefault,
      kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment, &block);
  if (s != noErr || block == NULL || abl->mNumberBuffers == 0) {
    free(abl);
    if (block) CFRelease(block);
    return NULL;
  }
  int64_t frames = (int64_t)CMSampleBufferGetNumSamples(sampleBuffer);
  if (planar) {
    if (abl->mNumberBuffers < channels) frames = 0;
    for (UInt32 c = 0; c < MIN(channels, abl->mNumberBuffers); c++) {
      frames = MIN(frames, (int64_t)(abl->mBuffers[c].mDataByteSize / sampleBytes));
    }
  } else {
    frames = MIN(frames, (int64_t)(abl->mBuffers[0].mDataByteSize / (sampleBytes * channels)));
  }
  float *out = frames > 0 ? malloc((size_t)frames * 2 * sizeof(float)) : NULL;
  if (out != NULL) {
    const UInt32 right = channels >= 2 ? 1 : 0;
    for (int64_t i = 0; i < frames; i++) {
      for (UInt32 side = 0; side < 2; side++) {
        const UInt32 c = side == 0 ? 0 : right;
        const void *base = planar ? abl->mBuffers[c].mData : abl->mBuffers[0].mData;
        const int64_t at = planar ? i : i * channels + c;
        out[i * 2 + side] = isFloat ? ((const float *)base)[at]
                                    : ((const int16_t *)base)[at] / 32768.0f;
      }
    }
  }
  CFRelease(block);
  free(abl);
  *outFrames = out ? frames : 0;
  *outRate = a->mSampleRate;
  return out;
}

/// [n] frames of [pcm] (interleaved stereo at [rate]) resampled to 48 kHz
/// through [lane]'s resampler; malloc'd, caller frees.
static float *To48k(MixLane *lane, const float *pcm, int64_t n, double rate, int64_t *outN) {
  if (fabs(rate - kRate) < 0.5) {
    float *copy = malloc((size_t)n * 2 * sizeof(float));
    if (copy) memcpy(copy, pcm, (size_t)n * 2 * sizeof(float));
    if (n > 0) {
      lane->last[0] = pcm[(n - 1) * 2];
      lane->last[1] = pcm[(n - 1) * 2 + 1];
      lane->haveLast = YES;
    }
    *outN = copy ? n : 0;
    return copy;
  }
  const double step = rate / kRate;
  const int64_t cap = (int64_t)ceil((double)(n + 1) / step) + 2;
  float *out = malloc((size_t)cap * 2 * sizeof(float));
  if (out == NULL || n <= 0) {
    *outN = 0;
    return out;
  }
  if (!lane->haveLast) {
    lane->last[0] = pcm[0];
    lane->last[1] = pcm[1];
    lane->haveLast = YES;
    lane->pos = 0;
  }
  // Input index -1 is the previous buffer's last frame.
  double pos = lane->pos - 1.0;
  int64_t m = 0;
  while (pos <= (double)(n - 1) && m < cap) {
    const int64_t i = (int64_t)floor(pos);
    const float frac = (float)(pos - (double)i);
    for (int side = 0; side < 2; side++) {
      const float a = i < 0 ? lane->last[side] : pcm[i * 2 + side];
      const float b = (i + 1 <= n - 1) ? pcm[(i + 1) * 2 + side] : a;
      out[m * 2 + side] = a + (b - a) * frac;
    }
    m++;
    pos += step;
  }
  lane->pos = pos - (double)(n - 1);
  lane->last[0] = pcm[(n - 1) * 2];
  lane->last[1] = pcm[(n - 1) * 2 + 1];
  *outN = m;
  return out;
}

/// Takes the mixer lock; a caller that must never wait (WebRTC's render
/// thread) only tries, and its buffer is dropped and counted when busy.
- (BOOL)lockWaiting:(BOOL)wait {
  if (wait) {
    os_unfair_lock_lock(&_lock);
    return YES;
  }
  if (os_unfair_lock_trylock(&_lock)) return YES;
  atomic_fetch_add(&_busyDrops, 1);
  return NO;
}

/// Mixes [n] frames of [pcm] (interleaved stereo at [rate]) into the lane
/// [name]. [stamp] is the host time of its first frame, or invalid for a
/// lane placed where it arrives. Each lane has ONE producer (its own queue,
/// or the render thread for the call), so its resampler runs outside the
/// lock.
- (void)pushStereo:(const float *)pcm
            frames:(int64_t)n
              rate:(double)rate
              lane:(NSString *)name
             stamp:(CMTime)stamp
               now:(CMTime)now
              wait:(BOOL)wait {
  if (n <= 0) return;
  float peak = 0;
  for (int64_t i = 0; i < n * 2; i++) peak = MAX(peak, fabsf(pcm[i]));

  if (![self lockWaiting:wait]) return;
  if (!_started) {
    os_unfair_lock_unlock(&_lock);
    return;
  }
  MixLane *lane = _lanes[name];
  if (lane == nil) {
    lane = [MixLane new];
    _lanes[name] = lane;
  }
  os_unfair_lock_unlock(&_lock);

  int64_t m = 0;
  float *mixed = To48k(lane, pcm, n, rate, &m);
  if (mixed == NULL || m <= 0) {
    free(mixed);
    return;
  }
  if (![self lockWaiting:wait]) {
    free(mixed);
    return;
  }
  if (_started) {
    const int64_t nowIdx = [self indexOf:now];
    const int64_t arrived = MAX(_readPos, nowIdx - m);
    int64_t at = lane->next;
    if (CMTIME_IS_NUMERIC(stamp)) {
      const int64_t stampIdx = [self indexOf:stamp];
      // A stamp off the host clock (more than a second from now) is not used.
      const BOOL sane = llabs(stampIdx - nowIdx) < (int64_t)kRate;
      if (at < 0) {
        at = sane ? stampIdx : arrived;
      } else if (sane && llabs(stampIdx - at) > kReanchorFrames) {
        at = stampIdx;
      }
      if (at + m <= _readPos || at > nowIdx + (int64_t)kRate) at = arrived;
    } else {
      if (at < 0 || at + m <= _readPos || at > nowIdx + kAheadFrames) at = arrived;
    }
    for (int64_t i = 0; i < m; i++) {
      const int64_t f = at + i;
      if (f < _readPos || f >= _readPos + kRingFrames) continue;
      const int64_t slot = f % kRingFrames;
      _ring[slot * 2] += mixed[i * 2];
      _ring[slot * 2 + 1] += mixed[i * 2 + 1];
    }
    lane->next = at + m;
    lane->frames += (uint64_t)m;
    lane->peak = MAX(lane->peak, peak);
  }
  os_unfair_lock_unlock(&_lock);
  free(mixed);
}

- (void)pushSample:(CMSampleBufferRef)sampleBuffer now:(CMTime)now lane:(NSString *)lane {
  if (sampleBuffer == NULL || !CMSampleBufferIsValid(sampleBuffer)) return;
  int64_t n = 0;
  double rate = 0;
  float *pcm = CopyStereo(sampleBuffer, &n, &rate);
  if (pcm == NULL) {
    [self countUnreadable];
    return;
  }
  [self pushStereo:pcm
            frames:n
              rate:rate
              lane:lane
             stamp:CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
               now:now
              wait:YES];
  free(pcm);
}

- (void)pushSystem:(CMSampleBufferRef)sampleBuffer now:(CMTime)now {
  [self pushSample:sampleBuffer now:now lane:kSystem];
}

- (void)pushCall:(AVAudioPCMBuffer *)buffer now:(CMTime)now {
  [self pushBuffer:buffer now:now lane:kCall];
}

- (void)pushMic:(AVAudioPCMBuffer *)buffer now:(CMTime)now {
  [self pushBuffer:buffer now:now lane:kMic];
}

/// One buffer from WebRTC's audio processing (a real-time thread, never
/// blocked), at the rate it reports, placed where it arrives.
- (void)pushBuffer:(AVAudioPCMBuffer *)buffer now:(CMTime)now lane:(NSString *)lane {
  AVAudioFormat *fmt = buffer.format;
  const AVAudioFrameCount n = buffer.frameLength;
  const AVAudioChannelCount channels = fmt.channelCount;
  const double rate = fmt.sampleRate;
  if (n == 0 || channels == 0 || rate < 8000 || rate > 192000) {
    atomic_fetch_add(&_rtUnreadable, 1);
    return;
  }
  const BOOL interleaved = fmt.isInterleaved;
  float *pcm = malloc((size_t)n * 2 * sizeof(float));
  if (pcm == NULL) return;
  const AVAudioChannelCount right = channels >= 2 ? 1 : 0;
  BOOL read = YES;
  for (AVAudioFrameCount i = 0; i < n && read; i++) {
    for (AVAudioChannelCount side = 0; side < 2; side++) {
      const AVAudioChannelCount c = side == 0 ? 0 : right;
      const size_t at = interleaved ? (size_t)i * channels + c : i;
      const size_t plane = interleaved ? 0 : c;
      if (fmt.commonFormat == AVAudioPCMFormatInt16 && buffer.int16ChannelData) {
        pcm[i * 2 + side] = buffer.int16ChannelData[plane][at] / 32768.0f;
      } else if (fmt.commonFormat == AVAudioPCMFormatFloat32 && buffer.floatChannelData) {
        pcm[i * 2 + side] = buffer.floatChannelData[plane][at];
      } else {
        read = NO;
        break;
      }
    }
  }
  if (read) {
    // Stamped by arrival: playout asks for sound just before it plays it,
    // capture hands it on just after it was recorded.
    [self pushStereo:pcm frames:n rate:rate lane:lane stamp:kCMTimeInvalid now:now wait:NO];
  } else {
    atomic_fetch_add(&_rtUnreadable, 1);
  }
  free(pcm);
}

- (void)pushSharePacket:(NSData *)opus key:(NSString *)key gain:(float)gain now:(CMTime)now {
  const NSUInteger samples = MacRecordingOpusSamples(opus.bytes, opus.length);
  if (samples == 0) {
    [self countUnreadable];
    return;
  }
  NSString *laneName = [kShare stringByAppendingFormat:@":%@", key];
  // Nothing is decoded before the timeline starts, or for a share already
  // further ahead of real time than any honest sender gets (a flood).
  os_unfair_lock_lock(&_lock);
  const BOOL started = _started;
  MixLane *held = _lanes[laneName];
  const BOOL ahead = started && held != nil && held->next > [self indexOf:now] + kAheadFrames;
  os_unfair_lock_unlock(&_lock);
  if (!started) return;
  if (ahead) {
    atomic_fetch_add(&_shareAhead, 1);
    return;
  }
  NSData *pcm = nil;
  os_unfair_lock_lock(&_shareLock);
  MacRecordingOpusDecoder *decoder = _decoders[key];
  if (decoder == nil && _decoders.count < kMacRecordingMaxShares) {
    decoder = [MacRecordingOpusDecoder new];
    _decoders[key] = decoder;
  }
  pcm = [decoder decode:opus samples:samples];
  os_unfair_lock_unlock(&_shareLock);
  if (decoder == nil) return;
  if (pcm == nil) {
    [self countUnreadable];
    return;
  }
  const int64_t n = (int64_t)pcm.length / 4;
  const int16_t *s16 = pcm.bytes;
  float *f = malloc((size_t)n * 2 * sizeof(float));
  if (f == NULL) return;
  const float g = !isfinite(gain) || gain < 0 ? 0 : (gain > 1 ? 1 : gain);
  for (int64_t i = 0; i < n * 2; i++) f[i] = s16[i] / 32768.0f * g;
  [self pushStereo:f frames:n rate:kRate lane:laneName stamp:kCMTimeInvalid now:now wait:YES];
  free(f);
}

- (void)shareEnded:(NSString *)key {
  os_unfair_lock_lock(&_shareLock);
  MacRecordingOpusDecoder *gone = _decoders[key];
  if (gone != nil) _endedBuilds += gone->_builds;
  [_decoders removeObjectForKey:key];
  os_unfair_lock_unlock(&_shareLock);
  NSString *name = [kShare stringByAppendingFormat:@":%@", key];
  os_unfair_lock_lock(&_lock);
  MixLane *lane = _lanes[name];
  if (lane != nil) {
    _endedShareFrames += lane->frames;
    _endedSharePeak = MAX(_endedSharePeak, lane->peak);
    [_lanes removeObjectForKey:name];
  }
  os_unfair_lock_unlock(&_lock);
}

- (uint64_t)framesOfLane:(NSString *)name {
  os_unfair_lock_lock(&_lock);
  uint64_t frames = _lanes[name] ? _lanes[name]->frames : 0;
  if ([name isEqualToString:kShare]) {
    frames = _endedShareFrames;
    for (NSString *k in _lanes) {
      if ([k hasPrefix:@"share:"]) frames += _lanes[k]->frames;
    }
  }
  os_unfair_lock_unlock(&_lock);
  return frames;
}

- (float)peakOfLane:(NSString *)name {
  os_unfair_lock_lock(&_lock);
  float peak = _lanes[name] ? _lanes[name]->peak : 0;
  if ([name isEqualToString:kShare]) {
    peak = _endedSharePeak;
    for (NSString *k in _lanes) {
      if ([k hasPrefix:@"share:"]) peak = MAX(peak, _lanes[k]->peak);
    }
  }
  os_unfair_lock_unlock(&_lock);
  return peak;
}

- (uint64_t)shareDecoderBuilds {
  os_unfair_lock_lock(&_shareLock);
  uint64_t builds = _endedBuilds;
  for (MacRecordingOpusDecoder *d in _decoders.allValues) builds += d->_builds;
  os_unfair_lock_unlock(&_shareLock);
  return builds;
}

- (uint64_t)unreadable {
  os_unfair_lock_lock(&_lock);
  const uint64_t n = _unreadable;
  os_unfair_lock_unlock(&_lock);
  return n + atomic_load(&_rtUnreadable);
}

- (uint64_t)shareAhead {
  return atomic_load(&_shareAhead);
}

- (uint64_t)busyDrops {
  return atomic_load(&_busyDrops);
}

- (NSString *)summary {
  NSMutableString *s = [NSMutableString
      stringWithFormat:@"audio=%llu refused=%llu unreadable=%llu rtUnreadable=%llu "
                       @"rtBusy=%llu shareAhead=%llu",
                       self.framesWritten, self.chunksRefused, self.unreadable,
                       (unsigned long long)atomic_load(&_rtUnreadable), self.busyDrops,
                       self.shareAhead];
  for (NSString *lane in @[ kCall, kShare, kMic, kSystem ]) {
    [s appendFormat:@" %@=%llu(peak %.3f)", lane, [self framesOfLane:lane],
                    [self peakOfLane:lane]];
  }
  return s;
}

- (void)writeUntil:(CMTime)now {
  [self writeTo:now lag:YES];
}

- (void)finishAt:(CMTime)now {
  [self writeTo:now lag:NO];
}

- (void)writeTo:(CMTime)now lag:(BOOL)lag {
  int16_t *chunk = malloc((size_t)kChunkFrames * 2 * sizeof(int16_t));
  if (chunk == NULL) return;
  for (;;) {
    os_unfair_lock_lock(&_lock);
    if (!_started) {
      os_unfair_lock_unlock(&_lock);
      break;
    }
    const int64_t target = [self indexOf:now] - (lag ? _latencyFrames : 0);
    const int64_t n = MIN(target - _readPos, kChunkFrames);
    if (n <= 0) {
      os_unfair_lock_unlock(&_lock);
      break;
    }
    const int64_t first = _readPos;
    for (int64_t i = 0; i < n; i++) {
      const int64_t slot = (first + i) % kRingFrames;
      for (int side = 0; side < 2; side++) {
        float v = _ring[slot * 2 + side];
        _ring[slot * 2 + side] = 0;
        if (v > 1.0f) v = 1.0f;
        if (v < -1.0f) v = -1.0f;
        chunk[i * 2 + side] = (int16_t)lrintf(v * 32767.0f);
      }
    }
    _readPos = first + n;
    const CMTime pts = CMTimeAdd(_base, CMTimeMake(first, (int32_t)kRate));
    os_unfair_lock_unlock(&_lock);

    CMSampleBufferRef sb = [self sampleBufferOf:chunk frames:n at:pts];
    BOOL written = sb != NULL && _sink(sb);
    if (sb) CFRelease(sb);
    os_unfair_lock_lock(&_lock);
    if (written) {
      _framesWritten += (uint64_t)n;
    } else {
      _chunksRefused++;
    }
    os_unfair_lock_unlock(&_lock);
  }
  free(chunk);
}

- (CMSampleBufferRef)sampleBufferOf:(const int16_t *)pcm
                             frames:(int64_t)frames
                                 at:(CMTime)pts CF_RETURNS_RETAINED {
  if (_outFormat == NULL) return NULL;
  const size_t bytes = (size_t)frames * 4;
  CMBlockBufferRef block = NULL;
  if (CMBlockBufferCreateWithMemoryBlock(kCFAllocatorDefault, NULL, bytes, kCFAllocatorDefault,
                                         NULL, 0, bytes, kCMBlockBufferAssureMemoryNowFlag,
                                         &block) != kCMBlockBufferNoErr) {
    return NULL;
  }
  if (CMBlockBufferReplaceDataBytes(pcm, block, 0, bytes) != kCMBlockBufferNoErr) {
    CFRelease(block);
    return NULL;
  }
  CMSampleBufferRef sb = NULL;
  OSStatus s = CMAudioSampleBufferCreateReadyWithPacketDescriptions(
      kCFAllocatorDefault, block, _outFormat, (CMItemCount)frames, pts, NULL, &sb);
  CFRelease(block);
  return s == noErr ? sb : NULL;
}

@end

#pragma mark - Share intake

const NSUInteger kMacRecordingMaxPendingShare = 50;

@implementation MacRecordingShareIntake {
  MacRecordingAudioMixer *_mixer;
  dispatch_queue_t _queue;
  _Atomic int _pending;
  _Atomic int _maxPending;
  _Atomic bool _cancelled;
  _Atomic uint64_t _dropped;
}

- (instancetype)initWithMixer:(MacRecordingAudioMixer *)mixer {
  self = [super init];
  if (self) {
    _mixer = mixer;
    _queue = dispatch_queue_create("com.anonlisten.hollow.rec.share", DISPATCH_QUEUE_SERIAL);
  }
  return self;
}

- (BOOL)take:(NSData *)opus key:(NSString *)key gain:(float)gain now:(CMTime)now {
  if (atomic_load(&_cancelled)) return NO;
  const int before = atomic_fetch_add(&_pending, 1);
  if (before >= (int)kMacRecordingMaxPendingShare) {
    atomic_fetch_sub(&_pending, 1);
    atomic_fetch_add(&_dropped, 1);
    return NO;
  }
  int seen = atomic_load(&_maxPending);
  while (before + 1 > seen && !atomic_compare_exchange_weak(&_maxPending, &seen, before + 1)) {
  }
  MacRecordingAudioMixer *mixer = _mixer;
  dispatch_async(_queue, ^{
    if (!atomic_load(&self->_cancelled)) {
      [mixer pushSharePacket:opus key:key gain:gain now:now];
    }
    atomic_fetch_sub(&self->_pending, 1);
  });
  return YES;
}

- (void)ended:(NSString *)key {
  if (atomic_load(&_cancelled)) return;
  MacRecordingAudioMixer *mixer = _mixer;
  dispatch_async(_queue, ^{ [mixer shareEnded:key]; });
}

- (void)cancel {
  atomic_store(&_cancelled, true);
}

- (void)drain {
  dispatch_sync(_queue, ^{});
}

- (uint64_t)dropped {
  return atomic_load(&_dropped);
}

- (int)maxPending {
  return atomic_load(&_maxPending);
}

@end
