import 'dart:convert';
import 'dart:io';
import 'dart:math' show Random;

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart' show AppLifecycleState, WidgetsBinding, WidgetsBindingObserver;
import 'package:path_provider/path_provider.dart';
import 'package:flutter_local_notifications/flutter_local_notifications.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/hidden_notification.dart';
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/message_preview.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/peer_id_label.dart';
import 'package:hollow/src/core/push/fcm_api.dart';
import 'package:hollow/src/core/push/fcm_link.dart';
import 'package:hollow/src/core/services/ios_launch_gate.dart';
import 'package:hollow/src/core/services/relay_triggers.dart' show kPushNudge;
import 'package:hollow/src/core/services/unified_push_service.dart';
import 'package:hollow/src/rust/api/identity.dart' as identity_api;
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/push.dart' as push_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';

/// Whether `RustLib.init()` has run in THIS isolate. Android reuses the FCM
/// background isolate across pushes, and a second init() call throws.
bool _rustInitializedInIsolate = false;

/// True if [e] is flutter_rust_bridge's "already initialized" error, which means
/// Rust is ready (not a real failure).
bool _isAlreadyInitializedError(Object e) {
  final s = e.toString().toLowerCase();
  return s.contains('initialize flutter_rust_bridge twice') ||
      s.contains('should not initialize') ||
      s.contains('already init');
}

// Accumulates recent message previews per sender across SEPARATE push wakeups
// so the notification stacks them inbox-style instead of replacing; each fetch
// returns only its own batch. Capped and TTL'd so it cannot grow unbounded,
// and reset when the chat is opened.
const int _maxCachedLines = 6;
const int _lineCacheTtlMs = 60 * 60 * 1000; // 1 hour

/// Where the push path keeps its log and line cache: the `hollow/` folder of
/// the app documents dir, which on iOS is the private sandbox rather than the
/// App Group data root.
@visibleForTesting
String? pushDirOverride;

Future<String> _pushDir() async {
  final override = pushDirOverride;
  if (override != null) return override;
  final dir = await getApplicationDocumentsDirectory();
  return '${dir.path}/hollow';
}

/// The push diagnostics log, for the debug-log export.
Future<String> pushDebugLogPath() async => '${await _pushDir()}/push_debug.log';

Future<File> _lineCacheFile() async =>
    File('${await _pushDir()}/push_lines.json');

/// Set once this install's identity is gone: the push path logs, caches and
/// shows nothing more in this isolate.
bool _pushQuiet = false;

/// Firebase's token delete, still in flight when a new identity asks for one.
Future<void>? _pendingTokenDelete;

/// Whether an identity lives on this install and no wipe waits on it. A wake
/// for a wiped install must leave no banner and no line on disk.
Future<bool> _identityPresent() async {
  if (_pushQuiet) return false;
  try {
    return await storage_api.hasIdentity() &&
        !await storage_api.hasPendingWipe();
  } catch (_) {
    final root = hollowDataDir;
    return File('$root/identity.key').existsSync() &&
        !File('$root/pending_wipe.marker').existsSync();
  }
}

/// What [forgetPushRegistration] fires, one entry per provider.
@visibleForTesting
List<Future<void> Function()> pushForgetSteps = [
  _deleteFirebaseToken,
  _unregisterUnifiedPush,
  _unregisterApns,
  () => FlutterLocalNotificationsPlugin().cancelAll(),
];

Future<void> _deleteFirebaseToken() async {
  if (!Platform.isAndroid && !Platform.isIOS) return;
  final delete = fcmLink.deleteToken();
  _pendingTokenDelete = delete.catchError((_) {});
  await delete;
}

Future<void> _unregisterUnifiedPush() async {
  if (!UnifiedPushController.supported) return;
  await UnifiedPushController.instance.forget();
}

/// APNs stops delivering to this install until it registers again, which
/// Firebase does at the next launch.
Future<void> _unregisterApns() async {
  if (!Platform.isIOS) return;
  await const MethodChannel('hollow/app_group')
      .invokeMethod<void>('unregisterForRemoteNotifications');
}

/// Unregisters this install from every push provider and deletes what the push
/// path keeps on disk, waiting on no network: a wiped phone would otherwise
/// keep being woken for an identity that is gone, under a token that ties it to
/// the next one. [quiet] also stops this isolate from logging, caching or
/// showing anything more; a launch that lands on Welcome passes false.
Future<void> forgetPushRegistration({bool quiet = true}) async {
  if (quiet) _pushQuiet = true;
  for (final step in pushForgetSteps) {
    try {
      step().catchError((_) {});
    } catch (_) {}
  }
  try {
    final dir = await _pushDir();
    for (final name in ['push_debug.log', 'push_lines.json']) {
      final f = File('$dir/$name');
      if (f.existsSync()) f.deleteSync();
    }
  } catch (_) {}
  try {
    await (await _bannerPictureDir()).delete(recursive: true);
  } catch (_) {}
}

/// Merges [newItems] (message_id to text) for [sender] into the cached list
/// and returns the accumulated, most-recent window, oldest first and capped at
/// [_maxCachedLines]. Keyed by message_id so an EDIT REPLACES its line in
/// place rather than stacking a second entry.
Future<List<String>> _accumulateLines(
    String sender, List<MapEntry<String, String>> newItems) async {
  // Nothing a hidden banner would show is written to disk either.
  if (await _bannersHidden()) return [for (final it in newItems) it.value];
  Map<String, dynamic> data = {};
  try {
    final f = await _lineCacheFile();
    if (await f.exists()) {
      data = jsonDecode(await f.readAsString()) as Map<String, dynamic>;
    }
  } catch (_) {}

  final nowMs = DateTime.now().millisecondsSinceEpoch;
  final entry = (data[sender] as Map<String, dynamic>?) ?? {};
  final lastMs = (entry['ts'] as int?) ?? 0;
  final expired = (nowMs - lastMs) > _lineCacheTtlMs;

  // Ordered list of {id, text}. Preserve order; replace by id on edit.
  final items = <Map<String, String>>[];
  if (!expired) {
    for (final e in (entry['items'] as List?) ?? const []) {
      final m = (e as Map).cast<String, dynamic>();
      items.add({'id': '${m['id']}', 'text': '${m['text']}'});
    }
  }

  for (final it in newItems) {
    final id = it.key;
    final text = it.value;
    final idx = id.isNotEmpty ? items.indexWhere((m) => m['id'] == id) : -1;
    if (idx >= 0) {
      items[idx]['text'] = text; // edit: replace in place, keep position
    } else {
      items.add({'id': id, 'text': text});
    }
  }

  final windowed = items.length > _maxCachedLines
      ? items.sublist(items.length - _maxCachedLines)
      : items;

  data[sender] = {'ts': nowMs, 'items': windowed};
  if (await _identityPresent()) {
    try {
      final f = await _lineCacheFile();
      await f.writeAsString(jsonEncode(data));
    } catch (_) {}
  }
  return windowed.map((m) => m['text'] ?? '').toList();
}

/// Dismisses the OS notification for [sender], for when the user opens that
/// chat. With Android grouping it also removes the group SUMMARY once no
/// per-peer children remain, or an empty "Hollow" header lingers in the tray.
Future<void> dismissPeerNotification(String sender) async {
  final plugin = FlutterLocalNotificationsPlugin();
  await plugin.cancel(sender.hashCode);
  if (!Platform.isAndroid) return;
  try {
    final android = plugin.resolvePlatformSpecificImplementation<
        AndroidFlutterLocalNotificationsPlugin>();
    final active = await android?.getActiveNotifications() ?? const [];
    // If the only thing left in our group is the summary, drop it. Filtered
    // by the DM group key: without that, active CHANNEL notifications count
    // as children and keep an empty DM header lingering.
    final messageChildren = active.where((n) =>
        n.groupKey == _dmGroupKey && n.id != _groupSummaryId && n.id != 0);
    if (messageChildren.isEmpty) {
      await plugin.cancel(_groupSummaryId);
    }
  } catch (_) {
    // getActiveNotifications is unsupported below API 23 — harmless to skip.
  }
}

/// Takes back every banner a person's devices left on this phone, for a block:
/// [ids] holds the master and each device id their banners may be keyed by.
Future<void> withdrawPersonNotifications(Set<String> ids) async {
  if (!Platform.isAndroid && !Platform.isIOS) return;
  try {
    final plugin = FlutterLocalNotificationsPlugin();
    for (final id in ids) {
      await dismissPeerNotification(id);
      if (Platform.isIOS) await plugin.cancel(_iosCollapseId(id));
      await clearNotificationLines(id);
    }
    if (Platform.isIOS) await removeIosThreadBanners(ids);
  } catch (e) {
    await _pushLog('withdrawing a blocked person\'s banners failed: $e');
  }
}

/// Clears cached notification lines for a sender, so the next message starts
/// a fresh stack. Null clears all.
Future<void> clearNotificationLines(String? sender) async {
  try {
    final f = await _lineCacheFile();
    if (!await f.exists()) return;
    if (sender == null) {
      await f.writeAsString('{}');
      return;
    }
    final data = jsonDecode(await f.readAsString()) as Map<String, dynamic>;
    data.remove(sender);
    await f.writeAsString(jsonEncode(data));
  } catch (_) {}
}

// Local banners posted by the LIVE node (app backgrounded but still on the
// relay), so a message surfaces as a real OS banner with no fetch or decrypt:
// the caller already has the decrypted text, resolved name and avatar. Keyed
// per person and channel exactly like the push path, so opening the chat
// clears them and an edit does not double-notify.

/// Posts a local DM banner from the foreground isolate. [personKey] is the
/// sender's MASTER id, one card per person; [messageId] lets an edit replace
/// a line in place.
Future<void> showLocalDmNotification({
  required String personKey,
  required String displayName,
  required String messageId,
  required String text,
  Uint8List? avatarBytes,
}) async {
  if (!Platform.isAndroid && !Platform.isIOS) return;
  final preview = _clipPreview(messagePreviewText(text));
  final texts = await _accumulateLines(personKey, [MapEntry(messageId, preview)]);
  await _showNotification(
    sender: personKey,
    title: displayName,
    body: texts.last,
    lines: texts,
    avatarBytes: avatarBytes,
  );
}

/// Stands in for "this is a phone" where a test runs off one, so the live channel
/// banner is judged up to the call that posts it.
@visibleForTesting
bool debugBannersOnPhone = false;

/// Posts a local channel banner, keyed exactly like the push path so
/// dismissal and grouping line up.
Future<void> showLocalChannelNotification({
  required String serverId,
  required String channelId,
  required String serverName,
  required String channelName,
  required String senderName,
  required String messageId,
  required String text,
}) async {
  if (!Platform.isAndroid && !Platform.isIOS && !debugBannersOnPhone) return;
  final hidden = await channelNsfwHiddenNow(serverId, channelId);
  if (hidden != false) {
    // Never the channel's name where nothing can say it may show; never silence
    // for that alone.
    await _pushLog('live channel banner: '
        '${hidden == null ? 'cannot judge, nameless' : 'hidden, dropped'}');
    if (hidden == null) await _showGenericNotification();
    return;
  }
  final raw = _clipPreview(messagePreviewText(text));
  final texts = await _accumulateLines(
      _channelLineKey(serverId, channelId), [MapEntry(messageId, '$senderName: $raw')]);
  await _showChannelNotification(
    server: serverId,
    channel: channelId,
    title: '${serverName.isNotEmpty ? serverName : 'Server'} • #$channelName',
    body: texts.isNotEmpty ? texts.last : '$senderName: $raw',
    lines: texts,
  );
}

/// Posts one test banner so the user can confirm notifications arrive. Throws
/// so the caller can report the failure.
Future<void> showTestNotification() async {
  if (!Platform.isAndroid && !Platform.isIOS) {
    throw StateError('This platform cannot post a test notification.');
  }
  final plugin = FlutterLocalNotificationsPlugin();
  await _initNotificationPlugin(plugin);
  // No payload and no group: a tap opens nothing, and the banner never counts
  // as a child that keeps a DM or channel group summary alive.
  await plugin.show(
    _testNotifId,
    'Hollow',
    'Notifications are working on this device.',
    const NotificationDetails(
      android: AndroidNotificationDetails(
        'hollow_messages',
        'Messages',
        channelDescription: 'Hollow message notifications',
        importance: Importance.high,
        priority: Priority.high,
        icon: '@drawable/ic_stat_hollow',
      ),
      iOS: DarwinNotificationDetails(
        presentAlert: true,
        presentBanner: true,
        presentSound: true,
        interruptionLevel: InterruptionLevel.active,
      ),
    ),
  );
}

/// Whether the OS currently lets Hollow post notifications, as Android or iOS
/// reports it. Null when the platform cannot answer.
Future<bool?> mobileNotificationsEnabled() async {
  final plugin = FlutterLocalNotificationsPlugin();
  try {
    if (Platform.isAndroid) {
      return await plugin
          .resolvePlatformSpecificImplementation<
              AndroidFlutterLocalNotificationsPlugin>()
          ?.areNotificationsEnabled();
    }
    if (Platform.isIOS) {
      final opts = await plugin
          .resolvePlatformSpecificImplementation<
              IOSFlutterLocalNotificationsPlugin>()
          ?.checkPermissions();
      return opts?.isEnabled;
    }
  } catch (_) {}
  return null;
}

/// Shows the OS permission prompt where one is still available, and returns
/// the OS answer. Null when it cannot be asked at all.
Future<bool?> requestMobileNotificationPermission() async {
  final plugin = FlutterLocalNotificationsPlugin();
  try {
    if (Platform.isAndroid) {
      return await plugin
          .resolvePlatformSpecificImplementation<
              AndroidFlutterLocalNotificationsPlugin>()
          ?.requestNotificationsPermission();
    }
    if (Platform.isIOS) {
      return await plugin
          .resolvePlatformSpecificImplementation<
              IOSFlutterLocalNotificationsPlugin>()
          ?.requestPermissions(alert: true, sound: true, badge: true);
    }
  } catch (_) {}
  return null;
}

/// Event kinds and counts only: no name, id or text, because the file sits
/// outside the encrypted store and goes out with the debug-log export.
Future<void> _pushLog(String msg) async {
  if (!await _identityPresent()) return;
  try {
    final file = File(await pushDebugLogPath());
  // Cap the log at 1MB, keeping the last ~256KB, so it cannot grow unbounded
  // across many pushes.
    const maxBytes = 1024 * 1024;
    const keepBytes = 256 * 1024;
    try {
      if (await file.exists() && await file.length() > maxBytes) {
        final data = await file.readAsBytes();
        var start = data.length - keepBytes;
        if (start < 0) start = 0;
        final nl = data.indexOf(0x0a, start);
        if (nl != -1 && nl + 1 < data.length) start = nl + 1;
        await file.writeAsBytes(data.sublist(start));
      }
    } catch (_) {}
    final ts = DateTime.now().toIso8601String();
    await file.writeAsString('$ts $msg\n', mode: FileMode.append);
  } catch (_) {}
}

/// Never rename or move it: Firebase keeps this name and library on the phone,
/// and after an app update calls them for every push until the app is opened.
@pragma('vm:entry-point')
Future<void> _firebaseBackgroundHandler(Object raw) async {
  final message = await fcmLink.backgroundMessage(raw);
  if (kDebugMode) {
    // What Google delivered, as field names and sizes only.
    debugPrint('[HOLLOW-PUSH] FCM data fields: '
        '${message.data.map((k, v) => MapEntry(k, '$v'.length))}');
  }
  await firebaseWake(message.data);
}

/// One Firebase wake. On iOS the Notification Service Extension shows and
/// stores every push, and this runs in the app's own process, whose full node
/// refuses a fetch: the wake adds nothing there, and a database read in it is
/// one more lock iOS could freeze the app holding (0xdead10cc). So iOS reads
/// nothing beyond whether an identity is still here.
@visibleForTesting
Future<void> firebaseWake(Map<String, dynamic> fields) async {
  if (_wakeOnIos) {
    if (!await _identityPresent()) {
      await forgetPushRegistration();
      return;
    }
    await _pushLog('iOS: the extension shows and stores this push');
    return;
  }
  final data = await openFirebaseWake(fields,
      rustReady: await _initRustForBackground());
  if (data == null) return;
  await handlePushWake(data);
}

/// The wake a Firebase data block carries, or null to drop it. Once this
/// install registered its wake key set, only a fresh block sealed to it counts,
/// once (AR-26): Google and Apple read no ids, and a plain, tampered or
/// replayed wake is never acted on. [tap] only asks which chat a tapped banner
/// opens. With Rust down nothing can be judged, so the wake names nobody.
@visibleForTesting
Future<Map<String, dynamic>?> openFirebaseWake(Map<String, dynamic> data,
    {required bool rustReady, bool tap = false}) async {
  if (!rustReady) return const {'type': 'wake'};
  try {
    final opened = await push_api.openPushWake(fields: {
      for (final e in data.entries)
        if (e.value is String) e.key: e.value as String,
    }, tap: tap);
    if (opened == null) {
      debugPrint('[HOLLOW-PUSH] Wake dropped: not sealed to this install');
    }
    return opened;
  } catch (_) {
    return null;
  }
}

/// The iOS threads a DM's banners sit in: ours under the person, the
/// extension's under the person it found in the hints, else the sending device.
/// A sealed wake carries no collapse id, so the phone groups and replaces them.
@visibleForTesting
Set<String> iosDmThreads(String sender, String personKey) =>
    {personKey, sender};

/// The iOS thread of one channel's banners, the extension's and ours.
@visibleForTesting
String iosChannelThread(String server, String channel) => '$server:$channel';

/// Removes the banners iOS still shows in [threads] that we did not post
/// ourselves (ours are replaced in place by id), before the populated banner
/// takes their place.
@visibleForTesting
Future<void> removeIosThreadBanners(Iterable<String> threads) =>
    const MethodChannel('hollow/app_group').invokeMethod<void>(
        'removeDeliveredInThreads', threads.toSet().toList());

/// One wake, whichever provider carried it: Firebase's data block or a
/// decrypted UnifiedPush message, both the sidecar's
/// `{type, sender, server, channel, mention}`.
Future<void> handlePushWake(Map<String, dynamic> data) async {
  final bool rustReady = await _initRustForBackground();
  // A wake for a wiped or never-used install shows nothing and writes nothing,
  // and the registration that let it through is dropped.
  if (!await _identityPresent()) {
    await forgetPushRegistration();
    return;
  }
  // PRIVACY: the kind only, never the payload: its ids map who writes to whom.
  await _pushLog('Handler started, type=${data['type']}');
  if (!rustReady) await _pushLog('Rust init FAILED: $_rustInitError');

  // Channel pushes carry type=channel_wake plus server and channel ids, and
  // go down a separate pipeline.
  if (data['type'] == 'channel_wake') {
    await _handleChannelWake(data, rustReady);
    await _forgetIfWiped();
    return;
  }

  final sender = data['sender'] as String?;
  if (sender == null || sender.isEmpty) {
    if (_wakeOnIos) {
      await _pushLog('No sender in payload, leaving the NSE banner as-is');
      return;
    }
    await _pushLog('No sender in payload, showing generic');
    await _showGenericNotification();
    return;
  }

  // Resolve the cached profile but DO NOT post yet: on the happy path we wait
  // for the fetched content and post ONE already-populated notification, with
  // no generic flash and no visible swap. A content-free banner is only the
  // fallback when the fetch fails, times out or returns nothing.
  String displayName = shortPeerLabel(sender);
  Uint8List? avatarBytes;

  // Per-PERSON notification key: the relay `sender` is a DEVICE id, so a
  // friend DMing from two devices would create two cards, and
  // `dismissPeerNotification`, keyed on master, would clear neither.
  // getPushProfile warms the Rust resolver from DB links first; a
  // single-device peer resolves to itself.
  String personKey = sender;

  if (rustReady) {
    (displayName, avatarBytes, personKey) = await _resolveDmPushProfile(sender);
    // The relay filter keys on device ids it knew at the last pref sync; a
    // device linked since still wakes us, so the mute is re-checked here.
    if (await _dmPushMuted(personKey)) {
      await _pushLog('DM muted, no banner');
      return;
    }
  }

  // Fetch and decrypt the content BEFORE showing the banner, so the user sees
  // a correct, populated notification on its first appearance.
  bool contentShown = false;

  bool liveNodeHandled = false;
  if (rustReady && Platform.isAndroid) {
    final (handled, arrived) = await _tryLiveDmNudge(sender, personKey);
    liveNodeHandled = handled;
    // arrived is only ever true when handled is: the helper returns
    // (false, false) on a failed nudge.
    contentShown = arrived;
  }

  if (rustReady && !liveNodeHandled) {
    contentShown = await _fetchAndShowDmContent(
        sender, personKey, displayName, avatarBytes);
  }

  await _showDmFallbackIfNeeded(
      contentShown, sender, personKey, displayName, avatarBytes);

  await _pushLog('Handler complete');
  await _forgetIfWiped();
}

/// A destruction order the fetch node carried wipes the install mid-wake.
Future<void> _forgetIfWiped() async {
  if (!await _identityPresent()) await forgetPushRegistration();
}

/// The same `notif:dm:` setting the live path consults, read straight from
/// the store because the background isolate has no providers.
Future<bool> _dmPushMuted(String personKey) async {
  try {
    return await storage_api.loadSetting(key: 'notif:dm:$personKey') ==
        'false';
  } catch (_) {
    return false;
  }
}

/// Resolves the cached display name, avatar and per-PERSON notification key
/// for [sender]. Defaults to the truncated peer id, null and sender itself on
/// any failure. While banners are hidden no avatar is read or decoded.
Future<(String, Uint8List?, String)> _resolveDmPushProfile(
    String sender) async {
  String? chosenName;
  Uint8List? avatarBytes;
  String personKey = sender;
  try {
    final profile = await network_api.getPushProfile(
        peerId: sender, withAvatar: !await _bannersHidden());
    await _pushLog('getPushProfile: found=${profile != null}, '
        'hasAvatar=${profile?.avatarBytes != null}');
    if (profile != null && profile.displayName.isNotEmpty) {
      chosenName = profile.displayName;
    }
    avatarBytes = profile?.avatarBytes;
    // Resolve AFTER getPushProfile (it warmed the resolver).
    try {
      final m = await network_api.identityFor(peerId: sender);
      if (m.isNotEmpty) personKey = m;
    } catch (_) {}
  } catch (e) {
    await _pushLog('getPushProfile FAILED: $e');
  }
  return (chosenName ?? shortPeerLabel(personKey), avatarBytes, personKey);
}

/// The live node's half of a push wake. A phone closes its relay socket a few
/// seconds into the background and keeps it closed until told otherwise, so
/// the session comes back first; the rejoin would wait in the client's queue
/// until the app returned. The relay replays the session's frames on resume,
/// and the phone closes again shortly after (relay_triggers.dart).
@visibleForTesting
Future<bool> rejoinThroughLiveNode(Future<bool> Function() rejoin) async {
  try {
    await network_api.relayNudge(reason: kPushNudge);
  } catch (_) {}
  return rejoin();
}

/// Android keeps the FULL node registered while backgrounded, so
/// `startFetchNode` refuses to start and every backgrounded DM push used to
/// degrade to a "Sent you a message" placeholder. Nudge the LIVE node
/// instead: its session resumes and it rejoins the DM room, the relay replays
/// what it holds (the session's ring, the offline buffer), and the MAIN
/// isolate posts the real content notification through
/// the normal routing, with mute and message-id dedup respected. This handler
/// then only confirms delivery and stays silent.
///
/// Returns (liveNodeHandled, arrived). A handled nudge is terminal either way,
/// since the fetch node cannot run while the full node is registered; on
/// timeout the caller's generic fallback still fires.
Future<(bool, bool)> _tryLiveDmNudge(String sender, String personKey) async {
  try {
    if (await rejoinThroughLiveNode(
        () => network_api.nudgeLiveDmFetch(senderPeerId: sender))) {
      await _pushLog('Live node running — nudged DM room join, waiting for arrival');
      final arrived = await _waitForLiveDmArrival(personKey);
      await _pushLog(arrived
          ? 'Live node delivered the DM — main isolate owns the banner'
          : 'Live node did not deliver in time — falling back');
      return (true, arrived);
    }
  } catch (e) {
    await _pushLog('Live-node nudge FAILED: $e');
  }
  return (false, false);
}

/// Notification preview line for one fetched DM.
///
/// An image DM renders as a plain "Photo" line, never a BigPicture preview:
/// decoding and downscaling on the notification thread made the whole banner
/// noticeably slow to appear. The image still arrives and is written to disk.
/// A fetched row carries no attachment metadata, so `imagePath` is the only
/// signal that the file landed as an image.
String _dmPreviewText(network_api.FetchedMessage m) =>
    _clipPreview(messagePreviewText(m.text,
        attachment: m.imagePath == null ? null : _imagePlaceholder));

/// Stands in for the attachment a fetched row does not carry, so a file-only
/// image DM previews as "Photo" rather than the bare "File" fallback.
const _imagePlaceholder = FileAttachment(
  fileId: '',
  fileName: '',
  fileExt: 'png',
  mimeType: 'image/png',
  sizeBytes: 0,
  isImage: true,
  totalChunks: 0,
);

/// Notification bodies are one line; anything longer is cut, not wrapped.
String _clipPreview(String s) =>
    s.length > 200 ? '${s.substring(0, 200)}...' : s;

/// iOS happy path: the APNs alert banner rewritten by the NSE is ALREADY on
/// screen, so remove it and post ONE silent content banner in its place,
/// leaving a single per-peer notification rather than two stacked. A plain
/// wake's banner went by the sender hash. The content post is silent because
/// the alert already sounded; on Android this is simply the first alerting
/// post.
Future<void> _cancelIosDmApnsBanner(String sender, String personKey) async {
  try {
    await removeIosThreadBanners(iosDmThreads(sender, personKey));
    await FlutterLocalNotificationsPlugin().cancel(_iosCollapseId(sender));
    await _pushLog('iOS: cancelled the APNs banner');
  } catch (e) {
    await _pushLog('iOS: cancel APNs banner failed: $e');
  }
}

/// Tier 2 DM path: fetch, decrypt and post the ONE populated notification.
/// True when real content was shown, or the relay answered with nothing this
/// device does not already have (Rust drops what it held): no banner then.
Future<bool> _fetchAndShowDmContent(String sender, String personKey,
    String displayName, Uint8List? avatarBytes) async {
  try {
    await _pushLog('Starting fetch');
    // The relay replays buffered offline messages immediately on join, so the
    // fetch node collects them within a second or so; the timeout only bounds
    // the empty case, and stays well inside Android's background window.
    final messages = await network_api.startFetchNode(
      senderPeerId: sender,
      timeoutSecs: 12,
    );
    await _pushLog('Fetch returned ${messages.length} messages');
    if (messages.isEmpty) {
      await _pushLog('Nothing new behind the wake, no banner');
      return true;
    }
    // FIFO, oldest first. Truncate each, then merge with the cached lines
    // keyed by message_id so an edit replaces rather than stacks.
    final batch = messages
        .map((m) => MapEntry(m.messageId, _dmPreviewText(m)))
        .toList();
    final texts = await _accumulateLines(personKey, batch);

    // iOS: swap the NSE banner for the populated one (see helper). The
    // picture is written first, so the gap with no banner stays short.
    final iosReplace = Platform.isIOS;
    final picture = (path: await _prepareBannerPicture(avatarBytes));
    if (iosReplace) {
      await _cancelIosDmApnsBanner(sender, personKey);
    }

    // First and only post on the happy path, already populated. No
    // imagePath: BigPicture is omitted for speed (see _dmPreviewText).
    await _showNotification(
      sender: personKey,
      title: displayName,
      body: texts.last,
      lines: texts,
      avatarBytes: avatarBytes,
      // iOS content banner is silent (alert already sounded); Android alerts.
      silent: iosReplace,
      prepared: picture,
    );
    await _pushLog(
        'Populated notification shown with ${texts.length} line(s)');
    return true;
  } catch (e) {
    await _pushLog('Fetch FAILED: $e');
  }
  return false;
}

/// Fallback for when no real content could be shown: the fetch failed or
/// Rust never initialized.
///
/// iOS posts NOTHING. The NSE has already shown a name+avatar banner from the
/// same push, and a second entry would break the single-banner guarantee; the
/// message still synced to the DB via the fetch. Android has no NSE, so the
/// background handler is the only banner source and must post the fallback.
///
/// Anyone who knows this device's id can make the relay wake it, so a wake that
/// yielded nothing names its sender only when Rust knows them (K3). A locked
/// identity cannot judge, so it gets the generic banner, which names nobody.
Future<void> _showDmFallbackIfNeeded(bool contentShown, String sender,
    String personKey, String displayName, Uint8List? avatarBytes) async {
  if (contentShown) return;
  final known = await _pushSenderKnown(sender, null);
  if (known == false) {
    await _pushLog('Empty wake from an unknown sender, no banner');
    return;
  }
  if (known == null) {
    if (!_wakeOnIos) await _showGenericNotification();
    return;
  }
  if (!_wakeOnIos) {
    await _showNotification(
      sender: personKey,
      title: displayName,
      body: 'Sent you a message',
      avatarBytes: avatarBytes,
    );
    await _pushLog('Fallback notification shown');
  } else {
    await _pushLog('iOS: no content — leaving NSE banner as-is (no double post)');
  }
}

/// Whether Rust would name [sender] in a fallback banner: not blocked or
/// revoked, and a friend, our own device or a member of [server]. Null when
/// nothing can be judged (a locked identity, Rust unavailable).
Future<bool?> _pushSenderKnown(String sender, String? server) async {
  if (sender.isEmpty) return false;
  try {
    return await network_api.pushSenderKnown(peerId: sender, serverId: server);
  } catch (e) {
    await _pushLog('pushSenderKnown FAILED: $e');
    return null;
  }
}

/// Where a push wake's isolate resolves its data root.
@visibleForTesting
Future<void> Function() pushWakeDataDirInit = initHollowDataDir;

/// The wake runs on iOS, where the Notification Service Extension has already
/// posted this push's banner: the app may only replace it with fetched content.
bool get _wakeOnIos => defaultTargetPlatform == TargetPlatform.iOS;

/// Logged only once the wake is known to be for a live identity.
Object? _rustInitError;

/// Initializes Rust FFI in the background isolate. CRITICAL: Android reuses
/// the isolate across FCM messages and `RustLib.init()` is NOT idempotent,
/// throwing "Should not initialize flutter_rust_bridge twice" the second time.
/// Rust is ALREADY initialized and usable then, so that must count as success;
/// aborting is why every push after the first degraded to a bare peer id.
Future<bool> _initRustForBackground() async {
  try {
    // An iOS wake runs in the app's isolate, whose root is the App Group copy;
    // resolving again would pick the private folder the extension cannot read.
    if (!hollowDataDirResolved) await pushWakeDataDirInit();

    if (!_rustInitializedInIsolate) {
      try {
        await RustLib.init();
        _rustInitializedInIsolate = true;
      } catch (e) {
        // A second init in a reused isolate throws but Rust is in fact
        // ready. Any other init error is a real failure.
        if (_isAlreadyInitializedError(e)) {
          _rustInitializedInIsolate = true;
        } else {
          rethrow;
        }
      }
    }

    if (Platform.isAndroid || Platform.isIOS) {
      // set_data_dir uses a OnceLock on the Rust side — safe to call repeatedly.
      await identity_api.setDataDir(path: hollowDataDir);
    }
    return true;
  } catch (e) {
    _rustInitError = e;
    return false;
  }
}

/// Android nudge path: the live full node was asked to rejoin the DM room, so
/// wait for the decrypted row to land in SQLCipher. The message store global
/// is process-wide, so this reads the same DB the live node writes. True when
/// a friend message from [masterId] arrived, newly or already within the last
/// minute, where the main isolate has already posted the notification.
Future<bool> _waitForLiveDmArrival(String masterId) async {
  try {
    await storage_api.openMessageStore();
  } catch (_) {}

  int baselineId = 0;
  try {
    final recent = await storage_api.loadMessages(peerId: masterId, limit: 3);
    if (recent.isNotEmpty) {
      baselineId = recent
          .map((m) => m.id.toInt())
          .reduce((a, b) => a > b ? a : b);
      // Already-arrived: the live socket survived and delivered before this
      // handler ran.
      final nowMs = DateTime.now().millisecondsSinceEpoch;
      if (recent.any(
          (m) => !m.isMine && nowMs - m.timestamp.toInt() < 60 * 1000)) {
        return true;
      }
    }
  } catch (e) {
    await _pushLog('Baseline DB read failed: $e');
  }

  // Poll for a NEW friend row. 10s stays well inside the FCM background
  // window and covers a WS reconnect plus relay replay round trip.
  final deadline = DateTime.now().add(const Duration(seconds: 10));
  while (DateTime.now().isBefore(deadline)) {
    await Future.delayed(const Duration(milliseconds: 500));
    try {
      final msgs = await storage_api.loadMessages(peerId: masterId, limit: 5);
      if (msgs.any((m) => !m.isMine && m.id.toInt() > baselineId)) {
        return true;
      }
    } catch (_) {}
  }
  return false;
}

/// Channel-wake sibling of [_waitForLiveDmArrival]. Watches the channel from
/// the push payload: the replay may span several channels, but the triggering
/// one is what this wake is for.
Future<bool> _waitForLiveChannelArrival(String serverId, String channelId) async {
  try {
    await storage_api.openMessageStore();
  } catch (_) {}

  int baselineId = 0;
  try {
    final recent = await storage_api.loadChannelMessages(
        serverId: serverId, channelId: channelId, limit: 3);
    if (recent.isNotEmpty) {
      baselineId =
          recent.map((m) => m.id.toInt()).reduce((a, b) => a > b ? a : b);
      final nowMs = DateTime.now().millisecondsSinceEpoch;
      // Already-arrived: the live socket beat the push wake to it.
      if (recent.any(
          (m) => !m.isMine && nowMs - m.timestamp.toInt() < 60 * 1000)) {
        return true;
      }
    }
  } catch (e) {
    await _pushLog('channel_wake: baseline DB read failed: $e');
  }

  final deadline = DateTime.now().add(const Duration(seconds: 10));
  while (DateTime.now().isBefore(deadline)) {
    await Future.delayed(const Duration(milliseconds: 500));
    try {
      final msgs = await storage_api.loadChannelMessages(
          serverId: serverId, channelId: channelId, limit: 5);
      if (msgs.any((m) => !m.isMine && m.id.toInt() > baselineId)) {
        return true;
      }
    } catch (_) {}
  }
  return false;
}

// Channel push payload: {type: channel_wake, sender, server, channel,
// mention}. The buffered channel ciphertext is fetched and decrypted via the
// server room, which holds the posts of every channel: each channel with new ones
// this phone's settings show gets a banner of its own.
Future<void> _handleChannelWake(
    Map<String, dynamic> data, bool rustReady) async {
  final sender = data['sender'] as String? ?? '';
  final server = data['server'] as String? ?? '';
  final channel = data['channel'] as String? ?? '';
  if (server.isEmpty) {
    await _pushLog('channel_wake: no server in payload — ignored');
    return;
  }

  var (serverName, channelName, notifLevel, ageRestricted) =
      kChannelWakeUnknownMeta;
  if (rustReady) {
    final meta = await _loadChannelWakeMeta(server, channel);
    // The payload names the server; one we do not hold, or one this phone hides
    // as age-restricted, is never joined or fetched, and nothing is shown for it.
    if (meta == null) {
      await _pushLog('channel_wake: not a server we show — dropped');
      return;
    }
    (serverName, channelName, notifLevel, ageRestricted) = meta;
  }
  // A channel muted here (the relay's filters were stale) ends nothing: one push
  // stands in for every post the relay held in this server, so the fetch still
  // looks at the other channels. Rust drops the posts each channel's setting
  // hides and judges mentions on the posts, never on the sender's flag.

  bool liveNodeHandled = false;
  if (rustReady && Platform.isAndroid) {
    final (handled, arrived) = await _tryLiveChannelNudge(server, channel);
    liveNodeHandled = handled;
    if (arrived) return;
    // Timeout while handled: fall through to the generic fallback below, as
    // the fetch node cannot run while the full node is registered.
  }

  // Null until a fetch answered.
  ({Map<String, List<network_api.FetchedMessage>> byChannel, bool unread})? fetched;
  if (rustReady && !liveNodeHandled) {
    fetched = await _fetchChannelWakeMessages(sender, server);
  }

  // One getPushProfile per sender for the whole wake, shared by the posting
  // loop and the fallback.
  final profileNames = <String, String>{};

  final posted = await _postChannelWakeBanners(
    byChannel: fetched?.byChannel ?? const {},
    server: server,
    channel: channel,
    serverName: serverName,
    channelName: channelName,
    notifLevel: notifLevel,
    rustReady: rustReady,
    profileNames: profileNames,
  );

  if (!posted && ageRestricted) {
    await _pushLog('channel_wake: nothing read of an age-restricted or unread server, no banner');
  }
  if (fetched != null && fetched.unread) {
    // Beside the banners that just sounded, so it makes no sound of its own.
    if ((posted || !ageRestricted) && !_wakeOnIos) {
      await _showChannelNotification(
        server: server,
        channel: _kNoChannel,
        title: _channelWakeBannerTitle(serverName, ''),
        body: 'New channel messages',
        silent: posted,
      );
      await _pushLog('channel_wake: more posts this phone could not read');
    }
  } else if (fetched != null && fetched.byChannel.isEmpty) {
    await _pushLog('channel_wake: nothing new behind the wake, no banner');
  }
  if (channelWakeShowsFallback(
      fetched: fetched != null,
      posted: posted,
      ageRestricted: ageRestricted,
      notifLevel: notifLevel)) {
    await _showChannelWakeFallback(
      sender: sender,
      server: server,
      channel: channel,
      serverName: serverName,
      channelName: channelName,
      profileNames: profileNames,
    );
  }
  await _pushLog('Handler complete');
}

/// Whether a channel wake ends in the generic banner: only when no fetch answered
/// ([fetched]), since Rust fails a fetch that met anything it could not read and an
/// empty answer is nothing new. A mentions-only channel shows only mentions we read
/// ourselves, and nothing read of an 18+ server shows nothing at all.
@visibleForTesting
bool channelWakeShowsFallback({
  required bool fetched,
  required bool posted,
  required bool ageRestricted,
  required String notifLevel,
}) =>
    !fetched && !posted && !ageRestricted && notifLevel == 'all';

/// A channel wake's meta when Rust is not up or cannot read it: counted as
/// age-restricted, so no banner names a server this phone may hide (the NSE
/// fails closed the same way).
@visibleForTesting
const kChannelWakeUnknownMeta = ('', '', 'all', true);

/// Resolve (serverName, channelName, notifLevel, ageRestricted) for the wake's
/// triggering channel from SQLCipher: null for a server we do not show,
/// [kChannelWakeUnknownMeta] when the lookup itself fails.
Future<(String, String, String, bool)?> _loadChannelWakeMeta(
    String server, String channel) async {
  try {
    final meta = await network_api.getPushChannelMeta(
        serverId: server, channelId: channel);
    if (meta == null) return null;
    return (
      meta.serverName,
      meta.channelName,
      meta.notifLevel,
      meta.ageRestricted,
    );
  } catch (e) {
    await _pushLog('getPushChannelMeta FAILED: $e');
    return kChannelWakeUnknownMeta;
  }
}

/// Android with the full node still registered: the fetch node cannot start,
/// so nudge the LIVE node to rejoin the server room and let the relay replay
/// the buffered channel ciphertext. The MAIN isolate then posts the real
/// per-channel notification through the normal routing, prefs and mention
/// filtering respected. Mirrors the DM nudge path and returns
/// (liveNodeHandled, arrived).
Future<(bool, bool)> _tryLiveChannelNudge(String server, String channel) async {
  try {
    if (await rejoinThroughLiveNode(
        () => network_api.nudgeLiveRoomJoin(roomCode: server))) {
      await _pushLog('channel_wake: live node running — nudged server room join');
      final arrived = await _waitForLiveChannelArrival(server, channel);
      await _pushLog(arrived
          ? 'channel_wake: live node delivered — main isolate owns the banner'
          : 'channel_wake: live node did not deliver in time — fallback');
      return (true, arrived);
    }
  } catch (e) {
    await _pushLog('channel_wake: live-node nudge FAILED: $e');
  }
  return (false, false);
}

/// Tier 2: fetches and decrypts the buffered channel ciphertext. The relay
/// replays the whole server-room buffer, so one wake often yields messages for
/// SEVERAL channels, grouped here per channel id. Null when the fetch failed, which
/// may hide a new post; empty when it found nothing new. `unread`: posts Rust could
/// not read came beside the ones it did, its last entry, which names no channel.
Future<({Map<String, List<network_api.FetchedMessage>> byChannel, bool unread})?>
    _fetchChannelWakeMessages(String sender, String server) async {
  final byChannel = <String, List<network_api.FetchedMessage>>{};
  var unread = false;
  try {
    final messages = await network_api.startFetchNode(
      senderPeerId: sender.isEmpty ? server : sender,
      timeoutSecs: 12,
      serverRoom: server,
    );
    await _pushLog('channel fetch returned ${messages.length} message(s)');
    for (final m in messages) {
      final cid = m.channelId;
      if (m.serverId != server) continue;
      if (cid == null) {
        unread = true;
        continue;
      }
      byChannel.putIfAbsent(cid, () => []).add(m);
    }
  } catch (e) {
    await _pushLog('channel fetch FAILED: $e');
    return null;
  }
  return (byChannel: byChannel, unread: unread);
}

/// Display name for [peerId] with a per-wake [cache], falling back to the
/// truncated peer id when no profile is cached.
Future<String> _channelWakeNameOf(
    String peerId, Map<String, String> cache) async {
  final cached = cache[peerId];
  if (cached != null) return cached;
  var name = shortPeerLabel(peerId);
  try {
    final profile =
        await network_api.getPushProfile(peerId: peerId, withAvatar: false);
    if (profile != null && profile.displayName.isNotEmpty) {
      name = profile.displayName;
    }
  } catch (_) {}
  cache[peerId] = name;
  return name;
}

@visibleForTesting
Future<(String, Uint8List?, String)> resolveDmPushProfileForTest(
        String sender) =>
    _resolveDmPushProfile(sender);

@visibleForTesting
Future<String> channelWakeNameForTest(String peerId) =>
    _channelWakeNameOf(peerId, <String, String>{});

/// Per-channel local level check: the replay burst may span channels the user
/// muted individually. The triggering channel reuses the already-loaded
/// [triggerName] and [triggerLevel]; others re-resolve their own meta.
Future<(String, String)> _channelWakeBannerMeta(String server, String cid,
    String channel, String triggerName, String triggerLevel,
    bool rustReady) async {
  var chName = cid == channel ? triggerName : '';
  var level = cid == channel ? triggerLevel : 'all';
  if (rustReady && cid != channel) {
    try {
      final meta = await network_api.getPushChannelMeta(
          serverId: server, channelId: cid);
      if (meta != null) {
        chName = meta.channelName;
        level = meta.notifLevel;
      }
    } catch (_) {}
  }
  return (chName, level);
}

/// Preview line for one fetched channel message, text only; the caller
/// prefixes the sender name.
String _channelWakePreviewText(String text) =>
    _clipPreview(messagePreviewText(text));

/// iOS: replaces the APNs/NSE banner with one silent populated banner,
/// mirroring the DM swap flow. Our own banner shares the plain wake's id, so
/// posting replaces that one.
Future<void> _cancelIosChannelApnsBanner(String server, String channel) async {
  try {
    await removeIosThreadBanners({iosChannelThread(server, channel)});
  } catch (_) {}
}

/// Banner title for a channel wake, "Server • #channel", degrading to the
/// server name alone when the channel name is unknown.
String _channelWakeBannerTitle(String serverName, String chName) {
  final sName = serverName.isNotEmpty ? serverName : 'Server';
  return chName.isNotEmpty ? '$sName • #$chName' : sName;
}

/// Posts one populated banner per channel that passed its local level check.
/// True when at least one banner was posted.
Future<bool> _postChannelWakeBanners({
  required Map<String, List<network_api.FetchedMessage>> byChannel,
  required String server,
  required String channel,
  required String serverName,
  required String channelName,
  required String notifLevel,
  required bool rustReady,
  required Map<String, String> profileNames,
}) async {
  var posted = false;
  for (final entry in byChannel.entries) {
    final cid = entry.key;

    // Rust already applied each channel's level to the posts it decrypted,
    // judging mentions itself; this only honours a level changed since.
    final (chName, level) = await _channelWakeBannerMeta(
        server, cid, channel, channelName, notifLevel, rustReady);
    if (level == 'nothing') continue;

    final batch = <MapEntry<String, String>>[];
    for (final m in entry.value) {
      final name = await _channelWakeNameOf(m.fromPeer, profileNames);
      batch.add(
          MapEntry(m.messageId, '$name: ${_channelWakePreviewText(m.text)}'));
    }
    final texts = await _accumulateLines(_channelLineKey(server, cid), batch);

    final iosReplace = Platform.isIOS;
    if (iosReplace) {
      await _cancelIosChannelApnsBanner(server, cid);
    }

    await _showChannelNotification(
      server: server,
      channel: cid,
      title: _channelWakeBannerTitle(serverName, chName),
      body: texts.isNotEmpty ? texts.last : 'New messages',
      lines: texts,
      silent: iosReplace,
    );
    posted = true;
  }
  return posted;
}

/// Fallback with no decrypted content (fetch failed, stale MLS epoch, a post its
/// sender had no group to encrypt with). iOS leaves the NSE banner standing; Android is the only
/// banner source, so it posts a name-only line, and only for a sender who is a
/// member of the server (K3). With nothing read it never claims a mention.
Future<void> _showChannelWakeFallback({
  required String sender,
  required String server,
  required String channel,
  required String serverName,
  required String channelName,
  required Map<String, String> profileNames,
}) async {
  if (_wakeOnIos) {
    await _pushLog('channel_wake: no content — leaving NSE banner as-is');
    return;
  }
  final known = await _pushSenderKnown(sender, server);
  if (known == false) {
    await _pushLog('channel_wake: empty wake from a non-member, no banner');
    return;
  }
  final senderName = known == true
      ? await _channelWakeNameOf(sender, profileNames)
      : '';
  await _showChannelNotification(
    server: server,
    channel: channel,
    title: channelName.isNotEmpty
        ? '${serverName.isNotEmpty ? serverName : 'Server'} • #$channelName'
        : (serverName.isNotEmpty ? serverName : 'Hollow'),
    body: senderName.isEmpty ? 'New messages' : '$senderName sent a message',
  );
  await _pushLog('channel_wake: fallback notification shown');
}

/// The channel of a banner that says only that a server has new posts: its tap just
/// opens the app.
const _kNoChannel = '';

/// Line-cache key for a channel's accumulated notification lines.
String _channelLineKey(String server, String channel) => 'ch:$server:$channel';

/// Stable notification id for a channel: one banner per channel, updated in
/// place, mirroring `_iosCollapseId` semantics on Android.
int _channelNotifId(String server, String channel) =>
    _iosCollapseId('$server:$channel');

/// Deterministic 31-bit FNV-1a hash of a peer_id. MUST match the sidecar's
/// `iosCollapseId` byte-for-byte: the sidecar sets it as the
/// `apns-collapse-id`, iOS uses that as the delivered notification's
/// identifier, and `cancel(id)` removes it by that stringified integer. Only a
/// plain wake (a token registered without its key set) carries one; a sealed
/// wake's banner goes by its thread. NOT security-relevant.
int _iosCollapseId(String peerId) {
  var h = 0x811c9dc5; // FNV offset basis
  for (final c in peerId.codeUnits) {
    h ^= c & 0xff;
    h = (h * 0x01000193) & 0xffffffff; // FNV prime, keep 32-bit
  }
  return h & 0x7fffffff; // 31-bit positive
}

// Every per-peer message notification shares this group key so Android
// bundles them under ONE expandable "Hollow" header instead of N loose
// banners. A separate summary notification (fixed id) is the bundle header;
// iOS ignores groupKey and threads by its own rules.
const String _dmGroupKey = 'hollow_dm_group';
// Fixed id for the group summary. Per-peer notifications use sender.hashCode
// and generic ones use 0, so this sentinel must collide with neither.
const int _groupSummaryId = 0x40000001;
// Channel notifications bundle under their own group, separate from the DM
// bundle; per-channel ids are a positive 31-bit FNV and never collide.
const String _channelGroupKey = 'hollow_channel_group';
const int _channelGroupSummaryId = 0x40000002;
// Outside the per-peer and per-channel hash space, so the test banner can
// never replace a real message card.
const int _testNotifId = 0x40000003;

// The hidden banner of a voice move, beside the one for messages (id 0).
const int _hiddenMoveId = 0x40000004;

/// The banner App Lock allows (C-35), posted in place of every content banner
/// while it is on: one card for everything, no name, no text, no avatar.
Future<void> showHiddenNotification() => _showGenericNotification();

/// The same banner for a move to another voice room (#109).
Future<void> showHiddenMoveNotification() =>
    _showGenericNotification(id: _hiddenMoveId, body: kHiddenMoveBody);

/// App Lock is on (a PIN or password guards the identity), so no banner names
/// a sender or quotes a message, and no preview text is kept on disk. Asked of
/// the identity file itself, which every isolate can read. Unknown counts as on.
Future<bool> _bannersHidden() async {
  try {
    return (await identity_api.getIdentityProtectionStatus()).hasPassword;
  } catch (_) {
    return true;
  }
}

Future<void> _showGenericNotification(
    {int id = 0, String body = kHiddenNotificationBody}) async {
  if (!await _identityPresent()) return;
  final plugin = FlutterLocalNotificationsPlugin();
  await _initNotificationPlugin(plugin);
  await plugin.show(
    id,
    kHiddenNotificationTitle,
    body,
    const NotificationDetails(
      android: AndroidNotificationDetails(
        'hollow_messages',
        'Messages',
        channelDescription: 'Hollow message notifications',
        importance: Importance.high,
        priority: Priority.high,
        icon: '@drawable/ic_stat_hollow',
        // Join the Hollow group so a generic notification bundles with the
        // per-peer cards rather than floating as a stray banner.
        groupKey: _dmGroupKey,
        groupAlertBehavior: GroupAlertBehavior.all,
      ),
      iOS: DarwinNotificationDetails(),
    ),
  );
}

@visibleForTesting
Future<void> showDmBannerForTest({
  required String sender,
  required String title,
  required String body,
  Uint8List? avatarBytes,
  bool silent = false,
  ({String? path})? prepared,
}) => _showNotification(
  sender: sender,
  title: title,
  body: body,
  avatarBytes: avatarBytes,
  silent: silent,
  prepared: prepared,
);

@visibleForTesting
Future<String?> prepareBannerPictureForTest(Uint8List? bytes) =>
    _prepareBannerPicture(bytes);

/// Where iOS banner pictures wait to be attached; null = the app's caches.
@visibleForTesting
String? bannerPictureDirOverride;

/// A copy older than this was never attached (iOS moves the ones it takes).
@visibleForTesting
const kBannerPictureLeftoverAge = Duration(minutes: 5);

const _pngSignature = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

bool _isPng(Uint8List b) {
  if (b.length <= _pngSignature.length) return false;
  for (var i = 0; i < _pngSignature.length; i++) {
    if (b[i] != _pngSignature[i]) return false;
  }
  return true;
}

Future<Directory> _bannerPictureDir() async {
  final override = bannerPictureDirOverride;
  if (override != null) return Directory(override);
  return Directory(
    '${(await getTemporaryDirectory()).path}/hollow_banner_pictures',
  );
}

/// A fresh file holding [bytes] for ONE iOS banner, or null for no picture.
/// iOS moves an attached file into its own store, so no copy is ever shared;
/// only our own PNG is written (the NSE's rule), so ImageIO never parses
/// anything a peer chose.
Future<String?> _writeBannerPicture(Uint8List? bytes) async {
  if (bytes == null || !_isPng(bytes)) return null;
  File? file;
  try {
    final dir = await _bannerPictureDir();
    await dir.create(recursive: true);
    await _sweepBannerPictures(dir);
    // Exclusive: a name another isolate's copy holds is never written over
    // (nor removed below).
    final candidate = File(
      '${dir.path}/${DateTime.now().microsecondsSinceEpoch}_'
      '${Random().nextInt(1 << 32)}.png',
    );
    await candidate.create(exclusive: true);
    file = candidate;
    await file.writeAsBytes(bytes);
    return file.path;
  } catch (_) {
    if (file != null) await _removeBannerPicture(file.path);
    return null;
  }
}

/// Copies a crash or a refused post left behind. Only old ones: another
/// isolate's copy may be on its way to the OS right now.
Future<void> _sweepBannerPictures(Directory dir) async {
  final cutoff = DateTime.now().subtract(kBannerPictureLeftoverAge);
  try {
    await for (final e in dir.list(followLinks: false)) {
      try {
        final stat = await FileStat.stat(e.path);
        if (stat.type == FileSystemEntityType.notFound ||
            stat.modified.isBefore(cutoff)) {
          await e.delete(recursive: true);
        }
      } catch (_) {}
    }
  } catch (_) {}
}

Future<void> _removeBannerPicture(String? path) async {
  if (path == null) return;
  try {
    await File(path).delete();
  } catch (_) {}
}

/// The iOS banner picture for [avatarBytes]; Android draws its large icon from
/// the bytes themselves.
Future<String?> _prepareBannerPicture(Uint8List? avatarBytes) async =>
    defaultTargetPlatform == TargetPlatform.iOS
    ? _writeBannerPicture(avatarBytes)
    : null;

/// Old copies a crash left with no later banner to sweep them.
@visibleForTesting
Future<void> sweepBannerPicturesAtLaunch() async {
  try {
    final dir = await _bannerPictureDir();
    if (await dir.exists()) await _sweepBannerPictures(dir);
  } catch (_) {}
}

Future<void> _showNotification({
  required String sender,
  required String title,
  required String body,
  List<String>? lines,
  Uint8List? avatarBytes,
  bool silent = false,
  // A picture the caller wrote already ([_prepareBannerPicture]); its copy is
  // this call's to post or delete.
  ({String? path})? prepared,
}) async {
  if (!await _identityPresent()) {
    await _removeBannerPicture(prepared?.path);
    return;
  }
  if (await _bannersHidden()) {
    await _removeBannerPicture(prepared?.path);
    await _showGenericNotification();
    return;
  }
  final plugin = FlutterLocalNotificationsPlugin();
  await _initNotificationPlugin(plugin);

  // OS notifications cannot render emote images or attachments; show the same
  // one line every other preview surface shows.
  body = messagePreviewText(body);
  lines = lines?.map(messagePreviewText).toList();

  // BitmapFactory decodes this, so it is only ever getPushProfile's avatar: a
  // PNG Rust drew from the checked still, never the bytes the peer sent.
  AndroidBitmap<Object>? largeIcon;
  if (avatarBytes != null && avatarBytes.isNotEmpty) {
    largeIcon = ByteArrayAndroidBitmap(avatarBytes);
  }

  // Inbox style when there are several messages. NOT BigPictureStyleInformation:
  // decoding and downscaling the photo on the notification thread made the
  // banner noticeably slow to appear. The image still syncs to the DB via the
  // fetch; only the heavy preview render is dropped.
  StyleInformation? style;
  if (lines != null && lines.length > 1) {
    const maxLines = 3;
    final shown = lines.length > maxLines
        ? lines.sublist(lines.length - maxLines)
        : lines;
    final hidden = lines.length - shown.length;
    style = InboxStyleInformation(
      shown,
      contentTitle: title,
      summaryText: hidden > 0
          ? '+$hidden more · ${lines.length} new messages'
          : '${lines.length} new messages',
    );
  }

  // The populated content banner alerts (sound plus heads-up); the `silent`
  // flag is reserved for in-place updates that must not re-buzz. Grouping: the
  // per-peer CHILD alerts so the message buzzes, while the summary posted
  // below stays silent, or both would alert.
  NotificationDetails details(String? picture) => NotificationDetails(
    android: AndroidNotificationDetails(
      'hollow_messages',
      'Messages',
      channelDescription: 'Hollow message notifications',
      importance: silent ? Importance.low : Importance.high,
      priority: silent ? Priority.low : Priority.high,
      icon: '@drawable/ic_stat_hollow',
      largeIcon: largeIcon,
      onlyAlertOnce: true,
      silent: silent,
      styleInformation: style,
      number: lines != null && lines.length > 1 ? lines.length : null,
      groupKey: _dmGroupKey,
      setAsGroupSummary: false,
      groupAlertBehavior: GroupAlertBehavior.children,
    ),
    iOS: DarwinNotificationDetails(
      threadIdentifier: sender,
      // CRITICAL iOS: `silent` means "do not re-buzz", NOT "do not show".
      // On the happy path we cancel the NSE banner and post THIS one as
      // the replacement, so it MUST still appear as a heads-up banner.
      // Not .passive, which drops it into the list without a heads-up and
      // makes the content swap invisible once the alert auto-dismisses.
      presentSound: !silent,
      presentBanner: true,
      presentAlert: true,
      interruptionLevel: InterruptionLevel.active,
      attachments: picture == null
          ? null
          : [DarwinNotificationAttachment(picture, identifier: 'avatar')],
    ),
  );

  // iOS draws a banner picture only from a file attachment; Android has
  // its large icon above. The same Rust-drawn PNG either way.
  var picture = prepared != null
      ? prepared.path
      : await _prepareBannerPicture(avatarBytes);
  // A wipe may have run while the picture was written: nothing posts for an
  // identity that is gone.
  if (!await _identityPresent()) {
    await _removeBannerPicture(picture);
    return;
  }
  // The plugin replies twice to an attachment it cannot create (the error,
  // then the post), so a copy gone since is no picture rather than a refusal.
  if (picture != null && !File(picture).existsSync()) picture = null;
  // Tap target: the sender's DM chat.
  try {
    await plugin.show(
      sender.hashCode,
      title,
      body,
      details(picture),
      payload: sender,
    );
  } catch (e) {
    // A refused attachment fails the whole post: the banner goes without it.
    if (picture == null) rethrow;
    await _removeBannerPicture(picture);
    final why = e is PlatformException ? e.code : e.runtimeType;
    await _pushLog('banner picture refused ($why), posting without it');
    await plugin.show(
      sender.hashCode,
      title,
      body,
      details(null),
      payload: sender,
    );
  }
  // A wipe that ran during the post takes back the banner it could not see.
  if (!await _identityPresent()) {
    try {
      await plugin.cancel(sender.hashCode);
    } catch (_) {}
    return;
  }

  // Post or refresh the group SUMMARY. Android only visibly bundles at two or
  // more children, but posting unconditionally is harmless for one. SILENT,
  // so it never adds a second buzz alongside the child that just alerted.
  if (Platform.isAndroid) {
    await plugin.show(
      _groupSummaryId,
      'Hollow',
      'New messages',
      const NotificationDetails(
        android: AndroidNotificationDetails(
          'hollow_messages',
          'Messages',
          channelDescription: 'Hollow message notifications',
          importance: Importance.high,
          priority: Priority.high,
          icon: '@drawable/ic_stat_hollow',
          onlyAlertOnce: true,
          silent: true,
          groupKey: _dmGroupKey,
          setAsGroupSummary: true,
          groupAlertBehavior: GroupAlertBehavior.children,
        ),
      ),
    );
  }
}

/// Posts, or updates in place, the single banner for a channel: one stable id,
/// bundled under the channel group on Android and threaded by server on iOS.
Future<void> _showChannelNotification({
  required String server,
  required String channel,
  required String title,
  required String body,
  List<String>? lines,
  bool silent = false,
}) async {
  if (!await _identityPresent()) return;
  if (await _bannersHidden()) {
    await _showGenericNotification();
    return;
  }
  // A server this phone hides as age-restricted gets no banner, in any isolate.
  if (await serverAgeHiddenNow(server)) {
    await _pushLog('channel banner dropped: the server is hidden on this device');
    return;
  }
  final plugin = FlutterLocalNotificationsPlugin();
  await _initNotificationPlugin(plugin);

  // Same preview conversion as _showNotification (see there).
  body = messagePreviewText(body);
  lines = lines?.map(messagePreviewText).toList();

  StyleInformation? style;
  if (lines != null && lines.length > 1) {
    const maxLines = 3;
    final shown = lines.length > maxLines
        ? lines.sublist(lines.length - maxLines)
        : lines;
    final hidden = lines.length - shown.length;
    style = InboxStyleInformation(
      shown,
      contentTitle: title,
      summaryText: hidden > 0
          ? '+$hidden more · ${lines.length} new messages'
          : '${lines.length} new messages',
    );
  }

  await plugin.show(
    _channelNotifId(server, channel),
    title,
    body,
    NotificationDetails(
      android: AndroidNotificationDetails(
        'hollow_messages',
        'Messages',
        channelDescription: 'Hollow message notifications',
        importance: silent ? Importance.low : Importance.high,
        priority: silent ? Priority.low : Priority.high,
        icon: '@drawable/ic_stat_hollow',
        onlyAlertOnce: true,
        silent: silent,
        styleInformation: style,
        number: lines != null && lines.length > 1 ? lines.length : null,
        groupKey: _channelGroupKey,
        setAsGroupSummary: false,
        groupAlertBehavior: GroupAlertBehavior.children,
      ),
      iOS: DarwinNotificationDetails(
        threadIdentifier: iosChannelThread(server, channel),
        // Same decoupling as the DM path: silent = no re-buzz, but STILL a
        // visible heads-up banner, since this post replaces the NSE one.
        presentSound: !silent,
        presentBanner: true,
        presentAlert: true,
        interruptionLevel: InterruptionLevel.active,
      ),
    ),
    // Tap target: the channel's chat.
    payload: 'channel:$server:$channel',
  );

  // Silent group summary (Android bundle header), mirroring the DM group.
  if (Platform.isAndroid) {
    await plugin.show(
      _channelGroupSummaryId,
      'Hollow',
      'New channel messages',
      const NotificationDetails(
        android: AndroidNotificationDetails(
          'hollow_messages',
          'Messages',
          channelDescription: 'Hollow message notifications',
          importance: Importance.high,
          priority: Priority.high,
          icon: '@drawable/ic_stat_hollow',
          onlyAlertOnce: true,
          silent: true,
          groupKey: _channelGroupKey,
          setAsGroupSummary: true,
          groupAlertBehavior: GroupAlertBehavior.children,
        ),
      ),
    );
  }
}

/// Dismisses the OS notification for a channel and clears its accumulated
/// lines, with the server's banner that names no channel. Drops the channel group
/// summary when no channel banners remain.
Future<void> dismissChannelNotification(String server, String channel) async {
  await clearNotificationLines(_channelLineKey(server, channel));
  final plugin = FlutterLocalNotificationsPlugin();
  await plugin.cancel(_channelNotifId(server, channel));
  await plugin.cancel(_channelNotifId(server, _kNoChannel));
  if (_wakeOnIos) {
    // The extension's own: one that also told of another channel stays through later
    // wakes, so reading the channel is what ends it.
    try {
      await removeIosThreadBanners({iosChannelThread(server, channel)});
    } catch (_) {}
  }
  if (!Platform.isAndroid) return;
  try {
    final android = plugin.resolvePlatformSpecificImplementation<
        AndroidFlutterLocalNotificationsPlugin>();
    final active = await android?.getActiveNotifications() ?? const [];
    final channelChildren = active.where(
        (n) => n.groupKey == _channelGroupKey && n.id != _channelGroupSummaryId);
    if (channelChildren.isEmpty) {
      await plugin.cancel(_channelGroupSummaryId);
    }
  } catch (_) {
    // getActiveNotifications unsupported below API 23 — harmless to skip.
  }
}

Future<void> _initNotificationPlugin(
    FlutterLocalNotificationsPlugin plugin) async {
  // Status-bar small icon = the white-silhouette H vector. Android keeps only
  // the alpha channel, so a full-color mipmap would render as a white blob.
  const androidSettings =
      AndroidInitializationSettings('@drawable/ic_stat_hollow');
  const iosSettings = DarwinInitializationSettings(
    requestAlertPermission: false,
    requestBadgePermission: false,
    requestSoundPermission: false,
  );
  await plugin.initialize(
    const InitializationSettings(
      android: androidSettings,
      iOS: iosSettings,
    ),
    onDidReceiveNotificationResponse: (response) =>
        PushNotificationService._deliverOpenChat(response.payload),
  );
  if (Platform.isAndroid) {
    await plugin
        .resolvePlatformSpecificImplementation<
            AndroidFlutterLocalNotificationsPlugin>()
        ?.createNotificationChannel(const AndroidNotificationChannel(
          'hollow_messages',
          'Messages',
          description: 'Hollow message notifications',
          importance: Importance.high,
        ));
  }
}

class PushNotificationService {
  static final PushNotificationService _instance = PushNotificationService._();
  factory PushNotificationService() => _instance;
  PushNotificationService._();

  final FlutterLocalNotificationsPlugin _localNotifications =
      FlutterLocalNotificationsPlugin();

  bool _initialized = false;
  String? _currentToken;

  String? get currentToken => _currentToken;

  /// UI hook: navigates to the DM chat for a peer id, registered by the mobile
  /// shell once a navigator and providers exist. Taps that arrive earlier
  /// (cold start) are buffered and delivered on registration.
  static void Function(String peerId)? _openChatHandler;
  static String? _pendingOpenChatPeer;

  /// UI hook: navigates to a channel chat. Same buffering as the DM hook.
  static void Function(String serverId, String channelId)? _openChannelHandler;
  static (String, String)? _pendingOpenChannel;

  static void registerOpenChatHandler(void Function(String peerId) handler) {
    _openChatHandler = handler;
    final pending = _pendingOpenChatPeer;
    _pendingOpenChatPeer = null;
    if (pending != null) handler(pending);
  }

  static void registerOpenChannelHandler(
      void Function(String serverId, String channelId) handler) {
    _openChannelHandler = handler;
    final pending = _pendingOpenChannel;
    _pendingOpenChannel = null;
    if (pending != null) handler(pending.$1, pending.$2);
  }

  static void _deliverOpenChat(String? payload) {
    if (payload == null || payload.isEmpty) return;
    // Channel banner payloads are 'channel:<serverId>:<channelId>'; anything
    // else is a bare DM peer id.
    if (payload.startsWith('channel:')) {
      final rest = payload.substring('channel:'.length);
      final sep = rest.indexOf(':');
      if (sep > 0 && sep < rest.length - 1) {
        _deliverOpenChannel(rest.substring(0, sep), rest.substring(sep + 1));
      }
      return;
    }
    debugPrint('[HOLLOW-PUSH] Notification tap → open chat $payload');
    final handler = _openChatHandler;
    if (handler != null) {
      handler(payload);
    } else {
      _pendingOpenChatPeer = payload;
    }
  }

  @visibleForTesting
  static void debugDeliverOpenChannel(String serverId, String channelId) =>
      _deliverOpenChannel(serverId, channelId);

  static void _deliverOpenChannel(String serverId, String channelId) {
    if (serverId.isEmpty || channelId.isEmpty) return;
    debugPrint('[HOLLOW-PUSH] Notification tap → open channel $serverId/$channelId');
    final handler = _openChannelHandler;
    if (handler != null) {
      handler(serverId, channelId);
    } else {
      _pendingOpenChannel = (serverId, channelId);
    }
  }

  /// FCM message ids of the taps already routed: on iOS one tap can come both
  /// from firebase and from the app's own copy ([deliverHeldIosTaps]).
  static final _routedTaps = <String>{};
  static const _routedTapsCap = 64;

  /// Routes an FCM tap (a banner tapped while backgrounded or at cold start)
  /// to the right chat, based on the push type.
  static Future<void> _deliverFromRemote(FcmPush? message) async {
    if (message == null) return;
    await _deliverTap(message.id, message.data);
  }

  @visibleForTesting
  static Future<void> debugDeliverRemoteTap(FcmPush message) =>
      _deliverFromRemote(message);

  /// iOS: the banner taps AppDelegate kept, routed through the same path.
  /// firebase_messaging hands a tap to Dart through a one-slot buffer that a
  /// foreground push displaces while the app is held behind the screen or
  /// booting, and never reports a tap on the push that launched the process.
  @visibleForTesting
  static Future<void> deliverHeldIosTaps() async {
    if (defaultTargetPlatform != TargetPlatform.iOS) return;
    List<Object?>? taps;
    try {
      taps = await const MethodChannel(
        IosLaunchGate.channelName,
      ).invokeListMethod<Object?>('takeTaps');
    } catch (_) {
      return;
    }
    for (final tap in taps ?? const <Object?>[]) {
      if (tap is! Map) continue;
      // A banner the app posted itself carries the route it was given: no
      // wake to open, nothing firebase saw. AppDelegate sends exactly these
      // keys for one; anything more is a remote push wearing the marker.
      if (tap['local'] == '1' &&
          tap.keys.every((k) => k == 'local' || k == 'payload')) {
        final payload = tap['payload'];
        _deliverOpenChat(payload is String ? payload : null);
        continue;
      }
      String? id;
      final fields = <String, dynamic>{};
      for (final e in tap.entries) {
        final key = e.key, value = e.value;
        if (key is! String || value is! String) continue;
        if (key == 'gcm.message_id') {
          id = value;
        } else if (!key.startsWith('gcm.') && !key.startsWith('google.')) {
          fields[key] = value;
        }
      }
      await _deliverTap(id, fields);
    }
  }

  /// iOS: AppDelegate says a tap is waiting when it keeps one. With scenes iOS
  /// reports a tap after the scene is active, past the resume-time ask.
  @visibleForTesting
  static void listenForIosTapNudges() {
    const MethodChannel(IosLaunchGate.channelName).setMethodCallHandler((
      call,
    ) async {
      if (call.method == 'tapsWaiting') await deliverHeldIosTaps();
      return null;
    });
  }

  static Future<void> _deliverTap(
      String? messageId, Map<String, dynamic> fields) async {
    if (messageId != null && messageId.isNotEmpty) {
      if (!_routedTaps.add(messageId)) return;
      if (_routedTaps.length > _routedTapsCap) {
        _routedTaps.remove(_routedTaps.first);
      }
    }
    // A sealed wake is opened here too; one we cannot open just opens the app.
    final data = await openFirebaseWake(fields, rustReady: true, tap: true);
    if (data == null) return;
    if (data['type'] == 'channel_wake') {
      _deliverOpenChannel(data['server'] as String? ?? '',
          _bannerChannel(fields) ?? data['channel'] as String? ?? '');
      return;
    }
    _deliverOpenChat(data['sender'] as String?);
  }

  /// iOS: the channel the extension's banner led with, when it was not the one
  /// the wake names (a mention in another channel of that server). The extension
  /// strips the key from every push it does not set it on; one pushed so that the
  /// extension never ran can still carry it, and picks among the channels of that
  /// server this person may see, no more (`_openChannelFromPush`).
  static String? _bannerChannel(Map<String, dynamic> fields) {
    if (defaultTargetPlatform != TargetPlatform.iOS) return null;
    final channel = fields['banner_channel'];
    return channel is String && channel.isNotEmpty ? channel : null;
  }

  Future<void> initialize() async {
    if (_initialized) return;
    if (!Platform.isAndroid && !Platform.isIOS) return;
    // Runs once an identity is up, so a Welcome-time forget no longer applies.
    _pushQuiet = false;

    debugPrint('████ [HOLLOW-PUSH] Initializing push notifications...');
    _initialized = true;

    await _initLocalNotifications();
    if (Platform.isIOS) await sweepBannerPicturesAtLaunch();

    // Before the Firebase token, so a chosen distributor already owns the
    // relay's token slot when Firebase would register.
    final unifiedPush = UnifiedPushController.instance;
    unifiedPush.onFallBackToFirebase = reregisterToken;
    try {
      await unifiedPush.init();
    } catch (e) {
      debugPrint('[HOLLOW-PUSH] UnifiedPush init failed: $e');
    }

    await startGoogleOrAsk(
      google: fcmLink.available,
      startGoogle: _startFirebase,
      ask: requestMobileNotificationPermission,
    );
    await _deliverColdStartTaps();
    if (Platform.isIOS) {
      listenForIosTapNudges();
      await deliverHeldIosTaps();
      WidgetsBinding.instance.addObserver(_HeldTapsOnResume());
    }

    debugPrint('[HOLLOW-PUSH] Push notification service initialized');
  }

  /// Google's library asks for the banner permission itself. A build without it
  /// has to ask too: a UnifiedPush wake posts banners all the same.
  @visibleForTesting
  static Future<void> startGoogleOrAsk({
    required bool google,
    required Future<void> Function() startGoogle,
    required Future<void> Function() ask,
  }) async {
    if (google) {
      await startGoogle();
    } else {
      await ask();
    }
  }

  /// Taps, wakes and the token. On a phone without Play services Firebase
  /// throws, and only the banner permission is left to ask for.
  Future<void> _startFirebase() async {
    try {
      // A banner tapped while the app was away opens its chat. Listened first:
      // the next line delivers what iOS queued while the app waited behind the
      // screen (main.dart), a tap included, and a stream drops unheard events.
      fcmLink.onMessageOpenedApp.listen(_deliverFromRemote);

      fcmLink.onBackgroundMessage(_firebaseBackgroundHandler);

      await _requestPermissionAndToken();

      fcmLink.onMessage.listen(_handleForegroundMessage);

      fcmLink.onTokenRefresh.listen((newToken) {
        _currentToken = newToken;
        _registerTokenWithRelay(newToken);
      });
    } catch (e) {
      debugPrint('[HOLLOW-PUSH] Firebase messaging unavailable: $e');
      await requestMobileNotificationPermission();
    }
  }

  /// Requests notification permission and, when granted, acquires the FCM
  /// token and registers it with the relay.
  Future<void> _requestPermissionAndToken() async {
    try {
      if (await fcmLink.requestPermission()) {
        // iOS only: the APNs device token arrives asynchronously from Apple
        // AFTER requestPermission returns, and getToken() returns null or
        // throws without one, so wait for it first. No-op on Android.
        if (Platform.isIOS) {
          await _waitForApnsToken();
        }
        // A delete still in flight would otherwise take the fresh token with it.
        await _pendingTokenDelete?.timeout(const Duration(seconds: 10),
            onTimeout: () {});
        _currentToken = await fcmLink.getToken();
        debugPrint('████ [HOLLOW-PUSH] FCM token: ${_currentToken != null ? "${_currentToken!.substring(0, 20)}..." : "NULL"}');
        if (_currentToken != null) {
          _registerTokenWithRelay(_currentToken!);
          debugPrint('████ [HOLLOW-PUSH] Token sent to relay');
        }
      } else {
        debugPrint('████ [HOLLOW-PUSH] Notifications NOT authorized');
      }
    } catch (e) {
      debugPrint('████ [HOLLOW-PUSH] getToken/permission FAILED: $e');
    }
  }

  /// Cold-start tap delivery: the app was LAUNCHED by tapping a notification,
  /// two of the three push-tap entry points.
  Future<void> _deliverColdStartTaps() async {
    // Cold start: app launched by tapping a push notification.
    try {
      final initial = await fcmLink.getInitialMessage();
      await _deliverFromRemote(initial);
    } catch (_) {}
    // Cold start from a flutter_local_notifications banner, which the Android
    // background fetch posts; the payload is the sender id.
    try {
      final launch =
          await _localNotifications.getNotificationAppLaunchDetails();
      if (launch?.didNotificationLaunchApp == true) {
        _deliverOpenChat(launch!.notificationResponse?.payload);
      }
    } catch (_) {}
  }

  /// iOS: polls for the APNs device token, delivered asynchronously by Apple
  /// after permission is granted, before requesting the FCM token. Returns on
  /// arrival or after about 10s; on the Simulator it never arrives, so we time
  /// out and let getToken() fail gracefully.
  Future<void> _waitForApnsToken() async {
    for (var i = 0; i < 20; i++) {
      try {
        final apnsToken = await fcmLink.getAPNSToken();
        if (apnsToken != null) {
          debugPrint('████ [HOLLOW-PUSH] APNs token acquired after ${i * 500}ms');
          return;
        }
      } catch (e) {
        debugPrint('████ [HOLLOW-PUSH] getAPNSToken attempt $i failed: $e');
      }
      await Future<void>.delayed(const Duration(milliseconds: 500));
    }
    debugPrint('████ [HOLLOW-PUSH] APNs token unavailable after 10s '
        '(Simulator, or APNs not configured) — FCM token may be null');
  }

  Future<void> _initLocalNotifications() async {
    // Monochrome status-bar icon (see _initNotificationPlugin note).
    const androidSettings =
        AndroidInitializationSettings('@drawable/ic_stat_hollow');
    const iosSettings = DarwinInitializationSettings(
      requestAlertPermission: false,
      requestBadgePermission: false,
      requestSoundPermission: false,
    );

    await _localNotifications.initialize(
      const InitializationSettings(
        android: androidSettings,
        iOS: iosSettings,
      ),
      // Tap on a local banner while the app is alive (fg/bg, not killed).
      onDidReceiveNotificationResponse: (response) =>
          _deliverOpenChat(response.payload),
    );

    if (Platform.isAndroid) {
      await _localNotifications
          .resolvePlatformSpecificImplementation<
              AndroidFlutterLocalNotificationsPlugin>()
          ?.createNotificationChannel(const AndroidNotificationChannel(
            'hollow_messages',
            'Messages',
            description: 'Hollow message notifications',
            importance: Importance.high,
          ));
    }
  }

  void _registerTokenWithRelay(String token) {
    // The relay keeps one token per device; a chosen distributor holds it.
    if (UnifiedPushController.instance.isActive) return;
    final platform = Platform.isAndroid ? 'android' : 'ios';
    // .catchError, not try/catch: the call is fire-and-forget, so an async
    // "Node is not running" rejection would escape a sync try/catch into the
    // zone crash handler. initialize() re-registers the token after node
    // start, so swallowing here is safe.
    network_api
        .registerPushToken(token: token, platform: platform)
        .catchError((_) {});
  }

  void _handleForegroundMessage(FcmPush message) {
    // Empty wake-up push, and the app is already in the foreground, so the WS
    // is active.
  }

  Future<void> reregisterToken() async {
    if (_currentToken != null) {
      _registerTokenWithRelay(_currentToken!);
    }
  }
}

/// Every return to the screen routes the taps iOS reported while away.
class _HeldTapsOnResume with WidgetsBindingObserver {
  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) {
      PushNotificationService.deliverHeldIosTaps().catchError((_) {});
    }
  }
}
