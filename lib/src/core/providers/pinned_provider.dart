import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/service_providers.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;

/// Tracks pinned message IDs per channel.
/// State: Map of "serverId:channelId" to List of message IDs.
class PinnedNotifier extends Notifier<Map<String, List<String>>> {
  @override
  Map<String, List<String>> build() => {};

  /// Load pinned messages for a channel from DB.
  Future<void> loadPins(String serverId, String channelId) async {
    final key = '$serverId:$channelId';
    try {
      final pins = await crdt_api.getPinnedMessages(
        serverId: serverId,
        channelId: channelId,
      );
      state = {...state, key: pins};
      if (pins.isNotEmpty) {
        unawaited(ref.read(pinNotShownProvider.notifier).load(serverId, channelId));
      }
    } catch (e) {
      debugPrint('[HOLLOW] Failed to load pins: $e');
    }
  }

  /// Called when a message is pinned (from event).
  void applyPin(String serverId, String channelId, String messageId) {
    final key = '$serverId:$channelId';
    final current = state[key] ?? [];
    if (!current.contains(messageId)) {
      state = {...state, key: [...current, messageId]};
    }
    unawaited(ref.read(pinNotShownProvider.notifier).load(serverId, channelId));
  }

  /// Called when a message is unpinned (from event).
  void applyUnpin(String serverId, String channelId, String messageId) {
    final key = '$serverId:$channelId';
    ref.read(pinNotShownProvider.notifier).forget(key, messageId);
    final current = state[key];
    if (current != null) {
      final updated = current.where((id) => id != messageId).toList();
      if (updated.isEmpty) {
        state = Map.from(state)..remove(key);
      } else {
        state = {...state, key: updated};
      }
    }
  }
}

final pinnedProvider =
    NotifierProvider<PinnedNotifier, Map<String, List<String>>>(
        PinnedNotifier.new);

/// How a channel's pin verdict is read: the pinned ids this device keeps under a row that
/// is not the pin (Rust judges, `loadPinnedMessages`). Tests replace it.
final pinNotShownReadProvider = Provider<Future<Set<String>> Function(String serverId, String channelId)>(
    (ref) => (sid, cid) async =>
        (await ref.read(storageServiceProvider).loadPinnedMessages(serverId: sid, channelId: cid)).notShown.toSet());

/// Per "serverId:channelId", the pinned ids whose kept row is not the pin (T5b F1). Such a
/// row offers no pin action: an unpin there would take down the real pin, and a re-pin
/// would bind the row's author to it.
class PinNotShownNotifier extends Notifier<Map<String, Set<String>>> {
  @override
  Map<String, Set<String>> build() => {};

  /// Reads the channel's verdict again; null when the read fails.
  Future<Set<String>?> load(String serverId, String channelId) async {
    if (serverId.startsWith('conf:')) return const {};
    try {
      final notShown = await ref.read(pinNotShownReadProvider)(serverId, channelId);
      state = {...state, '$serverId:$channelId': notShown};
      return notShown;
    } catch (e) {
      debugPrint('[HOLLOW] Failed to read the pin verdict: $e');
      return null;
    }
  }

  void forget(String key, String messageId) {
    final current = state[key];
    if (current != null && current.contains(messageId)) {
      state = {...state, key: {...current}..remove(messageId)};
    }
  }

  /// The pin action [messageId]'s row offers, on a verdict read now: what a tap acts on.
  Future<PinAction> actionNow(String serverId, String channelId, String messageId) async {
    final notShown = await load(serverId, channelId);
    final pins = ref.read(pinnedProvider)['$serverId:$channelId'] ?? const <String>[];
    return pinActionOf(pins, notShown, messageId);
  }
}

final pinNotShownProvider =
    NotifierProvider<PinNotShownNotifier, Map<String, Set<String>>>(PinNotShownNotifier.new);

enum PinAction { pin, unpin, none }

/// What a channel row of [messageId] offers: Pin when it is not pinned, Unpin only when
/// the node's verdict ([notShown], null = not read yet) says this row is the pin.
PinAction pinActionOf(List<String> pinned, Set<String>? notShown, String messageId) {
  if (!pinned.contains(messageId)) return PinAction.pin;
  if (notShown == null || notShown.contains(messageId)) return PinAction.none;
  return PinAction.unpin;
}

/// A row's pin action by the cached verdict, for the menu as it builds.
final pinRowActionProvider = Provider.autoDispose.family<PinAction, (String, String)>((ref, row) {
  final (key, messageId) = row;
  final pinned = ref.watch(pinnedProvider.select((m) => m[key])) ?? const <String>[];
  final notShown = ref.watch(pinNotShownProvider.select((m) => m[key]));
  return pinActionOf(pinned, notShown, messageId);
});
