// The darwin plugin's per-connection state is shared by WebRTC's signaling
// thread and the main thread. Unsynchronized, it corrupted the heap: the app
// aborted in Flutter's EmbedderTaskRunner on a pending task that had turned
// empty (Dec 13, a glare teardown). Drives the REAL plugin and WebRTC through a
// fake messenger, loopback only, no microphone. Modes: no argument = the
// checks; "soak <seconds>" = the incident's shape, repeated, beside a copy of
// the engine's pending-task map; "loop <seconds>" = open channels closed as fast
// as they connect, nothing slowed down. A corrupted heap may also crash the
// process.
#import <FlutterMacOS/FlutterMacOS.h>
#import <WebRTC/WebRTC.h>
#import <objc/message.h>
#import <pthread.h>
#import <stdatomic.h>
#import "FlutterRTCDataChannel.h"
#import "FlutterRTCFrameCryptor.h"
#import "FlutterRTCPeerConnection.h"
#import "FlutterRTCVideoPlatformViewController.h"
#import "FlutterWebRTCPlugin.h"

static int failures = 0;
static void check(BOOL ok, NSString* what) {
  printf("%s %s\n", ok ? "ok  " : "FAIL", what.UTF8String);
  if (!ok) failures++;
}

#pragma mark - The engine's pending-task map

typedef struct Node {  // std::unordered_map<uint64_t, std::function<void()>>'s node
  struct Node* next;
  uint64_t hash;
  uint64_t baton;
  uint64_t inlineClosure[3];
  void* closure;
} Node;
static _Atomic uint64_t lastBaton;
static _Atomic long emptied;

static void postTask(void) {
  Node* node = calloc(1, sizeof(Node));
  node->baton = node->hash = ++lastBaton;
  node->closure = node;
  dispatch_async(dispatch_get_main_queue(), ^{
    if (node->closure != node) emptied++;
    free(node);
  });
}

#pragma mark - Fake messenger

@interface FakeMessenger : NSObject <FlutterBinaryMessenger>
@property(nonatomic) NSMutableDictionary<NSString*, FlutterBinaryMessageHandler>* handlers;
@property(nonatomic) NSMutableDictionary<NSNumber*, NSString*>* connections;
@property(nonatomic) NSMutableDictionary<NSString*, void (^)(NSDictionary*)>* listeners;
@end

@implementation FakeMessenger {
  FlutterBinaryMessengerConnection _last;
}
- (instancetype)init {
  self = [super init];
  _handlers = [NSMutableDictionary new];
  _connections = [NSMutableDictionary new];
  _listeners = [NSMutableDictionary new];
  return self;
}
- (void)sendOnChannel:(NSString*)channel message:(NSData*)message {
  [self sendOnChannel:channel message:message binaryReply:nil];
}
- (void)sendOnChannel:(NSString*)channel
              message:(NSData*)message
          binaryReply:(FlutterBinaryReply)reply {
  postTask();
  void (^listener)(NSDictionary*);
  @synchronized(self) {
    listener = _listeners[channel];
  }
  id event = message ? [[FlutterStandardMethodCodec sharedInstance] decodeEnvelope:message] : nil;
  if (listener && [event isKindOfClass:NSDictionary.class]) listener(event);
}
- (FlutterBinaryMessengerConnection)setMessageHandlerOnChannel:(NSString*)channel
                                          binaryMessageHandler:(FlutterBinaryMessageHandler)handler {
  @synchronized(self) {
    _handlers[channel] = handler;
    _connections[@(++_last)] = channel;
    return _last;
  }
}
- (void)cleanUpConnection:(FlutterBinaryMessengerConnection)connection {
  @synchronized(self) {
    NSString* channel = _connections[@(connection)];
    if (channel) [_handlers removeObjectForKey:channel];
    [_connections removeObjectForKey:@(connection)];
  }
}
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

#pragma mark - Where channels die

// WebRTC writes to a channel's adapter as each of its callbacks returns, so a
// channel freed inside one is the heap corruption, seen here without a crash.
static _Atomic long freed, freedInCallback, callbacksHeld;
static _Atomic int holdCallbacksMs;
static IMP originalDealloc, originalDelegate;
static BOOL onSignalingThread(void) {
  char name[64] = {0};
  pthread_getname_np(pthread_self(), name, sizeof name);
  return strncmp(name, "signaling", 9) == 0;
}
// void*: ARC must not retain an object that is going away.
static void countedDealloc(void* self, SEL command) {
  freed++;
  if (onSignalingThread()) freedInCallback++;
  ((void (*)(void*, SEL))originalDealloc)(self, command);
}
// The adapter asks for the delegate at the start of every callback, holding the
// channel: slowed down there, once nobody listens any more.
static void* heldDelegate(void* self, SEL command) {
  void* delegate = ((void* (*)(void*, SEL))originalDelegate)(self, command);
  if (!delegate && holdCallbacksMs && onSignalingThread()) {
    callbacksHeld++;
    usleep(holdCallbacksMs * 1000);
  }
  return delegate;
}
static void watchChannels(void) {
  Class channel = [RTCDataChannel class];
  originalDealloc = method_setImplementation(
      class_getInstanceMethod(channel, sel_registerName("dealloc")), (IMP)countedDealloc);
  originalDelegate = method_setImplementation(
      class_getInstanceMethod(channel, @selector(delegate)), (IMP)heldDelegate);
}

static FakeMessenger* messenger;

// On the main thread: one platform message, as Dart sends it.
static void deliver(NSString* channel, NSString* method, id args, void (^reply)(id)) {
  FlutterBinaryMessageHandler handler;
  @synchronized(messenger) {
    handler = messenger.handlers[channel];
  }
  if (!handler) return reply(nil);
  FlutterMethodCall* call = [FlutterMethodCall methodCallWithMethodName:method arguments:args];
  handler([[FlutterStandardMethodCodec sharedInstance] encodeMethodCall:call], ^(NSData* data) {
    postTask();
    reply(data ? [[FlutterStandardMethodCodec sharedInstance] decodeEnvelope:data] : nil);
  });
}

static NSString* const kNoReply = @"no reply";
// From a driver thread: awaits the reply, as Dart does.
static id ask(NSString* channel, NSString* method, id args, double seconds) {
  __block id answer = kNoReply;
  dispatch_semaphore_t done = dispatch_semaphore_create(0);
  dispatch_async(dispatch_get_main_queue(), ^{
    deliver(channel, method, args, ^(id value) {
      answer = value;
      dispatch_semaphore_signal(done);
    });
  });
  dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, seconds * NSEC_PER_SEC));
  return answer;
}
static id rtc(NSString* method, NSDictionary* args) {
  id answer = ask(@"FlutterWebRTC.Method", method, args, 30);
  return [answer isKindOfClass:FlutterError.class] || answer == kNoReply ? nil : answer;
}
static void listenTo(NSString* channel, void (^listener)(NSDictionary*)) {
  @synchronized(messenger) {
    messenger.listeners[channel] = listener;
  }
  ask(channel, @"listen", nil, 30);
}
static void cancelOn(NSString* channel) { ask(channel, @"cancel", nil, 30); }
static NSString* pcChannel(NSString* pc) {
  return [@"FlutterWebRTC/peerConnectionEvent" stringByAppendingString:pc];
}
static NSString* dcChannel(NSString* pc, NSString* dc) {
  return [NSString stringWithFormat:@"FlutterWebRTC/dataChannelEvent%@%@", pc, dc];
}
static NSString* newPc(void) {
  return rtc(@"createPeerConnection", @{
    @"configuration" : @{@"iceServers" : @[], @"sdpSemantics" : @"unified-plan"},
    @"constraints" : @{}
  })[@"peerConnectionId"];
}
static NSString* newDc(NSString* pc) {
  return rtc(@"createDataChannel", @{
    @"peerConnectionId" : pc,
    @"label" : @"hollow-data",
    @"dataChannelDict" : @{@"ordered" : @YES}
  })[@"flutterId"];
}
static RTCDataChannel* nativeDc(NSString* pc, NSString* dc) {
  __block RTCDataChannel* channel;
  dispatch_sync(dispatch_get_main_queue(), ^{
    channel = [FlutterWebRTCPlugin sharedSingleton].peerConnections[pc].dataChannels[dc];
  });
  return channel;
}
// rtc_data_channel_impl.dart close(), then rtc_peerconnection_impl.dart close() and dispose().
static void closeAll(NSString* pc, NSString* dc) {
  cancelOn(dcChannel(pc, dc));
  rtc(@"dataChannelClose", @{@"peerConnectionId" : pc, @"dataChannelId" : dc});
  rtc(@"peerConnectionClose", @{@"peerConnectionId" : pc});
  cancelOn(pcChannel(pc));
  rtc(@"peerConnectionDispose", @{@"peerConnectionId" : pc});
}

#pragma mark - Checks

static void unknownConnectionAnswers(void) {
  id answer = ask(@"FlutterWebRTC.Method", @"createDataChannel", @{
    @"peerConnectionId" : @"gone",
    @"label" : @"x",
    @"dataChannelDict" : @{}
  }, 2);
  check([answer isKindOfClass:FlutterError.class],
        @"createDataChannel on a closed connection answers with an error");
}

static RTCDataBuffer* textBuffer(int i) {
  NSData* data = [[NSString stringWithFormat:@"%d", i] dataUsingEncoding:NSUTF8StringEncoding];
  return [[RTCDataBuffer alloc] initWithData:data isBinary:NO];
}

static void queuedEventsKeepTheirOrder(void) {
  NSString* pc = newPc();
  NSString* dc = newDc(pc);
  RTCDataChannel* channel = nativeDc(pc, dc);
  FlutterWebRTCPlugin* plugin = [FlutterWebRTCPlugin sharedSingleton];
  for (int i = 1; i <= 3; i++) [plugin dataChannel:channel didReceiveMessageWithBuffer:textBuffer(i)];
  NSMutableArray* got = [NSMutableArray new];
  @synchronized(messenger) {
    messenger.listeners[dcChannel(pc, dc)] = ^(NSDictionary* event) {
      if (event[@"data"]) [got addObject:event[@"data"]];
    };
  }
  dispatch_sync(dispatch_get_main_queue(), ^{
    // A newer event is already waiting for the main thread when listen lands.
    dispatch_sync(dispatch_get_global_queue(0, 0), ^{
      [plugin dataChannel:channel didReceiveMessageWithBuffer:textBuffer(4)];
    });
    deliver(dcChannel(pc, dc), @"listen", nil, ^(id value) {});
  });
  ask(dcChannel(pc, dc), @"none", nil, 1);
  usleep(200 * 1000);
  NSString* order = [got componentsJoinedByString:@","];
  check([order isEqualToString:@"1,2,3,4"],
        [NSString stringWithFormat:@"events from before listen come first, in order (%@)", order]);
  closeAll(pc, dc);
}

static void listenLosesNoEvent(void) {
  const int kRounds = 60, kEvents = 400;
  int wrong = 0;
  for (int round = 0; round < kRounds; round++) @autoreleasepool {
    NSString* pc = newPc();
    NSString* dc = newDc(pc);
    RTCDataChannel* channel = nativeDc(pc, dc);
    NSMutableArray* got = [NSMutableArray new];
    @synchronized(messenger) {
      messenger.listeners[dcChannel(pc, dc)] = ^(NSDictionary* event) {
        if (event[@"data"]) [got addObject:event[@"data"]];
      };
    }
    dispatch_group_t sender = dispatch_group_create();
    dispatch_group_async(sender, dispatch_get_global_queue(0, 0), ^{
      for (int i = 0; i < kEvents; i++) {
        [[FlutterWebRTCPlugin sharedSingleton] dataChannel:channel
                               didReceiveMessageWithBuffer:textBuffer(i)];
      }
    });
    usleep(arc4random_uniform(400));
    ask(dcChannel(pc, dc), @"listen", nil, 30);
    dispatch_group_wait(sender, DISPATCH_TIME_FOREVER);
    __block BOOL exact = NO;
    dispatch_sync(dispatch_get_main_queue(), ^{
      exact = got.count == kEvents;
      for (int i = 0; exact && i < kEvents; i++) exact = [got[i] intValue] == i;
    });
    wrong += !exact;
    closeAll(pc, dc);
  }
  check(wrong == 0, [NSString stringWithFormat:@"no event is lost, repeated or moved around a listen "
                                               @"(%d of %d rounds were)", wrong, kRounds]);
}

static void eventsRaceListenAndCancel(void) {
  NSString* pc = newPc();
  NSString* dc = newDc(pc);
  RTCDataChannel* channel = nativeDc(pc, dc);
  FlutterWebRTCPlugin* plugin = [FlutterWebRTCPlugin sharedSingleton];
  RTCPeerConnection* connection = plugin.peerConnections[pc];
  __block _Atomic BOOL stop = NO;
  dispatch_group_t callbacks = dispatch_group_create();
  for (int t = 0; t < 2; t++) {
    dispatch_group_async(callbacks, dispatch_get_global_queue(0, 0), ^{
      while (!stop) @autoreleasepool {
        if (t) {
          [plugin dataChannel:channel didChangeBufferedAmount:1];
        } else {
          [(id<RTCPeerConnectionDelegate>)plugin peerConnection:connection
                                    didChangeIceConnectionState:RTCIceConnectionStateChecking];
        }
        usleep(5);
      }
    });
  }
  NSDate* end = [NSDate dateWithTimeIntervalSinceNow:4];
  while (end.timeIntervalSinceNow > 0) {
    dispatch_sync(dispatch_get_main_queue(), ^{
      for (int i = 0; i < 200; i++) @autoreleasepool {
        for (NSString* name in @[ dcChannel(pc, dc), pcChannel(pc) ]) {
          deliver(name, @"listen", nil, ^(id value) {});
          deliver(name, @"cancel", nil, ^(id value) {});
        }
      }
    });
  }
  stop = YES;
  dispatch_group_wait(callbacks, DISPATCH_TIME_FOREVER);
  check(YES, @"events from WebRTC's threads survive listen and cancel on the main thread");
  closeAll(pc, dc);
}

static void sharedDictionariesAreLocked(void) {
  NSString* pc = newPc();
  RTCPeerConnection* connection = [FlutterWebRTCPlugin sharedSingleton].peerConnections[pc];
  NSArray<NSMutableDictionary*>* shared = @[
    (NSMutableDictionary*)connection.dataChannels, (NSMutableDictionary*)connection.remoteTracks,
    (NSMutableDictionary*)connection.remoteStreams,
    (NSMutableDictionary*)[FlutterWebRTCPlugin sharedSingleton].localTracks
  ];
  for (NSMutableDictionary* dictionary in shared) {
    dispatch_group_t group = dispatch_group_create();
    for (int t = 0; t < 2; t++) {
      dispatch_group_async(group, dispatch_get_global_queue(0, 0), ^{
        for (int i = 0; i < 60000; i++) @autoreleasepool {
          NSString* key = [NSString stringWithFormat:@"t%d-%d", t, i % 97];
          dictionary[key] = [NSObject new];
          if (i % 3 == 0) [dictionary removeObjectForKey:key];
        }
      });
    }
    while (dispatch_group_wait(group, DISPATCH_TIME_NOW) != 0) @autoreleasepool {
      for (NSString* key in dictionary) (void)dictionary[key];
      for (id object in dictionary.allValues) (void)[dictionary allKeysForObject:object];
    }
    dispatch_group_wait(group, DISPATCH_TIME_FOREVER);
    [dictionary removeAllObjects];
    check(dictionary.count == 0 && dictionary[@"t0-1"] == nil,
          @"a shared dictionary takes two threads and empties");
  }
  rtc(@"peerConnectionClose", @{@"peerConnectionId" : pc});
}

// The SDK's adapter dies with its channel, so a channel let go while one of
// its callbacks runs is a use after free. A delegate slow enough to be seen.
@interface SlowDelegate : NSObject <RTCDataChannelDelegate>
@property(nonatomic) _Atomic int entered;
@property(nonatomic) _Atomic int finished;
@end
@implementation SlowDelegate
- (void)dataChannelDidChangeState:(RTCDataChannel*)channel {
  _entered++;
  usleep(20 * 1000);
  _finished++;
}
- (void)dataChannel:(RTCDataChannel*)channel didReceiveMessageWithBuffer:(RTCDataBuffer*)buffer {}
- (void)dataChannel:(RTCDataChannel*)channel didChangeBufferedAmount:(uint64_t)amount {}
@end

// A channel that never opened is closed at once, and let go at once.
static void unopenedCloseLeavesNoCallbackRunning(void) {
  int running = 0, attached = 0, entered = 0;
  for (int i = 0; i < 25; i++) @autoreleasepool {
    NSString* pc = newPc();
    NSString* dc = newDc(pc);
    RTCDataChannel* channel = nativeDc(pc, dc);
    SlowDelegate* slow = [SlowDelegate new];
    channel.delegate = slow;
    __block int left = 0;
    dispatch_sync(dispatch_get_main_queue(), ^{
      deliver(@"FlutterWebRTC.Method", @"dataChannelClose",
              @{@"peerConnectionId" : pc, @"dataChannelId" : dc}, ^(id value) {});
      left = slow.finished;
    });
    attached += channel.delegate != nil;
    usleep(40 * 1000);
    running += slow.finished != left;
    entered += slow.entered;
    rtc(@"peerConnectionClose", @{@"peerConnectionId" : pc});
  }
  check(running == 0 && attached == 0 && entered > 0,
        [NSString stringWithFormat:@"dataChannelClose lets an unopened channel go with its delegate "
                                   @"detached (%d left) and no callback running (%d of 25 were; %d "
                                   @"callbacks seen)",
                                   attached, running, entered]);
}

#pragma mark - Open channels

typedef struct {
  __unsafe_unretained NSString *ours, *oursDc, *theirs, *theirsDc;
} Pair;
static NSMutableArray* pairNames;  // keeps the names in every Pair alive

static void candidate(NSString* to, NSDictionary* candidate) {
  dispatch_async(dispatch_get_global_queue(0, 0), ^{
    rtc(@"addCandidate", @{@"peerConnectionId" : to, @"candidate" : candidate});
  });
}

// Two connections of this plugin joined over loopback by a channel we opened.
// [opened] hears of every channel their side opens on ours.
static BOOL connectPair(Pair* pair, void (^opened)(void)) {
  NSString* ours = newPc();
  NSString* theirs = newPc();
  __block NSString* theirsDc = nil;
  dispatch_semaphore_t open = dispatch_semaphore_create(0);
  listenTo(pcChannel(ours), ^(NSDictionary* event) {
    if ([event[@"event"] isEqual:@"onCandidate"]) candidate(theirs, event[@"candidate"]);
    if ([event[@"event"] isEqual:@"didOpenDataChannel"] && opened) opened();
  });
  listenTo(pcChannel(theirs), ^(NSDictionary* event) {
    if ([event[@"event"] isEqual:@"onCandidate"]) candidate(ours, event[@"candidate"]);
    if ([event[@"event"] isEqual:@"didOpenDataChannel"]) {
      theirsDc = event[@"flutterId"];
      dispatch_semaphore_signal(open);
    }
  });
  NSString* oursDc = newDc(ours);
  listenTo(dcChannel(ours, oursDc), ^(NSDictionary* event) {});
  id offer = rtc(@"createOffer", @{@"peerConnectionId" : ours, @"constraints" : @{}});
  rtc(@"setLocalDescription", @{@"peerConnectionId" : ours, @"description" : offer});
  rtc(@"setRemoteDescription", @{@"peerConnectionId" : theirs, @"description" : offer});
  id answer = rtc(@"createAnswer", @{@"peerConnectionId" : theirs, @"constraints" : @{}});
  rtc(@"setLocalDescription", @{@"peerConnectionId" : theirs, @"description" : answer});
  rtc(@"setRemoteDescription", @{@"peerConnectionId" : ours, @"description" : answer});
  if (dispatch_semaphore_wait(open, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)) != 0) {
    return NO;
  }
  listenTo(dcChannel(theirs, theirsDc), ^(NSDictionary* event) {});
  @synchronized(pairNames) {
    [pairNames addObjectsFromArray:@[ ours, oursDc, theirs, theirsDc ]];
  }
  *pair = (Pair){ours, oursDc, theirs, theirsDc};
  return YES;
}
static void closePair(Pair pair) {
  for (NSString* pc in @[ pair.ours, pair.theirs ]) {
    rtc(@"peerConnectionClose", @{@"peerConnectionId" : pc});
    cancelOn(pcChannel(pc));
  }
}

static void sendOnMain(NSString* pc, NSString* dc, id data) {
  deliver(@"FlutterWebRTC.Method", @"dataChannelSend", @{
    @"peerConnectionId" : pc,
    @"dataChannelId" : dc,
    @"type" : [data isKindOfClass:NSString.class] ? @"text" : @"binary",
    @"data" : data
  }, ^(id value) {});
}

// The peer's answer to the close is what ends an open channel, so its last
// callback comes after dataChannelClose has returned. [queuedKb] still to be
// sent puts the close off, with a callback for every 100 KB that leaves.
static BOOL closeWhileOpen(int queuedKb, int mainBusyUs, BOOL bothSides, int settleMs) {
  Pair pair;
  if (!connectPair(&pair, nil)) return NO;
  cancelOn(dcChannel(pair.ours, pair.oursDc));
  if (bothSides) cancelOn(dcChannel(pair.theirs, pair.theirsDc));
  FlutterStandardTypedData* part =
      [FlutterStandardTypedData typedDataWithBytes:[NSMutableData dataWithLength:64 * 1024]];
  dispatch_sync(dispatch_get_main_queue(), ^{
    // The app's run loop ends a pool with every task; dispatch_main does not.
    @autoreleasepool {
      for (int sent = 0; sent < queuedKb; sent += 64) sendOnMain(pair.ours, pair.oursDc, part);
      deliver(@"FlutterWebRTC.Method", @"dataChannelClose",
              @{@"peerConnectionId" : pair.ours, @"dataChannelId" : pair.oursDc}, ^(id value) {});
      if (bothSides) {
        deliver(@"FlutterWebRTC.Method", @"dataChannelClose",
                @{@"peerConnectionId" : pair.theirs, @"dataChannelId" : pair.theirsDc},
                ^(id value) {});
      }
    }
    usleep(mainBusyUs);
  });
  usleep(settleMs * 1000);
  closePair(pair);
  return YES;
}

static void openChannelOutlivesItsCallbacks(void) {
  const long before = freedInCallback, heldBefore = callbacksHeld, freedBefore = freed;
  int opened = 0;
  holdCallbacksMs = 10;
  for (int i = 0; i < 20; i++) @autoreleasepool {
    opened += closeWhileOpen(2048, 5000, NO, 300);
  }
  holdCallbacksMs = 0;
  usleep(100 * 1000);
  const long inside = freedInCallback - before, held = callbacksHeld - heldBefore;
  check(opened == 20 && held >= 20 && freed - freedBefore >= 20 && inside == 0,
        [NSString stringWithFormat:@"a channel closed while open is never freed inside its own "
                                   @"callback (%ld were; %d opened, %ld freed, %ld callbacks held)",
                                   inside, opened, (long)(freed - freedBefore), held]);
}

static _Atomic int messagesEntered, messagesFinished;
@interface SlowReader : NSObject <RTCDataChannelDelegate>
@end
@implementation SlowReader
- (void)dataChannelDidChangeState:(RTCDataChannel*)channel {}
- (void)dataChannel:(RTCDataChannel*)channel didReceiveMessageWithBuffer:(RTCDataBuffer*)buffer {
  messagesEntered++;
  usleep(20 * 1000);
  messagesFinished++;
}
- (void)dataChannel:(RTCDataChannel*)channel didChangeBufferedAmount:(uint64_t)amount {}
@end

// Messages are being read while the connection closes, the channel with it.
static void connectionCloseEndsItsCallbacks(void) {
  const long before = freedInCallback;
  const int kRounds = 15;
  int caught = 0, running = 0, later = 0, notFreed = 0;
  for (int i = 0; i < kRounds; i++) @autoreleasepool {
    Pair pair;
    if (!connectPair(&pair, nil)) continue;
    NSString* ours = pair.ours;
    NSString* oursDc = pair.oursDc;
    SlowReader* slow = [SlowReader new];
    cancelOn(dcChannel(ours, oursDc));
    dispatch_sync(dispatch_get_main_queue(), ^{
      @autoreleasepool {
        [FlutterWebRTCPlugin sharedSingleton].peerConnections[ours].dataChannels[oursDc].delegate = slow;
        [messenger setMessageHandlerOnChannel:dcChannel(ours, oursDc) binaryMessageHandler:nil];
      }
    });
    const int enteredBefore = messagesEntered;
    const long freedBefore = freed;
    const Pair sender = pair;
    dispatch_sync(dispatch_get_main_queue(), ^{
      for (int n = 0; n < 10; n++) sendOnMain(sender.theirs, sender.theirsDc, @"x");
    });
    for (int wait = 0; messagesEntered == enteredBefore && wait < 1000; wait++) usleep(1000);
    __block int entered = 0, finished = 0;
    __block BOOL midCallback = NO;
    dispatch_sync(dispatch_get_main_queue(), ^{
      @autoreleasepool {
        midCallback = messagesEntered > messagesFinished;
        deliver(@"FlutterWebRTC.Method", @"peerConnectionClose", @{@"peerConnectionId" : ours},
                ^(id value) {});
      }
      entered = messagesEntered;
      finished = messagesFinished;
    });
    caught += midCallback;
    running += entered != finished;
    usleep(50 * 1000);
    later += messagesEntered != entered;
    notFreed += freed == freedBefore;
    closePair(pair);
  }
  const long inside = freedInCallback - before;
  check(caught >= kRounds / 2 && running == 0 && later == 0 && notFreed == 0 && inside == 0,
        [NSString stringWithFormat:@"peerConnectionClose ends the callbacks of an open channel before "
                                   @"it lets go (%d of %d closes cut into one; %d left running, %d "
                                   @"began later, %ld channels freed inside one, %d not freed)",
                                   caught, kRounds, running, later, inside, notFreed]);
}

// A peer may open and close channels for as long as the connection lives.
static void channelsOfOneConnectionAreBounded(void) {
  __block _Atomic int announced = 0;
  Pair pair;
  if (!connectPair(&pair, ^{ announced++; })) return check(NO, @"a pair connects");
  const int kChannels = 41;
  FlutterWebRTCPlugin* plugin = [FlutterWebRTCPlugin sharedSingleton];
  RTCPeerConnection* ours = plugin.peerConnections[pair.ours];
  RTCPeerConnection* theirs = plugin.peerConnections[pair.theirs];
  for (int i = 0; i < kChannels; i++) @autoreleasepool {
    if (i == kChannels - 1) usleep(500 * 1000);
    NSString* dc = newDc(pair.theirs);
    usleep(20 * 1000);
    rtc(@"dataChannelClose", @{@"peerConnectionId" : pair.theirs, @"dataChannelId" : dc});
    usleep(10 * 1000);
  }
  usleep(200 * 1000);
  __block NSUInteger held = 0, closing = 0;
  dispatch_sync(dispatch_get_main_queue(), ^{
    held = ours.dataChannels.count;
    // Asked by name, so an older plugin still compiles against this test.
    const SEL kept = sel_registerName("closingDataChannels");
    if ([theirs respondsToSelector:kept]) {
      closing = [((id(*)(id, SEL))objc_msgSend)(theirs, kept) count];
    }
  });
  check(held == 16 && announced == 15,
        [NSString stringWithFormat:@"a peer that opened %d channels left us 16 (%lu held, %d announced)",
                                   kChannels, (unsigned long)held, (int)announced]);
  check(closing <= 1, [NSString stringWithFormat:@"channels we closed are let go once closed, not at "
                                                 @"the end of the connection (%lu of %d still kept)",
                                                 (unsigned long)closing, kChannels]);
  closePair(pair);
}

static NSUInteger handlersOf(NSString* prefix) {
  NSUInteger count = 0;
  @synchronized(messenger) {
    for (NSString* channel in messenger.handlers) count += [channel hasPrefix:prefix];
  }
  return count;
}

// Dart closes, cancels, then disposes. A handler left registered holds its
// connection (or channel) and everything it holds until the app quits.
static void disposeLetsTheConnectionGo(void) {
  __block _Atomic int announced = 0;
  Pair pair;
  if (!connectPair(&pair, ^{ announced++; })) return check(NO, @"a pair connects");
  for (int i = 0; i < 3; i++) newDc(pair.theirs);
  for (int i = 0; i < 100 && announced < 3; i++) usleep(50 * 1000);
  NSString* channels = [@"FlutterWebRTC/dataChannelEvent" stringByAppendingString:pair.ours];
  const NSUInteger before = handlersOf(channels);
  rtc(@"peerConnectionClose", @{@"peerConnectionId" : pair.ours});
  cancelOn(pcChannel(pair.ours));
  rtc(@"peerConnectionDispose", @{@"peerConnectionId" : pair.ours});
  const NSUInteger connection = handlersOf(pcChannel(pair.ours)), left = handlersOf(channels);
  check(announced == 3 && before == 4 && connection == 0 && left == 0,
        [NSString stringWithFormat:@"a disposed connection keeps no event handler (%lu of its own, %lu of "
                                   @"%lu channels; %d announced)",
                                   (unsigned long)connection, (unsigned long)left,
                                   (unsigned long)before, (int)announced]);
  closePair(pair);
}

#pragma mark - Sinks other threads read

// A thread reads [read] as WebRTC or a capture does while the main thread sets
// and clears it. Read unguarded, the block is freed in between: a crash.
static void hammer(NSString* what, id object, SEL read, void (^set)(void), void (^clear)(void)) {
  __block _Atomic BOOL stop = NO;
  dispatch_group_t readers = dispatch_group_create();
  for (int t = 0; t < 2; t++) {
    dispatch_group_async(readers, dispatch_get_global_queue(0, 0), ^{
      while (!stop) @autoreleasepool {
        void (^sink)(id) = ((id(*)(id, SEL))objc_msgSend)(object, read);
        if (sink) sink(nil);
      }
    });
  }
  NSDate* end = [NSDate dateWithTimeIntervalSinceNow:1.5];
  while (end.timeIntervalSinceNow > 0) {
    dispatch_sync(dispatch_get_main_queue(), ^{
      for (int i = 0; i < 2000; i++) @autoreleasepool {
        set();
        clear();
      }
    });
  }
  stop = YES;
  dispatch_group_wait(readers, DISPATCH_TIME_FOREVER);
  check(YES, [what stringByAppendingString:@" survives a reader on another thread"]);
}

static void sinksSurviveOtherThreads(void) {
  // Made without their init: only the accessors and the stream handler run.
  struct {
    const char* name;
    BOOL viaListen;
    SEL read, write;
  } sinks[] = {
      {"FlutterWebRTCPlugin", YES, @selector(eventSink), NULL},
      {"HollowScreenAudioStreamHandler", YES, @selector(sink), NULL},
      {"FlutterRTCVideoPlatformViewController", YES, @selector(eventSink), NULL},
      {"RTCFrameCryptor", YES, @selector(eventSink), NULL},
      {"MacScreenShareAudioCapturer", NO, sel_registerName("onPcm"), sel_registerName("setOnPcm:")},
      {"MacScreenShareAudioCapturer", NO, sel_registerName("stream"), sel_registerName("setStream:")},
      {"FlutterScreenCaptureKitCapturer", NO, sel_registerName("stream"), sel_registerName("setStream:")},
  };
  static NSMutableArray* alive;  // never deallocated, for want of an init
  alive = [NSMutableArray new];
  for (size_t i = 0; i < sizeof sinks / sizeof *sinks; i++) {
    id object = class_createInstance(NSClassFromString(@(sinks[i].name)), 0);
    if (!object) {
      check(NO, [NSString stringWithFormat:@"%s exists", sinks[i].name]);
      continue;
    }
    [alive addObject:object];
    const SEL write = sinks[i].write;
    const BOOL viaListen = sinks[i].viaListen;
    hammer([NSString stringWithFormat:@"%s.%@", sinks[i].name, NSStringFromSelector(sinks[i].read)],
           object, sinks[i].read,
           ^{
             NSObject* captured = [NSObject new];
             id value = [^(id event) { (void)captured; } copy];
             if (viaListen) {
               [(id<FlutterStreamHandler>)object onListenWithArguments:nil eventSink:value];
             } else {
               ((void (*)(id, SEL, id))objc_msgSend)(object, write, value);
             }
           },
           ^{
             if (viaListen) {
               [(id<FlutterStreamHandler>)object onCancelWithArguments:nil];
             } else {
               ((void (*)(id, SEL, id))objc_msgSend)(object, write, nil);
             }
           });
  }
}

#pragma mark - Soak

static void glareOnce(void) {
  NSString* pc = newPc();
  listenTo(pcChannel(pc), ^(NSDictionary* event) {});
  NSString* dc = newDc(pc);
  listenTo(dcChannel(pc, dc), ^(NSDictionary* event) {});
  dispatch_group_t dial = dispatch_group_create();
  dispatch_group_async(dial, dispatch_get_global_queue(0, 0), ^{
    id offer = rtc(@"createOffer", @{@"peerConnectionId" : pc, @"constraints" : @{}});
    if (offer) rtc(@"setLocalDescription", @{@"peerConnectionId" : pc, @"description" : offer});
  });
  usleep(arc4random_uniform(30 * 1000));
  closeAll(pc, dc);
  dispatch_group_wait(dial, DISPATCH_TIME_FOREVER);
}

static void soak(int seconds) {
  __block _Atomic long teardowns = 0;
  NSDate* end = [NSDate dateWithTimeIntervalSinceNow:seconds];
  dispatch_group_t drivers = dispatch_group_create();
  for (int i = 0; i < 4; i++) {
    dispatch_group_enter(drivers);
    [NSThread detachNewThreadWithBlock:^{
      while (end.timeIntervalSinceNow > 0) @autoreleasepool {
        glareOnce();
        teardowns++;
      }
      dispatch_group_leave(drivers);
    }];
  }
  dispatch_group_wait(drivers, DISPATCH_TIME_FOREVER);
  check(emptied == 0, [NSString stringWithFormat:@"%ld glare teardowns, %ld pending tasks lost their closure",
                                                 (long)teardowns, (long)emptied]);
}

static void loop(int seconds) {
  const long before = freedInCallback;
  __block _Atomic long opened = 0;
  NSDate* end = [NSDate dateWithTimeIntervalSinceNow:seconds];
  dispatch_group_t drivers = dispatch_group_create();
  for (int i = 0; i < 3; i++) {
    dispatch_group_async(drivers, dispatch_get_global_queue(0, 0), ^{
      while (end.timeIntervalSinceNow > 0) @autoreleasepool {
        opened += closeWhileOpen(0, arc4random_uniform(1500), arc4random_uniform(2), 3);
      }
    });
  }
  dispatch_group_wait(drivers, DISPATCH_TIME_FOREVER);
  const long inside = freedInCallback - before;
  check(opened > 0 && inside == 0 && emptied == 0,
        [NSString stringWithFormat:@"%ld open channels closed, %ld freed inside a callback, %ld "
                                   @"pending tasks lost their closure",
                                   (long)opened, inside, (long)emptied]);
}

int main(int argc, char** argv) {
  setvbuf(stdout, NULL, _IOLBF, 0);
  const char* mode = argc > 1 ? argv[1] : "";
  const int seconds = argc > 2 ? atoi(argv[2]) : 0;
  messenger = [FakeMessenger new];
  pairNames = [NSMutableArray new];
  watchChannels();
  FakeRegistrar* registrar = [FakeRegistrar new];
  registrar.fake = messenger;
  [FlutterWebRTCPlugin registerWithRegistrar:registrar];
  dispatch_async(dispatch_get_global_queue(0, 0), ^{
    // Every adapter but loopback ignored: no packet leaves this Mac.
    rtc(@"initialize", @{
      @"options" : @{
        @"networkIgnoreMask" :
            @[ @"adapterTypeEthernet", @"adapterTypeWifi", @"adapterTypeCellular", @"adapterTypeVpn" ]
      }
    });
    if (strcmp(mode, "soak") == 0) {
      soak(seconds);
    } else if (strcmp(mode, "loop") == 0) {
      loop(seconds);
    } else if (strcmp(mode, "open") == 0) {
      openChannelOutlivesItsCallbacks();
    } else {
      unknownConnectionAnswers();
      queuedEventsKeepTheirOrder();
      listenLosesNoEvent();
      unopenedCloseLeavesNoCallbackRunning();
      openChannelOutlivesItsCallbacks();
      connectionCloseEndsItsCallbacks();
      channelsOfOneConnectionAreBounded();
      disposeLetsTheConnectionGo();
      sharedDictionariesAreLocked();
      eventsRaceListenAndCancel();
      sinksSurviveOtherThreads();
    }
    _exit(failures ? 1 : 0);
  });
  dispatch_main();
}
