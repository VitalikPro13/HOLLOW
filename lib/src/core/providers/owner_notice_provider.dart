import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/server_provider.dart';

/// What the owner of a server should hear about it, newest per server
/// (HOL-SEC-260, HOL-SEC-264). The node says each at most once a day.
enum OwnerNotice { joinsWaiting, checkpointTooLarge }

/// How long a notice stands after the node last said it. While its reason
/// holds the node says it again once a day, at the next waiting joiner's ask
/// (at most six hours apart) or the next hourly checkpoint try; once the
/// reason ends it says nothing, so the notice lapses.
const Duration kOwnerNoticeLife = Duration(hours: 31);

class OwnerNoticeNotifier extends Notifier<Map<String, Set<OwnerNotice>>> {
  final Map<(String, OwnerNotice), Timer> _ends = {};

  @override
  Map<String, Set<OwnerNotice>> build() {
    ref.onDispose(() {
      for (final t in _ends.values) {
        t.cancel();
      }
      _ends.clear();
    });
    return const {};
  }

  void show(String serverId, OwnerNotice notice) {
    final now = {...?state[serverId], notice};
    state = {...state, serverId: now};
    _ends.remove((serverId, notice))?.cancel();
    _ends[(serverId, notice)] =
        Timer(kOwnerNoticeLife, () => dismiss(serverId, notice));
  }

  void dismiss(String serverId, OwnerNotice notice) {
    _ends.remove((serverId, notice))?.cancel();
    if (!(state[serverId]?.contains(notice) ?? false)) return;
    final left = {...?state[serverId]}..remove(notice);
    state = {...state}..[serverId] = left;
    if (left.isEmpty) state = {...state}..remove(serverId);
  }
}

final ownerNoticeProvider =
    NotifierProvider<OwnerNoticeNotifier, Map<String, Set<OwnerNotice>>>(
        OwnerNoticeNotifier.new);

/// The one notice the Access page shows for [serverId] after paused invite
/// links: joins waiting first, then a checkpoint too large.
final ownerNoticeForServerProvider =
    Provider.family<OwnerNotice?, String>((ref, serverId) {
  final set = ref.watch(ownerNoticeProvider)[serverId];
  if (set == null) return null;
  if (set.contains(OwnerNotice.joinsWaiting)) return OwnerNotice.joinsWaiting;
  if (set.contains(OwnerNotice.checkpointTooLarge)) {
    return OwnerNotice.checkpointTooLarge;
  }
  return null;
});

/// Whether [serverId]'s settings entry and its Access row carry the notice
/// dot: one of the owner's notices stands and the server is still ours.
final ownerNoticeDotProvider = Provider.family<bool, String>((ref, serverId) =>
    ref.watch(ownerNoticeForServerProvider(serverId)) != null &&
    ref.watch(myRoleProvider(serverId)).valueOrNull == 'owner');

/// What the dot says to a screen reader.
const String kOwnerNoticeDotLabel = 'Needs your attention';
