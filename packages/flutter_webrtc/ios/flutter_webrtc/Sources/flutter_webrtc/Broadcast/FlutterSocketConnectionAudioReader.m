//
//  FlutterSocketConnectionAudioReader.m
//
//  See the header for why audio has its own socket + framing. The parser
//  below is a plain byte accumulator: it can split/merge reads arbitrarily
//  and never desyncs as long as the sender writes well-formed
//  [uint32_le length][payload] frames back-to-back.
//

#include <mach/mach_time.h>

#import <WebRTC/RTCLogging.h>

#import "FlutterSocketConnectionAudioReader.h"
#import "FlutterSocketConnection.h"

static const NSUInteger kAudioReadChunk = 8 * 1024;
// PCM chunks are ~2-8 KB; anything above this means a desynced/hostile
// stream — reset rather than allocate unbounded.
static const uint32_t kAudioMaxFrame = 1 * 1024 * 1024;

@interface FlutterSocketConnectionAudioReader () <NSStreamDelegate>

@property(nonatomic, strong, nullable) FlutterSocketConnection* connection;
@property(nonatomic, strong) NSMutableData* buffer;

@end

@implementation FlutterSocketConnectionAudioReader {
  // One stats window (the socket's thread only), logged every 5 s while PCM
  // arrives, and once when the extension closes the socket.
  double _windowStart;  // seconds, 0 = no window yet
  NSUInteger _windowChunks;
  NSUInteger _windowBytes;
  NSUInteger _windowHandled;
}

- (void)startWithConnection:(FlutterSocketConnection*)connection {
  self.buffer = [NSMutableData data];
  _windowStart = 0;
  self.connection = connection;
  [self.connection openWithStreamDelegate:self];
}

- (void)stop {
  [self.connection close];
  self.connection = nil;
  self.buffer = nil;
}

// MARK: Private

- (double)seconds {
  static mach_timebase_info_data_t timebase;
  if (timebase.denom == 0) mach_timebase_info(&timebase);
  return (double)mach_absolute_time() * timebase.numer / timebase.denom / 1e9;
}

/// handled = chunks a Dart listener took (else dropped before Dart).
- (void)logStatsForce:(BOOL)force {
  double now = [self seconds];
  if (_windowStart == 0) _windowStart = now;
  double span = now - _windowStart;
  if (!force && span < 5.0) return;
  RTCLogWarning(@"[HOLLOW-SCREEN] broadcast audio in: %.1f chunks/s kb=%lu handled=%lu/%lu",
                _windowChunks / MAX(span, 0.001), (unsigned long)(_windowBytes / 1024),
                (unsigned long)_windowHandled, (unsigned long)_windowChunks);
  _windowStart = now;
  _windowChunks = 0;
  _windowBytes = 0;
  _windowHandled = 0;
}

- (void)readBytesFromStream:(NSInputStream*)stream {
  if (!stream.hasBytesAvailable || self.buffer == nil) {
    return;
  }

  uint8_t chunk[kAudioReadChunk];
  NSInteger bytesRead = [stream read:chunk maxLength:kAudioReadChunk];
  if (bytesRead <= 0) {
    return;
  }
  [self.buffer appendBytes:chunk length:(NSUInteger)bytesRead];

  // Drain every complete [u32le len][payload] frame.
  while (self.buffer.length >= 4) {
    uint32_t frameLen = 0;
    memcpy(&frameLen, self.buffer.bytes, 4);
    frameLen = CFSwapInt32LittleToHost(frameLen);

    if (frameLen == 0 || frameLen > kAudioMaxFrame) {
      RTCLogError(@"[HOLLOW-SCREEN] broadcast audio bad frame length %u, resetting", frameLen);
      self.buffer.length = 0;
      return;
    }
    if (self.buffer.length < 4 + (NSUInteger)frameLen) {
      return;  // incomplete — wait for more bytes
    }

    NSData* pcm = [self.buffer subdataWithRange:NSMakeRange(4, frameLen)];
    void (^handler)(NSData*) = self.onAudioData;
    _windowChunks++;
    _windowBytes += frameLen;
    if (handler) {
      _windowHandled++;
      handler(pcm);
    }
    [self.buffer replaceBytesInRange:NSMakeRange(0, 4 + frameLen)
                           withBytes:NULL
                              length:0];
  }
  [self logStatsForce:NO];
}

@end

@implementation FlutterSocketConnectionAudioReader (NSStreamDelegate)

- (void)stream:(NSStream*)aStream handleEvent:(NSStreamEvent)eventCode {
  switch (eventCode) {
    case NSStreamEventOpenCompleted:
      RTCLogWarning(@"[HOLLOW-SCREEN] broadcast audio socket open");
      break;
    case NSStreamEventHasBytesAvailable:
      [self readBytesFromStream:(NSInputStream*)aStream];
      break;
    case NSStreamEventEndEncountered:
      [self logStatsForce:YES];
      RTCLogWarning(@"[HOLLOW-SCREEN] broadcast audio socket ended by the extension");
      break;
    case NSStreamEventErrorOccurred:
      RTCLogError(@"[HOLLOW-SCREEN] broadcast audio socket error: %@",
                  aStream.streamError.localizedDescription);
      break;
    default:
      break;
  }
}

@end
