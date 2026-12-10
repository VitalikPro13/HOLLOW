import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:hollow/src/core/peer_id_label.dart';
import 'package:hollow/src/rust/api/identity.dart' as identity_api;
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;

/// Writes a tiny shared "push hints" cache into the iOS App Group container so
/// the Notification Service Extension can show a friend's real name and avatar
/// on a push banner: the extension runs in a separate sandbox and cannot read
/// the app's private encrypted DB.
///
/// `{ peerId: {name, avatar} }` in `push_hints/hints.json`, plus one
/// `push_hints/<peerId>.png` per friend with an avatar (our PNG of it, from
/// `getNotificationAvatar`). Plaintext the user
/// already displays, contained to the app-private group container and kept out
/// of device backups (AppDelegate.swift). With App Lock on it holds only the
/// locked marker. iOS-only, a no-op everywhere else. Tier B, decrypted message
/// text or images in the banner, is deliberately NOT here.
class PushHintsCache {
  PushHintsCache._();

  static const _channel = MethodChannel('hollow/app_group');

  /// Coalesce bursts of profile/friend events into one cache write.
  static Timer? _debounce;

  /// The friend ids of the last write, so a block change can rewrite without
  /// its caller knowing the friend list.
  static List<String> _lastIds = const [];

  /// Resolves the iOS App Group container path via the native MethodChannel.
  /// Null on non-iOS or when the App Group is not configured.
  static Future<String?> _appGroupDir() async {
    if (_dirForTest != null) return _dirForTest;
    if (!Platform.isIOS) return null;
    try {
      return await _channel.invokeMethod<String>('containerPath');
    } catch (e) {
      debugPrint('[HOLLOW-PUSHHINTS] App Group path unavailable: $e');
      return null;
    }
  }

  /// Schedules a debounced rewrite of the hints cache from the given friend
  /// ids. Safe to call frequently; the disk write happens at most once per
  /// ~1.5s.
  static void scheduleWrite(Iterable<String> friendPeerIds) {
    if (!Platform.isIOS) return;
    final ids = friendPeerIds.toList(growable: false);
    _retries = 0;
    _debounce?.cancel();
    _debounce = Timer(const Duration(milliseconds: 1500), () {
      writeNow(ids).catchError((e) {
        debugPrint('[HOLLOW-PUSHHINTS] write failed: $e');
      });
    });
  }

  /// Rewrite from the last friend list, after a block or unblock.
  static void rewriteLast() => scheduleWrite(_lastIds);

  /// Set by [forget]: a pending debounced write must not bring the names back.
  static bool _forgotten = false;

  /// [forget]s under way: no pass writes while one deletes.
  static int _clearing = 0;
  static bool get _stopped => _forgotten || _clearing > 0;

  /// The wipe's step: the hints and the extension's own log go, and with
  /// [stopWriting] nothing is written again this launch. Both sit in the App
  /// Group container, outside the data root, so the extension can read them.
  /// The pass under way ends (writing nothing more) before anything is deleted.
  static Future<void> forget({bool stopWriting = true}) async {
    if (stopWriting) _forgotten = true;
    _clearing++;
    try {
      _queued = null;
      _debounce?.cancel();
      _retry?.cancel();
      _retries = 0;
      _lastIds = const [];
      final running = _writing;
      if (running != null) {
        try {
          await running;
        } catch (_) {}
      }
      final dir = await _appGroupDir();
      if (dir == null) return;
      for (final name in ['push_hints', 'push_diag']) {
        try {
          final d = Directory('$dir/$name');
          if (d.existsSync()) d.deleteSync(recursive: true);
        } catch (_) {}
      }
    } finally {
      _clearing--;
    }
  }

  /// The App Group directory a test writes into, on any platform.
  static String? _dirForTest;

  @visibleForTesting
  static void useDirForTest(String? dir) {
    _dirForTest = dir;
    _forgotten = false;
    _clearing = 0;
    _queued = null;
    _retry?.cancel();
    _retries = 0;
  }

  /// The write under way and the friend list the next one takes: writes never
  /// overlap, so one never prunes a picture another has just written.
  static Future<void>? _writing;
  static List<String>? _queued;

  /// The rewrite for pictures not drawn yet, and how many came before it. Rust
  /// draws them meanwhile; past the last delay the next friend or profile event
  /// writes again.
  static Timer? _retry;
  static int _retries = 0;
  static const _retryDelays = [
    Duration(seconds: 3),
    Duration(seconds: 10),
    Duration(seconds: 30),
    Duration(minutes: 1),
    Duration(minutes: 3),
  ];

  @visibleForTesting
  static Duration? get retryDelay =>
      (_retry?.isActive ?? false) ? _retryDelays[_retries - 1] : null;

  /// Rewrite the shared push-hints cache now, after any write under way.
  /// iOS-only.
  static Future<void> writeNow(List<String> friendPeerIds) {
    _queued = friendPeerIds;
    return _writing ??= _drain();
  }

  static Future<void> _drain() async {
    try {
      while (true) {
        final ids = _queued;
        if (ids == null) break;
        _queued = null;
        await _write(ids);
      }
    } finally {
      _writing = null;
    }
  }

  static Future<void> _write(List<String> friendPeerIds) async {
    if (_stopped) return;
    _lastIds = friendPeerIds;
    final dir = await _appGroupDir();
    if (dir == null) return;

    // A hint makes the extension name the sender and fetch; a blocked friend's
    // wake must stay the generic banner, never "Name: Sent you a message".
    var blocked = const <String>{};
    try {
      blocked = (await storage_api.loadBlockedPeers()).toSet();
    } catch (e) {
      debugPrint('[HOLLOW-PUSHHINTS] loadBlockedPeers failed: $e');
    }

    final base = Directory('$dir/push_hints');
    if (_stopped) return;
    if (!base.existsSync()) base.createSync(recursive: true);

    // App Lock on: no name or avatar waits in the clear for the extension, and
    // the marker tells it to leave every banner generic (C-35).
    if (await _appLockOn()) {
      await _swapIn(base, {lockedMarkerKey: true});
      _prune(base, const {});
      _retryIfPending(0);
      return;
    }

    // The friend ids are MASTER ids, but a push `sender` is the relay-attested
    // DEVICE id of the sending device. The NSE does a raw `map[sender]` lookup
    // and has no resolver, so each friend's hint is additionally keyed under
    // EVERY device id resolving to that master; otherwise a device-id sender
    // misses and the banner degrades to a content-free "New message".
    final aliasesFor = <String, List<String>>{};
    try {
      for (final link in await network_api.getDeviceLinks()) {
        if (link.devicePeerId == link.masterPeerId) continue; // self-map: skip
        (aliasesFor[link.masterPeerId] ??= <String>[]).add(link.devicePeerId);
      }
    } catch (e) {
      debugPrint('[HOLLOW-PUSHHINTS] getDeviceLinks failed (master-only): $e');
    }

    final drawn = _drawnFrom(base);
    final map = <String, dynamic>{};
    final keep = <String>{}; // avatar files to retain this pass
    var pictures = 0;
    var pending = 0;

    for (final peerId in friendPeerIds) {
      if (_stopped) return;
      if (blocked.contains(peerId)) continue;
      try {
        final profile = await storage_api.getProfileLight(peerId: peerId);
        final (avatarPath, waiting, avatarOf) = await _picture(
          base,
          peerId,
          drawn[peerId],
        );
        if (_stopped) return;
        if (waiting) pending++;
        if (avatarPath != null) {
          pictures++;
          keep.add(avatarPath.split('/').last);
        }

        final entry = hintEntry(
          master: peerId,
          name: profile?.displayName,
          avatarPath: avatarPath,
          avatarOf: avatarOf,
        );
        // Keyed under the master AND every known device id of this friend,
        // so `map[sender]` in the NSE hits whichever device sent it.
        map[peerId] = entry;
        for (final deviceId in aliasesFor[peerId] ?? const <String>[]) {
          map[deviceId] = entry;
        }
      } catch (e) {
        debugPrint('[HOLLOW-PUSHHINTS] skip $peerId: $e');
      }
    }

    await _swapIn(base, map);
    _prune(base, keep);
    _retryIfPending(pending);
    try {
      network_api
          .logFromDart(
            message:
                '[HOLLOW-PUSHHINTS] wrote ${map.length} hint(s), '
                '$pictures picture(s), $pending not drawn yet',
          )
          .catchError((_) {});
    } catch (_) {}
  }

  /// The picture of [master]'s hint, keyed by the MASTER id (one per person,
  /// every alias entry points at it), whether a newer one is not drawn yet, and
  /// the digest of the avatar the file was drawn from. Only our PNG is ever
  /// there: the NSE hands it to ImageIO. Unchanged since [drawnFrom] keeps the
  /// file without a draw; not drawn yet (or unknown) keeps the last one; none,
  /// refused or undecodable removes it.
  static Future<(String?, bool, String?)> _picture(
    Directory base,
    String master,
    String? drawnFrom,
  ) async {
    final file = File('${base.path}/$master$_pictureExt');
    final had = file.existsSync() ? drawnFrom : null;
    storage_api.NotificationAvatar? answer;
    try {
      answer = await storage_api.getNotificationAvatar(
        peerId: master,
        drawnFrom: had,
      );
      if (_stopped) return (null, false, null);
      if (answer.unchanged && file.existsSync()) return (file.path, false, had);
      final icon = answer.icon;
      if (icon != null && icon.isNotEmpty) {
        // Renamed into place: the extension never reads a half-written file.
        final tmp = File('${file.path}.tmp');
        await tmp.writeAsBytes(icon, flush: true);
        if (_stopped) {
          tmp.deleteSync();
          return (null, false, null);
        }
        await tmp.rename(file.path);
        return (file.path, false, answer.digest);
      }
    } catch (e) {
      debugPrint('[HOLLOW-PUSHHINTS] picture of $master: $e');
    }
    final waiting = answer == null || answer.pending || answer.unchanged;
    final kept = waiting && file.existsSync();
    return (kept ? file.path : null, waiting, kept ? had : null);
  }

  /// The digest each master's picture was drawn from, as the last pass wrote it.
  static Map<String, String> _drawnFrom(Directory base) {
    try {
      final old = jsonDecode(
        File('${base.path}/hints.json').readAsStringSync(),
      );
      if (old is! Map) return const {};
      return {
        for (final e in old.entries)
          if (e.value is Map &&
              e.value['master'] == e.key &&
              e.value['avatar_of'] is String)
            e.key as String: e.value['avatar_of'] as String,
      };
    } catch (_) {
      return const {};
    }
  }

  /// Every hint picture is our PNG under this name. `.img` files are older
  /// builds', which could hold the peer's own bytes, and are always removed.
  static const _pictureExt = '.png';

  static void _retryIfPending(int pending) {
    _retry?.cancel();
    if (pending == 0 || _stopped) {
      _retries = 0;
      return;
    }
    if (_retries >= _retryDelays.length) return;
    _retry = Timer(_retryDelays[_retries++], () {
      writeNow(_lastIds).catchError((e) {
        debugPrint('[HOLLOW-PUSHHINTS] retry failed: $e');
      });
    });
  }

  /// One friend's hint. Every friend gets one, named or not: without an entry
  /// the extension neither names the sender nor fetches the text.
  /// `master` threads the NSE's banners per person, as Dart's are.
  @visibleForTesting
  static Map<String, dynamic> hintEntry({
    required String master,
    String? name,
    String? avatarPath,
    String? avatarOf,
  }) => {
    'name': (name == null || name.isEmpty) ? shortPeerLabel(master) : name,
    'avatar': ?avatarPath,
    'avatar_of': ?avatarOf,
    'master': master,
  };

  /// The key `NotificationService.swift` reads: present, it shows only the
  /// generic banner and fetches nothing.
  static const lockedMarkerKey = '~locked';

  static Future<bool> _appLockOn() async {
    try {
      return (await identity_api.getIdentityProtectionStatus()).hasPassword;
    } catch (_) {
      return true;
    }
  }

  /// Atomic swap so the extension never reads a half-written file.
  static Future<void> _swapIn(Directory base, Map<String, dynamic> map) async {
    if (_stopped) return;
    try {
      final tmp = File('${base.path}/hints.json.tmp');
      await tmp.writeAsString(jsonEncode(map), flush: true);
      await tmp.rename('${base.path}/hints.json');
    } catch (e) {
      debugPrint('[HOLLOW-PUSHHINTS] hints.json write failed: $e');
    }
  }

  /// Drops the pictures this pass does not keep, every older build's `.img`, and
  /// any write a kill cut short.
  static void _prune(Directory base, Set<String> keep) {
    try {
      for (final entity in base.listSync()) {
        if (entity is! File) continue;
        final name = entity.uri.pathSegments.last;
        final stale =
            name.endsWith('.img') ||
            name.endsWith('$_pictureExt.tmp') ||
            (name.endsWith(_pictureExt) && !keep.contains(name));
        if (stale) entity.deleteSync();
      }
    } catch (_) {}
  }
}
