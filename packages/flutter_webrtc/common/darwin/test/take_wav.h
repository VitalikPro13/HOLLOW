// A mono 16-bit PCM take on disk for the mic test's offline render, written and
// read back by hand so a fault in the shared WAV code (hollow_voice_wav.h)
// cannot hide behind itself.
#import <Foundation/Foundation.h>
#import <string.h>

static NSString *TakePath(NSString *name) {
  return [NSTemporaryDirectory()
      stringByAppendingPathComponent:[NSString stringWithFormat:@"%@_%@.wav", name, NSUUID.UUID.UUIDString]];
}

static NSData *TakeBytes(const int16_t *pcm, uint32_t count, uint32_t rate) {
  NSMutableData *d = [NSMutableData data];
  void (^u32)(uint32_t) = ^(uint32_t v) { [d appendBytes:&v length:4]; };
  void (^u16)(uint16_t) = ^(uint16_t v) { [d appendBytes:&v length:2]; };
  [d appendBytes:"RIFF" length:4];
  u32(36 + count * 2);
  [d appendBytes:"WAVEfmt " length:8];
  u32(16);
  u16(1);
  u16(1);
  u32(rate);
  u32(rate * 2);
  u16(2);
  u16(16);
  [d appendBytes:"data" length:4];
  u32(count * 2);
  [d appendBytes:pcm length:count * 2];
  return d;
}

// The samples of a canonical 44-byte-header take at `rate`, nil when the file
// is anything else.
static NSData *TakeSamples(NSString *path, uint32_t rate) {
  NSData *d = [NSData dataWithContentsOfFile:path];
  if (d.length < 44) return nil;
  const uint32_t data = (uint32_t)d.length - 44;
  NSData *want = [TakeBytes((const int16_t *)((const char *)d.bytes + 44), data / 2, rate) subdataWithRange:NSMakeRange(0, 44)];
  if (memcmp(want.bytes, d.bytes, 44) != 0) return nil;
  return [d subdataWithRange:NSMakeRange(44, data)];
}
