import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math' show min;
import 'dart:typed_data';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart'
    show TargetPlatform, defaultTargetPlatform;
import 'package:flutter/services.dart' show MethodChannel;
import 'package:flutter/widgets.dart'
    show AppLifecycleListener, AppLifecycleState, WidgetsBinding;
import 'package:flutter_riverpod/flutter_riverpod.dart' show ProviderContainer;
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/app_lock_provider.dart';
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

/// Saves [attachment] through the phone's Save sheet; null when cancelled, or
/// when the app is locked.
///
/// Only a stored WebP goes through memory, because it may have to change format.
/// Anything else, a video above all, is copied a piece at a time.
Future<String?> saveFromPhone(
    ProviderContainer container, FileAttachment attachment) async {
  if (await _coveredByLock(container)) return null;
  if (attachment.isImage && attachment.fileExt.toLowerCase() == 'webp') {
    final copy = await phoneSaveCopy(attachment);
    return saveBytesFromPhone(container, copy.name, copy.bytes);
  }
  final path = attachment.diskPath!;
  return _savePhoneFile(
    container,
    attachment.fileName,
    piece: (offset) => AtRest.readRange(path, offset, _pieceBytes),
    export: (dest) => AtRest.exportTo(path, dest),
  );
}

/// What a phone hands its save sheet for the stored WebP [attachment].
///
/// One that moves leaves as itself under a `.webp` name: turning a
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

/// The desktop Save dialog for a file someone else named; null when cancelled,
/// or when the app is locked.
///
/// The name only seeds a dialog the person confirms; it is made inert anyway,
/// so an accepted suggestion is always one file in the folder the dialog shows.
/// The idle lock can rise behind the open dialog: its answer then waits for the
/// unlock, so nothing is written while locked.
Future<String?> pickSavePathFor(
  ProviderContainer container,
  String fileName, {
  required List<String> allowedExtensions,
  String dialogTitle = 'Save file',
}) async {
  if (container.read(appLockedProvider)) return null;
  final path = await FilePicker.platform.saveFile(
    dialogTitle: dialogTitle,
    fileName: storage_api.safeSaveName(raw: fileName),
    type: FileType.custom,
    allowedExtensions: allowedExtensions,
  );
  if (path != null) await untilUnlocked(container);
  return path;
}

/// The phone Save sheet for [bytes] under a name someone else chose; null when
/// cancelled, or when the app is locked.
Future<String?> saveBytesFromPhone(
  ProviderContainer container,
  String fileName,
  Uint8List bytes,
) =>
    _savePhoneFile(
      container,
      fileName,
      piece: (offset) async => Uint8List.sublistView(
          bytes, offset, min(offset + _pieceBytes, bytes.length)),
      export: (dest) => File(dest).writeAsBytes(bytes),
    );

const _saveSheet = MethodChannel('hollow/save_sheet');

/// What Android copies at a time, so a whole video never sits in memory.
const _pieceBytes = 1 << 20;

/// Whether the lock covers the app, asked once it is on screen: a phone locks as
/// it comes back, so a Save that finished waiting behind the home screen would
/// find it open and put its sheet over the cover.
Future<bool> _coveredByLock(ProviderContainer container) async {
  await _untilOnScreen();
  return container.read(appLockedProvider);
}

Future<void> _untilOnScreen() async {
  final state = WidgetsBinding.instance.lifecycleState;
  if (state == null || state == AppLifecycleState.resumed) return;
  final back = Completer<void>();
  final listener = AppLifecycleListener(onResume: () {
    if (!back.isCompleted) back.complete();
  });
  await back.future;
  listener.dispose();
}

Future<String?> _savePhoneFile(
  ProviderContainer container,
  String fileName, {
  required Future<Uint8List> Function(int offset) piece,
  required Future<void> Function(String dest) export,
}) async {
  final name = storage_api.safeSaveName(raw: fileName);
  if (await _coveredByLock(container)) return null;
  return defaultTargetPlatform == TargetPlatform.iOS
      ? _saveStaged(container, name, export)
      : _saveIntoDocument(container, name, piece);
}

/// Android: the sheet makes the document first and the bytes go straight into
/// it, so no decrypted copy ever sits in the app's own folders.
///
/// Choosing a folder easily outlasts the relock span, so a lock that went up
/// meanwhile holds the writing until it lifts instead of losing the Save.
Future<String?> _saveIntoDocument(
  ProviderContainer container,
  String name,
  Future<Uint8List> Function(int offset) piece,
) async {
  final document =
      await _saveSheet.invokeMethod<String>('pick', {'name': name});
  if (document == null) return null;
  try {
    for (var offset = 0;;) {
      if (await _coveredByLock(container)) await untilUnlocked(container);
      final bytes = await piece(offset);
      if (bytes.isEmpty) break;
      await _saveSheet.invokeMethod<void>('write', bytes);
      offset += bytes.length;
    }
    await _saveSheet.invokeMethod<void>('finish');
    return document;
  } catch (_) {
    await _saveSheet.invokeMethod<void>('drop').catchError((_) {});
    rethrow;
  }
}

/// iOS: the sheet copies a real file, so [export] puts a decrypted one in the
/// app's private temp folder, which a wipe empties too. It goes with the sheet,
/// and the sheet closes when the lock rises.
Future<String?> _saveStaged(
  ProviderContainer container,
  String name,
  Future<void> Function(String dest) export,
) async {
  await sweepStaleSaveStages();
  final stage = Directory(p.join((await getTemporaryDirectory()).path,
      '.save_${DateTime.now().microsecondsSinceEpoch}'));
  await stage.create(recursive: true);
  try {
    final copy = p.join(stage.path, name);
    await export(copy);
    if (await _coveredByLock(container)) return null;
    final lock = container.listen<bool>(appLockedProvider, (_, locked) {
      if (locked) {
        _saveSheet.invokeMethod<void>('close').catchError((_) {});
      }
    });
    try {
      return await _saveSheet.invokeMethod<String>('save', {'path': copy});
    } finally {
      lock.close();
    }
  } finally {
    try {
      await stage.delete(recursive: true);
    } catch (_) {}
  }
}

final _saveStageName = RegExp(r'^\.save_\d+$');

/// Removes iOS Save staging folders a killed app left behind, each holding a
/// plaintext copy of a received file. Runs at launch and before every stage.
/// Through 0.15.1 they sat in the documents folder.
Future<void> sweepStaleSaveStages() async {
  for (final parent in [
    getTemporaryDirectory,
    getApplicationDocumentsDirectory,
  ]) {
    try {
      await for (final entry in (await parent()).list(followLinks: false)) {
        if (entry is Directory &&
            _saveStageName.hasMatch(p.basename(entry.path))) {
          try {
            await entry.delete(recursive: true);
          } catch (_) {}
        }
      }
    } catch (_) {}
  }
}
