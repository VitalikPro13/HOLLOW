import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';

/// Honest file card states: the one place that turns Rust's ask walk into a
/// caption and a control, so every surface that draws a file (generic card,
/// image placeholder, audio bubble, video bubble, sticker pack card) says the
/// same thing about bytes that are not on disk.

/// What the card offers while the bytes are not local.
enum FileCardControl {
  /// The plain Download button (a holder is reachable, or nothing is known).
  download,

  /// A request is out: a spinner takes the button's footprint and no taps, so
  /// a second press cannot queue a second ask.
  busy,

  /// Nothing to press: the queued ask self-heals when a holder shows up, and
  /// the hover-bar Download still re-issues it by hand.
  none,

  /// Tap to try again: a storage-node fill that failed and may work now.
  retry,

  /// Tap to open Settings > Storage node: only a node of ours brings the file.
  nodeSettings,
}

/// The caption under the file name, and what the control does.
class FileCardStatus {
  /// Null in the default state: the card keeps its ordinary size line.
  final String? caption;
  final FileCardControl control;

  const FileCardStatus({required this.control, this.caption});

  bool get hasCaption => caption != null;

  @override
  bool operator ==(Object other) =>
      other is FileCardStatus &&
      other.caption == caption &&
      other.control == control;

  @override
  int get hashCode => Object.hash(caption, control);

  @override
  String toString() => 'FileCardStatus($control, $caption)';
}

/// The retention policy removed the file, so nobody can serve it again.
const String kFileCardExpiredCaption =
    "Removed by this server's retention policy";

/// The media budget removed the bytes to save space (S10); a tap fetches them again.
const String kFileCardEvictedCaption = 'Removed from this device to save space';

/// Nobody who has the file is reachable: the channel wording.
const String kFileCardWaitingCaption = 'Waiting for a peer who has this file';

/// A request is out and unanswered.
const String kFileCardRequestingCaption = 'Requesting...';

/// The DM wording for [kFileCardWaitingCaption]: exactly one person can serve
/// the file, so the card names them.
String fileCardOfflineCaption(String name) =>
    '$name is offline. Hollow will fetch it when they return.';

/// A holder answered "I do not have it".
String fileCardGoneCaption(String name) => '$name no longer has this file';

/// Downloading from a storage node: named, since it is the honest half of
/// "downloading" (shown with the progress).
String fileCardNodeCaption(String name) => "Downloading from $name's storage node";
const String kFileCardOwnNodeCaption = 'Downloading from your storage node';
String fileCardNodeGoneCaption(String name) =>
    "$name's storage node no longer has this file";
const String kFileCardOwnNodeGoneCaption =
    'Your storage node no longer has this file';
String fileCardNodeWaitingCaption(String name) =>
    "$name's storage node isn't answering. Hollow will try again.";
const String kFileCardOwnNodeWaitingCaption =
    "Your storage node isn't answering. Hollow will try again.";
String fileCardNodeUnreachableCaption(String name) =>
    "$name's storage node isn't answering";
const String kFileCardOwnNodeUnreachableCaption =
    "Your storage node isn't answering";
String fileCardNodeHomeCaption(String name) =>
    "$name's storage node is on their home network, so you can't reach it from here.";
String fileCardNodeChangedCaption(String name) =>
    "$name's storage node has a new key. Hollow stopped downloading from it.";
const String kFileCardOwnNodeChangedCaption =
    'Your storage node has a new key. Check it in Settings.';
const String kFileCardOwnNodeUnsetCaption =
    'Connect your storage node to download this file.';
String fileCardNodeOfferCaption(String name) =>
    "This file is on $name's storage node. To download it, accept their storage offer.";
String fileCardNodePendingCaption(String name) =>
    "Not on $name's storage node yet. Hollow will try again.";
const String kFileCardOwnNodePendingCaption =
    'Not on your storage node yet. Hollow will try again.';
const String kFileCardBrokenCaption =
    "This file is damaged, so Hollow won't download it";
const String kFileCardNoSpaceCaption =
    'Not enough free space to download this file';

/// The caption and control for [attachment], given its live [transfer] row.
///
/// [nameOf] maps a MASTER identity to a display name and is only ever called
/// with the availability peer, so a caller may resolve that one profile alone.
/// Precedence runs most certain first: expired row, then Rust's ask walk, then
/// a file the media budget removed (only while nothing is live on the row), then
/// the plain Download button.
/// Idle path only: a transfer in flight draws progress, a complete one content.
FileCardStatus fileCardStatus({
  required FileAttachment attachment,
  FileTransferState? transfer,
  required String Function(String master) nameOf,
}) {
  if (attachment.isExpired) {
    return const FileCardStatus(
      control: FileCardControl.none,
      caption: kFileCardExpiredCaption,
    );
  }

  final availability = transfer?.availability;
  if (availability != null) {
    final peer = availability.peerId;
    switch (availability.state) {
      case FileAvailabilityState.requesting:
        return const FileCardStatus(
          control: FileCardControl.busy,
          caption: kFileCardRequestingCaption,
        );
      case FileAvailabilityState.waiting:
        // A named peer means a DM, where that one person is offline; no name
        // means a channel, where any member might have it.
        return FileCardStatus(
          control: FileCardControl.none,
          caption: peer.isEmpty
              ? kFileCardWaitingCaption
              : fileCardOfflineCaption(nameOf(peer)),
        );
      case FileAvailabilityState.gone:
        // Without a named peer there is nobody to blame, and "waiting" is the
        // honest half of what we know.
        return FileCardStatus(
          control: FileCardControl.none,
          caption: peer.isEmpty
              ? kFileCardWaitingCaption
              : fileCardGoneCaption(nameOf(peer)),
        );
      case FileAvailabilityState.expired:
        // The row's own flag is authoritative and lands a beat later; this
        // keeps the card honest until it does.
        return const FileCardStatus(
          control: FileCardControl.none,
          caption: kFileCardExpiredCaption,
        );
      case FileAvailabilityState.node:
        return FileCardStatus(
          control: FileCardControl.busy,
          caption: fileCardNodeCaption(nameOf(peer)),
        );
      case FileAvailabilityState.ownNode:
        return const FileCardStatus(
          control: FileCardControl.busy,
          caption: kFileCardOwnNodeCaption,
        );
      case FileAvailabilityState.nodeGone:
        return FileCardStatus(
          control: FileCardControl.none,
          caption: fileCardNodeGoneCaption(nameOf(peer)),
        );
      case FileAvailabilityState.ownNodeGone:
        return const FileCardStatus(
          control: FileCardControl.none,
          caption: kFileCardOwnNodeGoneCaption,
        );
      case FileAvailabilityState.nodePending:
        return FileCardStatus(
          control: FileCardControl.none,
          caption: fileCardNodePendingCaption(nameOf(peer)),
        );
      case FileAvailabilityState.ownNodePending:
        return const FileCardStatus(
          control: FileCardControl.none,
          caption: kFileCardOwnNodePendingCaption,
        );
      case FileAvailabilityState.nodeWaiting:
        return FileCardStatus(
          control: FileCardControl.none,
          caption: fileCardNodeWaitingCaption(nameOf(peer)),
        );
      case FileAvailabilityState.ownNodeWaiting:
        return const FileCardStatus(
          control: FileCardControl.none,
          caption: kFileCardOwnNodeWaitingCaption,
        );
      case FileAvailabilityState.nodeUnreachable:
        return FileCardStatus(
          control: FileCardControl.retry,
          caption: fileCardNodeUnreachableCaption(nameOf(peer)),
        );
      case FileAvailabilityState.ownNodeUnreachable:
        return const FileCardStatus(
          control: FileCardControl.retry,
          caption: kFileCardOwnNodeUnreachableCaption,
        );
      case FileAvailabilityState.nodeHome:
        return FileCardStatus(
          control: FileCardControl.retry,
          caption: fileCardNodeHomeCaption(nameOf(peer)),
        );
      case FileAvailabilityState.nodeChanged:
        return FileCardStatus(
          control: FileCardControl.none,
          caption: fileCardNodeChangedCaption(nameOf(peer)),
        );
      case FileAvailabilityState.ownNodeChanged:
        return const FileCardStatus(
          control: FileCardControl.none,
          caption: kFileCardOwnNodeChangedCaption,
        );
      case FileAvailabilityState.ownNodeUnset:
        return const FileCardStatus(
          control: FileCardControl.nodeSettings,
          caption: kFileCardOwnNodeUnsetCaption,
        );
      case FileAvailabilityState.nodeOffer:
        // S8 adds the control that opens the offer.
        return FileCardStatus(
          control: FileCardControl.none,
          caption: fileCardNodeOfferCaption(nameOf(peer)),
        );
      case FileAvailabilityState.broken:
        return const FileCardStatus(
          control: FileCardControl.none,
          caption: kFileCardBrokenCaption,
        );
      case FileAvailabilityState.noSpace:
        return const FileCardStatus(
          control: FileCardControl.retry,
          caption: kFileCardNoSpaceCaption,
        );
    }
  }

  // Only with nothing live on the row: once tapped, the walk above speaks.
  final isComplete = attachment.isComplete || (transfer?.isComplete ?? false);
  if (attachment.isEvicted &&
      !isComplete &&
      (transfer?.chunksReceived ?? 0) == 0) {
    return const FileCardStatus(
      control: FileCardControl.download,
      caption: kFileCardEvictedCaption,
    );
  }

  return const FileCardStatus(control: FileCardControl.download);
}

/// What the message hover bar (and the mobile long-press sheet, and the
/// right-click menu) offers for a file, mirroring the card.
enum FileBarAction {
  /// Today's Download action, labelled `Download`.
  download,

  /// The same action labelled `Try again`: an explicit request makes Rust
  /// re-walk the holders instead of resting on a settled ask.
  tryAgain,

  /// Cancel the outstanding ask; Download here would re-issue a request that
  /// visibly does nothing.
  stopWaiting,

  /// No file action at all: retention removed it, so nobody can serve it.
  none,
}

/// The bar's action for [attachment], from the same status the card draws.
///
/// The card's control is the source of truth; only `none` needs the raw
/// availability state to tell a queued ask from a dead one from a removal.
FileBarAction fileBarAction({
  required FileAttachment attachment,
  FileTransferState? transfer,
}) {
  // The caption is unused here, so no name has to be resolved.
  final status = fileCardStatus(
    attachment: attachment,
    transfer: transfer,
    nameOf: _asIs,
  );
  switch (status.control) {
    case FileCardControl.download:
      return FileBarAction.download;
    case FileCardControl.retry:
      // A storage node that stopped answering, or a full disk: asking again
      // is a deliberate retry, not a first download.
      return transfer?.availability == null
          ? FileBarAction.download
          : FileBarAction.tryAgain;
    case FileCardControl.nodeSettings:
      // The card itself opens the setting; from here the holders are asked again.
      return FileBarAction.tryAgain;
    case FileCardControl.busy:
      return FileBarAction.stopWaiting;
    case FileCardControl.none:
      if (attachment.isExpired) return FileBarAction.none;
      switch (transfer?.availability?.state) {
        case FileAvailabilityState.waiting:
        case FileAvailabilityState.nodeWaiting:
        case FileAvailabilityState.ownNodeWaiting:
          return FileBarAction.stopWaiting;
        case FileAvailabilityState.gone:
        case FileAvailabilityState.nodePending:
        case FileAvailabilityState.ownNodePending:
        case FileAvailabilityState.nodeGone:
        case FileAvailabilityState.ownNodeGone:
          return FileBarAction.tryAgain;
        default:
          return FileBarAction.none;
      }
  }
}

String _asIs(String master) => master;

/// Whether a message menu offers Download for [attachment] at all: never for a
/// file retention removed, which no request can bring back.
bool attachmentDownloadable(FileAttachment attachment) =>
    !attachment.isExpired;

/// The wording for [action], shared by the hover bar, the message menu and the
/// mobile action sheet so the three can never drift.
///
/// [download] lets a surface keep its own name for the plain action; the honest
/// states read the same everywhere.
String fileBarActionLabel(FileBarAction action,
        {String download = 'Download'}) =>
    switch (action) {
      FileBarAction.download => download,
      FileBarAction.tryAgain => 'Try again',
      FileBarAction.stopWaiting => 'Stop waiting for this file',
      FileBarAction.none => '',
    };


// Our own post on its way to our storage node (S7). Only this device's rows
// reach here: the device that sent a post is the one that uploads it.

/// Our large send before its post exists: Hollow still reads and seals the file.
const String kOwnSendPreparing = 'Preparing to send. Keep Hollow open.';
/// A large send that ended without a post, for a reason with no words of its own.
const String kOwnSendFailed = "This file wasn't sent.";

/// The same for one file of an album, which has to say which.
String ownSendFailedCaption(String fileName) => '"$fileName" wasn\'t sent.';

/// On that file's own tile.
const String kOwnSendFailedMark = 'Not sent';
const String kOwnPlacementCopying = 'Copying to your storage node';
const String kOwnPlacementCopyingNodeOnly =
    "Copying to your storage node. Keep Hollow open until it's done.";
const String kOwnPlacementPlaced = 'On your storage node';
const String kOwnPlacementUnreachable =
    "Your storage node isn't answering. Hollow will try again.";
const String kOwnPlacementFull =
    'Your storage node has no room right now. Hollow will try again.';
const String kOwnPlacementDaily =
    "Your storage node's daily upload limit is used up. Hollow will try again tomorrow.";
const String kOwnPlacementTooBig = 'This file is too big for your storage node';
const String kOwnPlacementRefused =
    "Your storage node doesn't accept uploads from this device";
const String kOwnPlacementFailed =
    "Hollow couldn't copy this file to your storage node";
/// A node-only post on our node whose friend has not accepted our node yet.
String ownPlacementUnansweredCaption(String name) =>
    'On your storage node. $name gets this file once they accept your offer.';

String ownPlacementDeclinedCaption(String name) =>
    "$name doesn't use your storage node, so they can't get this file";

/// A node-only post on our node whose friend has no offer from us to accept.
String ownPlacementNotOfferedCaption(String name) =>
    "You don't offer $name your storage node, so they can't get this file";

/// What the line under our own post offers.
enum OwnPlacementAction {
  none,

  /// Re-arm the upload (`storage_node_retry_placement`).
  tryAgain,
}

/// The line under our own post: what its copy on our storage node is doing.
class OwnPlacementStatus {
  final String caption;
  final OwnPlacementAction action;

  /// 0..1 while bytes move, else null.
  final double? progress;

  /// The quiet, settled state (placed): drawn in the faded tier.
  final bool settled;

  /// Nothing was sent: drawn in the error colour.
  final bool failed;

  const OwnPlacementStatus({
    required this.caption,
    this.action = OwnPlacementAction.none,
    this.progress,
    this.settled = false,
    this.failed = false,
  });

  @override
  bool operator ==(Object other) =>
      other is OwnPlacementStatus &&
      other.caption == caption &&
      other.action == action &&
      other.progress == progress &&
      other.settled == settled &&
      other.failed == failed;

  @override
  int get hashCode =>
      Object.hash(caption, action, progress, settled, failed);

  @override
  String toString() =>
      'OwnPlacementStatus($caption, $action, $progress)';
}

/// The line for one placement row of OUR post, null when nothing shows (a
/// dropped row of a post the friend got anyway, an unknown state). [friendName]
/// names the DM's other side for
/// the declined wording. Rust's state strings: queued | uploading | waiting |
/// placed | failed | dropped; `why` names the reason.
OwnPlacementStatus? ownPlacementStatus({
  required String state,
  String? why,
  required BigInt sent,
  required BigInt total,
  required bool nodeOnly,
  bool friendDeclined = false,
  bool friendUnanswered = false,
  bool friendOffered = true,
  required String Function() friendName,
}) {
  // A node-only post whose friend turned our node down reaches nobody,
  // wherever the upload stands; the caption says so, and nothing else can.
  if (nodeOnly && friendDeclined) {
    return OwnPlacementStatus(
        caption: ownPlacementDeclinedCaption(friendName()));
  }
  // A dropped job (our node changed or went) never resumes: a node-only post
  // then reaches nobody, and the caption says so.
  if (state == 'dropped') {
    return nodeOnly
        ? const OwnPlacementStatus(caption: kOwnPlacementFailed)
        : null;
  }
  if (why == 'key_changed') {
    return const OwnPlacementStatus(caption: kFileCardOwnNodeChangedCaption);
  }
  final copying = nodeOnly ? kOwnPlacementCopyingNodeOnly : kOwnPlacementCopying;
  switch (state) {
    case 'queued':
      return OwnPlacementStatus(caption: copying);
    case 'uploading':
      final progress = total > BigInt.zero
          ? (sent.toDouble() / total.toDouble()).clamp(0.0, 1.0)
          : null;
      return OwnPlacementStatus(caption: copying, progress: progress);
    case 'placed':
      if (nodeOnly && friendUnanswered) {
        return OwnPlacementStatus(
            caption: friendOffered
                ? ownPlacementUnansweredCaption(friendName())
                : ownPlacementNotOfferedCaption(friendName()));
      }
      return const OwnPlacementStatus(
          caption: kOwnPlacementPlaced, settled: true);
    case 'waiting':
      return switch (why) {
        'unreachable' =>
          const OwnPlacementStatus(caption: kOwnPlacementUnreachable),
        'full' => const OwnPlacementStatus(caption: kOwnPlacementFull),
        'daily' => const OwnPlacementStatus(caption: kOwnPlacementDaily),
        'refused' => const OwnPlacementStatus(caption: kOwnPlacementRefused),
        // Parked for a reason this build does not name: still on its way.
        _ => OwnPlacementStatus(caption: copying),
      };
    case 'failed':
      return switch (why) {
        'too_big' => const OwnPlacementStatus(caption: kOwnPlacementTooBig),
        'refused' => const OwnPlacementStatus(caption: kOwnPlacementRefused),
        _ => const OwnPlacementStatus(
            caption: kOwnPlacementFailed, action: OwnPlacementAction.tryAgain),
      };
  }
  return null;
}

/// Whether sending the same file again can end otherwise: a photo too large to
/// clean stays too large.
bool sendAgainCanWork(String error) => error != 'storage_node:too_big_to_clean';

/// The toast for a send our large path refused, by Rust's `FileFailed` code;
/// null for any other error. [friendName] names the DM's other side.
String? storageNodeSendFailureToast(String error, String Function() friendName) =>
    switch (error) {
      'storage_node:route_changed' =>
        "Your storage node can't take this file right now, so it wasn't sent.",
      'storage_node:route_changed_friend' =>
        "${friendName()} can't get this file from your storage node right now, "
            "so it wasn't sent.",
      'storage_node:no_space' => 'Not enough free space to send this file.',
      'storage_node:source_changed' =>
        "This file changed while Hollow was reading it, so it wasn't sent.",
      'storage_node:too_big_to_clean' =>
        "This file wasn't sent. ${tooBigToCleanReason()}",
      _ => null,
    };
