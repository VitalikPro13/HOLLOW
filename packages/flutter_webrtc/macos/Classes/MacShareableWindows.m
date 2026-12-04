#import "MacShareableWindows.h"

#import <AppKit/AppKit.h>
#import <WebRTC/RTCLogging.h>

// Points. A titled window's title bar alone is 28 tall and the smallest app
// windows (Calculator 230x408) sit far above this; below it are only helper
// surfaces (Chromium's 66x20 windows, a link status bubble 22 tall).
static const CGFloat kMinShareWidth = 100;
static const CGFloat kMinShareHeight = 50;

@implementation MacShareableWindows

+ (BOOL)isShareableInfo:(NSDictionary *)info
              ownerKind:(MacWindowOwnerKind)kind
          ownerBundleId:(NSString *)bundleId {
  id layer = info[(__bridge NSString *)kCGWindowLayer];
  if (![layer isKindOfClass:[NSNumber class]] || [layer intValue] != 0) return NO;
  CGRect frame;
  id bounds = info[(__bridge NSString *)kCGWindowBounds];
  if (![bounds isKindOfClass:[NSDictionary class]] ||
      !CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)bounds, &frame) ||
      frame.size.width < kMinShareWidth || frame.size.height < kMinShareHeight) {
    return NO;
  }
  switch (kind) {
    case MacWindowOwnerNoApp:
      return NO;
    case MacWindowOwnerBackgroundApp:
      return ![bundleId hasPrefix:@"com.apple."];
    case MacWindowOwnerRegularApp:
      return YES;
  }
  return NO;
}

+ (BOOL)isShareableSource:(RTCDesktopSource *)source log:(BOOL)log {
  if (source.sourceType != RTCDesktopSourceTypeWindow) return YES;
  long long wid = source.sourceId.longLongValue;
  if (wid <= 0 || wid > UINT32_MAX) return NO;
  return [self isShareableWindow:(CGWindowID)wid name:source.name log:log];
}

+ (BOOL)isShareableWindow:(CGWindowID)wid name:(NSString *)name log:(BOOL)log {
  NSDictionary *info = nil;
  CFArrayRef list = CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, wid);
  if (list != NULL) {
    if (CFArrayGetCount(list) > 0) {
      info = [(__bridge NSDictionary *)CFArrayGetValueAtIndex(list, 0) copy];
    }
    CFRelease(list);
  }

  MacWindowOwnerKind kind = MacWindowOwnerNoApp;
  NSString *bundleId = nil;
  id pid = info[(__bridge NSString *)kCGWindowOwnerPID];
  if ([pid isKindOfClass:[NSNumber class]]) {
    NSRunningApplication *app =
        [NSRunningApplication runningApplicationWithProcessIdentifier:[pid intValue]];
    if (app != nil) {
      bundleId = app.bundleIdentifier;
      kind = app.activationPolicy == NSApplicationActivationPolicyRegular
                 ? MacWindowOwnerRegularApp
                 : MacWindowOwnerBackgroundApp;
    }
  }

  BOOL shareable = [self isShareableInfo:info ownerKind:kind ownerBundleId:bundleId];
  if (!shareable && log) {
    // Warning: Hollow's sink forwards warnings and up (webrtc_native_log.dart).
    NSDictionary *b = info[(__bridge NSString *)kCGWindowBounds];
    RTCLogWarning(@"Share picker leaves out window %u \"%@\" (owner %@, %@, layer %@, %@x%@)", wid,
                  name, info[(__bridge NSString *)kCGWindowOwnerName] ?: @"gone",
                  bundleId ?: @"no app", info[(__bridge NSString *)kCGWindowLayer] ?: @"-",
                  b[@"Width"] ?: @"-", b[@"Height"] ?: @"-");
  }
  return shareable;
}

+ (NSArray<RTCDesktopSource *> *)shareableSources:(NSArray<RTCDesktopSource *> *)sources
                                              log:(BOOL)log {
  NSMutableArray<RTCDesktopSource *> *kept = [NSMutableArray arrayWithCapacity:sources.count];
  for (RTCDesktopSource *source in sources) {
    if ([self isShareableSource:source log:log]) [kept addObject:source];
  }
  return kept;
}

@end
