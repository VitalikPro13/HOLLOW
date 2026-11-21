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

/// Accumulated sync progress for a server.
class SyncProgress {
  final int receivedCount;
  final int totalCount;

  /// Channels whose older history (pages below what the device holds) is
  /// arriving, until the server's next sync completion.
  final Set<String> olderChannels;
  const SyncProgress(
      {this.receivedCount = 0,
      this.totalCount = 0,
      this.olderChannels = const {}});
}

/// Per-server sync progress accumulator.
class SyncProgressNotifier extends Notifier<Map<String, SyncProgress>> {
  @override
  Map<String, SyncProgress> build() => {};

  /// [olderChannel] names a page of older history: it never counts toward the
  /// catch-up's "of N", it only marks the channel as loading older messages.
  void updateProgress(String serverId, int received, int total,
      {String? olderChannel}) {
    final current = state[serverId] ?? const SyncProgress();
    state = {
      ...state,
      serverId: olderChannel == null
          ? SyncProgress(
              receivedCount: current.receivedCount + received,
              totalCount: current.totalCount + total,
              olderChannels: current.olderChannels,
            )
          : SyncProgress(
              receivedCount: current.receivedCount,
              totalCount: current.totalCount,
              olderChannels: {...current.olderChannels, olderChannel},
            ),
    };
  }

  /// Whether older history of [channelId] is arriving.
  bool loadingOlder(String serverId, String channelId) =>
      state[serverId]?.olderChannels.contains(channelId) ?? false;

  void clearServer(String serverId) {
    state = Map.of(state)..remove(serverId);
  }
}

final syncProgressProvider =
    NotifierProvider<SyncProgressNotifier, Map<String, SyncProgress>>(
        SyncProgressNotifier.new);
