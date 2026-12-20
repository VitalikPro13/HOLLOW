import 'dart:ffi';
import 'dart:io';

import 'package:ffi/ffi.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';

import 'x11_window_owner.dart';

/// Which desktop capture source types the CURRENT session can actually produce.
///
/// Wayland is the only case that differs: windows cannot be enumerated there
/// at all (a media list pops a portal dialog, and a window list used to
/// SIGSEGV inside libwebrtc, issue #30), so shares ride the
/// `wayland-portal:<gen>` sentinel and the portal's own picker
/// (`flutter_screen_capture.cc`).
class DesktopCaptureSupport {
  /// A Wayland session, decided exactly as libwebrtc's
  /// `DesktopCapturer::IsRunningUnderWayland()`, so our answer and its
  /// capturer choice cannot disagree.
  static bool get isWaylandSession {
    if (!Platform.isLinux) return false;
    final env = Platform.environment;
    if (!(env['XDG_SESSION_TYPE'] ?? '').startsWith('wayland')) return false;
    return (env['WAYLAND_DISPLAY'] ?? '').isNotEmpty;
  }

  /// Whether windows can be ENUMERATED. False on Wayland (portal picker only).
  static bool get canShareWindows => !isWaylandSession;

  /// Whether the picker delegates the choice to xdg-desktop-portal.
  static bool get usePortalPicker => isWaylandSession;

  /// Source types worth enumerating. Empty under the portal picker, where
  /// enumeration itself pops a prompt.
  static List<SourceType> get sourceTypes =>
      usePortalPicker ? const [] : const [SourceType.Screen, SourceType.Window];

  // Reusing the SAME portal generation restores the previous pick without a
  // prompt; bumping it forces a fresh one. RAM-only by design: the native
  // side's restore tokens die with the process.

  static int _portalGeneration = 0;

  /// True once a portal share succeeded this run, so the next can reuse it.
  static bool portalGrantLikely = false;

  /// The deviceId sentinel `getDisplayMedia` understands.
  static String get portalSourceId => 'wayland-portal:$_portalGeneration';

  /// Windows share capturer: Windows.Graphics.Capture for window shares (a
  /// covered or background window keeps streaming, so the window is not
  /// raised and Windows draws its capture border; where WGC is unavailable
  /// the legacy capturer takes over and raises it) and for screen shares.
  /// Both held 60 fps on WGC idle and under load (m1-webrtc 5d), where DXGI
  /// screen capture drops to ~41 while a video plays; WGC's extra idle CPU is
  /// the accepted price of a steady 60 (Vitalik, Dec 20).
  /// `HOLLOW_SHARE_CAPTURER` (legacy, wgc-window, wgc-screen, wgc) overrides
  /// both, for measurements.
  static const bool wgcWindowShares = true;
  static const bool wgcScreenShares = true;

  /// The `hollowCapture` video constraint the desktop plugin reads; null =
  /// the legacy capturers (and everywhere but Windows).
  static Map<String, Object>? captureOptions({
    @visibleForTesting bool? isWindows,
    @visibleForTesting Map<String, String>? environment,
  }) {
    if (!(isWindows ?? Platform.isWindows)) return null;
    var window = wgcWindowShares;
    var screen = wgcScreenShares;
    switch ((environment ?? Platform.environment)['HOLLOW_SHARE_CAPTURER']) {
      case 'legacy':
        window = false;
        screen = false;
      case 'wgc-window':
        window = true;
        screen = false;
      case 'wgc-screen':
        window = false;
        screen = true;
      case 'wgc':
        window = true;
        screen = true;
    }
    if (!window && !screen) return null;
    return {'wgcWindow': window, 'wgcScreen': screen, 'noFocus': window};
  }

  /// Whether [sourceId] is a portal-first sentinel. Such a share must NEVER
  /// re-enumerate sources first: enumeration pops a portal dialog of its own.
  static bool isPortalSourceId(String sourceId) =>
      sourceId.startsWith('wayland-portal:');

  /// Forgets the current portal grant so the NEXT share prompts afresh.
  static void bumpPortalGeneration() {
    _portalGeneration++;
    portalGrantLikely = false;
  }

  /// Whether [source] is one of Hollow's own windows, which the picker never
  /// offers: its share audio would carry Hollow itself (the call's voices, a
  /// watched share's sound). A window source's id is its handle on Windows and
  /// its X11 window id on Linux; the capturer refuses such a window as well.
  static bool isOwnWindow(DesktopCapturerSource source) {
    if (source.type != SourceType.Window) return false;
    final own = debugOwnPid ?? pid;
    if (source.pid != 0 && source.pid == own) return true;
    final id = int.tryParse(source.id);
    if (id == null || id <= 0) return false;
    final owner = (debugWindowPidOf ?? _windowPidOf)(id);
    return owner != 0 && owner == own;
  }

  /// Test seams for [isOwnWindow]: this process's id and a window's owner.
  @visibleForTesting
  static int? debugOwnPid;
  @visibleForTesting
  static int Function(int hwnd)? debugWindowPidOf;

  /// Test seam for the Linux owner lookup alone (an X11 window id to its
  /// `_NET_WM_PID`).
  @visibleForTesting
  static int Function(int xid)? debugX11WindowPid;

  static int Function(int, Pointer<Uint32>)? _getWindowThreadProcessId;
  static bool _lookedUp = false;

  static int _windowPidOf(int id) => switch (defaultTargetPlatform) {
    TargetPlatform.windows => _win32WindowPid(id),
    TargetPlatform.linux => (debugX11WindowPid ?? X11WindowOwner.pidOf)(id),
    _ => 0,
  };

  static int _win32WindowPid(int hwnd) {
    if (!Platform.isWindows) return 0;
    if (!_lookedUp) {
      _lookedUp = true;
      try {
        _getWindowThreadProcessId = DynamicLibrary.open('user32.dll')
            .lookupFunction<
              Uint32 Function(IntPtr, Pointer<Uint32>),
              int Function(int, Pointer<Uint32>)
            >('GetWindowThreadProcessId');
      } catch (_) {}
    }
    final fn = _getWindowThreadProcessId;
    if (fn == null) return 0;
    final out = calloc<Uint32>();
    try {
      return fn(hwnd, out) == 0 ? 0 : out.value;
    } finally {
      calloc.free(out);
    }
  }
}

/// Our own share's capture and self-preview, shared by voice channels and
/// DM calls.
class ShareCapture {
  /// Test seams: stand-ins for the platform picker and the preview renderer.
  @visibleForTesting
  static Future<MediaStream> Function()? debugOpen;
  @visibleForTesting
  static RTCVideoRenderer Function()? debugRenderer;

  /// Opens the platform capture. The picker (Android consent, the iOS
  /// broadcast sheet, the Wayland portal) is up for as long as this waits,
  /// and the app stays usable meanwhile.
  static Future<MediaStream> open({
    required String sourceId,
    required int width,
    required int height,
    required int fps,
    required bool shareAudio,
  }) async {
    final seam = debugOpen;
    if (seam != null) return seam();
    // Capture screen ONCE. Source enumeration is desktop-only; mobile
    // captures THE screen (MediaProjection / ReplayKit broadcast).
    if (Platform.isAndroid) {
      // Constraints are ignored by the Android plugin (MediaProjection captures
      // at native display size); the per-peer encoder cap does the downscaling.
      return navigator.mediaDevices.getDisplayMedia({
        'video': true,
        'audio': false,
      });
    } else if (Platform.isIOS) {
      // 'broadcast' selects the ReplayKit Broadcast Upload Extension path.
      return navigator.mediaDevices.getDisplayMedia({
        'video': {'deviceId': 'broadcast'},
        'audio': false,
      });
    } else {
      // A Wayland portal-first share MUST NOT re-enumerate: enumerating here
      // would pop an extra xdg-desktop-portal dialog. A re-list only: a full
      // listing also captures a thumbnail of every source, and on Windows the
      // platform thread waits behind those (#172: minutes, while sharing).
      if (!DesktopCaptureSupport.isPortalSourceId(sourceId)) {
        await desktopCapturer.updateSources(
          types: DesktopCaptureSupport.sourceTypes,
        );
      }
      // Windows and Linux carry share audio over a data channel, so never ask
      // getDisplayMedia for audio: the WASAPI path crashes Windows.
      final getDisplayAudio =
          shareAudio && !Platform.isWindows && !Platform.isLinux;

      final capture = DesktopCaptureSupport.captureOptions();
      final stream = await navigator.mediaDevices.getDisplayMedia({
        'video': {
          'deviceId': {'exact': sourceId},
          'hollowCapture': ?capture,
          'mandatory': {
            'frameRate': fps.toDouble(),
            'width': width,
            'height': height,
          },
        },
        'audio': getDisplayAudio,
      });
      // The portal grant now exists: the next share can reuse it promptless.
      if (DesktopCaptureSupport.isPortalSourceId(sourceId)) {
        DesktopCaptureSupport.portalGrantLikely = true;
      }
      return stream;
    }
  }

  /// The video track ids of the shares we are sending now, desktop or phone,
  /// by owner; a call recording films one and follows it when the source
  /// changes (#171, #172).
  static final OwnShares ownShares = OwnShares._();

  /// Called by [owner] whenever its live capture stream changes; null = it
  /// shares nothing now. Never touches another owner's share.
  static void noteOwnShare(ShareOwner owner, MediaStream? capture) {
    String? id;
    try {
      final tracks = capture?.getVideoTracks() ?? const <MediaStreamTrack>[];
      id = tracks.isEmpty ? null : tracks.first.id;
    } catch (_) {
      id = null;
    }
    ownShares.note(owner, id);
  }

  static RTCVideoRenderer newPreview() =>
      debugRenderer?.call() ?? RTCVideoRenderer();

  /// Closes a capture and preview no share owns; either may be null.
  static Future<void> close(
    MediaStream? capture,
    RTCVideoRenderer? preview,
  ) async {
    if (preview != null) {
      try {
        preview.srcObject = null;
        await preview.dispose();
      } catch (_) {}
    }
    if (capture == null) return;
    for (final t in capture.getTracks()) {
      try {
        await t.stop();
      } catch (_) {}
    }
    try {
      await capture.dispose();
    } catch (_) {}
  }
}

/// Who sends a share of ours: a voice room or meeting, or a DM call.
enum ShareOwner { room, dmCall }

/// Our live shares' video track ids, one per owner, so one owner ending (a DM
/// ring cleaned up while a room share runs) never ends another's.
class OwnShares extends ChangeNotifier {
  OwnShares._();
  final Map<ShareOwner, String> _tracks = {};

  /// The owner whose share went live last; null while we share nothing.
  ShareOwner? get newest => _tracks.isEmpty ? null : _tracks.keys.last;

  String? trackOf(ShareOwner? owner) => owner == null ? null : _tracks[owner];

  void note(ShareOwner owner, String? trackId) {
    if (_tracks[owner] == trackId) return;
    _tracks.remove(owner);
    if (trackId != null) _tracks[owner] = trackId;
    notifyListeners();
  }

  @visibleForTesting
  void debugReset() => _tracks.clear();
}
