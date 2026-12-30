import 'dart:async';
import 'dart:io';
import 'dart:ui';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/services/gif_thumb_cache.dart';
import 'package:hollow/src/core/rust_licenses.dart';
import 'package:hollow/src/core/services/video_backend.dart';
import 'package:hollow/src/core/providers/channel_on_screen_provider.dart';
import 'package:hollow/src/core/providers/member_panel_provider.dart';
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/core/app_relaunch.dart' show runBeforeAppExit;
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/identity.dart' as identity_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/core/perf_sentinel.dart';
import 'package:hollow/src/core/services/webrtc_native_log.dart';
import 'package:hollow/src/core/services/deep_link_service.dart';
import 'package:hollow/src/core/services/tray_service.dart';
import 'package:hollow/src/core/services/unified_push_service.dart';
import 'package:hollow/src/core/frame_schedule_probe.dart';
import 'package:hollow/src/core/shared_tickers.dart';
import 'package:hollow/src/core/reduce_motion.dart';
import 'package:hollow/src/core/shop_availability.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/ui/app.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/dialogs/storage_node_exit_guard.dart';
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/core/crash_log.dart';
import 'package:hollow/src/core/push/fcm_link.dart';
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/single_instance_lock.dart';
import 'package:hollow/src/core/services/ios_data_dir_migration.dart';
import 'package:hollow/src/core/services/ios_launch_gate.dart';
import 'package:hollow/src/core/services/stored_picks.dart';
import 'package:hollow/src/ui/shader_warmup.dart';
import 'package:window_manager/window_manager.dart';

/// Global provider container, used by the window and tray listeners.
late final ProviderContainer _container;

/// True when this is the only instance, so it is safe to proceed.
bool _acquireSingleInstanceLock() {
  final sep = Platform.pathSeparator;
  final String lockDir;
  if (isPortableMode || isPinnedProfile) {
    // Portable copies and pinned profiles (issue #47) lock inside their own
    // data root, so a portable and an installed copy can coexist. Two
    // profiles from the SAME exe still cannot: the native
    // SendAppLinkToInstance() forwarder exits a second instance pre-Flutter.
    lockDir = hollowDataDir;
  } else {
    final appDataDir = Platform.environment['APPDATA'] ??
        Platform.environment['HOME'] ??
        '.';
    lockDir = '$appDataDir${sep}Hollow';
  }
  return SingleInstanceLock.acquire(lockDir);
}

/// Captures Flutter framework and platform/async errors into
/// hollow_crash.log, alongside hollow_debug.log.
Future<void> _initCrashLogging() async {
  try {
    CrashLog.init(hollowDataDir);

    FlutterError.onError = (details) {
      FlutterError.presentError(details); // still print to console
      CrashLog.record(
          'FLUTTER-ERROR', details.exceptionAsString(), details.stack);
    };

    // Async and platform errors the Flutter framework does not catch.
    PlatformDispatcher.instance.onError = (error, stack) {
      debugPrint('[HOLLOW-CRASH] $error\n$stack');
      CrashLog.record('PLATFORM-ERROR', error, stack);
      return true; // handled
    };
  } catch (e) {
    debugPrint('[HOLLOW] Failed to init crash logging: $e');
  }
}

Future<void> main(List<String> args) async {
  // A push woke a dead process: run the wake handler only, never the app.
  if (Platform.isAndroid && args.contains(kUnifiedPushBackgroundArg)) {
    await runUnifiedPushBackground();
    return;
  }

  final binding = FrameScheduleProbe.ensureInitialized();

  // A push launched a dead app behind the screen: the iOS extension handles
  // that push, so nothing boots (no database, no node) until the app is shown.
  final heldBehindScreen = await IosLaunchGate.waitUntilOnScreen();

  // Portrait-only on phones and tablets: landscape and tablet layouts are
  // unhandled. Also enforced in AndroidManifest.xml and Info.plist (iPad
  // needs UIRequiresFullScreen for the lock to hold).
  if (Platform.isAndroid || Platform.isIOS) {
    await SystemChrome.setPreferredOrientations(
        [DeviceOrientation.portraitUp]);
  }

  // In release, debugPrint is a real print on every platform and the event
  // dispatcher prints per network event. Release diagnostics go through
  // hollow_log!/logFromDart into hollow_debug.log instead.
  if (kReleaseMode) {
    debugPrint = (String? message, {int? wrapWidth}) {};
  }

  registerRustLicenses();

  // #155: Windows releases 0.12.1 to 0.14.1 left their build machine's database
  // in <app>\hollow_data; the installer clears it too, the zip has only this.
  // Before detection, so the folder is judged without it.
  final strayDir = Platform.isWindows ? portableCandidatePath() : null;
  final strayRemoved =
      strayDir == null ? const <String>[] : removeShippedStrayData(strayDir);

  // Must run before the single-instance lock, so a portable copy locks inside
  // its own data folder, and before any file I/O.
  await initHollowDataDir(forcePortable: args.contains('--portable'));

  if (Platform.isWindows || Platform.isLinux || Platform.isMacOS) {
    if (!_acquireSingleInstanceLock()) {
      exit(0);
    }
  }

  // Pre-compile GPU shaders before the first frame so Skia does not compile
  // them mid-animation (20-200ms each, dropped frames).
  //
  // DESKTOP-SKIA ONLY, paired with `ImpellerSwitch::Disabled` in
  // windows/runner/main.cpp and `fl_dart_project_set_enable_impeller` in
  // linux/runner/my_application.cc. Impeller compiles its shaders at build
  // time, so warming them there only delays the first frame; move this
  // condition whenever a platform goes back to Impeller.
  if (Platform.isWindows || Platform.isLinux) {
    await HollowShaderWarmUp().execute();
  }

  // iOS: the data dir moves into the App Group container so the Notification
  // Service Extension can open the SAME SQLCipher DB and identity. Must
  // happen BEFORE RustLib opens it; falls back to the private dir on failure.
  if (Platform.isIOS) {
    final migrated =
        await IosDataDirMigration.resolveAndMigrate(hollowDataDir);
    if (migrated != null) {
      overrideHollowDataDir(migrated);
      debugPrint('████ [HOLLOW] iOS data dir → App Group: $migrated');
    }
  }
  // Plaintext a killed or older app left outside the data root: picker
  // copies, Save stages, exports. Done before anything can pick or stage.
  if (Platform.isIOS || Platform.isAndroid) {
    await sweepAtLaunch();
  }

  await RustLib.init();

  // The dirs crate returns None on mobile, and a portable copy or pinned
  // profile needs Rust's data_dir() to follow the chosen root rather than
  // the OS profile dir.
  if (Platform.isAndroid || Platform.isIOS || isPortableMode || isPinnedProfile) {
    await identity_api.setDataDir(path: hollowDataDir);
  }
  if (Platform.isAndroid || Platform.isIOS) await namePickFolders();
  // The portable verdict into hollow_debug.log, so a "marker not picked up"
  // report is diagnosable from the log alone.
  if (Platform.isWindows || Platform.isLinux || Platform.isMacOS) {
    network_api
        .logFromDart(
            message: '[PORTABLE] $portableDetectionNote'
                '${isPortableMode ? ' (ACTIVE, data root: $hollowDataDir)' : ''}')
        .catchError((_) {});
    if (strayRemoved.isNotEmpty) {
      network_api
          .logFromDart(
              message: '[PORTABLE] removed the stray ${strayRemoved.join(', ')} '
                  'an old release shipped beside the app')
          .catchError((_) {});
    }
  }

  if (IosLaunchGate.unanswered) {
    network_api
        .logFromDart(message: '[HOLLOW-LAUNCH] gate channel missing, booting')
        .catchError((_) {});
  }
  if (heldBehindScreen != null) {
    network_api
        .logFromDart(
            message: '[HOLLOW-LAUNCH] launched behind the screen, waited '
                '${heldBehindScreen.inSeconds} s for it to be shown')
        .catchError((_) {});
  }

  // Frame-stall logger plus slow platform-channel watchdog. Anomalies only.
  PerfSentinel.init();
  WebRtcNativeLog.start();
  // One burst, 20s in, naming what keeps asking for frames on an idle window.
  binding.startBurst(sink: PerfSentinel.emit);

  // Required before any FCM token generation.
  if ((Platform.isAndroid || Platform.isIOS) && fcmLink.available) {
    try {
      await fcmLink.init();
      debugPrint('████ [HOLLOW] Firebase initialized in main()');
    } catch (e) {
      debugPrint('████ [HOLLOW] Firebase init failed in main(): $e');
    }
  }

  registerVideoBackend();

  final container = ProviderContainer();
  _container = container;

  // Initialized before runApp so the cold-start protocol launch link is
  // captured; handled links buffer until HollowShell mounts. On desktop an
  // incoming link restores the window first, since Hollow is usually hidden.
  await DeepLinkService.instance.init(container);
  if (Platform.isWindows || Platform.isLinux || Platform.isMacOS) {
    DeepLinkService.instance.bringToForeground =
        TrayService.instance.restoreWindow;
  }

  // Custom window chrome on desktop: no native title bar.
  if (Platform.isWindows || Platform.isLinux || Platform.isMacOS) {
    await windowManager.ensureInitialized();
    // macOS keeps its native traffic lights, and `TitleBarStyle.hidden`
    // already gives a frameless content area. Windows and Linux hide the
    // native controls entirely and draw their own.
    final windowOptions = WindowOptions(
      size: const Size(1280, 800),
      minimumSize: const Size(800, 500),
      center: true,
      backgroundColor: const Color(0xFF0D0F14),
      titleBarStyle: TitleBarStyle.hidden,
      windowButtonVisibility: Platform.isMacOS,
    );
    windowManager.waitUntilReadyToShow(windowOptions, () async {
      // setAsFrameless() strips the macOS traffic lights too.
      if (!Platform.isMacOS) {
        await windowManager.setAsFrameless();
      }
      // Intercept close so we can minimize to tray instead.
      await windowManager.setPreventClose(true);
      windowManager.addListener(_HollowWindowListener());
      await windowManager.show();
      await windowManager.focus();
    });

    // Always-visible tray icon on Windows (issue #50); shared window-restore
    // on every desktop platform.
    await TrayService.instance.init(container, quitApp: _quitApp);

    await _installLinuxDesktopIntegration();
  }

  await _initCrashLogging();

  // Before runApp so no shop button can flash onto a store build while the
  // answer is still in flight (Apple 3.1.1 / Play policy).
  await ShopAvailability.prime();
  await AgeGate.prime();

  // Older versions kept GIF search previews on disk; the cache is RAM-only now.
  unawaited(GifThumbCache.purgeLegacyDiskCache());

  // Seed reduce-motion from the OS flag BEFORE tickers start, or decorative
  // animations spin on the login screen with Reduce Motion on. The persisted
  // in-app override is applied in _bootstrap() once the DB opens.
  ReduceMotionController.instance.initFromOs();

  // No-op if reduce-motion already left the controller disabled.
  SharedTickers.instance.start();

  runApp(UncontrolledProviderScope(
    container: container,
    child: const HollowApp(),
  ));
}

/// Full app shutdown: tray "Quit Hollow", and the close button when
/// minimize-to-tray is off (Windows and macOS; Linux quits via [_linuxQuit]).
Future<void> _quitApp() async {
  if (!await _mayQuit()) return;
  await windowManager.hide();
  await runBeforeAppExit();
  try {
    await _container.read(webRtcProvider.notifier).disposeAll();
  } catch (_) {}
  try {
    await network_api.notifyShutdown();
    await Future.delayed(const Duration(milliseconds: 200));
  } catch (_) {}
  await TrayService.instance.destroyIcon();
  SingleInstanceLock.release();
  await windowManager.destroy();
}

/// A file still on its way to our storage node asks before a quit (A-S7-8);
/// the window comes forward first, since the tray quits a hidden one.
Future<bool> _mayQuit() async {
  try {
    final busy = node_api.storageNodeBusy();
    if (busy.sealing == 0 && busy.waiting == 0 && busy.nodeOnlyCopying == 0) {
      return true;
    }
    await TrayService.instance.restoreWindow();
  } catch (_) {
    return true;
  }
  return confirmExitWhileStorageBusy(hollowNavigatorKey.currentContext,
      restart: false);
}

/// Set when a Linux close press issued a `minimize()` the window manager may
/// have ignored; the NEXT close press then quits instead (issue #59).
///
/// Cleared on focus: where the minimize really landed the window comes back
/// only by being restored, which focuses it. On wlroots (Hyprland, sway)
/// `set_minimized` is a no-op, nothing ever re-focuses, and the flag survives
/// as the way out.
bool _linuxCloseMayHaveBeenIgnored = false;

/// Whether a just-issued `minimize()` visibly iconified the window.
///
/// `isMinimized()` reads GDK_WINDOW_STATE_ICONIFIED, set asynchronously, hence
/// a poll. Used ONLY to decide whether to warn, never to quit: GTK on Wayland
/// underreports ICONIFIED even where minimize works, and a false negative must
/// not close the app out from under someone.
Future<bool> _minimizeVisiblyTookEffect() async {
  for (var i = 0; i < 8; i++) {
    await Future.delayed(const Duration(milliseconds: 50));
    try {
      if (await windowManager.isMinimized()) return true;
    } catch (_) {}
  }
  return false;
}

/// Tells the user the app is still here and how to close it. Only ever SEEN
/// when the minimize was ignored; otherwise it paints into a hidden window.
void _warnLinuxCloseIgnored() {
  try {
    final overlay = hollowNavigatorKey.currentState?.overlay;
    if (overlay == null) return;
    HollowToast.show(
      overlay.context,
      'Hollow is still running. Press close again to quit.',
      type: HollowToastType.info,
      overlayState: overlay,
    );
  } catch (e) {
    debugPrint('[HOLLOW] close hint toast failed: $e');
  }
}

/// Clean shutdown on Linux (no tray to clean up).
Future<void> _linuxQuit() async {
  if (!await _mayQuit()) return;
  await runBeforeAppExit();
  try {
    await _container.read(webRtcProvider.notifier).disposeAll();
  } catch (_) {}
  try {
    await network_api.notifyShutdown();
    await Future.delayed(const Duration(milliseconds: 200));
  } catch (_) {}
  SingleInstanceLock.release();
  await windowManager.destroy();
}

/// Installs the .desktop file and icon to XDG paths and registers the
/// hollow:// scheme handler. Re-written whenever the desired content changes
/// (exe moved, or an install predating the MimeType/%u fields).
Future<void> _installLinuxDesktopIntegration() async {
  if (!Platform.isLinux) return;
  final homeDir = Platform.environment['HOME'];
  if (homeDir == null) return;

  final appsDir = Directory('$homeDir/.local/share/applications');
  final iconsDir = Directory('$homeDir/.local/share/icons');
  final desktopFile = File('${appsDir.path}/com.anonlisten.hollow.desktop');

  final exeDir = File(Platform.resolvedExecutable).parent.path;
  final bundledDesktop = File('$exeDir/com.anonlisten.hollow.desktop');
  final bundledIcon = File('$exeDir/com.anonlisten.hollow.png');

  if (!bundledDesktop.existsSync() || !bundledIcon.existsSync()) return;

  try {
    if (!appsDir.existsSync()) appsDir.createSync(recursive: true);
    if (!iconsDir.existsSync()) iconsDir.createSync(recursive: true);

    // %u passes a clicked hollow:// URI as an argument; MimeType registers
    // us as its handler.
    final iconDest = '${iconsDir.path}/com.anonlisten.hollow.png';
    final content = '[Desktop Entry]\n'
        'Type=Application\n'
        'Name=Hollow\n'
        'Comment=Encrypted distributed messaging\n'
        'Exec=${Platform.resolvedExecutable} %u\n'
        'Icon=$iconDest\n'
        'Terminal=false\n'
        'Categories=Network;InstantMessaging;\n'
        'MimeType=x-scheme-handler/hollow;\n'
        'StartupWMClass=com.anonlisten.hollow\n';

    final upToDate = desktopFile.existsSync() &&
        desktopFile.readAsStringSync() == content;
    if (upToDate) return;

    bundledIcon.copySync(iconDest);
    desktopFile.writeAsStringSync(content);

    // Claim the scheme so browsers resolve hollow:// immediately. Best
    // effort: the MimeType line alone works on most DEs after a cache
    // refresh.
    try {
      await Process.run('update-desktop-database', [appsDir.path]);
    } catch (_) {}
    try {
      await Process.run('xdg-mime',
          ['default', 'com.anonlisten.hollow.desktop', 'x-scheme-handler/hollow']);
    } catch (_) {}
  } catch (e) {
    debugPrint('[HOLLOW] Linux desktop integration failed: $e');
  }
}

/// Handles window close, minimize, restore — pauses animations when hidden.
class _HollowWindowListener extends WindowListener {
  @override
  void onWindowMinimize() {
    SharedTickers.instance.pause();
    _container.read(windowMinimizedProvider.notifier).state = true;
  }

  @override
  void onWindowRestore() {
    SharedTickers.instance.resume();
    _container.read(windowMinimizedProvider.notifier).state = false;
  }

  @override
  void onWindowFocus() {
    SharedTickers.instance.resume();
    _container.read(windowFocusedProvider.notifier).state = true;
    // A focused window is not minimized, whichever way it came back.
    _container.read(windowMinimizedProvider.notifier).state = false;
    // The window came back, so the last minimize did land: the next close
    // press minimizes again rather than quitting (#59).
    _linuxCloseMayHaveBeenIgnored = false;
    // macOS re-shows the window natively from the Dock without going through
    // the tray restore path, so sync the visible state here.
    if (Platform.isMacOS) {
      _container.read(windowVisibleProvider.notifier).state = true;
    }
  }

  @override
  void onWindowBlur() {
    // Drives native-toast gating, so messages in the open conversation still
    // notify while we are away.
    _container.read(windowFocusedProvider.notifier).state = false;
    // An idle but VISIBLE window ran the render pipeline at vsync forever,
    // 69% of one core, because only minimize and hide-to-tray called
    // pause(). A window behind another app is the common case, so this was
    // most of Hollow's idle cost. onWindowFocus resumes.
    SharedTickers.instance.pause();
  }

  @override
  void onWindowClose() async {
    bool minimizeToTray = true;
    try {
      final val = await storage_api.loadSetting(key: 'minimize_to_tray');
      minimizeToTray = val != 'false';
    } catch (_) {}

    if (minimizeToTray) {
      if (Platform.isLinux) {
        // The Linux taskbar provides restore and quit, so an already
        // minimized window means the close came from taskbar "Quit".
        // wlroots compositors implement no minimize at all, making
        // gtk_window_iconify() a silent no-op: this branch was unreachable
        // and the close button read as dead (#59).
        if (await windowManager.isMinimized() ||
            _linuxCloseMayHaveBeenIgnored) {
          await _linuxQuit();
        } else {
          await windowManager.minimize();
          // Arm the second door only after the poll window, so focus churn
          // from the minimize itself cannot clear the flag we just set.
          if (!await _minimizeVisiblyTookEffect()) {
            _linuxCloseMayHaveBeenIgnored = true;
            _warnLinuxCloseIgnored();
          }
        }
      } else if (Platform.isMacOS) {
        // macOS idiom: hide, and keep running in the Dock. Clicking the Dock
        // icon re-shows via applicationShouldHandleReopen, which fires
        // onWindowFocus and resumes the tickers.
        _container.read(windowVisibleProvider.notifier).state = false;
        SharedTickers.instance.pause();
        await windowManager.hide();
      } else {
        // Windows: hide to the always-visible tray. Issue #50 keeps the icon
        // up for the whole session; this re-asserts it if creation failed at
        // startup.
        await TrayService.instance.ensureIcon();
        _container.read(windowVisibleProvider.notifier).state = false;
        SharedTickers.instance.pause();
        await windowManager.hide();
      }
    } else {
      if (Platform.isLinux) {
        await _linuxQuit();
      } else {
        await _quitApp();
      }
    }
  }
}
