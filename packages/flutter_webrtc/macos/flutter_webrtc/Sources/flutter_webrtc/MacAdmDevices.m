#import "MacAdmDevices.h"

#import <WebRTC/RTCLogging.h>

// A flip (A2DP <-> HFP, a rate set in Audio MIDI Setup) sends several format
// and rate notifications over a few hundred ms; the module is restarted once
// they have stopped.
static const int64_t kSettleNs = 300 * NSEC_PER_MSEC;

static AudioObjectID DefaultOutputDevice(void) {
  AudioObjectPropertyAddress a = {kAudioHardwarePropertyDefaultOutputDevice,
                                  kAudioObjectPropertyScopeGlobal,
                                  kAudioObjectPropertyElementMain};
  AudioObjectID dev = kAudioObjectUnknown;
  UInt32 size = sizeof(dev);
  if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &a, 0, NULL, &size, &dev) != noErr) {
    return kAudioObjectUnknown;
  }
  return dev;
}

static AudioObjectID DeviceForUID(NSString *uid) {
  AudioObjectPropertyAddress list = {kAudioHardwarePropertyDevices, kAudioObjectPropertyScopeGlobal,
                                     kAudioObjectPropertyElementMain};
  UInt32 size = 0;
  if (AudioObjectGetPropertyDataSize(kAudioObjectSystemObject, &list, 0, NULL, &size) != noErr ||
      size == 0) {
    return kAudioObjectUnknown;
  }
  NSMutableData *ids = [NSMutableData dataWithLength:size];
  if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &list, 0, NULL, &size,
                                 ids.mutableBytes) != noErr) {
    return kAudioObjectUnknown;
  }
  const AudioObjectID *devs = ids.bytes;
  AudioObjectPropertyAddress uidAddr = {kAudioDevicePropertyDeviceUID,
                                        kAudioObjectPropertyScopeGlobal,
                                        kAudioObjectPropertyElementMain};
  for (UInt32 i = 0; i < size / sizeof(AudioObjectID); i++) {
    CFStringRef cf = NULL;
    UInt32 len = sizeof(cf);
    if (AudioObjectGetPropertyData(devs[i], &uidAddr, 0, NULL, &len, &cf) != noErr || cf == NULL) {
      continue;
    }
    NSString *s = (__bridge_transfer NSString *)cf;
    if ([s isEqualToString:uid]) return devs[i];
  }
  return kAudioObjectUnknown;
}

/// The output format `AudioDeviceMac::InitPlayout` reads and converts for.
static BOOL ReadOutputFormat(AudioObjectID dev, double *rate, UInt32 *channels) {
  AudioObjectPropertyAddress a = {kAudioDevicePropertyStreamFormat, kAudioDevicePropertyScopeOutput,
                                  kAudioObjectPropertyElementMain};
  AudioStreamBasicDescription f = {0};
  UInt32 size = sizeof(f);
  if (dev == kAudioObjectUnknown ||
      AudioObjectGetPropertyData(dev, &a, 0, NULL, &size, &f) != noErr) {
    return NO;
  }
  *rate = f.mSampleRate;
  *channels = f.mChannelsPerFrame;
  return YES;
}

static BOOL DeviceListed(AudioObjectID dev) {
  AudioObjectPropertyAddress list = {kAudioHardwarePropertyDevices, kAudioObjectPropertyScopeGlobal,
                                     kAudioObjectPropertyElementMain};
  UInt32 size = 0;
  if (AudioObjectGetPropertyDataSize(kAudioObjectSystemObject, &list, 0, NULL, &size) != noErr) {
    return YES;  // unknown: keep listening
  }
  NSMutableData *ids = [NSMutableData dataWithLength:size];
  if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &list, 0, NULL, &size,
                                 ids.mutableBytes) != noErr) {
    return YES;
  }
  const AudioObjectID *devs = ids.bytes;
  for (UInt32 i = 0; i < size / sizeof(AudioObjectID); i++) {
    if (devs[i] == dev) return YES;
  }
  return NO;
}

/// Brings a stopped side back to the state it was in. YES once it is there.
static BOOL Resume(RTCAudioDeviceModule *adm, BOOL input, BOOL initialized, BOOL running) {
  if (!initialized) return YES;
  if ((input ? [adm initRecording] : [adm initPlayout]) != 0) return NO;
  if (running && (input ? [adm startRecording] : [adm startPlayout]) != 0) return NO;
  return running ? (input ? adm.isRecording : adm.isPlaying)
                 : (input ? adm.isRecordingInitialized : adm.isPlayoutInitialized);
}

static void StopSide(RTCAudioDeviceModule *adm, BOOL input) {
  if (input) {
    [adm stopRecording];
  } else {
    [adm stopPlayout];
  }
}

static RTCIODevice *CurrentDevice(RTCAudioDeviceModule *adm, BOOL input) {
  return input ? adm.inputDevice : adm.outputDevice;
}

static void SetDevice(RTCAudioDeviceModule *adm, BOOL input, RTCIODevice *device) {
  if (input) {
    adm.inputDevice = device;
  } else {
    adm.outputDevice = device;
  }
}

/// Moves one side to `device`: the module refuses a set while that side is
/// initialized, so a live side is stopped, moved and brought back. A side the
/// new device cannot run goes back to the previous device (NO), so the call
/// keeps the mic or output it had.
static BOOL MoveSide(RTCAudioDeviceModule *adm, BOOL input, RTCIODevice *device) {
  RTCIODevice *previous = CurrentDevice(adm, input);
  if ([previous.deviceId isEqualToString:device.deviceId]) return YES;
  BOOL initialized = NO, running = NO, set = NO;
  // The engine may initialize the side again between our stop and set.
  for (int attempt = 0; attempt < 2 && !set; attempt++) {
    const BOOL nowInitialized = input ? adm.isRecordingInitialized : adm.isPlayoutInitialized;
    const BOOL nowRunning = input ? adm.isRecording : adm.isPlaying;
    initialized = initialized || nowInitialized;
    running = running || nowRunning;
    if (nowInitialized) StopSide(adm, input);
    SetDevice(adm, input, device);
    set = [CurrentDevice(adm, input).deviceId isEqualToString:device.deviceId];
  }
  if (set && Resume(adm, input, initialized, running)) return YES;
  if (previous != nil) {
    StopSide(adm, input);
    SetDevice(adm, input, previous);
  }
  Resume(adm, input, initialized, running);
  RTCLogEx(RTCLoggingSeverityError,
           [NSString stringWithFormat:@"Hollow ADM: could not move %@ to %@, kept %@",
                                      input ? @"recording" : @"playout", device.name,
                                      previous.name]);
  return NO;
}

static NSHashTable<MacAdmFormatWatch *> *Watches(void) {
  static NSHashTable *table;
  static dispatch_once_t once;
  dispatch_once(&once, ^{
    table = [NSHashTable weakObjectsHashTable];
  });
  return table;
}

@interface MacAdmFormatWatch ()
@property(nonatomic, readonly) RTCAudioDeviceModule *adm;
@property(atomic, readwrite) NSUInteger restarts;
@property(atomic, readwrite) AudioObjectID watchedDevice;
@end

@implementation MacAdmDevices

static NSString *gWantedInput;
static NSString *gWantedOutput;

+ (dispatch_queue_t)queue {
  static dispatch_queue_t q;
  static dispatch_once_t once;
  dispatch_once(&once, ^{
    q = dispatch_queue_create("hollow.adm.devices", DISPATCH_QUEUE_SERIAL);
  });
  return q;
}

+ (RTCIODevice *)device:(NSString *)wanted among:(NSArray<RTCIODevice *> *)devices {
  if (wanted.length == 0) return nil;
  for (RTCIODevice *d in devices) {
    if ([d.deviceId isEqualToString:wanted]) return d;
  }
  const AudioObjectID dev = DeviceForUID(wanted);
  if (dev == kAudioObjectUnknown) return nil;
  NSString *own = [NSString stringWithFormat:@"%u", (unsigned)dev];
  for (RTCIODevice *d in devices) {
    if ([d.deviceId isEqualToString:own]) return d;
  }
  return nil;
}

+ (BOOL)pickInput:(NSString *)wanted on:(RTCAudioDeviceModule *)adm {
  @synchronized(self) {
    gWantedInput = [wanted copy];
  }
  NSArray<RTCIODevice *> *devices = adm.inputDevices;
  if (devices.count == 0) return YES;
  RTCIODevice *device = [self device:wanted among:devices];
  return device != nil && [self useInput:device on:adm];
}

+ (BOOL)pickOutput:(NSString *)wanted on:(RTCAudioDeviceModule *)adm {
  @synchronized(self) {
    gWantedOutput = [wanted copy];
  }
  NSArray<RTCIODevice *> *devices = adm.outputDevices;
  if (devices.count == 0) return YES;
  RTCIODevice *device = [self device:wanted among:devices];
  return device != nil && [self useOutput:device on:adm];
}

+ (void)pickInput:(NSString *)wanted
               on:(RTCAudioDeviceModule *)adm
       completion:(void (^)(BOOL))completion {
  NSString *w = [wanted copy];
  dispatch_async(self.queue, ^{
    const BOOL ok = [self pickInput:w on:adm];
    if (completion) dispatch_async(dispatch_get_main_queue(), ^{ completion(ok); });
  });
}

+ (void)pickOutput:(NSString *)wanted
                on:(RTCAudioDeviceModule *)adm
        completion:(void (^)(BOOL))completion {
  NSString *w = [wanted copy];
  dispatch_async(self.queue, ^{
    const BOOL ok = [self pickOutput:w on:adm];
    if (completion) dispatch_async(dispatch_get_main_queue(), ^{ completion(ok); });
  });
}

+ (void)applyPicksOn:(RTCAudioDeviceModule *)adm {
  NSString *input, *output;
  @synchronized(self) {
    input = gWantedInput;
    output = gWantedOutput;
  }
  if (input.length > 0) {
    RTCIODevice *device = [self device:input among:adm.inputDevices];
    if (device != nil) [self useInput:device on:adm];
  }
  if (output.length > 0) {
    RTCIODevice *device = [self device:output among:adm.outputDevices];
    if (device != nil) [self useOutput:device on:adm];
  }
}

+ (void)applyPicksLaterOn:(RTCAudioDeviceModule *)adm {
  dispatch_async(self.queue, ^{
    [self applyPicksOn:adm];
  });
}

+ (BOOL)useInput:(RTCIODevice *)device on:(RTCAudioDeviceModule *)adm {
  return MoveSide(adm, YES, device);
}

+ (BOOL)useOutput:(RTCIODevice *)device on:(RTCAudioDeviceModule *)adm {
  const BOOL ok = MoveSide(adm, NO, device);
  NSArray<MacAdmFormatWatch *> *watches;
  @synchronized(Watches()) {
    watches = Watches().allObjects;
  }
  for (MacAdmFormatWatch *w in watches) {
    if (w.adm == adm) [w retarget];
  }
  return ok;
}

+ (AudioObjectID)playoutDeviceOf:(RTCAudioDeviceModule *)adm {
  RTCIODevice *d = adm.outputDevice;
  if (d == nil || [d.deviceId isEqualToString:@"default"]) return DefaultOutputDevice();
  const long long v = d.deviceId.longLongValue;
  if (v <= 0 || v > UINT32_MAX) return kAudioObjectUnknown;
  return (AudioObjectID)v;
}

@end

// A failed restart is tried again this often, then left to the next change.
static const int kRestartTries = 4;
static const int64_t kRetryNs = 1000 * NSEC_PER_MSEC;

@implementation MacAdmFormatWatch {
  dispatch_queue_t _work;    // MacAdmDevices.queue: every module call and all state below
  dispatch_queue_t _notify;  // CoreAudio's listener blocks: forward only
  AudioObjectPropertyListenerBlock _onChange;
  BOOL _running;
  AudioObjectID _watched;
  double _rate;  // the format playout last ran at on _watched
  UInt32 _channels;
  uint64_t _generation;
  BOOL _owed;          // we stopped playout and it is not back yet
  BOOL _owedPlaying;   // ... and it was playing then
  int _tries;
}

static const AudioObjectPropertyAddress kSystemAddrs[] = {
    {kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyScopeGlobal,
     kAudioObjectPropertyElementMain},
    {kAudioHardwarePropertyDevices, kAudioObjectPropertyScopeGlobal,
     kAudioObjectPropertyElementMain},
};
static const AudioObjectPropertyAddress kDeviceAddrs[] = {
    {kAudioDevicePropertyNominalSampleRate, kAudioObjectPropertyScopeGlobal,
     kAudioObjectPropertyElementMain},
    {kAudioDevicePropertyStreamFormat, kAudioDevicePropertyScopeOutput,
     kAudioObjectPropertyElementMain},
};

- (instancetype)initWithModule:(RTCAudioDeviceModule *)adm {
  if ((self = [super init])) {
    _adm = adm;
    _work = MacAdmDevices.queue;
    _notify = dispatch_queue_create("hollow.adm.format.notify", DISPATCH_QUEUE_SERIAL);
    _watched = kAudioObjectUnknown;
    __weak MacAdmFormatWatch *weakSelf = self;
    _onChange = ^(UInt32 count, const AudioObjectPropertyAddress *addrs) {
      [weakSelf formatMayHaveChanged];
    };
    @synchronized(Watches()) {
      [Watches() addObject:self];
    }
  }
  return self;
}

- (void)dealloc {
  // No block holds self any more, so nothing of ours runs on _work: unhook directly.
  [self unhookAll];
}

- (BOOL)readFormatOf:(AudioObjectID)dev rate:(double *)rate channels:(UInt32 *)channels {
  BOOL (^reader)(AudioObjectID, double *, UInt32 *) = self.formatReader;
  return reader ? reader(dev, rate, channels) : ReadOutputFormat(dev, rate, channels);
}

- (void)start {
  dispatch_async(_work, ^{
    if (self->_running) return;
    self->_running = YES;
    for (size_t i = 0; i < sizeof(kSystemAddrs) / sizeof(kSystemAddrs[0]); i++) {
      AudioObjectAddPropertyListenerBlock(kAudioObjectSystemObject, &kSystemAddrs[i],
                                          self->_notify, self->_onChange);
    }
    [self watch:[MacAdmDevices playoutDeviceOf:self.adm]];
  });
}

- (void)stop {
  dispatch_async(_work, ^{
    [self unhookAll];
  });
}

- (void)retarget {
  dispatch_async(_work, ^{
    if (!self->_running) return;
    [self watch:[MacAdmDevices playoutDeviceOf:self.adm]];
  });
}

- (void)unhookAll {
  if (!_running) return;
  _running = NO;
  for (size_t i = 0; i < sizeof(kSystemAddrs) / sizeof(kSystemAddrs[0]); i++) {
    AudioObjectRemovePropertyListenerBlock(kAudioObjectSystemObject, &kSystemAddrs[i], _notify,
                                           _onChange);
  }
  [self unhookDevice];
}

- (void)unhookDevice {
  if (_watched == kAudioObjectUnknown) return;
  for (size_t i = 0; i < sizeof(kDeviceAddrs) / sizeof(kDeviceAddrs[0]); i++) {
    AudioObjectRemovePropertyListenerBlock(_watched, &kDeviceAddrs[i], _notify, _onChange);
  }
  _watched = kAudioObjectUnknown;
  self.watchedDevice = kAudioObjectUnknown;
}

/// On _work. Listens to `dev`; a new device's format is the one playout runs
/// at. The same device keeps its baseline: a change waiting to settle must
/// still restart.
- (void)watch:(AudioObjectID)dev {
  if (dev == _watched) return;
  [self unhookDevice];
  // A device that is not there (unplugged) is hooked once it is listed again.
  if (dev != kAudioObjectUnknown && !DeviceListed(dev)) return;
  if (dev != kAudioObjectUnknown) {
    for (size_t i = 0; i < sizeof(kDeviceAddrs) / sizeof(kDeviceAddrs[0]); i++) {
      AudioObjectAddPropertyListenerBlock(dev, &kDeviceAddrs[i], _notify, _onChange);
    }
  }
  _watched = dev;
  self.watchedDevice = dev;
  if (![self readFormatOf:dev rate:&_rate channels:&_channels]) {
    _rate = 0;
    _channels = 0;
  }
}

- (void)formatMayHaveChanged {
  dispatch_async(_work, ^{
    const uint64_t generation = ++self->_generation;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, kSettleNs), self->_work, ^{
      if (generation == self->_generation) [self settled];
    });
  });
}

/// On _work, once the notifications stopped (or a failed restart's retry).
- (void)settled {
  if (!_running) return;
  const AudioObjectID dev = [MacAdmDevices playoutDeviceOf:self.adm];
  if (dev != _watched) {
    // A new default output: the module restarts playout on it itself.
    [self watch:dev];
    if (!_owed) return;
  }
  double rate = 0;
  UInt32 channels = 0;
  if (![self readFormatOf:dev rate:&rate channels:&channels]) {
    // Gone (unplugged): listen again from scratch when it is back.
    if (!DeviceListed(dev)) [self unhookDevice];
    return;
  }
  const BOOL moved = rate != _rate || channels != _channels;
  if (!moved && !_owed) return;
  if (!_owed) {
    if (!self.adm.isPlayoutInitialized) {
      // Playout reads the format afresh when it starts.
      _rate = rate;
      _channels = channels;
      return;
    }
    _owedPlaying = self.adm.isPlaying;
    _owed = YES;
    _tries = 0;
  }
  const double was = _rate;
  if ([self restartPlayout]) {
    _owed = NO;
    _rate = rate;
    _channels = channels;
    self.restarts = self.restarts + 1;
    RTCLogEx(RTCLoggingSeverityWarning,
             [NSString stringWithFormat:@"Hollow ADM: playout device %u went from %.0f Hz to "
                                        @"%.0f Hz x%u, playout restarted",
                                        (unsigned)dev, was, rate, (unsigned)channels]);
    return;
  }
  _tries++;
  RTCLogEx(RTCLoggingSeverityError,
           [NSString stringWithFormat:@"Hollow ADM: playout restart on device %u at %.0f Hz "
                                      @"failed (try %d of %d)",
                                      (unsigned)dev, rate, _tries, kRestartTries]);
  if (_tries >= kRestartTries) return;  // the next change tries again
  const uint64_t generation = _generation;
  dispatch_after(dispatch_time(DISPATCH_TIME_NOW, kRetryNs), _work, ^{
    if (generation == self->_generation) [self settled];
  });
}

/// Stop, init and (if it played) start; YES once playout is back as it was.
- (BOOL)restartPlayout {
  RTCAudioDeviceModule *adm = self.adm;
  if (adm.isPlayoutInitialized) [adm stopPlayout];
  if ([adm initPlayout] != 0) return NO;
  if (_owedPlaying && [adm startPlayout] != 0) return NO;
  return _owedPlaying ? adm.isPlaying : adm.isPlayoutInitialized;
}

@end
