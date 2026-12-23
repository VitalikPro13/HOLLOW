/// The largest file Hollow sends, matching Rust's `DEFAULT_MAX_FILE_SIZE`.
/// Anything bigger is refused at every send site until Storage Nodes carry it.
const int kMaxFileSendBytes = 34 * 1024 * 1024;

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

/// The notice for a recorded voice message past the limit.
const String kVoiceMessageTooLargeNotice =
    'This voice message is too big to send. Hollow sends files up to 34 MB.';
