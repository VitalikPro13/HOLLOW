#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#import <WebRTC/WebRTC.h>

NS_ASSUME_NONNULL_BEGIN

/// Who owns a window, as far as the share picker cares.
typedef NS_ENUM(NSInteger, MacWindowOwnerKind) {
  /// No running application: WindowServer itself or a daemon.
  MacWindowOwnerNoApp,
  /// An app with a Dock icon.
  MacWindowOwnerRegularApp,
  /// An accessory or background-only app (menu bar extras, system agents).
  MacWindowOwnerBackgroundApp,
};

/// The share picker offers only windows a person can mean to share. WebRTC's
/// window list keeps any on-screen layer-0 window, so a tiny helper window an
/// app put up when the share started showed up as a shareable "Window" with a
/// purple thumbnail that vanished again and could not be shared.
@interface MacShareableWindows : NSObject

/// YES for a screen, and for a window whose owner and layer make it an app's
/// own window (`isShareableInfo:` on the window's current CGWindowList entry).
+ (BOOL)isShareableSource:(RTCDesktopSource *)source log:(BOOL)log;

/// The same for a window id (`name` only names it in the log).
+ (BOOL)isShareableWindow:(CGWindowID)windowId name:(NSString *)name log:(BOOL)log;

/// `sources` without the ones `isShareableSource:` refuses, order kept.
+ (NSArray<RTCDesktopSource *> *)shareableSources:(NSArray<RTCDesktopSource *> *)sources
                                              log:(BOOL)log;

/// The decision on one CGWindowList entry. Refused: no entry (the window is
/// gone), a layer other than 0, a window under 100x50 points (helper windows:
/// starting a share put up an untitled 66x20 Brave window, listed as a purple
/// "Window"), an owner that is no app (WindowServer), and an Apple background
/// agent (Control Center, WindowManager, screencaptureui).
/// A third-party accessory app's window stays: those are ordinary windows.
+ (BOOL)isShareableInfo:(nullable NSDictionary *)info
              ownerKind:(MacWindowOwnerKind)kind
          ownerBundleId:(nullable NSString *)bundleId;

@end

NS_ASSUME_NONNULL_END
