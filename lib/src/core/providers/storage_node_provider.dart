import 'dart:math' show max;

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/call_record.dart';
import 'package:hollow/src/core/models/storage_node_view.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/call_records_provider.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/saved_messages_provider.dart';
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;

/// Bumped by every storage node event and action, so each read below runs
/// again: the reads are cheap sync FFI over the store and the client's RAM.
final storageNodeRevisionProvider = StateProvider<int>((_) => 0);

T? _read<T extends Object>(T? Function() f) {
  try {
    return f();
  } catch (e) {
    // No node or store yet (start, lock, tests): nothing to show.
    debugPrint('[HOLLOW-NODE] a storage node read failed: $e');
    return null;
  }
}

/// Our own node setting could not be read (store locked, node not running):
/// Settings says so and offers a retry, never "No node connected".
final ownNodeReadFailedProvider = Provider<bool>((ref) {
  ref.watch(storageNodeRevisionProvider);
  try {
    node_api.storageNodeOwn();
    return false;
  } catch (_) {
    return true;
  }
});

/// Our own node; null while none is set or while it cannot be read
/// ([ownNodeReadFailedProvider] tells the two apart).
final ownNodeViewProvider = Provider<OwnNodeView?>((ref) {
  ref.watch(storageNodeRevisionProvider);
  final own = _read(node_api.storageNodeOwn);
  if (own == null) return null;
  return ownNodeViewFrom(
    own,
    _read(node_api.storageNodeOwnHealth),
    _read(node_api.storageNodeFriendsUsing) ?? const [],
  );
});

final nodeSharingProvider = Provider<NodeSharingView>((ref) {
  ref.watch(storageNodeRevisionProvider);
  final grants = _read(node_api.storageNodeGrants);
  return NodeSharingView(
    mode: grants?.mode ?? 'none',
    picks: grants?.picks ?? const [],
    leftOut: grants?.leftOut ?? const [],
    offerDefault: _read(node_api.storageNodeOfferDefault) ?? 'ask',
  );
});

/// The node link with the friend whose MASTER id is the argument.
final nodeLinkViewProvider =
    Provider.family<NodeLinkView?, String>((ref, master) {
  ref.watch(storageNodeRevisionProvider);
  final link = _read(() => node_api.storageNodeLink(friend: master));
  return link == null ? null : NodeLinkView.from(link);
});

/// That friend's offer of their node, answered or not; null when they offer
/// none.
final nodeOfferViewProvider =
    Provider.family<NodeOfferView?, String>((ref, master) {
  ref.watch(storageNodeRevisionProvider);
  final offers = _read(node_api.storageNodeIncomingOffers) ?? const [];
  for (final o in offers) {
    if (o.owner == master) return NodeOfferView.from(o);
  }
  return null;
});

/// That friend reported answering an offer our identity never made
/// (`NetworkEvent.nodeForeignOffer`), and the alert was not dismissed since.
final nodeForeignOfferProvider = Provider.family<bool, String>((ref, master) {
  ref.watch(storageNodeRevisionProvider);
  return _read(() => node_api.storageNodeForeignOffer(friend: master)) ??
      false;
});

/// The most a phone's photo picker copies out for a DM with [master] (or Saved
/// messages): the send limit, or what our storage node takes where it carries
/// larger files. Only a bound on the copy: Rust still routes the staged file.
final dmPickMaxBytesProvider = Provider.family<int, String>((ref, master) {
  final own = ref.watch(ownNodeViewProvider);
  if (own == null) return kMaxFileSendBytes;
  if (ref.watch(savedMessagesPeerIdProvider) != master) {
    if (ref.watch(peerBlockedProvider(master))) return kMaxFileSendBytes;
    final link = ref.watch(nodeLinkViewProvider(master));
    if (link == null || !link.weOffer || link.theyAccepted == false) {
      return kMaxFileSendBytes;
    }
  }
  return max(own.maxFileBytes ?? _kNodeFileMaxUnknown, kMaxFileSendBytes);
});

/// Stands in until the node has told its limit: the route refuses by the real
/// one once the file is staged.
const _kNodeFileMaxUnknown = 4 * 1024 * 1024 * 1024;

/// Whether the choice of who may use our node keeps [master] out, so an Offer
/// would let them in: left out under "All friends", not picked under "Picked
/// friends". Never under "Nobody": offering one friend there would bring back
/// every friend that choice keeps picked ([nodeForNobodyProvider]).
bool nodeCanOfferTo(NodeSharingView sharing, String master) =>
    switch (sharing.mode) {
      'all' => sharing.leftOut.contains(master),
      'picked' => !sharing.picks.contains(master),
      _ => false,
    };

/// Our choice of who may use our node, when we have one and the friend (MASTER
/// id) is an accepted, unblocked friend we do not offer it to; null otherwise.
final _notOfferedUnderProvider =
    Provider.family<NodeSharingView?, String>((ref, master) {
  if (ref.watch(ownNodeViewProvider) == null) return null;
  if (ref.watch(friendsProvider)[master]?.status != 'accepted') return null;
  if (ref.watch(peerBlockedProvider(master))) return null;
  if (ref.watch(nodeLinkViewProvider(master))?.weOffer ?? true) return null;
  return ref.watch(nodeSharingProvider);
});

/// Whether our node is offered to [master], or is about to be: the choice of
/// who may use it speaks before the offers and withdrawals it causes go out.
final nodeOfferedToProvider = Provider.family<bool, String>((ref, master) {
  final sharing = ref.watch(nodeSharingProvider);
  final chosen = switch (sharing.mode) {
    'all' => !sharing.leftOut.contains(master),
    'picked' => sharing.picks.contains(master),
    _ => false,
  };
  if (!chosen) return false;
  if (ref.watch(nodeLinkViewProvider(master))?.weOffer ?? true) return true;
  return ref.watch(ownNodeViewProvider) != null &&
      ref.watch(friendsProvider)[master]?.status == 'accepted' &&
      !ref.watch(peerBlockedProvider(master));
});

/// The choice keeps this friend out and an Offer would let them in
/// ([nodeCanOfferTo]): their profile and a refused large file offer it.
final nodeOfferableProvider = Provider.family<bool, String>((ref, master) {
  final sharing = ref.watch(_notOfferedUnderProvider(master));
  return sharing != null && nodeCanOfferTo(sharing, master);
});

/// This friend is kept out because nobody may use our node: a refused large
/// file points to the setting. Their profile says nothing about it, since the
/// choice is not about them.
final nodeForNobodyProvider = Provider.family<bool, String>((ref, master) =>
    ref.watch(_notOfferedUnderProvider(master))?.mode == 'none');

/// Whether the DM with a friend (MASTER id) shows its node link: a section in
/// the profile panel (phone: the profile sheet).
final nodeLinkShownProvider = Provider.family<bool, String>((ref, master) =>
    !(ref.watch(nodeLinkViewProvider(master))?.isEmpty ?? true) ||
    ref.watch(nodeOfferableProvider(master)));

/// What the DM with a friend places between its messages by time: the calls,
/// and that friend's node offer as a Hollow note.
final dmTimelineMarksProvider =
    Provider.family<List<DmTimelineMark>, String>((ref, master) {
  final calls = ref.watch(dmCallRecordsProvider(master));
  // A blocked person's offer is their words too (Apple 1.2).
  final offer = ref.watch(peerBlockedProvider(master))
      ? null
      : ref.watch(nodeOfferViewProvider(master));
  if (offer == null) return calls;
  return [...calls, offer]..sort((a, b) => a.placedAt.compareTo(b.placedAt));
});

/// What the storage node screens can ask for. Every change re-reads the
/// views through [onChanged].
class NodeActions {
  final VoidCallback onChanged;

  const NodeActions({required this.onChanged});

  Future<T> _then<T>(Future<T> f) async {
    try {
      return await f;
    } finally {
      onChanged();
    }
  }

  /// What the node at [endpoint] says it is, its key proven by a status it
  /// signed for us. Nothing is trusted until [connect].
  Future<NodeProbeView> probe(String endpoint) async => NodeProbeView.from(
      await node_api.storageNodeProbe(endpoint: endpoint));

  /// Makes the node the person compared ours: [nodeId] is the one whose
  /// fingerprint was shown; Rust refuses any other key. [token] is the setup
  /// token of an unclaimed node, empty for one of ours.
  Future<void> connect(String endpoint, String nodeId, String token) => _then(
      node_api.storageNodeConnect(
          endpoint: endpoint, nodeId: nodeId, token: token));

  Future<void> test() => _then(node_api.storageNodeTest());

  Future<void> removeOwn() => _then(node_api.storageNodeRemoveOwn());

  /// [picks] count under "picked", [leftOut] under "all"; both are always
  /// sent, so each choice keeps its own list across a switch.
  Future<void> setGrants(String mode,
          {required List<String> picks, required List<String> leftOut}) =>
      _then(node_api.storageNodeSetGrants(
          mode: mode, picks: picks, leftOut: leftOut));

  /// Our node goes to [master] too, every other friend's place kept: off the
  /// left-out list under "All friends", onto the picks under "Picked friends".
  /// Changes nothing and answers false once [sharing] no longer keeps just
  /// them out ([nodeCanOfferTo]): an Offer can stay on screen past a change of
  /// the choice, here or on another device.
  Future<bool> offerTo(NodeSharingView sharing, String master) async {
    if (!nodeCanOfferTo(sharing, master)) return false;
    await (sharing.mode == 'all'
        ? setGrants('all',
            picks: sharing.picks,
            leftOut: [...sharing.leftOut]..remove(master))
        : setGrants('picked',
            picks: {...sharing.picks, master}.toList()..sort(),
            leftOut: sharing.leftOut));
    return true;
  }

  Future<void> setOfferDefault(String value) =>
      _then(node_api.storageNodeSetOfferDefault(value: value));

  /// Accept, or decline ("Not now", "Stop using"); a decline is signed (Q9).
  Future<void> answerOffer(String owner, bool accept) =>
      _then(node_api.storageNodeAnswerOffer(owner: owner, accept: accept));

  /// Clears the foreign-offer alert for [friend] on this device.
  Future<void> dismissForeignOffer(String friend) => _then(Future.sync(
      () => node_api.storageNodeDismissForeignOffer(friend: friend)));
}

final nodeActionsProvider = Provider<NodeActions>((ref) => NodeActions(
    onChanged: () => ref.read(storageNodeRevisionProvider.notifier).state++));
