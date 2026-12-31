import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/history_statement.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_peek_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/unsent_files_provider.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/core/services/relay_triggers.dart'
    show holdingStorageTask;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;

/// Live storage-usage breakdown for the Storage Manager UI (Settings → Storage).
///
/// Settings warms it on open ([warmStorageBreakdown]) and it outlives its last
/// listener for a minute, so the Storage tab paints its figures on the first
/// frame instead of a spinner. The action methods below invalidate it after
/// any clear or evict.
final storageBreakdownProvider =
    FutureProvider.autoDispose<storage_api.StorageBreakdown>((ref) async {
  final link = ref.keepAlive();
  final timer = Timer(const Duration(minutes: 1), link.close);
  ref.onDispose(timer.cancel);
  return storage_api.getStorageBreakdown();
});

/// Starts reading the breakdown before the Storage tab is on screen.
void warmStorageBreakdown(ProviderContainer container) =>
    container.read(storageBreakdownProvider.future).ignore();

/// What one backup file and one device link hold of the files this device keeps
/// for its servers. Rust leaves them out past these (`BACKUP_VAULT_LIMIT`,
/// `LINK_VAULT_LIMIT`), so the dialogs say it before the person goes ahead.
const int kBackupVaultLimitMb = 512;
const int kLinkVaultLimitMb = 256;

/// The size of those files when it is past [limitMb] and they stay out; null
/// when they fit, and while the size is unknown, when Rust decides alone.
int? keptFilesPast(storage_api.StorageBreakdown? usage, int limitMb) {
  final held = usage?.vaultShardBytes.toInt() ?? 0;
  return held > limitMb * 1024 * 1024 ? held : null;
}

/// Progress of the one-time sweep that encrypts files left in the clear by an
/// older version.
///
/// Polls only while the sweep is running, and only while the Storage Manager is
/// on screen; the last value is a settled state that cannot change again this
/// launch.
final atRestStatusProvider = StreamProvider.autoDispose<AtRestStatus>((ref) {
  const interval = Duration(seconds: 2);
  final controller = StreamController<AtRestStatus>();
  Timer? timer;

  Future<void> tick() async {
    try {
      final status = await AtRest.status();
      if (controller.isClosed) return;
      controller.add(status);
      if (!status.running) {
        timer?.cancel();
        await controller.close();
      }
    } catch (_) {
      timer?.cancel();
      if (!controller.isClosed) await controller.close();
    }
  }

  tick();
  timer = Timer.periodic(interval, (_) => tick());
  ref.onDispose(() {
    timer?.cancel();
    if (!controller.isClosed) controller.close();
  });
  return controller.stream;
});

/// Where this device's history of a channel begins (server, channel), `null`
/// when it knows of no gap at the start: after a clear or a late join it lacks
/// the start, which other members still hold.
final channelHistoryCoverageProvider =
    FutureProvider.autoDispose.family<HistoryStatement?, (String, String)>(
  (ref, key) async {
    final c = await storage_api.channelHistoryCoverage(
        serverId: key.$1, channelId: key.$2);
    return c == null
        ? null
        : HistoryStatement.fromWire(c.historyFrom?.toInt(), c.historyReason);
  },
);

/// This device's last check of a channel (server, channel) against another
/// member's copy, for the Archive's line; `null` with none.
final channelHistoryCheckProvider =
    FutureProvider.autoDispose.family<HistoryCheck?, (String, String)>(
  (ref, key) async {
    final c = await storage_api.channelHistoryCheck(
        serverId: key.$1, channelId: key.$2);
    return c == null ? null : HistoryCheck.fromWire(c.from.toInt(), c.at.toInt());
  },
);

/// This device's history window in days, `null` = keep everything.
final historyWindowProvider =
    AsyncNotifierProvider<HistoryWindowNotifier, int?>(HistoryWindowNotifier.new);

class HistoryWindowNotifier extends AsyncNotifier<int?> {
  @override
  Future<int?> build() => storage_api.historyWindow();

  /// Saves at once; a narrower window prunes in the background. Throws on a
  /// failure so the caller can say so.
  Future<storage_api.HistoryWindowChange> set(int? days) async {
    final change = await storage_api.setHistoryWindow(days: days);
    state = AsyncData(days);
    ref.read(channelPeekProvider.notifier).dropAll();
    ref.invalidate(channelHistoryCoverageProvider);
    ref.invalidate(channelHistoryCheckProvider);
    return change;
  }
}

/// Actions for the Storage Manager: clear cached file bytes, enforce the files
/// cap, and clear/evict the vault cache. Each refreshes the breakdown. The
/// FFIs keep the signed FileHeader rows, so only the heavy bytes go.
final storageActionsProvider = Provider<StorageActions>((ref) {
  return StorageActions(ref);
});

class StorageActions {
  StorageActions(this._ref);
  final Ref _ref;

  void _refresh() => _ref.invalidate(storageBreakdownProvider);

  /// Delete ALL downloaded file bytes (keep headers). Returns bytes freed.
  Future<int> clearAllFileBytes() async {
    try {
      final freed = await storage_api.clearAllFileBytes();
      return freed.toInt();
    } catch (e) {
      debugPrint('[HOLLOW-STORAGE] clearAllFileBytes failed: $e');
      return 0;
    } finally {
      _refresh();
    }
  }

  /// Downloaded files a clear left in place because our storage node still
  /// needs them (one conversation, or everywhere). 0 when it cannot tell.
  int keptForNode({String? contextType, String? contextId}) {
    try {
      return node_api.storageNodeKeptFiles(
          contextType: contextType, contextId: contextId);
    } catch (_) {
      return 0;
    }
  }

  /// Delete file bytes for a single conversation/server. Returns bytes freed.
  Future<int> clearContext(String contextType, String contextId) async {
    try {
      final freed = await storage_api.clearFileBytesForContext(
        contextType: contextType,
        contextId: contextId,
      );
      return freed.toInt();
    } catch (e) {
      debugPrint('[HOLLOW-STORAGE] clearContext($contextType,$contextId) failed: $e');
      return 0;
    } finally {
      _refresh();
    }
  }

  /// Clear the entire vault cache (pure cache). Returns bytes freed.
  Future<int> clearVaultCache() async {
    try {
      final freed = await storage_api.clearVaultCache();
      return freed.toInt();
    } catch (e) {
      debugPrint('[HOLLOW-STORAGE] clearVaultCache failed: $e');
      return 0;
    } finally {
      _refresh();
    }
  }

  List<String> _clearedServers(String? serverId) => serverId == null
      ? _ref.read(serverListProvider).keys.toList()
      : [serverId];

  /// Clear one server's messages ([serverId]) or every server's from this
  /// device (DMs stay). Throws on a failure so the confirm shows it; open
  /// channels reload from the cleared database.
  Future<storage_api.ClearedMessages> clearServerMessages({
    String? serverId,
  }) async {
    try {
      final cleared = await holdingStorageTask(
        () => storage_api.clearServerMessages(serverId: serverId),
      );
      for (final id in _clearedServers(serverId)) {
        _ref
            .read(unsentFilesProvider.notifier)
            .dropServer(id)
            .catchError((_) {});
      }
      return cleared;
    } finally {
      _refresh();
      _ref.invalidate(channelHistoryCoverageProvider);
      _ref.invalidate(channelHistoryCheckProvider);
      final chats = _ref.read(channelChatProvider.notifier);
      final peeks = _ref.read(channelPeekProvider.notifier);
      for (final id in _clearedServers(serverId)) {
        chats.clearServerCache(id);
        peeks.dropServer(id);
      }
    }
  }

  /// Delete cached asset blobs (emotes/stickers/GIFs) not referenced by a
  /// personal set or a server's CRDT state. Returns bytes freed.
  Future<int> clearUnreferencedAssets() async {
    try {
      final freed = await storage_api.clearUnreferencedAssetBlobs();
      return freed.toInt();
    } catch (e) {
      debugPrint('[HOLLOW-STORAGE] clearUnreferencedAssets failed: $e');
      return 0;
    } finally {
      _refresh();
    }
  }
}

/// Format a byte count as a human-readable size (e.g. "1.4 GB", "320 MB").
String formatBytes(int bytes) {
  if (bytes <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  var size = bytes.toDouble();
  var unit = 0;
  while (size >= 1024 && unit < units.length - 1) {
    size /= 1024;
    unit++;
  }
  final fixed = (unit == 0 || size >= 100) ? 0 : 1;
  return '${size.toStringAsFixed(fixed)} ${units[unit]}';
}
