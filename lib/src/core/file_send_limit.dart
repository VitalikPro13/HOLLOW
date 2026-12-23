/// The largest file Hollow sends, matching Rust's `DEFAULT_MAX_FILE_SIZE`.
/// Anything bigger is refused at every send site, except a DM or Saved messages
/// file our own storage node carries.
const int kMaxFileSendBytes = 34 * 1024 * 1024;

/// The largest picture file Hollow shows (Rust's `image_check::Budget::PEER`);
/// a storage node can carry one over the send limit.
const int kMaxShownImageBytes = 128 * 1024 * 1024;

bool fileTooLargeToSend(int sizeBytes) => sizeBytes > kMaxFileSendBytes;

/// Rust's words for a file over the limit (`file_handler::handle_send_file`),
/// for one refused before Rust sees it.
const String kFileTooLargeError =
    'File too large (${kMaxFileSendBytes ~/ (1024 * 1024)}MB limit)';

/// The notice for one file left out for its size.
String fileTooLargeNotice(String name) =>
    '"$name" is too big to send. Hollow sends files up to 34 MB.';

/// The notice for [count] files left out for their size.
String filesTooLargeNotice(int count) =>
    '$count files are too big to send. Hollow sends files up to 34 MB.';

/// The notice for [count] files over the limit, in a DM where our storage
/// node carries such files: no 34 MB claim, some may go through the node.
String nodeFilesRefusedNotice(int count) =>
    '$count files can\'t be sent through your storage node.';

/// The largest photo or raw the large send cleans (Rust's
/// `strip_stream::WHOLE_MAX`); a video or a movie of sound of any size is
/// cleaned.
const int kCleanInMemoryMaxBytes = 256 * 1024 * 1024;

/// The notice for a recorded voice message past the limit.
const String kVoiceMessageTooLargeNotice =
    'This voice message is too big to send. Hollow sends files up to 34 MB.';

/// A size as the refusal lines write it ("40 MB", "1.5 GB").
String fileSizeLabel(int bytes) {
  final mb = bytes / (1024 * 1024);
  if (mb >= 1024) return '${(mb / 1024).toStringAsFixed(1)} GB';
  return '${mb.toStringAsFixed(0)} MB';
}

/// Why one DM or Saved messages file over the limit is not sent although we
/// have a storage node: [why] is Rust's `SendRouteFfi.why` for a "refused"
/// route, [friendName] the DM's other side. [nodeForNobody]: the friend was not
/// offered the node because nobody is, so the line says where to change that.
/// Anything unknown, and no node at all, reads as [fileTooLargeNotice].
String largeFileRefusedNotice({
  required String fileName,
  required String? why,
  int? limitBytes,
  required String friendName,
  bool nodeForNobody = false,
}) {
  final name = friendName.isEmpty ? 'They' : friendName;
  switch (why) {
    case 'over_limit':
      if (limitBytes == null || limitBytes <= 0) break;
      return '"$fileName" is too big to send. Your storage node takes files '
          'up to ${fileSizeLabel(limitBytes)}.';
    case 'node_down':
      return '"$fileName" can\'t be sent right now because your storage node '
          'isn\'t answering.';
    case 'node_full':
    case 'too_big':
      return '"$fileName" is too big for the space left on your storage node.';
    case 'too_big_to_clean':
      return '"$fileName" is too big to send. ${tooBigToCleanReason(limitBytes)}';
    case 'no_space':
      return '"$fileName" needs more free space on this device before it can '
          'be sent.';
    case 'declined':
      return '"$fileName" is too big to send. $name doesn\'t use your storage '
          'node.';
    case 'not_offered' when nodeForNobody:
      return '"$fileName" is too big to send. To send it, let '
          '${friendName.isEmpty ? 'them' : friendName} use your storage node '
          'in Security settings.';
    case 'not_offered':
      return '"$fileName" is too big to send. $name can get big files once you '
          'offer them your storage node.';
    case 'home_only':
      return '"$fileName" is too big to send. $name can\'t reach your storage '
          'node from outside your network.';
  }
  return fileTooLargeNotice(fileName);
}

/// The action on the `not_offered` refusal: offers our node to that friend.
const kNodeOfferAction = 'Offer';

/// The action on that refusal while nobody may use our node: opens
/// Security on the setting that decides who may.
const kNodeOpenSettings = 'Open settings';

/// What a screen reader hears for the two: the button alone names neither the
/// friend nor the setting.
String nodeOfferActionLabel(String friendName) =>
    'Offer your storage node to ${friendName.isEmpty ? 'them' : friendName}';
const kNodeOpenSettingsLabel =
    'Open settings to choose who may use your storage node';

/// After that Offer: the file still waits for the friend's accept.
String nodeOfferedNotice(String friendName) =>
    'You offered ${friendName.isEmpty ? 'them' : friendName} your storage '
    'node. Send the file again once they accept.';

/// Why a photo or raw over [limitBytes] (Rust's bound when it names one) is
/// not sent through the node. It names only those kinds: a video or a movie of
/// sound of any size is cleaned.
String tooBigToCleanReason([int? limitBytes]) {
  final limit =
      (limitBytes ?? 0) > 0 ? limitBytes! : kCleanInMemoryMaxBytes;
  return "Hollow can't remove location and camera details from photos over "
      '${fileSizeLabel(limit)}.';
}
