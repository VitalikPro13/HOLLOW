import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart' show rootBundle;
import 'package:flutter_local_notifications/flutter_local_notifications.dart'
    show
        DarwinInitializationSettings,
        DarwinNotificationAction,
        DarwinNotificationAttachment,
        DarwinNotificationCategory,
        DarwinNotificationDetails,
        MacOSFlutterLocalNotificationsPlugin,
        NotificationsEnabledOptions;
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart'
    show NotificationResponse;
import 'package:flutter_local_notifications_windows/flutter_local_notifications_windows.dart';
import 'package:hollow/src/core/hidden_notification.dart';
import 'package:hollow/src/core/message_preview.dart';
import 'package:hollow/src/core/services/linux_notifier.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;

/// Notification-routing breadcrumbs into hollow_debug.log.
///
/// `debugPrint` goes nowhere in a release build, and "no notification
/// appeared" is only ever reported FROM a release build, so a completely dead
/// toast path used to look identical to a healthy one.
void notifLog(String msg) {
  try {
    network_api
        .logFromDart(message: '[HOLLOW-NOTIF] $msg')
        .catchError((_) {});
  } catch (_) {
    // Rust not loaded yet: a breadcrumb is never worth a crash.
  }
}

/// Desktop OS-level notifications (Windows / macOS / Linux).
///
/// Windows talks to `FlutterLocalNotificationsWindows()` directly, because the
/// unified facade does not route Windows in v18. That is the RICH path (avatar,
/// text, an inline Reply, rendered as an Action Center toast) and it needs the
/// registered Start-menu shortcut the Inno Setup installer creates. macOS goes
/// through `UNUserNotificationCenter` (avatar, inline Reply, per-conversation
/// thread): the `NSUserNotificationCenter` that `local_notifier` uses is
/// deprecated and delivers nothing on current macOS, so a posted toast never
/// reached Notification Center. Linux posts plain toasts through
/// [LinuxNotifier], since rich actions and images are unreliable across
/// desktop environments.
///
/// [SystemNotificationNotifier] decides WHEN to call this; this decides HOW.
/// Windows carries the toast's launch arguments in `payload`, so a Reply
/// encodes its target as `reply:<peerId>` and the typed text arrives in
/// `response.data[<inputId>]`.
class DesktopNotificationService {
  DesktopNotificationService._({String? os, LinuxNotifier? linux})
      : _os = os ?? Platform.operatingSystem,
        _linuxNotifier = linux;
  static final DesktopNotificationService instance =
      DesktopNotificationService._();

  /// A service that takes the [os] branch (`Platform.operatingSystem` names)
  /// and posts Linux toasts through [linux].
  @visibleForTesting
  factory DesktopNotificationService.forTest(
          {required String os, LinuxNotifier? linux}) =>
      DesktopNotificationService._(os: os, linux: linux);

  final String _os;
  bool get _isWindows => _os == 'windows';
  bool get _isMacOS => _os == 'macos';

  /// Windows rich-toast plugin, constructed LAZILY and only on Windows: the
  /// constructor dlopen's `flutter_local_notifications_windows.dll`, which
  /// throws elsewhere, and an eager field initializer broke Linux DM toasts.
  FlutterLocalNotificationsWindows? _winPlugin;
  FlutterLocalNotificationsWindows get _win =>
      _winPlugin ??= FlutterLocalNotificationsWindows();

  MacOSFlutterLocalNotificationsPlugin? _macPlugin;
  MacOSFlutterLocalNotificationsPlugin get _mac =>
      _macPlugin ??= MacOSFlutterLocalNotificationsPlugin();

  /// The DM category carries the inline Reply action; channel toasts have none.
  static const String _macDmCategory = 'hollow_dm';

  bool _initialized = false;

  /// Single-flight guard for [init]: a burst of messages during startup could
  /// otherwise run `_win.initialize()` several times concurrently, and that
  /// registers a COM class object for a fixed GUID.
  Future<void>? _initFuture;

  /// Absolute path to the bundled brand icon, written to a temp file at init
  /// because Flutter assets have no on-disk path. The peer avatar uses the
  /// separate app-logo-override slot, so both appear.
  String? _brandIconPath;

  /// Every posted message gets its OWN toast id so a new one never replaces an
  /// earlier toast: replacing wipes any reply the user is mid-typing.
  int _toastCounter = 0;

  LinuxNotifier? _linuxNotifier;
  LinuxNotifier get _linux => _linuxNotifier ??= LinuxNotifier();

  /// The last Linux toast per source, so a follow-up can close it. Held as a
  /// future so a second toast still finds the first while it is being posted.
  final Map<String, Future<int?>> _activeNative = {};

  /// The newest toast ids posted per payload, so one person's can be taken
  /// back after a block.
  final Map<String, Set<int>> _postedBySource = {};

  void _notePosted(String payload, int id) {
    final ids = _postedBySource[payload] ??= {};
    ids.add(id);
    if (ids.length > 50) ids.remove(ids.first);
  }

  /// Tap on a toast opens this conversation. Payload matches the mobile push
  /// path: a bare peer id for a DM, `channel:<serverId>:<channelId>` otherwise.
  static void Function(String payload)? _openHandler;

  /// The user submitted an inline Reply on a DM toast. Windows only.
  static void Function(String peerId, String text)? _replyHandler;

  /// The payload of the toast posted while the app is locked: a tap only
  /// brings the window, and with it the unlock prompt, to the front.
  static const String lockedPayload = 'locked';

  /// While locked every message replaces this one toast, so not even the
  /// number of conversations shows. Outside the per-message counter's range.
  static const int _lockedToastId = 0x7ffffff0;
  static const int _lockedMoveToastId = 0x7ffffff1;

  static void registerOpenHandler(void Function(String payload) handler) {
    _openHandler = handler;
  }

  static void registerReplyHandler(
      void Function(String peerId, String text) handler) {
    _replyHandler = handler;
  }

  static bool get isSupported =>
      Platform.isWindows || Platform.isMacOS || Platform.isLinux;

  /// True once the OS notification backend accepted [init]. False means no
  /// toast can fire this session, which is the only "permission" signal
  /// Windows and Linux expose.
  bool get isReady => _initialized;

  Future<void> init() => _initFuture ??= _init();

  Future<void> _init() async {
    if (_initialized || !isSupported) return;
    try {
      if (_isWindows) {
        _brandIconPath = await _writeBrandIcon();
        final ready = await _win.initialize(
          WindowsInitializationSettings(
            appName: 'Hollow',
            // Must match the AppUserModelID on the installed Start-menu
            // shortcut, or toasts lose the app name and grouping.
            appUserModelId: 'com.anonlisten.hollow',
            // Stable activation-callback GUID; keep constant across releases.
            guid: 'b6f4c0de-7a21-4e9f-9c3a-7d2f1e0a55c1',
            iconPath: _brandIconPath,
          ),
          onNotificationReceived: _onWindowsResponse,
        );
        // False when Windows refused the toast notifier, e.g. the notification
        // platform is unavailable (no desktop session, a stopped service).
        if (!ready) {
          throw StateError('the Windows notification platform is unavailable');
        }
      } else if (_isMacOS) {
        // `initialize` IS the permission request, so the prompt shows at
        // startup (the shell bootstrap awaits this), not at the first message.
        // The alert and sound requests are spelled out rather than left to the
        // plugin defaults, because that timing is a decision. The answer lands
        // in System Settings > Notifications > Hollow.
        final granted = await _mac.initialize(
          DarwinInitializationSettings(
            requestAlertPermission: true,
            requestSoundPermission: true,
            requestBadgePermission: false,
            defaultPresentBadge: false,
            notificationCategories: [
              DarwinNotificationCategory(_macDmCategory, actions: [
                DarwinNotificationAction.text(
                  _replyActionId,
                  'Reply',
                  buttonTitle: 'Send',
                  placeholder: 'Reply…',
                ),
              ]),
            ],
          ),
          onDidReceiveNotificationResponse: _onDarwinResponse,
        );
        notifLog('macOS notification permission granted=$granted');
      } else {
        // Throws when no notification server answers on the session bus.
        final caps = await _linux.capabilities();
        notifLog('Linux notification server: ${caps.join(',')}');
      }
      _initialized = true;
      notifLog('backend ready ($_os, '
          'brandIcon=${_brandIconPath != null})');
    } catch (e) {
      // On Windows this covers `_win.initialize()`. If it throws,
      // `_initialized` stays false and EVERY toast below returns silently
      // for the rest of the session.
      debugPrint('[HOLLOW] DesktopNotificationService init failed: $e');
      notifLog('BACKEND INIT FAILED — no OS toast will fire this session: $e');
      // Let a later message retry rather than caching the failure forever.
      _initFuture = null;
    }
  }

  /// What macOS reports about Hollow's notification authorization right now.
  /// Null off macOS or when the OS does not answer. Goes through the SAME
  /// plugin instance [init] configured: a second `initialize` would re-register
  /// the reply category and re-raise the prompt.
  Future<NotificationsEnabledOptions?> checkPermission() async {
    if (!_isMacOS) return null;
    try {
      return await _mac.checkPermissions();
    } catch (e) {
      notifLog('macOS checkPermissions failed: $e');
      return null;
    }
  }

  /// Asks macOS for alert and sound permission. Answers false without showing
  /// anything once the user has denied it, so the caller offers system settings.
  Future<bool> requestPermission() async {
    if (!_isMacOS) return false;
    try {
      final granted = await _mac.requestPermissions(alert: true, sound: true);
      notifLog('macOS permission re-request granted=$granted');
      return granted ?? false;
    } catch (e) {
      notifLog('macOS requestPermissions failed: $e');
      return false;
    }
  }

  /// Posts the "are notifications working" toast. No Reply action and an EMPTY
  /// payload, so the open and reply handlers ignore a tap. Throws when the
  /// backend is not up, since the caller shows the failure to the user.
  Future<void> showTest() async {
    await init();
    if (!_initialized) {
      throw StateError(
          'Hollow could not reach the notification service on this device.');
    }
    const title = 'Hollow';
    const body = 'Notifications are working on this device.';
    final id = (_toastCounter++) & 0x7fffffff;
    if (_isWindows) {
      await _win.show(id, title, body,
          payload: '', details: const WindowsNotificationDetails());
    } else if (_isMacOS) {
      await _mac.show(id, title, body,
          payload: '', notificationDetails: const DarwinNotificationDetails());
    } else {
      await _linux.show(title, body);
    }
    notifLog('test toast posted id=$id');
  }

  /// The wipe's step: every toast Hollow left in the OS history goes, since
  /// Windows keeps them on disk with names and previews until dismissed.
  Future<void> clearAll() async {
    if (!_initialized) return;
    try {
      if (_isWindows) {
        await _win.cancelAll();
      } else if (_isMacOS) {
        await _mac.cancelAll();
      } else {
        await _closeAllNative();
      }
    } catch (_) {}
  }

  /// Writes the bundled icon to a temp file and returns its path, since the
  /// Windows toast needs a real on-disk one. Null on failure, which costs
  /// only the header icon.
  Future<String?> _writeBrandIcon() async {
    try {
      final data = await rootBundle.load('assets/hollow_logo_rounded.png');
      final f = File('${Directory.systemTemp.path}/hollow_brand_icon.png');
      await f.writeAsBytes(data.buffer.asUint8List(), flush: true);
      return f.path;
    } catch (e) {
      debugPrint('[HOLLOW] brand icon write failed: $e');
      return null;
    }
  }

  /// Windows response router. `response.payload` carries the toast's launch
  /// arguments: our payload for a body tap, the action's for a button press.
  void _onWindowsResponse(NotificationResponse response) {
    final args = response.payload ?? '';
    if (args.startsWith('$_replyActionId:')) {
      final peerId = args.substring(_replyActionId.length + 1);
      final text = (response.data[_replyTextId] ?? '').trim();
      if (peerId.isNotEmpty && text.isNotEmpty) {
        _replyHandler?.call(peerId, text);
      }
      return;
    }
    if (args.isNotEmpty) {
      _openHandler?.call(args);
    }
  }

  /// macOS response router: the Reply action carries its text in `input`, a
  /// body tap only the payload.
  void _onDarwinResponse(NotificationResponse response) {
    final payload = response.payload ?? '';
    if (response.actionId == _replyActionId) {
      final text = (response.input ?? '').trim();
      if (payload.isNotEmpty && text.isNotEmpty) {
        _replyHandler?.call(payload, text);
      }
      return;
    }
    if (payload.isNotEmpty) {
      _openHandler?.call(payload);
    }
  }

  static const String _replyActionId = 'reply';
  static const String _replyTextId = 'replyText';

  /// Posts a DM toast; [body] is the SINGLE new message line. On Windows each
  /// message stacks its own toast rather than replacing an earlier one, which
  /// would wipe a reply in progress.
  Future<void> showDm({
    required String sourceKey,
    required String title,
    required String body,
    Uint8List? avatarBytes,
  }) async {
    await init();
    if (!_initialized) {
      notifLog('DROPPED DM toast — backend never initialized');
      return;
    }
    // OS toasts cannot render emote images or attachments; show the same one
    // line every other preview surface shows.
    body = messagePreviewText(body);
    if (_isWindows) {
      await _showWindows(
        sourceHash: sourceKey.hashCode & 0x7fffffff,
        title: title,
        body: body,
        avatarBytes: avatarBytes,
        payload: sourceKey,
        replyTarget: sourceKey,
      );
    } else if (_isMacOS) {
      await _showMac(
        threadKey: 'dm:$sourceKey',
        title: title,
        body: body,
        avatarBytes: avatarBytes,
        payload: sourceKey,
        reply: true,
      );
    } else {
      unawaited(_postNative(sourceKey: 'dm:$sourceKey', title: title, body: body));
    }
  }

  /// Posts a channel toast. No Reply action: a channel send needs the right
  /// context and posting-permission checks a toast cannot do cleanly.
  Future<void> showChannel({
    required String serverId,
    required String channelId,
    required String title,
    required String body,
    Uint8List? avatarBytes,
  }) async {
    await init();
    if (!_initialized) {
      notifLog('DROPPED channel toast — backend never initialized');
      return;
    }
    body = messagePreviewText(body);
    final key = '$serverId:$channelId';
    if (_isWindows) {
      await _showWindows(
        sourceHash: key.hashCode & 0x7fffffff,
        title: title,
        body: body,
        avatarBytes: avatarBytes,
        payload: 'channel:$serverId:$channelId',
        replyTarget: null,
      );
    } else if (_isMacOS) {
      await _showMac(
        threadKey: 'ch:$key',
        title: title,
        body: body,
        avatarBytes: avatarBytes,
        payload: 'channel:$serverId:$channelId',
        reply: false,
      );
    } else {
      unawaited(_postNative(sourceKey: 'ch:$key', title: title, body: body));
    }
  }

  /// The toast App Lock allows (C-35): no name, no text, no avatar, no Reply.
  Future<void> showHidden() => _showHidden(_lockedToastId, kHiddenNotificationBody);

  /// Beside it, never over it: a waiting message is still said.
  Future<void> showHiddenMove() =>
      _showHidden(_lockedMoveToastId, kHiddenMoveBody);

  Future<void> _showHidden(int toastId, String body) async {
    await init();
    if (!_initialized) {
      notifLog('DROPPED locked toast — backend never initialized');
      return;
    }
    try {
      if (_isWindows) {
        await _win.show(toastId, kHiddenNotificationTitle, body,
            payload: lockedPayload, details: const WindowsNotificationDetails());
      } else if (_isMacOS) {
        await _mac.show(toastId, kHiddenNotificationTitle, body,
            payload: lockedPayload,
            notificationDetails: const DarwinNotificationDetails());
      } else {
        final id = await _postNative(
            sourceKey: lockedPayload,
            title: kHiddenNotificationTitle,
            body: body);
        if (id == null) return;
      }
      notifLog('locked toast posted');
    } catch (e) {
      notifLog('locked toast FAILED: $e');
    }
  }

  /// Takes back the DM toasts posted for any of [sourceKeys], for a block.
  Future<void> withdrawDm(Set<String> sourceKeys) => _withdraw(sourceKeys);

  /// Takes back a channel's toasts, once this device hides the channel.
  Future<void> withdrawChannel(String serverId, String channelId) =>
      _withdraw({'channel:$serverId:$channelId'}, dm: false);

  /// [sourceKeys] are payloads; a Linux toast goes by `dm:` or `ch:` and the id.
  Future<void> _withdraw(Set<String> sourceKeys, {bool dm = true}) async {
    if (!_initialized) return;
    try {
      for (final key in sourceKeys) {
        for (final id in _postedBySource.remove(key) ?? const <int>{}) {
          if (_isWindows) {
            await _win.cancel(id);
          } else if (_isMacOS) {
            await _mac.cancel(id);
          }
        }
        await _closeNative(
            dm ? 'dm:$key' : 'ch:${key.substring('channel:'.length)}');
      }
    } catch (e) {
      notifLog('withdrawing toasts FAILED: $e');
    }
  }

  /// Takes every Hollow toast back out of the notification centre as the lock
  /// goes up: a preview posted a minute before must not outlive it.
  Future<void> withdrawAll() async {
    if (!_initialized) return;
    try {
      if (_isWindows) {
        await _win.cancelAll();
      } else if (_isMacOS) {
        await _mac.cancelAll();
      } else {
        await _closeAllNative();
      }
      _postedBySource.clear();
    } catch (e) {
      notifLog('withdrawing toasts FAILED: $e');
    }
  }

  /// Notification Center accepts PNG, JPEG and GIF attachments and rejects the
  /// whole post for anything else, so an avatar in another format is skipped.
  static String? _attachmentExt(Uint8List b) {
    if (b.length < 4) return null;
    if (b[0] == 0x89 && b[1] == 0x50 && b[2] == 0x4E && b[3] == 0x47) {
      return 'png';
    }
    if (b[0] == 0xFF && b[1] == 0xD8 && b[2] == 0xFF) return 'jpg';
    if (b[0] == 0x47 && b[1] == 0x49 && b[2] == 0x46) return 'gif';
    return null;
  }

  Future<void> _showMac({
    required String threadKey,
    required String title,
    required String body,
    required String payload,
    required bool reply,
    Uint8List? avatarBytes,
  }) async {
    // Fresh id per message so it stacks, and a fresh file per attachment: the
    // system MOVES an attached file into its own store.
    final id = (_toastCounter++) & 0x7fffffff;
    String? avatarPath;
    final ext = avatarBytes == null ? null : _attachmentExt(avatarBytes);
    if (avatarBytes != null && ext != null) {
      try {
        final f = File('${Directory.systemTemp.path}/hollow_notif_$id.$ext');
        await f.writeAsBytes(avatarBytes, flush: true);
        avatarPath = f.path;
      } catch (_) {}
    }
    try {
      await _mac.show(
        id,
        title,
        body,
        payload: payload,
        notificationDetails: DarwinNotificationDetails(
          threadIdentifier: threadKey,
          categoryIdentifier: reply ? _macDmCategory : null,
          attachments: avatarPath == null
              ? null
              : [DarwinNotificationAttachment(avatarPath, identifier: 'avatar')],
        ),
      );
      _notePosted(payload, id);
      notifLog('macOS notification posted id=$id avatar=${avatarPath != null}');
    } catch (e) {
      debugPrint('[HOLLOW] macOS notification failed: $e');
      notifLog('macOS notification FAILED id=$id: $e');
    }
  }

  Future<void> _showWindows({
    required int sourceHash,
    required String title,
    required String body,
    required String payload,
    required String? replyTarget,
    Uint8List? avatarBytes,
  }) async {
    // The avatar is written per-SOURCE, not per-message, so it is reused
    // across a peer's toasts. WindowsImage wants a file URI.
    String? avatarPath;
    if (avatarBytes != null && avatarBytes.isNotEmpty) {
      try {
        final f =
            File('${Directory.systemTemp.path}/hollow_notif_$sourceHash.png');
        await f.writeAsBytes(avatarBytes, flush: true);
        avatarPath = f.path;
      } catch (_) {}
    }

    final images = <WindowsImage>[
      if (avatarPath != null)
        WindowsImage(
          Uri.file(avatarPath, windows: true),
          altText: 'avatar',
          crop: WindowsImageCrop.circle,
          placement: WindowsImagePlacement.appLogoOverride,
        ),
    ];

    final inputs = <WindowsInput>[
      if (replyTarget != null)
        const WindowsTextInput(
          id: _replyTextId,
          placeHolderContent: 'Reply…',
        ),
    ];

    final actions = <WindowsAction>[
      if (replyTarget != null)
        WindowsAction(
          content: 'Send',
          // Encode the target so the response callback can recover who to DM.
          arguments: '$_replyActionId:$replyTarget',
          inputId: _replyTextId,
        ),
    ];

    // Fresh id per message: the new toast STACKS beside any earlier one
    // rather than replacing it. 31-bit positive.
    final id = (_toastCounter++) & 0x7fffffff;

    try {
      await _win.show(
        id,
        title,
        body,
        payload: payload,
        details: WindowsNotificationDetails(
          images: images,
          inputs: inputs,
          actions: actions,
        ),
      );
      // A success line matters as much as the failure one: if this appears
      // with no toast on screen, the OS suppressed it (Focus assist, or
      // Hollow switched off in Windows notification settings).
      _notePosted(payload, id);
      notifLog('Windows toast posted id=$id avatar=${avatarPath != null}');
    } catch (e) {
      debugPrint('[HOLLOW] Windows toast failed: $e');
      notifLog('Windows toast FAILED id=$id: $e');
    }
  }

  /// Posts a Linux toast for [sourceKey], replacing that source's last one.
  /// Registers it at once, so a withdraw reaches a toast still being posted;
  /// the future completes with the server's id, null when posting failed.
  Future<int?> _postNative({
    required String sourceKey,
    required String title,
    required String body,
  }) {
    final previous = _activeNative.remove(sourceKey);
    final posted = _linux.show(title, body).then<int?>((id) {
      notifLog('native toast posted $sourceKey');
      return id;
    }, onError: (Object e) {
      debugPrint('[HOLLOW] native toast failed: $e');
      notifLog('native toast FAILED $sourceKey: $e');
      return null;
    });
    _activeNative[sourceKey] = posted;
    if (previous != null) {
      unawaited(previous.then((id) => id == null ? null : _linux.close(id)));
    }
    return posted;
  }

  Future<void> _closeNative(String sourceKey) async {
    final id = await _activeNative.remove(sourceKey);
    if (id != null) await _linux.close(id);
  }

  Future<void> _closeAllNative() async {
    for (final key in _activeNative.keys.toList()) {
      await _closeNative(key);
    }
  }
}
