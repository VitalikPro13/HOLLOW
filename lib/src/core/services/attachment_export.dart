import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:file_picker/file_picker.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/ui/components/animated_gif_image.dart'
    show isAnimatedImageBytes;
import 'package:path/path.dart' as p;
import 'package:path_provider/path_provider.dart';

import 'at_rest.dart';

/// Copies the attachment at [diskPath] out to [destPath], decrypting on the way.
///
/// The one Save-as path for every surface. Rethrows so the caller can say what
/// failed; the copy it leaves outside the data root is plaintext.
Future<void> exportAttachmentTo(String diskPath, String destPath) async {
  await AtRest.exportTo(diskPath, destPath);
}

/// The Save-as confirmation, which has to say the copy is no longer protected.
String exportedCopyMessage(String destPath) =>
    'Saved an unprotected copy to ${_folderOf(destPath)}';

String _folderOf(String destPath) {
  try {
    return p.basename(File(destPath).parent.path);
  } catch (_) {
    return destPath;
  }
}

String _baseName(String fileName) => fileName.contains('.')
    ? fileName.substring(0, fileName.lastIndexOf('.'))
    : fileName;

/// Bytes a suggested name may take: Rust `safe_file_name` keeps 200 UTF-8 bytes
/// and may prefix one `_` (a reserved device name) before cutting again.
const _maxSaveNameBytes = 199;

/// [base] with the extension Save chose, the base shortened (whole characters)
/// so the cut a long name gets never lands in that extension.
String _named(String base, String ext) {
  final room = _maxSaveNameBytes - utf8.encode('.$ext').length;
  var used = 0;
  final kept = StringBuffer();
  for (final rune in base.runes) {
    final size = utf8.encode(String.fromCharCode(rune)).length;
    if (used + size > room) break;
    used += size;
    kept.writeCharCode(rune);
  }
  return '$kept.$ext';
}

/// The name a desktop Save dialog suggests for [attachment].
///
/// Every send stores a picture as WebP under its original name, so a stored
/// WebP defaults to that name's format where Save writes it as it was: a sent
/// GIF as an animated GIF, a WebP as its own bytes (#195). Anything else
/// defaults to PNG, an animated one as APNG.
String saveAsDefaultName(FileAttachment attachment) {
  if (!attachment.isImage) return attachment.fileName;
  final name = attachment.fileName;
  final base = _baseName(name);
  final stored = attachment.fileExt.toLowerCase();
  final original =
      name.contains('.') ? name.split('.').last.toLowerCase() : '';
  if (stored == 'gif' || (stored == 'webp' && original == 'gif')) {
    return _named(base, 'gif');
  }
  if (stored == 'webp' && original == 'webp') return _named(base, 'webp');
  // A photo sent as a JPEG comes back as one: the stored copy is a JPEG or a
  // still WebP, and either saves as a JPEG without losing anything it showed.
  if (original == 'jpg' || original == 'jpeg') return _named(base, original);
  return _named(base, 'png');
}

/// What a phone hands its save sheet for [attachment] (the sheet takes bytes).
///
/// A stored WebP that moves leaves as itself under a `.webp` name: turning a
/// long clip into a PNG took tens of seconds and could pass the size cap, and
/// the Files apps on both phones keep a WebP as it is. A still one becomes a
/// PNG; when that fails the stored bytes go instead, so a phone can always
/// save what it shows.
Future<({Uint8List bytes, String name})> phoneSaveCopy(
  FileAttachment attachment, {
  Future<Uint8List> Function(String path)? toPng,
}) async {
  final path = attachment.diskPath!;
  final stored = await AtRest.read(path);
  if (!attachment.isImage || attachment.fileExt.toLowerCase() != 'webp') {
    return (bytes: stored, name: attachment.fileName);
  }
  final base = _baseName(attachment.fileName);
  if (isAnimatedImageBytes(stored)) {
    return (bytes: stored, name: _named(base, 'webp'));
  }
  try {
    final png = await (toPng ?? _storedAsPng)(path);
    return (bytes: png, name: _named(base, 'png'));
  } catch (_) {
    return (bytes: stored, name: _named(base, 'webp'));
  }
}

Future<Uint8List> _storedAsPng(String path) =>
    network_api.convertImageFormat(sourcePath: path, targetFormat: 'png');

final _savingFiles = <String>{};

/// Runs [save] unless a Save of [fileId] is already under way, and says
/// whether it ran: a second tap would convert the same picture twice.
Future<bool> oneSavePerFile(String fileId, Future<void> Function() save) async {
  if (!_savingFiles.add(fileId)) return false;
  try {
    await save();
    return true;
  } finally {
    _savingFiles.remove(fileId);
  }
}

/// The desktop Save dialog for a file someone else named; null when cancelled.
///
/// The name only seeds a dialog the person confirms; it is made inert anyway,
/// so an accepted suggestion is always one file in the folder the dialog shows.
Future<String?> pickSavePathFor(
  String fileName, {
  required List<String> allowedExtensions,
  String dialogTitle = 'Save file',
}) =>
    FilePicker.platform.saveFile(
      dialogTitle: dialogTitle,
      fileName: storage_api.safeSaveName(raw: fileName),
      type: FileType.custom,
      allowedExtensions: allowedExtensions,
    );

/// The phone Save sheet for [bytes] under a name someone else chose; null when
/// cancelled.
///
/// iOS's picker first writes `Documents/<name>`, deleting whatever is already
/// there (our `hollow` folder included), so the copy is staged in a folder of
/// its own, which goes once the sheet closes and takes the plaintext with it.
Future<String?> saveBytesFromPhone(
  String fileName,
  Uint8List bytes, {
  String dialogTitle = 'Save file',
}) async {
  final name = storage_api.safeSaveName(raw: fileName);
  if (!Platform.isIOS) {
    return FilePicker.platform
        .saveFile(dialogTitle: dialogTitle, fileName: name, bytes: bytes);
  }
  await sweepStaleSaveStages();
  final stageName = '.save_${DateTime.now().microsecondsSinceEpoch}';
  final stage = Directory(
      p.join((await getApplicationDocumentsDirectory()).path, stageName));
  await stage.create();
  try {
    return await FilePicker.platform.saveFile(
        dialogTitle: dialogTitle, fileName: '$stageName/$name', bytes: bytes);
  } finally {
    try {
      await stage.delete(recursive: true);
    } catch (_) {}
  }
}

final _saveStageName = RegExp(r'^\.save_\d+$');

/// Removes iOS Save staging folders a killed app left behind, each holding a
/// plaintext copy of a received file. Runs at launch and before every stage.
Future<void> sweepStaleSaveStages() async {
  if (!Platform.isIOS) return;
  try {
    final docs = await getApplicationDocumentsDirectory();
    await for (final entry in docs.list(followLinks: false)) {
      if (entry is Directory && _saveStageName.hasMatch(p.basename(entry.path))) {
        try {
          await entry.delete(recursive: true);
        } catch (_) {}
      }
    }
  } catch (_) {}
}
