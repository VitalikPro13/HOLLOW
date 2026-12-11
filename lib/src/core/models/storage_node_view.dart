/// What the storage node screens draw (storage nodes S8): plain data built
/// from `api/storage_node.rs`, so the widgets never read the FFI themselves.
library;

import 'package:hollow/src/core/models/call_record.dart';
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;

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

  /// It answers, but files Hollow put on it are not there.
  missing,

  /// The address answers for another key than the one trusted on first use.
  keyChanged,
}

class OwnNodeView {
  /// `OwnNodeFfi.endpoint`.
  final String endpoint;

  /// `OwnNodeFfi.node_id`: 32 hex characters.
  final String nodeId;

  /// The node id in eight groups of four, as `hollow-blobd` prints it; Rust
  /// spells it (`hbp_auth::node_fingerprint`).
  final String fingerprint;

  final OwnNodeHealth health;

  /// When this device last saw the node change.
  final DateTime? checkedAt;

  /// From the node's newest signed status; its operator sets them.
  final int? usedBytes;
  final int? quotaBytes;
  final int? maxFileBytes;

  /// The MASTER ids of friends who accepted our offer of this node.
  final List<String> friendsUsing;

  /// Friends cannot reach this address: it leads into the home network, as
  /// this device sees it (a name may still resolve publicly elsewhere).
  final bool homeNetwork;

  const OwnNodeView({
    required this.endpoint,
    required this.nodeId,
    required this.fingerprint,
    this.health = OwnNodeHealth.checking,
    this.checkedAt,
    this.usedBytes,
    this.quotaBytes,
    this.maxFileBytes,
    this.friendsUsing = const [],
    this.homeNetwork = false,
  });

  /// The address without its scheme, for a sentence.
  String get host => Uri.tryParse(endpoint)?.host.isNotEmpty == true
      ? Uri.parse(endpoint).host
      : endpoint;
}

/// How this device sees our node, worst first: a key we never trusted, then
/// silence, missing files, no room.
OwnNodeHealth ownNodeHealthFrom(node_api.OwnNodeHealthFfi? h) {
  if (h == null) return OwnNodeHealth.checking;
  if (h.keyChanged) return OwnNodeHealth.keyChanged;
  if (h.atMs == 0) return OwnNodeHealth.checking;
  if (!h.answers) return OwnNodeHealth.notAnswering;
  if (h.holds == false) return OwnNodeHealth.missing;
  if (!h.accepting) return OwnNodeHealth.full;
  return OwnNodeHealth.ok;
}

OwnNodeView ownNodeViewFrom(node_api.OwnNodeFfi own,
        node_api.OwnNodeHealthFfi? health, List<String> friendsUsing) =>
    OwnNodeView(
      endpoint: own.endpoint,
      nodeId: own.nodeId,
      fingerprint: own.fingerprint,
      health: ownNodeHealthFrom(health),
      checkedAt: health == null || health.atMs == 0
          ? null
          : DateTime.fromMillisecondsSinceEpoch(health.atMs),
      usedBytes: health?.usedBytes?.toInt(),
      quotaBytes: health?.quotaBytes?.toInt(),
      maxFileBytes: health?.maxFileBytes?.toInt(),
      friendsUsing: friendsUsing,
      homeNetwork: health?.homeNetwork ?? false,
    );

/// What a node at a typed address says it is, before anything is trusted.
class NodeProbeView {
  /// The address as it is kept.
  final String endpoint;
  final String nodeId;
  final String fingerprint;

  /// Someone holds it already: no setup token, and it connects only if it is
  /// ours.
  final bool claimed;

  /// The key our node already has (a new address for it).
  final bool sameAsOurs;

  const NodeProbeView({
    required this.endpoint,
    required this.nodeId,
    required this.fingerprint,
    this.claimed = false,
    this.sameAsOurs = false,
  });

  factory NodeProbeView.from(node_api.NodeProbeFfi p) => NodeProbeView(
        endpoint: p.endpoint,
        nodeId: p.nodeId,
        fingerprint: p.fingerprint,
        claimed: p.claimed,
        sameAsOurs: p.sameAsOurs,
      );
}

/// Who our node is offered to, and what we do with offers made to us.
/// `storage_node_grants` and `storage_node_offer_default`.
class NodeSharingView {
  /// "none" | "all" | "picked".
  final String mode;

  /// MASTER ids, for "picked".
  final List<String> picks;

  /// MASTER ids "all" leaves out; every other friend, later ones too, gets an
  /// offer.
  final List<String> leftOut;

  /// "ask" | "always" | "never".
  final String offerDefault;

  const NodeSharingView({
    this.mode = 'none',
    this.picks = const [],
    this.leftOut = const [],
    this.offerDefault = 'ask',
  });
}

/// A friend's offer of their node, as the DM's Hollow note shows it.
class NodeOfferView implements DmTimelineMark {
  /// The friend's MASTER id.
  final String owner;

  /// The node's host, for display only.
  final String host;

  /// "ask" | "accepted" | "declined": our identity's answer on this device.
  final String state;

  /// When the friend signed the offer: where the chat places the note.
  final DateTime at;

  const NodeOfferView({
    required this.owner,
    required this.host,
    this.state = 'ask',
    required this.at,
  });

  factory NodeOfferView.from(node_api.IncomingOfferFfi o) => NodeOfferView(
        owner: o.owner,
        host: o.host,
        state: o.state,
        at: DateTime.fromMillisecondsSinceEpoch(o.atMs),
      );

  bool get unanswered => state == 'ask';

  @override
  DateTime get placedAt => at;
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

  /// Our own node answers and holds what was probed, as this device last saw.
  final bool? ourNodeOk;

  /// This device reached their node on its last real download; never probed.
  final bool? weReachTheirs;

  /// That download found their node's address on their home network.
  final bool theirNodeHome;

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
    this.theirNodeHome = false,
    this.ourHost = '',
    this.theirHost = '',
  });

  factory NodeLinkView.from(node_api.NodeLinkFfi f) => NodeLinkView(
        weOffer: f.weOffer,
        theyAccepted: f.theyAccepted,
        theyOffer: f.theyOffer,
        weAccepted: f.weAccepted,
        theirOwnerOk: f.theirOwnerOk,
        theirFriendOk: f.theirFriendOk,
        ourNodeOk: f.ourNodeOk,
        weReachTheirs: f.weReachTheirs,
        theirNodeHome: f.theirNodeHome,
        ourHost: f.ourHost,
        theirHost: f.theirHost,
      );

  /// Nothing to show: neither of us offers a node to the other.
  bool get isEmpty => !weOffer && !theyOffer;
}
