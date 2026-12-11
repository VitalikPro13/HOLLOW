import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/storage_node_view.dart';
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;

/// The storage node screens show only once their wiring lands (S8 phase 2);
/// until then every surface below draws nothing.
final storageNodeUiProvider = Provider<bool>((_) => false);

/// Our own node; null while none is set.
final ownNodeViewProvider = Provider<OwnNodeView?>((_) => null);

final nodeSharingProvider =
    Provider<NodeSharingView>((_) => const NodeSharingView());

/// The node link with the friend whose MASTER id is the argument.
final nodeLinkViewProvider =
    Provider.family<NodeLinkView?, String>((_, master) => null);

/// That friend's offer we have not answered, shown once in the DM.
final nodeOfferViewProvider =
    Provider.family<NodeOfferView?, String>((_, master) => null);

/// That friend reported answering an offer our identity never made
/// (`NetworkEvent.nodeForeignOffer`, at most once a day per friend).
final nodeForeignOfferProvider =
    Provider.family<bool, String>((_, master) => false);

/// Whether the DM with a friend (MASTER id) shows its node link: a section in
/// the profile panel (phone: the profile sheet).
final nodeLinkShownProvider = Provider.family<bool, String>((ref, master) =>
    ref.watch(storageNodeUiProvider) &&
    !(ref.watch(nodeLinkViewProvider(master))?.isEmpty ?? true));

/// What the storage node screens can ask for. The calls Rust already has go
/// straight to it; the rest throw until their FFI lands (listed in the S8
/// report): reading a fresh node's key, the claim, a connection test.
class NodeActions {
  const NodeActions();

  /// The node id a fresh node at [endpoint] names in its `/status`, before
  /// anything is trusted (`storage_nodes::claim`, first half).
  Future<String> fetchNodeId(String endpoint) =>
      Future.error(StateError('Connecting a storage node is not available yet'));

  /// Claims the node with its setup token once the person compared the
  /// fingerprint, then sets it as ours (`claim` + `storage_node_set_own`).
  Future<void> claim(String endpoint, String token) =>
      Future.error(StateError('Connecting a storage node is not available yet'));

  Future<void> test() =>
      Future.error(StateError('Testing the storage node is not available yet'));

  /// Trusts the key a changed node now answers for, after the person compared it.
  Future<void> trustNewKey() =>
      Future.error(StateError('Trusting a new node key is not available yet'));

  Future<void> removeOwn() => node_api.storageNodeRemoveOwn();

  Future<void> setGrants(String mode, List<String> picks) =>
      node_api.storageNodeSetGrants(mode: mode, picks: picks);

  Future<void> setOfferDefault(String value) =>
      node_api.storageNodeSetOfferDefault(value: value);

  /// Accept, or decline ("Not now", "Stop using"); a decline is signed (Q9).
  Future<void> answerOffer(String owner, bool accept) =>
      node_api.storageNodeAnswerOffer(owner: owner, accept: accept);

  /// Clears a foreign-offer alert for [friend].
  Future<void> dismissForeignOffer(String friend) async {}
}

final nodeActionsProvider = Provider<NodeActions>((_) => const NodeActions());
