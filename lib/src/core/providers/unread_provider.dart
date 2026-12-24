import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/unread_marker_provider.dart';
import 'package:hollow/src/core/providers/unsent_files_provider.dart';

/// Tracks unread message state per channel and per DM.
///
/// "Seen" = the channel/DM was selected while the app was focused, stored in
/// app_settings under `seen:ch:{serverId}:{channelId}` / `seen:dm:{peerId}`.
/// The count compares that pointer with the latest in-memory message id.
class UnreadNotifier extends Notifier<UnreadState> {
  /// Per-conversation debounce for the sibling read-marker push (#80): reading
  /// at the bottom of a busy channel moves the pointer once per message.
  final Map<String, Timer> _markerPush = {};

  /// Per DM, the unread posts that arrived late, above everything loaded: they
  /// are older than the read marker, so the database never counts them.
  final Map<String, Set<String>> _lateDms = {};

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
        _lateDms.remove(peer);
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
    final storedSeen = <String, String>{};
    try {
      for (final e
          in await storage_api.loadSettingsWithPrefix(prefix: 'seen:')) {
        storedSeen[e.key] = e.value;
      }
    } catch (_) {
      // Store not open / transient FFI error — fall through with defaults.
    }

    // The read places go in before anything is counted: a recount that starts
    // meanwhile, for a channel that shows again, counts from them. A channel that
    // counts nothing keeps its own for that day.
    state = state.copyWith(
      channelLastSeen: {
        for (final MapEntry(key: serverId, value: channels)
            in serverChannels.entries)
          for (final cid in channels)
            '$serverId:$cid': ?storedSeen['seen:ch:$serverId:$cid'],
        ...state.channelLastSeen,
      },
      dmLastSeen: {
        for (final peerId in dmPeerIds)
          peerId: ?storedSeen['seen:dm:$peerId'],
        ...state.dmLastSeen,
      },
    );

    for (final MapEntry(key: serverId, value: channels)
        in serverChannels.entries) {
      await recomputeServerUnread(serverId, channels);
    }

    final dmCounts = <String, int>{};
    for (final peerId in dmPeerIds) {
      final val = state.dmLastSeen[peerId];
      try {
        final int count;
        if (val != null) {
          count = await storage_api.countUnreadDm(
            peerId: peerId,
            lastSeenMessageId: val,
          );
        } else {
          // Never opened — count all messages from peer.
          count = await storage_api.countAllUnreadDm(peerId: peerId);
        }
        // One read meanwhile stays read.
        if (count > 0 && state.dmLastSeen[peerId] == val) {
          dmCounts[peerId] = count;
        }
      } catch (_) {}
    }

    state = state.copyWith(dmUnreadCounts: {
      for (final e in {...state.dmUnreadCounts, ...dmCounts}.entries)
        e.key: math.max(e.value, state.dmUnreadCounts[e.key] ?? 0),
    });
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

  /// Recompute unread counts from the DB for [channelIds], every channel of a server
  /// or some. [notCounted] are ones the caller knows more about than the hidden set
  /// does yet; they are left alone.
  ///
  /// The DB answers later, so everything is judged as it lands, over the state as it
  /// is then: a channel hidden meanwhile gets nothing back, one read meanwhile stays
  /// read, and a post that came in is kept.
  Future<void> recomputeServerUnread(String serverId, List<String> channelIds,
      {Set<String> notCounted = const {}}) async {
    if (ref.read(ageGateProvider).hidden.contains(serverId)) return;
    final notifSettings = ref.read(notificationSettingsProvider.notifier);
    bool silent(String cid) =>
        notifSettings.effectiveUnreadLevel(serverId, cid) ==
        NotificationLevel.nothing;

    final asked = {
      for (final cid in channelIds)
        if (!notCounted.contains(cid) && !silent(cid))
          cid: state.channelLastSeen['$serverId:$cid'],
    };
    var results = const <String, storage_api.UnreadMentionCount>{};
    try {
      results = await _countFromDb(serverId, asked.keys, (cid) => asked[cid]);
    } catch (e) {
      debugPrint('[HOLLOW-UNREAD] recompute error for $serverId: $e');
    }

    if (ref.read(ageGateProvider).hidden.contains(serverId)) return;
    final counts = Map<String, int>.from(state.channelUnreadCounts);
    final mentions = Map<String, int>.from(state.channelMentionCounts);
    // Keep the higher of DB vs in-memory: in-memory may include hint-based
    // increments for channels whose messages haven't synced yet. Message-ID
    // dedup prevents double-counting.
    void keepHigher(Map<String, int> map, String key, int fromDb) {
      final n = math.max(fromDb, map[key] ?? 0);
      n > 0 ? map[key] = n : map.remove(key);
    }

    for (final cid in channelIds) {
      final key = '$serverId:$cid';
      if (silent(cid)) {
        counts.remove(key);
        mentions.remove(key);
        continue;
      }
      final result = results[cid];
      if (result == null || state.channelLastSeen[key] != asked[cid]) continue;
      final onlyMentions = notifSettings.effectiveUnreadLevel(serverId, cid) ==
          NotificationLevel.mentions;
      keepHigher(counts, key, onlyMentions ? result.mentions : result.total);
      keepHigher(mentions, key, result.mentions);
    }
    debugPrint('[HOLLOW-UNREAD] recompute done for $serverId: counts=$counts');
    state = state.copyWith(
      channelUnreadCounts: counts,
      channelMentionCounts: mentions,
    );
  }

  /// Recompute unread count for a single DM peer from DB.
  /// Called after DM sync completes.
  Future<void> recomputeDmUnread(String peerId) async {
    final lastSeen = state.dmLastSeen[peerId];
    int count;
    try {
      if (lastSeen != null) {
        count = await storage_api.countUnreadDm(
          peerId: peerId,
          lastSeenMessageId: lastSeen,
        );
      } else {
        count = await storage_api.countAllUnreadDm(peerId: peerId);
      }
    } catch (_) {
      return;
    }
    // Read during the count: whatever moved the marker set the badge as well.
    if (state.dmLastSeen[peerId] != lastSeen) return;
    count += _lateDms[peerId]?.length ?? 0;
    final updatedCounts = Map<String, int>.from(state.dmUnreadCounts);
    if (count > 0) {
      updatedCounts[peerId] = count;
    } else {
      updatedCounts.remove(peerId);
    }
    state = state.copyWith(dmUnreadCounts: updatedCounts);
  }

  /// Mark a channel as seen (user is viewing it).
  Future<void> markChannelSeen(
      String serverId, String channelId, String? latestMessageId) async {
    if (ref.read(unsentFilesProvider).containsKey(latestMessageId)) {
      latestMessageId = ref
          .read(channelChatProvider.notifier)
          .newestSentId(serverId, channelId);
    }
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

  /// [messageId], a file of ours without a post, may have been marked read with its
  /// card: the marker goes back to the newest row before it.
  void unmarkUnposted(String peerId, String messageId) {
    if (state.dmLastSeen[peerId] != messageId) return;
    markDmSeen(peerId, messageId, late: false).catchError((_) {});
  }

  /// Mark a DM as seen. Not [late] when a message only came or went at the bottom:
  /// that moves the marker, but a late post stands above what is on screen.
  Future<void> markDmSeen(String peerId, String? latestMessageId,
      {bool late = true}) async {
    // A file of ours without a post can be the newest row on screen: our other
    // devices drop its id, and Rust counts unread from the row a marker names.
    if (ref.read(notSentIdsProvider).contains(latestMessageId)) {
      latestMessageId = ref.read(chatProvider.notifier).newestSentId(peerId);
    }
    if (latestMessageId == null) return;
    if (late) _lateDms.remove(peerId);
    final left = _lateDms[peerId]?.length ?? 0;
    // See markChannelSeen: the entry pointer is captured before it moves.
    ref.read(unreadMarkerProvider.notifier)
        .noteSeen(dmMarkerKey(peerId), state.dmLastSeen[peerId]);
    // No-op guard: already seen up to this message and no pending unread —
    // skip the map clones, state replacement, and FFI settings write.
    if (state.dmLastSeen[peerId] == latestMessageId &&
        (state.dmUnreadCounts[peerId] ?? 0) == left) {
      return;
    }

    final updatedSeen = Map<String, String>.from(state.dmLastSeen);
    updatedSeen[peerId] = latestMessageId;

    final updatedCounts = Map<String, int>.from(state.dmUnreadCounts);
    left > 0 ? updatedCounts[peerId] = left : updatedCounts.remove(peerId);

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

  /// The post [messageId] was deleted: one that came late and was never read
  /// takes its count along.
  void lateDmGone(String peerId, String messageId) {
    if (!(_lateDms[peerId]?.remove(messageId) ?? false)) return;
    final left = (state.dmUnreadCounts[peerId] ?? 0) - 1;
    final counts = Map<String, int>.from(state.dmUnreadCounts);
    left > 0 ? counts[peerId] = left : counts.remove(peerId);
    state = state.copyWith(dmUnreadCounts: counts);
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
    _lateDms.remove(peerId);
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

  /// Forget the counts of servers this device now hides, so no badge or total
  /// carries them.
  void dropServers(Set<String> serverIds) {
    if (serverIds.isEmpty) return;
    _keepCounts((key) => !serverIds.contains(key.split(':').first));
  }

  /// The same for channels, as `"serverId:channelId"`. Where the person last read
  /// stays, for the day they show again.
  void dropChannels(Set<String> channels) {
    if (channels.isEmpty) return;
    _keepCounts((key) => !channels.contains(key));
  }

  void _keepCounts(bool Function(String key) kept) {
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

  /// Called when a new live channel message arrives.
  /// Increments unread count if the channel is not currently viewed. [above]: see
  /// [onDmMessage].
  void onChannelMessage(String serverId, String channelId,
      String messageId, bool isCurrentlyViewing,
      {bool isMention = false, bool above = false}) {
    final gate = ref.read(ageGateProvider);
    if (gate.hidden.contains(serverId) ||
        gate.hidesChannel(serverId, channelId)) {
      return;
    }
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
    if (!above) updatedLatest[key] = messageId;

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

  /// Called when a new live DM arrives. [above]: a late one, older than the rows
  /// the chat holds, so it counts without being the newest.
  void onDmMessage(String peerId, String messageId, bool isCurrentlyViewing,
      {bool above = false}) {
    if (isCurrentlyViewing) {
      markDmSeen(peerId, messageId, late: false);
      return;
    }

    final updatedCounts = Map<String, int>.from(state.dmUnreadCounts);
    updatedCounts[peerId] = (updatedCounts[peerId] ?? 0) + 1;

    if (above) {
      _lateDms.putIfAbsent(peerId, () => {}).add(messageId);
      state = state.copyWith(dmUnreadCounts: updatedCounts);
      return;
    }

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
