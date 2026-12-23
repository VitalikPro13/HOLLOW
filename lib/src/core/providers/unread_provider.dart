import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/unread_marker_provider.dart';

/// Tracks unread message state per channel and per DM.
///
/// "Seen" = the channel/DM was selected while the app was focused, stored in
/// app_settings under `seen:ch:{serverId}:{channelId}` / `seen:dm:{peerId}`.
/// The count compares that pointer with the latest in-memory message id.
class UnreadNotifier extends Notifier<UnreadState> {
  /// Per-conversation debounce for the sibling read-marker push (#80): reading
  /// at the bottom of a busy channel moves the pointer once per message.
  final Map<String, Timer> _markerPush = {};

  @override
  UnreadState build() {
    // A blocked person's conversation leaves the screen, and its badge with
    // it, on every device of ours the block reaches.
    ref.listen<Set<String>>(blockedUsersProvider,
        (prev, next) => _clearNewlyBlocked(prev ?? const {}, next));
    return const UnreadState();
  }

  void _clearNewlyBlocked(Set<String> prev, Set<String> next) {
    final links = ref.read(deviceLinkProvider);
    for (final peerId in state.dmUnreadCounts.keys.toList()) {
      final master = links.identityOf(peerId);
      if (next.contains(master) && !prev.contains(master)) {
        unawaited(markDmSeenLatest(peerId).catchError((Object _) => false));
      }
    }
  }

  void _pushReadMarker(String key, String messageId) {
    _markerPush.remove(key)?.cancel();
    _markerPush[key] = Timer(const Duration(milliseconds: 400), () {
      _markerPush.remove(key);
      network_api
          .syncReadMarker(key: key, messageId: messageId)
          .catchError((_) {});
    });
  }

  /// Adopts sibling read pointers (#80) and returns the ones that moved, so the
  /// caller can retire their notification surfaces. Never pushed back: the
  /// sender already holds them.
  Future<List<storage_api.AppliedReadMarker>> applyRemoteReadMarkers(
      List<network_api.ReadMarkerEntry> markers) async {
    final List<storage_api.AppliedReadMarker> applied;
    try {
      applied = await storage_api.applyRemoteReadMarkers(markers: [
        for (final m in markers)
          storage_api.RemoteReadMarker(key: m.key, ts: m.ts),
      ]);
    } catch (_) {
      return const [];
    }
    if (applied.isEmpty) return applied;
    final dmSeen = Map<String, String>.from(state.dmLastSeen);
    final dmCounts = Map<String, int>.from(state.dmUnreadCounts);
    final chSeen = Map<String, String>.from(state.channelLastSeen);
    final chCounts = Map<String, int>.from(state.channelUnreadCounts);
    final chMentions = Map<String, int>.from(state.channelMentionCounts);
    final dmPeers = <String>[];
    final channels = <String, List<String>>{};
    for (final m in applied) {
      // An empty id means only the sibling's timestamp moved (its row is not
      // here yet): the pointer stays, the recount below floors on the mark.
      if (m.key.startsWith('dm:')) {
        final peer = m.key.substring(3);
        if (m.messageId.isNotEmpty) dmSeen[peer] = m.messageId;
        dmCounts.remove(peer);
        dmPeers.add(peer);
      } else if (m.key.startsWith('ch:')) {
        final rest = m.key.substring(3);
        final i = rest.indexOf(':');
        if (i <= 0) continue;
        if (m.messageId.isNotEmpty) chSeen[rest] = m.messageId;
        chCounts.remove(rest);
        chMentions.remove(rest);
        channels
            .putIfAbsent(rest.substring(0, i), () => [])
            .add(rest.substring(i + 1));
      }
    }
    state = state.copyWith(
      dmLastSeen: dmSeen,
      dmUnreadCounts: dmCounts,
      channelLastSeen: chSeen,
      channelUnreadCounts: chCounts,
      channelMentionCounts: chMentions,
    );
    // The sibling may have read less than this device holds: recount from the
    // DB, whose count carries the new pointer.
    for (final peer in dmPeers) {
      await recomputeDmUnread(peer);
    }
    for (final e in channels.entries) {
      await recomputeServerUnread(e.key, e.value);
    }
    return applied;
  }

  /// Load last-seen state from DB on startup and compute actual unread counts,
  /// respecting notification settings (All/Mentions/Nothing).
  ///
  /// The seen-pointers come from ONE batched `seen:` prefix read, not a serial
  /// `loadSetting` per channel and per DM.
  Future<void> loadAll(
      Map<String, List<String>> serverChannels,
      List<String> dmPeerIds) async {
    final channelSeen = <String, String>{};
    final dmSeen = <String, String>{};
    final channelCounts = <String, int>{};
    final channelMentions = <String, int>{};
    final dmCounts = <String, int>{};
    final notifSettings = ref.read(notificationSettingsProvider.notifier);

    final storedSeen = <String, String>{};
    try {
      for (final e
          in await storage_api.loadSettingsWithPrefix(prefix: 'seen:')) {
        storedSeen[e.key] = e.value;
      }
    } catch (_) {
      // Store not open / transient FFI error — fall through with defaults.
    }

    for (final entry in serverChannels.entries) {
      final serverId = entry.key;
      if (ref.read(ageGateProvider).hidden.contains(serverId)) continue;
      final counted = <String, NotificationLevel>{};
      for (final cid in entry.value) {
        final level = notifSettings.effectiveUnreadLevel(serverId, cid);
        if (level == NotificationLevel.nothing) continue;
        counted[cid] = level;
        final val = storedSeen['seen:ch:$serverId:$cid'];
        if (val != null) channelSeen['$serverId:$cid'] = val;
      }
      try {
        final results = await _countFromDb(
            serverId, counted.keys, (cid) => channelSeen['$serverId:$cid']);
        results.forEach((cid, result) {
          final count = counted[cid] == NotificationLevel.mentions
              ? result.mentions
              : result.total;
          if (count > 0) channelCounts['$serverId:$cid'] = count;
          if (result.mentions > 0) {
            channelMentions['$serverId:$cid'] = result.mentions;
          }
        });
      } catch (_) {}
    }

    for (final peerId in dmPeerIds) {
      final val = storedSeen['seen:dm:$peerId'];
      try {
        final int count;
        if (val != null) {
          dmSeen[peerId] = val;
          count = await storage_api.countUnreadDm(
            peerId: peerId,
            lastSeenMessageId: val,
          );
        } else {
          // Never opened — count all messages from peer.
          count = await storage_api.countAllUnreadDm(peerId: peerId);
        }
        if (count > 0) dmCounts[peerId] = count;
      } catch (_) {}
    }

    state = UnreadState(
      channelLastSeen: channelSeen,
      dmLastSeen: dmSeen,
      channelUnreadCounts: channelCounts,
      dmUnreadCounts: dmCounts,
      channelMentionCounts: channelMentions,
    );
  }

  /// Unread and mention counts of [channelIds] from the DB. Rust judges the
  /// mentions, by the rule the notifications follow.
  Future<Map<String, storage_api.UnreadMentionCount>> _countFromDb(
      String serverId,
      Iterable<String> channelIds,
      String? Function(String channelId) lastSeen) async {
    final ids = channelIds.toList();
    if (ids.isEmpty) return const {};
    final counts = await storage_api.countUnreadChannelsWithMentions(
      serverId: serverId,
      localMaster: ref.read(identityProvider).peerId ?? '',
      channels: [
        for (final cid in ids)
          storage_api.ChannelSeen(
              channelId: cid, lastSeenMessageId: lastSeen(cid)),
      ],
    );
    return Map.fromIterables(ids, counts);
  }

  /// Recompute unread counts from DB for all channels of a server.
  /// Respects notification settings (All/Mentions/Nothing).
  Future<void> recomputeServerUnread(
      String serverId, List<String> channelIds) async {
    if (ref.read(ageGateProvider).hidden.contains(serverId)) return;
    final updatedCounts = Map<String, int>.from(state.channelUnreadCounts);
    final updatedMentions = Map<String, int>.from(state.channelMentionCounts);
    final notifSettings = ref.read(notificationSettingsProvider.notifier);
    final counted = <String, NotificationLevel>{};
    for (final cid in channelIds) {
      final level = notifSettings.effectiveUnreadLevel(serverId, cid);
      if (level == NotificationLevel.nothing) {
        updatedCounts.remove('$serverId:$cid');
        updatedMentions.remove('$serverId:$cid');
      } else {
        counted[cid] = level;
      }
    }

    try {
      final results = await _countFromDb(serverId, counted.keys,
          (cid) => state.channelLastSeen['$serverId:$cid']);
      results.forEach((cid, result) {
        final key = '$serverId:$cid';
        final level = counted[cid];
        final dbCount = level == NotificationLevel.mentions
            ? result.mentions
            : result.total;
        // Keep the higher of DB vs in-memory: in-memory may include hint-based
        // increments for channels whose messages haven't synced yet. Message-ID
        // dedup prevents double-counting.
        final existingCount = updatedCounts[key] ?? 0;
        final existingMentions = updatedMentions[key] ?? 0;
        final finalCount = dbCount > existingCount ? dbCount : existingCount;
        final finalMentions = result.mentions > existingMentions ? result.mentions : existingMentions;
        debugPrint('[HOLLOW-UNREAD] recompute $key: level=$level db=$dbCount existing=$existingCount → $finalCount');
        if (finalCount > 0) {
          updatedCounts[key] = finalCount;
        } else {
          updatedCounts.remove(key);
        }
        if (finalMentions > 0) {
          updatedMentions[key] = finalMentions;
        } else {
          updatedMentions.remove(key);
        }
      });
    } catch (e) {
      debugPrint('[HOLLOW-UNREAD] recompute error for $serverId: $e');
    }
    debugPrint('[HOLLOW-UNREAD] recompute done for $serverId: counts=$updatedCounts');
    state = state.copyWith(
      channelUnreadCounts: updatedCounts,
      channelMentionCounts: updatedMentions,
    );
  }

  /// Recompute unread count for a single DM peer from DB.
  /// Called after DM sync completes.
  Future<void> recomputeDmUnread(String peerId) async {
    final updatedCounts = Map<String, int>.from(state.dmUnreadCounts);
    try {
      final lastSeen = state.dmLastSeen[peerId];
      final int count;
      if (lastSeen != null) {
        count = await storage_api.countUnreadDm(
          peerId: peerId,
          lastSeenMessageId: lastSeen,
        );
      } else {
        count = await storage_api.countAllUnreadDm(peerId: peerId);
      }
      if (count > 0) {
        updatedCounts[peerId] = count;
      } else {
        updatedCounts.remove(peerId);
      }
    } catch (_) {}
    state = state.copyWith(dmUnreadCounts: updatedCounts);
  }

  /// Mark a channel as seen (user is viewing it).
  Future<void> markChannelSeen(
      String serverId, String channelId, String? latestMessageId) async {
    if (latestMessageId == null) return;
    final key = '$serverId:$channelId';
    // Record where this visit STARTED before the pointer moves, so the chat can
    // draw a "new messages" line where reading left off (issue #54).
    ref.read(unreadMarkerProvider.notifier).noteSeen(
        channelMarkerKey(serverId, channelId), state.channelLastSeen[key]);
    // No-op guard: already seen up to this message and nothing pending —
    // skip the map clones, state replacement, and FFI settings write.
    if (state.channelLastSeen[key] == latestMessageId &&
        !state.channelUnreadCounts.containsKey(key) &&
        !state.channelMentionCounts.containsKey(key)) {
      return;
    }

    final updatedSeen =
        Map<String, String>.from(state.channelLastSeen);
    updatedSeen[key] = latestMessageId;

    final updatedCounts =
        Map<String, int>.from(state.channelUnreadCounts);
    updatedCounts.remove(key);
    final updatedMentions =
        Map<String, int>.from(state.channelMentionCounts);
    updatedMentions.remove(key);

    state = state.copyWith(
      channelLastSeen: updatedSeen,
      channelUnreadCounts: updatedCounts,
      channelMentionCounts: updatedMentions,
    );

    await storage_api.saveSetting(
      key: 'seen:ch:$serverId:$channelId',
      value: latestMessageId,
    );
    _pushReadMarker('ch:$serverId:$channelId', latestMessageId);
  }

  /// Marks a channel read up to [shownId], its newest post in memory, or the
  /// newest one stored when it was never opened here ([markDmSeenLatest]'s twin).
  ///
  /// A channel with neither a post in memory nor a count is left alone: a mark
  /// travels to the person's other devices, one per channel.
  Future<void> markChannelSeenLatest(
      String serverId, String channelId, String? shownId) async {
    final key = '$serverId:$channelId';
    var latest = shownId;
    var landed = 0, landedMentions = 0;
    if (latest == null) {
      final count = state.channelUnreadCounts[key] ?? 0;
      final mentions = state.channelMentionCounts[key] ?? 0;
      if (!state.channelUnreadCounts.containsKey(key) &&
          !state.channelMentionCounts.containsKey(key)) {
        return;
      }
      final rows = await storage_api.loadChannelMessages(
          serverId: serverId, channelId: channelId, limit: 1);
      latest = rows.lastOrNull?.messageId ?? state.channelLatestId[key];
      // A post that came in during the read is past the mark and stays counted.
      if (latest != state.channelLatestId[key]) {
        landed = (state.channelUnreadCounts[key] ?? 0) - count;
        landedMentions = (state.channelMentionCounts[key] ?? 0) - mentions;
      }
    }
    if (latest != null) {
      final marked = markChannelSeen(serverId, channelId, latest);
      if (landed > 0 || landedMentions > 0) {
        state = state.copyWith(
          channelUnreadCounts: {
            ...state.channelUnreadCounts,
            if (landed > 0) key: landed,
          },
          channelMentionCounts: {
            ...state.channelMentionCounts,
            if (landedMentions > 0) key: landedMentions,
          },
        );
      }
      return marked;
    }
    // A count that outlived its posts: no mark to move, so only the count goes.
    state = state.copyWith(
      channelUnreadCounts: {...state.channelUnreadCounts}..remove(key),
      channelMentionCounts: {...state.channelMentionCounts}..remove(key),
    );
  }

  /// The channels of [serverId] that carry a count.
  Set<String> countedChannels(String serverId) => {
        for (final key in [
          ...state.channelUnreadCounts.keys,
          ...state.channelMentionCounts.keys,
        ])
          if (key.startsWith('$serverId:')) key.substring(serverId.length + 1),
      };

  /// Mark a DM as seen.
  Future<void> markDmSeen(String peerId, String? latestMessageId) async {
    if (latestMessageId == null) return;
    // See markChannelSeen: the entry pointer is captured before it moves.
    ref.read(unreadMarkerProvider.notifier)
        .noteSeen(dmMarkerKey(peerId), state.dmLastSeen[peerId]);
    // No-op guard: already seen up to this message and no pending unread —
    // skip the map clones, state replacement, and FFI settings write.
    if (state.dmLastSeen[peerId] == latestMessageId &&
        !state.dmUnreadCounts.containsKey(peerId)) {
      return;
    }

    final updatedSeen = Map<String, String>.from(state.dmLastSeen);
    updatedSeen[peerId] = latestMessageId;

    final updatedCounts = Map<String, int>.from(state.dmUnreadCounts);
    updatedCounts.remove(peerId);

    state = state.copyWith(
      dmLastSeen: updatedSeen,
      dmUnreadCounts: updatedCounts,
    );

    await storage_api.saveSetting(
      key: 'seen:dm:$peerId',
      value: latestMessageId,
    );
    _pushReadMarker('dm:$peerId', latestMessageId);
  }

  /// Marks the DM with [peerId] read up to its newest message.
  ///
  /// A caller that already holds the newest message should use [markDmSeen]; this
  /// is for surfaces that only know the peer. The newest id comes from the live
  /// map first and the DB only when absent, because a conversation never opened
  /// this session has no live entry. Returns true when the badge is now clear.
  Future<bool> markDmSeenLatest(String peerId) async {
    var latest = state.dmLatestId[peerId];
    if (latest == null) {
      try {
        final rows = await storage_api.loadMessages(peerId: peerId, limit: 1);
        latest = rows.isNotEmpty ? rows.first.messageId : null;
      } catch (_) {}
    }
    if (latest != null) {
      await markDmSeen(peerId, latest);
      return true;
    }
    // A count with no message behind it: the conversation is gone but the badge
    // outlived it. There is no watermark to move, so drop the count.
    if (!state.dmUnreadCounts.containsKey(peerId)) return true;
    final counts = Map<String, int>.from(state.dmUnreadCounts);
    counts.remove(peerId);
    state = state.copyWith(dmUnreadCounts: counts);
    return true;
  }

  /// Clears the unread badge on every DM that carries one. Returns how many
  /// conversations were cleared, so the caller can say so.
  Future<int> markAllDmsSeen() async {
    final peerIds = state.dmUnreadCounts.keys.toList();
    for (final peerId in peerIds) {
      await markDmSeenLatest(peerId);
    }
    return peerIds.length;
  }

  /// Called when a new live channel message arrives.
  /// Increments unread count if the channel is not currently viewed.
  /// Forget the counts of servers this device now hides, so no badge or total
  /// carries them.
  void dropServers(Set<String> serverIds) {
    if (serverIds.isEmpty) return;
    bool kept(String key) => !serverIds.contains(key.split(':').first);
    state = state.copyWith(
      channelUnreadCounts: {
        for (final e in state.channelUnreadCounts.entries)
          if (kept(e.key)) e.key: e.value,
      },
      channelMentionCounts: {
        for (final e in state.channelMentionCounts.entries)
          if (kept(e.key)) e.key: e.value,
      },
    );
  }

  void onChannelMessage(String serverId, String channelId,
      String messageId, bool isCurrentlyViewing,
      {bool isMention = false}) {
    if (ref.read(ageGateProvider).hidden.contains(serverId)) return;
    if (isCurrentlyViewing) {
      markChannelSeen(serverId, channelId, messageId);
      return;
    }

    final key = '$serverId:$channelId';
    final updatedCounts =
        Map<String, int>.from(state.channelUnreadCounts);
    updatedCounts[key] = (updatedCounts[key] ?? 0) + 1;

    final updatedLatest =
        Map<String, String>.from(state.channelLatestId);
    updatedLatest[key] = messageId;

    Map<String, int>? updatedMentions;
    if (isMention) {
      updatedMentions = Map<String, int>.from(state.channelMentionCounts);
      updatedMentions[key] = (updatedMentions[key] ?? 0) + 1;
    }

    state = state.copyWith(
      channelUnreadCounts: updatedCounts,
      channelLatestId: updatedLatest,
      channelMentionCounts: updatedMentions,
    );
  }

  /// Called when a new live DM arrives.
  void onDmMessage(
      String peerId, String messageId, bool isCurrentlyViewing) {
    if (isCurrentlyViewing) {
      markDmSeen(peerId, messageId);
      return;
    }

    final updatedCounts = Map<String, int>.from(state.dmUnreadCounts);
    updatedCounts[peerId] = (updatedCounts[peerId] ?? 0) + 1;

    final updatedLatest = Map<String, String>.from(state.dmLatestId);
    updatedLatest[peerId] = messageId;

    state = state.copyWith(
      dmUnreadCounts: updatedCounts,
      dmLatestId: updatedLatest,
    );
  }

  /// Get unread count for a channel.
  int channelUnreadCount(String serverId, String channelId) {
    return state.channelUnreadCounts['$serverId:$channelId'] ?? 0;
  }

  /// Get total unread count for a server (sum of all channels).
  int serverUnreadCount(String serverId) {
    int total = 0;
    for (final entry in state.channelUnreadCounts.entries) {
      if (entry.key.startsWith('$serverId:')) {
        total += entry.value;
      }
    }
    return total;
  }

  /// Whether a channel has unread messages.
  bool isChannelUnread(String serverId, String channelId) {
    return channelUnreadCount(serverId, channelId) > 0;
  }

  /// Whether any channel in a server has unread messages.
  bool isServerUnread(String serverId) {
    return serverUnreadCount(serverId) > 0;
  }

  /// Get unread count for a DM.
  int dmUnreadCount(String peerId) {
    return state.dmUnreadCounts[peerId] ?? 0;
  }

  /// Whether a DM has unread messages.
  bool isDmUnread(String peerId) {
    return dmUnreadCount(peerId) > 0;
  }

  int channelMentionCount(String serverId, String channelId) {
    return state.channelMentionCounts['$serverId:$channelId'] ?? 0;
  }

  int serverMentionCount(String serverId) {
    int total = 0;
    for (final entry in state.channelMentionCounts.entries) {
      if (entry.key.startsWith('$serverId:')) {
        total += entry.value;
      }
    }
    return total;
  }

  bool isChannelMentioned(String serverId, String channelId) {
    return channelMentionCount(serverId, channelId) > 0;
  }

  /// Whether any DM has unread messages.
  bool hasAnyDmUnread() {
    return state.dmUnreadCounts.values.any((c) => c > 0);
  }
}

/// Immutable unread state.
class UnreadState {
  /// Last seen message ID per channel (key: "serverId:channelId").
  final Map<String, String> channelLastSeen;

  /// Last seen message ID per DM (key: peerId).
  final Map<String, String> dmLastSeen;

  /// Current unread counts per channel (key: "serverId:channelId").
  final Map<String, int> channelUnreadCounts;

  /// Current unread counts per DM (key: peerId).
  final Map<String, int> dmUnreadCounts;

  /// Latest message ID per channel (for marking seen).
  final Map<String, String> channelLatestId;

  /// Latest message ID per DM.
  final Map<String, String> dmLatestId;

  /// Mention counts per channel (key: "serverId:channelId").
  final Map<String, int> channelMentionCounts;

  const UnreadState({
    this.channelLastSeen = const {},
    this.dmLastSeen = const {},
    this.channelUnreadCounts = const {},
    this.dmUnreadCounts = const {},
    this.channelLatestId = const {},
    this.dmLatestId = const {},
    this.channelMentionCounts = const {},
  });

  UnreadState copyWith({
    Map<String, String>? channelLastSeen,
    Map<String, String>? dmLastSeen,
    Map<String, int>? channelUnreadCounts,
    Map<String, int>? dmUnreadCounts,
    Map<String, String>? channelLatestId,
    Map<String, String>? dmLatestId,
    Map<String, int>? channelMentionCounts,
  }) {
    return UnreadState(
      channelLastSeen: channelLastSeen ?? this.channelLastSeen,
      dmLastSeen: dmLastSeen ?? this.dmLastSeen,
      channelUnreadCounts: channelUnreadCounts ?? this.channelUnreadCounts,
      dmUnreadCounts: dmUnreadCounts ?? this.dmUnreadCounts,
      channelLatestId: channelLatestId ?? this.channelLatestId,
      dmLatestId: dmLatestId ?? this.dmLatestId,
      channelMentionCounts: channelMentionCounts ?? this.channelMentionCounts,
    );
  }

  bool isChannelUnread(String serverId, String channelId) =>
      (channelUnreadCounts['$serverId:$channelId'] ?? 0) > 0;

  int channelUnreadCount(String serverId, String channelId) =>
      channelUnreadCounts['$serverId:$channelId'] ?? 0;

  int channelMentions(String serverId, String channelId) =>
      channelMentionCounts['$serverId:$channelId'] ?? 0;

  bool isDmUnread(String peerId) => (dmUnreadCounts[peerId] ?? 0) > 0;

  int dmUnreadCount(String peerId) => dmUnreadCounts[peerId] ?? 0;

  int serverUnreadCount(String serverId) {
    int total = 0;
    for (final entry in channelUnreadCounts.entries) {
      if (entry.key.startsWith('$serverId:')) total += entry.value;
    }
    return total;
  }

  int serverMentionCount(String serverId) {
    int total = 0;
    for (final entry in channelMentionCounts.entries) {
      if (entry.key.startsWith('$serverId:')) total += entry.value;
    }
    return total;
  }
}

final unreadProvider =
    NotifierProvider<UnreadNotifier, UnreadState>(UnreadNotifier.new);

/// Pre-computed DM unread total, filtered by notification settings.
final dmUnreadBadgeProvider = Provider<int>((ref) {
  final unread = ref.watch(unreadProvider);
  final notifSettings = ref.watch(notificationSettingsProvider);
  int total = 0;
  for (final entry in unread.dmUnreadCounts.entries) {
    if (notifSettings.dmEnabled[entry.key] ?? true) total += entry.value;
  }
  return total;
});
