import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

/// Tracks which peer IDs are currently syncing, per-server.
class SyncingPeersNotifier extends Notifier<Map<String, Set<String>>> {
  @override
  Map<String, Set<String>> build() => {};

  void addPeer(String serverId, String peerId) {
    final current = state[serverId] ?? {};
    state = {...state, serverId: {...current, peerId}};
  }

  void clearServer(String serverId) {
    state = Map.of(state)..remove(serverId);
  }
}

final syncingPeersProvider =
    NotifierProvider<SyncingPeersNotifier, Map<String, Set<String>>>(
        SyncingPeersNotifier.new);

/// Is a specific peer currently syncing (across any server)?
final isPeerSyncingProvider = Provider.family<bool, String>((ref, peerId) {
  final syncingPeers = ref.watch(syncingPeersProvider);
  return syncingPeers.values.any((peers) => peers.contains(peerId));
});

/// One channel's newest-first fill, as the node counts it: rows this device took
/// in so far ([loaded]) and how far back the fill has come ([reached], 0 to 1;
/// null when the node knows no lowest point).
class OlderProgress {
  final int loaded;
  final double? reached;
  final DateTime at;
  const OlderProgress(
      {required this.loaded, required this.reached, required this.at});
}

/// Accumulated sync progress for a server.
class SyncProgress {
  final int receivedCount;
  final int totalCount;

  /// Channels whose older history (pages below what the device holds) is
  /// arriving, until the node says that fill ended.
  final Map<String, OlderProgress> older;
  const SyncProgress(
      {this.receivedCount = 0, this.totalCount = 0, this.older = const {}});
}

/// Per-server sync progress accumulator.
class SyncProgressNotifier extends Notifier<Map<String, SyncProgress>> {
  /// A line nothing of its server touched for this long goes, on a timer as
  /// well as at the next event (a restarted node never ends its lines); the
  /// node ends a stalled fill after 15 s itself.
  static const staleOlder = Duration(seconds: 30);

  /// The clock lines are aged by; tests move it.
  @visibleForTesting
  static DateTime Function() now = DateTime.now;

  Timer? _prune;

  @override
  Map<String, SyncProgress> build() {
    ref.onDispose(() => _prune?.cancel());
    return {};
  }

  /// [olderChannel] names a newest-first fill's line: [received] is its rows
  /// so far, never added to the catch-up's "of N"; [done] ends the line.
  void updateProgress(String serverId, int received, int total,
      {String? olderChannel, double? reached, bool done = false}) {
    _pruneStale();
    final current = state[serverId] ?? const SyncProgress();
    if (olderChannel == null) {
      state = {
        ...state,
        serverId: SyncProgress(
          receivedCount: current.receivedCount + received,
          totalCount: current.totalCount + total,
          older: current.older,
        ),
      };
      return;
    }
    // The node fills a server's channels in turn and keeps every line while
    // any page of the server lands, so one channel's event ages them all.
    final at = now();
    final older = {
      for (final MapEntry(key: cid, value: p) in current.older.entries)
        cid: OlderProgress(loaded: p.loaded, reached: p.reached, at: at)
    };
    if (done) {
      older.remove(olderChannel);
    } else {
      older[olderChannel] =
          OlderProgress(loaded: received, reached: reached, at: at);
    }
    state = {
      ...state,
      serverId: SyncProgress(
        receivedCount: current.receivedCount,
        totalCount: current.totalCount,
        older: older,
      ),
    };
    _armPrune();
  }

  void _pruneStale() {
    final cutoff = now().subtract(staleOlder);
    var changed = false;
    final next = <String, SyncProgress>{};
    for (final MapEntry(key: sid, value: p) in state.entries) {
      final kept = {
        for (final e in p.older.entries)
          if (e.value.at.isAfter(cutoff)) e.key: e.value
      };
      changed |= kept.length != p.older.length;
      next[sid] = SyncProgress(
          receivedCount: p.receivedCount,
          totalCount: p.totalCount,
          older: kept);
    }
    if (changed) state = next;
  }

  /// Wakes when the oldest line would go stale, while any line is shown.
  void _armPrune() {
    _prune?.cancel();
    _prune = null;
    DateTime? oldest;
    for (final p in state.values) {
      for (final line in p.older.values) {
        if (oldest == null || line.at.isBefore(oldest)) oldest = line.at;
      }
    }
    if (oldest == null) return;
    final due = oldest.add(staleOlder).difference(now());
    _prune = Timer(
        due.isNegative ? Duration.zero : due + const Duration(milliseconds: 1),
        () {
      _pruneStale();
      _armPrune();
    });
  }

  /// A batch of the server's pages completed: the catch-up's count starts
  /// over, older-history lines stay until the node ends them (their pages
  /// complete in batches while the fill goes on).
  void completed(String serverId) {
    _pruneStale();
    final older = state[serverId]?.older ?? const {};
    state = older.isEmpty
        ? (Map.of(state)..remove(serverId))
        : {...state, serverId: SyncProgress(older: older)};
  }

  void clearServer(String serverId) {
    state = Map.of(state)..remove(serverId);
  }
}

final syncProgressProvider =
    NotifierProvider<SyncProgressNotifier, Map<String, SyncProgress>>(
        SyncProgressNotifier.new);
