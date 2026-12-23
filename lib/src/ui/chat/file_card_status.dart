import 'package:flutter/widgets.dart' show StringCharacters;
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/unsent_files_provider.dart';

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

/// No peer holds the file, but a newer Hollow also put it on a storage node,
/// which this build cannot read.
const String kFileCardNeedsUpdateCaption = 'Update Hollow to download this file';

/// The retention policy removed the file, so nobody can serve it again.
const String kFileCardExpiredCaption =
    "Removed by this server's retention policy";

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

/// The caption and control for [attachment], given its live [transfer] row.
///
/// [nameOf] maps a MASTER identity to a display name and is only ever called
/// with the availability peer, so a caller may resolve that one profile alone.
/// Precedence runs most certain first: expired row, then Rust's ask walk, then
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
          caption: attachment.nodePinned
              ? kFileCardNeedsUpdateCaption
              : peer.isEmpty
                  ? kFileCardWaitingCaption
                  : fileCardOfflineCaption(nameOf(peer)),
        );
      case FileAvailabilityState.gone:
        // Without a named peer there is nobody to blame, and "waiting" is the
        // honest half of what we know.
        return FileCardStatus(
          control: FileCardControl.none,
          caption: attachment.nodePinned
              ? kFileCardNeedsUpdateCaption
              : peer.isEmpty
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
    }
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
    case FileCardControl.busy:
      return FileBarAction.stopWaiting;
    case FileCardControl.none:
      if (attachment.isExpired) return FileBarAction.none;
      switch (transfer?.availability?.state) {
        case FileAvailabilityState.waiting:
          return FileBarAction.stopWaiting;
        case FileAvailabilityState.gone:
          return FileBarAction.tryAgain;
        default:
          return FileBarAction.none;
      }
  }
}

String _asIs(String master) => master;

// Our own file that the node did not send. The reasons arrive in Rust's words
// (`FileFailed`, `file_handler.rs`), pinned by `test/unsent_file_test.dart`.

/// On an album tile, which has no room for more.
const String kNotSentMark = 'Not sent';

const String kRefusedDetails =
    'Could not remove the location and camera details from this file, so it was not sent';
const String kRefusedImage =
    "Hollow can't send this image because it is too large or damaged.";
const String kRefusedMediaOnly =
    'This is a media-only channel. Only images, GIFs, and videos can be posted';
const String kRefusedTooLarge = 'File too large (';
const String kRefusedCaption = 'This message is too long to send.';
const String kRefusedSlowMode = 'Slow mode is on.';
const String kRefusedPosting =
    "You don't have permission to post in this channel";
const String kRefusedMuted = 'You are muted on this server';
const String kRefusedChatOff = 'Text chat is off in this voice room';
const String kRefusedRead = 'Failed to read file';
const String kRefusedSave = 'Failed to save the file';

/// Whether sending the same file to the same place can end otherwise: what the
/// file itself is refused for stays.
bool canSendAgain(String error) =>
    error != kRefusedDetails &&
    error != kRefusedImage &&
    error != kRefusedMediaOnly &&
    error != kRefusedCaption &&
    !error.startsWith(kRefusedTooLarge);

/// Why a file was not sent, in one sentence that still holds days later; null
/// when there is nothing to add to that it was not.
String? notSentReason(String error) {
  if (error.startsWith(kRefusedTooLarge)) {
    final mb = RegExp(r'\((\d+)MB limit\)').firstMatch(error)?.group(1);
    return mb == null ? null : 'Files here can be up to $mb MB.';
  }
  if (error.startsWith(kRefusedSlowMode)) return 'Slow mode was on.';
  if (error.startsWith(kRefusedRead)) return "Hollow couldn't open the file.";
  if (error.startsWith(kRefusedSave)) {
    return "Hollow couldn't save its own copy. This device may be out of space.";
  }
  return switch (error) {
    kRefusedDetails =>
      "Hollow couldn't remove the location and camera details from it.",
    kRefusedImage => 'The image is too large or damaged.',
    kRefusedMediaOnly => 'This channel only takes images, GIFs and videos.',
    kRefusedCaption => 'The message text is too long.',
    kRefusedPosting => "You couldn't post in this channel.",
    kRefusedMuted => 'You were muted on this server.',
    kRefusedChatOff => 'Text chat was off in this voice room.',
    _ => null,
  };
}

/// [name] cut in the middle once it would take the line over: the start tells
/// the file, the end its kind.
String _shortName(String name) {
  final chars = name.characters;
  if (chars.length <= 36) return name;
  return '${chars.take(22)}\u2026${chars.takeLast(12)}';
}

/// The line under [files], ours and not sent (at least one). [named] tells which
/// file of an album it is about.
String notSentCaption(List<UnsentFile> files, {bool named = false}) {
  final what = files.length > 1
      ? "${files.length} files weren't sent."
      : named
          ? '"${_shortName(files.single.name)}" wasn\'t sent.'
          : "This file wasn't sent.";
  final reasons = {for (final f in files) notSentReason(f.error)};
  final reason = reasons.length == 1 ? reasons.single : null;
  return reason == null ? what : '$what $reason';
}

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
