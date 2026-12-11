/// What the storage node screens draw (storage nodes phase 1, S8). Plain data:
/// the fields Rust already hands Dart (`api/storage_node.rs`) sit beside the
/// ones that have no FFI yet, which the wiring fills from the node's health
/// book and signed `/status`.
library;

/// How our own node looks from this device, worst first where several apply.
enum OwnNodeHealth {
  /// No answer yet since the app started, or a test is running.
  checking,

  /// It answers under the trusted key, takes writes and holds what we probed.
  ok,

  /// It stopped answering.
  notAnswering,

  /// It answers but takes no more writes (its quota is reserved).
  full,

  /// The address answers for another key than the one trusted on first use.
  keyChanged,
}

class OwnNodeView {
  /// `OwnNodeFfi.endpoint`.
  final String endpoint;

  /// `OwnNodeFfi.node_id`: 32 hex characters.
  final String nodeId;

  /// FFI gap: `hbp_client::health` (answers, accepting, holds, key_changed).
  final OwnNodeHealth health;

  /// FFI gap: with [OwnNodeHealth.keyChanged], the node id the address now
  /// answers for (`hbp_client::key_changed` keeps only a flag today).
  final String? newNodeId;

  /// FFI gap: `NodeHealth.at_ms`, the last change this device saw.
  final DateTime? checkedAt;

  /// FFI gap: the signed `/status` (`used_bytes`, `quota_bytes`,
  /// `max_file_bytes`), all set by the node's operator.
  final int? usedBytes;
  final int? quotaBytes;
  final int? maxFileBytes;

  /// The MASTER ids of friends who accepted our offer (`node_out` rows whose
  /// current choice accepts). No list FFI yet: `storage_node_link` per friend.
  final List<String> friendsUsing;

  const OwnNodeView({
    required this.endpoint,
    required this.nodeId,
    this.health = OwnNodeHealth.checking,
    this.newNodeId,
    this.checkedAt,
    this.usedBytes,
    this.quotaBytes,
    this.maxFileBytes,
    this.friendsUsing = const [],
  });

  /// The node id in eight groups of four, as `hollow-blobd setup-token`
  /// prints it (`hbp_auth::node_fingerprint`).
  String get fingerprint => nodeFingerprint(nodeId);

  /// The address without its scheme, for a sentence.
  String get host => Uri.tryParse(endpoint)?.host.isNotEmpty == true
      ? Uri.parse(endpoint).host
      : endpoint;
}

/// `hbp_auth::node_fingerprint`, from the node id.
String nodeFingerprint(String nodeId) {
  final groups = <String>[];
  for (var i = 0; i < nodeId.length; i += 4) {
    groups.add(nodeId.substring(i, i + 4 > nodeId.length ? nodeId.length : i + 4));
  }
  return groups.join('-');
}

/// Who our node is offered to, and what we do with offers made to us.
/// `storage_node_grants` and `storage_node_offer_default`.
class NodeSharingView {
  /// "none" | "all" | "picked".
  final String mode;

  /// MASTER ids, for "picked".
  final List<String> picks;

  /// "ask" | "always" | "never".
  final String offerDefault;

  const NodeSharingView({
    this.mode = 'none',
    this.picks = const [],
    this.offerDefault = 'ask',
  });
}

/// A friend's offer we have not answered: `IncomingOfferFfi` in state "ask".
class NodeOfferView {
  /// The friend's MASTER id.
  final String owner;

  /// The node's host, for display only.
  final String host;

  const NodeOfferView({required this.owner, required this.host});
}

/// The node link with one friend, both ways (`NodeLinkFfi` plus our own view).
class NodeLinkView {
  final bool weOffer;
  final bool? theyAccepted;
  final bool theyOffer;
  final bool? weAccepted;

  /// What the friend last told us (`heard_health`): their node answers and holds
  /// their files; they reach ours.
  final bool? theirOwnerOk;
  final bool? theirFriendOk;

  /// FFI gap: our own node answers and holds our files (`hbp_client::health`).
  final bool? ourNodeOk;

  /// FFI gap: this device reaches their node (`NodeHealth.reachable` for it).
  final bool? weReachTheirs;

  /// Our node's host and theirs, for display.
  final String ourHost;
  final String theirHost;

  const NodeLinkView({
    this.weOffer = false,
    this.theyAccepted,
    this.theyOffer = false,
    this.weAccepted,
    this.theirOwnerOk,
    this.theirFriendOk,
    this.ourNodeOk,
    this.weReachTheirs,
    this.ourHost = '',
    this.theirHost = '',
  });

  /// Nothing to show: neither of us offers a node to the other.
  bool get isEmpty => !weOffer && !theyOffer;
}
