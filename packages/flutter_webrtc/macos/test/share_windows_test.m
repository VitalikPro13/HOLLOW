// macOS: the share picker offers only windows a person can mean to share
// (MacShareableWindows). The decision is checked on CGWindowList entries shaped
// like system UI (Control Center, WindowServer), like the 66x20 helper windows
// Chromium and Electron apps keep at layer 0 (the purple "Window" of Dec 4) and
// like ordinary app windows; then the
// live lookup on this Mac: WindowServer's and Control Center's own windows are
// refused, a window this test opens (off every display) is kept, and so is
// every window WebRTC's list offers from a regular app. No permission needed.
// Built by packages/flutter_webrtc/linux/test/run_native_tests.sh
// share-windows-darwin (needs the WebRTC pod in macos/Pods).
#import <AppKit/AppKit.h>
#import <WebRTC/WebRTC.h>
#import "MacShareableWindows.h"

static int gFailures = 0;

@interface Sink : NSObject <RTCDesktopMediaListDelegate>
@end
@implementation Sink
- (void)didDesktopSourceAdded:(RTCDesktopSource *)source {}
- (void)didDesktopSourceRemoved:(RTCDesktopSource *)source {}
- (void)didDesktopSourceNameChanged:(RTCDesktopSource *)source {}
- (void)didDesktopSourceThumbnailChanged:(RTCDesktopSource *)source {}
@end

static void Check(BOOL ok, NSString *what) {
  printf("  %s %s\n", ok ? "ok  " : "FAIL", what.UTF8String);
  if (!ok) gFailures++;
}

static NSDictionary *Sized(NSString *owner, int layer, CGFloat w, CGFloat h) {
  NSDictionary *bounds = CFBridgingRelease(
      CGRectCreateDictionaryRepresentation(CGRectMake(10, 40, w, h)));
  return @{
    (__bridge NSString *)kCGWindowOwnerName : owner,
    (__bridge NSString *)kCGWindowLayer : @(layer),
    (__bridge NSString *)kCGWindowNumber : @4242,
    (__bridge NSString *)kCGWindowOwnerPID : @4242,
    (__bridge NSString *)kCGWindowBounds : bounds,
  };
}

static NSDictionary *Entry(NSString *owner, int layer) { return Sized(owner, layer, 800, 600); }

static BOOL RegularKeeps(NSDictionary *entry) {
  return [MacShareableWindows isShareableInfo:entry
                                    ownerKind:MacWindowOwnerRegularApp
                                ownerBundleId:@"com.brave.Browser"];
}

static void Sizes(void) {
  printf("decisions on window size (regular apps)\n");
  // Dec 4, NEW8: starting a share put up this untitled 66x20 layer-0 window of
  // Brave at (10,40); the picker showed it as "Window" with a purple thumbnail.
  Check(!RegularKeeps(Sized(@"Brave Browser", 0, 66, 20)),
        @"Brave's 66x20 helper window (the purple \"Window\") is left out");
  Check(![MacShareableWindows isShareableInfo:Sized(@"LibreraCommander", 0, 66, 20)
                                    ownerKind:MacWindowOwnerRegularApp
                                ownerBundleId:@"app.librera.LibreraCommander"],
        @"an Electron app's 66x20 helper window is left out");
  Check(!RegularKeeps(Sized(@"Brave Browser", 0, 382, 22)),
        @"a browser's link status bubble (382x22) is left out");
  Check(!RegularKeeps(Sized(@"Brave Browser", 0, 99, 600)), @"a window 99 points wide is left out");
  Check(!RegularKeeps(Sized(@"Brave Browser", 0, 800, 49)), @"a window 49 points tall is left out");
  NSMutableDictionary *noBounds = [Entry(@"Brave Browser", 0) mutableCopy];
  [noBounds removeObjectForKey:(__bridge NSString *)kCGWindowBounds];
  Check(!RegularKeeps(noBounds), @"an entry without bounds is left out");
  Check(RegularKeeps(Sized(@"Brave Browser", 0, 100, 50)), @"a 100x50 window is kept");
  Check(RegularKeeps(Sized(@"Calculator", 0, 230, 408)), @"a small app window (Calculator) is kept");
  Check(RegularKeeps(Sized(@"Brave Browser", 0, 1920, 962)), @"a maximized browser window is kept");
}

static void Decisions(void) {
  printf("decisions on CGWindowList entries\n");
  Check(![MacShareableWindows isShareableInfo:Entry(@"Control Center", 25)
                                    ownerKind:MacWindowOwnerBackgroundApp
                                ownerBundleId:@"com.apple.controlcenter"],
        @"the Control Center recording pill (menu bar, layer 25) is left out");
  Check(![MacShareableWindows isShareableInfo:Entry(@"Control Center", 0)
                                    ownerKind:MacWindowOwnerBackgroundApp
                                ownerBundleId:@"com.apple.controlcenter"],
        @"a Control Center window at layer 0 is left out");
  Check(![MacShareableWindows isShareableInfo:Entry(@"Window Server", 0)
                                    ownerKind:MacWindowOwnerNoApp
                                ownerBundleId:nil],
        @"a WindowServer status indicator at layer 0 is left out");
  Check(![MacShareableWindows isShareableInfo:Entry(@"screencaptureui", 0)
                                    ownerKind:MacWindowOwnerBackgroundApp
                                ownerBundleId:@"com.apple.screencaptureui"],
        @"screencaptureui's window is left out");
  Check(![MacShareableWindows isShareableInfo:Entry(@"WindowManager", 0)
                                    ownerKind:MacWindowOwnerBackgroundApp
                                ownerBundleId:@"com.apple.WindowManager"],
        @"WindowManager's (Stage Manager) window is left out");
  Check(![MacShareableWindows isShareableInfo:Entry(@"Terminal", 3)
                                    ownerKind:MacWindowOwnerRegularApp
                                ownerBundleId:@"com.apple.Terminal"],
        @"a regular app's floating window (layer 3) is left out");
  NSMutableDictionary *noLayer = [Entry(@"X", 0) mutableCopy];
  [noLayer removeObjectForKey:(__bridge NSString *)kCGWindowLayer];
  Check(![MacShareableWindows isShareableInfo:noLayer
                                    ownerKind:MacWindowOwnerRegularApp
                                ownerBundleId:@"com.example.x"],
        @"an entry without a layer is left out");
  Check(![MacShareableWindows isShareableInfo:nil
                                    ownerKind:MacWindowOwnerRegularApp
                                ownerBundleId:@"com.brave.Browser"],
        @"a window that is gone (no entry) is left out");
  Check([MacShareableWindows isShareableInfo:Entry(@"Terminal", 0)
                                   ownerKind:MacWindowOwnerRegularApp
                               ownerBundleId:@"com.apple.Terminal"],
        @"an Apple app's own window (Terminal) is kept");
  Check([MacShareableWindows isShareableInfo:Entry(@"Brave Browser", 0)
                                   ownerKind:MacWindowOwnerRegularApp
                               ownerBundleId:@"com.brave.Browser"],
        @"a browser window is kept");
  Check([MacShareableWindows isShareableInfo:Entry(@"Raycast", 0)
                                   ownerKind:MacWindowOwnerBackgroundApp
                               ownerBundleId:@"com.raycast.macos"],
        @"a third-party menu bar app's window is kept");
  Check([MacShareableWindows isShareableInfo:Entry(@"java", 0)
                                   ownerKind:MacWindowOwnerBackgroundApp
                               ownerBundleId:nil],
        @"a background app without a bundle id (a script's window) is kept");
}

static void Live(void) {
  printf("live lookups on this Mac\n");
  CFArrayRef all = CGWindowListCopyWindowInfo(kCGWindowListOptionAll, kCGNullWindowID);
  int serverWindows = 0, ccWindows = 0;
  BOOL serverOk = YES, ccOk = YES;
  for (NSDictionary *w in (__bridge NSArray *)all) {
    NSString *owner = w[(__bridge NSString *)kCGWindowOwnerName];
    CGWindowID wid = [w[(__bridge NSString *)kCGWindowNumber] unsignedIntValue];
    if ([owner isEqualToString:@"Window Server"]) {
      serverWindows++;
      if ([MacShareableWindows isShareableWindow:wid name:@"" log:NO]) serverOk = NO;
    } else if ([owner isEqualToString:@"Control Center"]) {
      ccWindows++;
      if ([MacShareableWindows isShareableWindow:wid name:@"" log:NO]) ccOk = NO;
    }
  }
  CFRelease(all);
  Check(serverWindows > 0 && serverOk,
        [NSString stringWithFormat:@"all %d WindowServer windows are left out", serverWindows]);
  Check(ccWindows > 0 && ccOk,
        [NSString stringWithFormat:@"all %d Control Center windows are left out", ccWindows]);
  Check(![MacShareableWindows isShareableWindow:0xFFFFFFF0u name:@"" log:NO],
        @"a window id nobody holds is left out");

  // Hollow's sink (webrtc_native_log.dart) forwards warnings and up only.
  __block NSString *logged = nil;
  RTCCallbackLogger *sink = [RTCCallbackLogger new];
  sink.severity = RTCLoggingSeverityWarning;
  [sink start:^(NSString *message) {
    if ([message containsString:@"Share picker leaves out window"]) logged = message;
  }];
  [MacShareableWindows isShareableWindow:0xFFFFFFF0u name:@"probe" log:YES];
  [sink stop];
  Check(logged != nil, [NSString stringWithFormat:@"a refusal reaches a warning-level log sink (%@)",
                                                  [logged stringByTrimmingCharactersInSet:
                                                      NSCharacterSet.newlineCharacterSet]]);

  // A plain window of this test (no Dock icon: a background app without a
  // bundle id), placed off every display.
  [NSApplication sharedApplication];
  // Borderless: a titled window is moved back onto a display. Fully transparent.
  NSWindow *own = [[NSWindow alloc] initWithContentRect:NSMakeRect(-30000, -30000, 200, 120)
                                              styleMask:NSWindowStyleMaskBorderless
                                                backing:NSBackingStoreBuffered
                                                  defer:NO];
  own.alphaValue = 0;
  own.ignoresMouseEvents = YES;
  [own orderBack:nil];
  // The window server knows the window once the run loop flushed it.
  [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.3]];
  CGWindowID ownId = (CGWindowID)own.windowNumber;
  Check(ownId > 0 && [MacShareableWindows isShareableWindow:ownId name:@"" log:NO],
        @"this test's own plain window is kept");
  [own close];

  // Every window WebRTC lists from a regular app stays.
  Sink *listSink = [Sink new];
  RTCDesktopMediaList *list =
      [[RTCDesktopMediaList alloc] initWithType:RTCDesktopSourceTypeWindow delegate:listSink];
  [list UpdateSourceList:YES updateAllThumbnails:NO];
  NSArray<RTCDesktopSource *> *sources = [list getSources];
  NSArray<RTCDesktopSource *> *kept = [MacShareableWindows shareableSources:sources log:NO];
  // Sized against the floor; a small one listed here is a live helper window.
  int regular = 0, regularKept = 0, small = 0, smallKept = 0;
  for (RTCDesktopSource *s in sources) {
    CFArrayRef e = CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow,
                                              (CGWindowID)s.sourceId.longLongValue);
    if (e == NULL) continue;
    if (CFArrayGetCount(e) > 0) {
      NSDictionary *w = (__bridge NSDictionary *)CFArrayGetValueAtIndex(e, 0);
      NSRunningApplication *app = [NSRunningApplication
          runningApplicationWithProcessIdentifier:[w[(__bridge NSString *)kCGWindowOwnerPID]
                                                      intValue]];
      CGRect frame = CGRectZero;
      CGRectMakeWithDictionaryRepresentation(
          (__bridge CFDictionaryRef)w[(__bridge NSString *)kCGWindowBounds], &frame);
      BOOL isKept = [kept containsObject:s];
      if (frame.size.width < 100 || frame.size.height < 50) {
        small++;
        if (isKept) smallKept++;
      } else if (app.activationPolicy == NSApplicationActivationPolicyRegular) {
        regular++;
        if (isKept) regularKept++;
      }
    }
    CFRelease(e);
  }
  Check(regular > 0 && regularKept == regular,
        [NSString stringWithFormat:@"%d of %d listed regular-app windows kept (%lu listed)",
                                   regularKept, regular, (unsigned long)sources.count]);
  Check(smallKept == 0, [NSString stringWithFormat:@"%d of %d listed windows under 100x50 kept",
                                                   smallKept, small]);

  RTCDesktopMediaList *screens =
      [[RTCDesktopMediaList alloc] initWithType:RTCDesktopSourceTypeScreen delegate:listSink];
  [screens UpdateSourceList:YES updateAllThumbnails:NO];
  NSArray<RTCDesktopSource *> *displays = [screens getSources];
  BOOL allScreens = displays.count > 0;
  for (RTCDesktopSource *s in displays) {
    if (![MacShareableWindows isShareableSource:s log:NO]) allScreens = NO;
  }
  Check(allScreens, [NSString stringWithFormat:@"all %lu screens are kept",
                                               (unsigned long)displays.count]);
}

int main(void) {
  @autoreleasepool {
    Decisions();
    Sizes();
    Live();
  }
  if (gFailures > 0) {
    printf("share-windows-darwin: %d FAILED\n", gFailures);
    return 1;
  }
  printf("share-windows-darwin: passed\n");
  return 0;
}
