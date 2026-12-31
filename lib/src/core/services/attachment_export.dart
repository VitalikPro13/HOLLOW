import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math' show min;
import 'dart:typed_data';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart'
    show TargetPlatform, defaultTargetPlatform, visibleForTesting;
import 'package:flutter/services.dart' show MethodChannel;
import 'package:flutter/widgets.dart'
    show AppLifecycleListener, AppLifecycleState, WidgetsBinding;
import 'package:flutter_riverpod/flutter_riverpod.dart' show ProviderContainer;
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/app_lock_provider.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/ui/components/animated_gif_image.dart'
    show isAnimatedImageBytes;
import 'package:path/path.dart' as p;
import 'package:path_provider/path_provider.dart';

import 'at_rest.dart';
import 'picked_copies.dart';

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
  // Sent through a storage node as it was (a HEIC or raw photo over the send
  // limit): Save copies those bytes, so the name must not claim a PNG.
  if (original.isNotEmpty && original == stored) return _named(base, stored);
  return _named(base, 'png');
}

/// Why a picture or video went to the Files sheet rather than Photos.
enum PhotosRefusal {
  /// The person turned Photos access off.
  off,

  /// The device does not allow it (Screen Time, a management profile), so
  /// there is no setting the person can change.
  restricted,
}

/// What a phone Save did with its copy.
class PhoneSave {
  const PhoneSave._(
      {this.document, this.inPhotos = false, this.notPhotos, this.busy = false});

  static const nothing = PhoneSave._();

  /// The document the system's sheet made; null when it went to Photos or
  /// nowhere.
  final String? document;

  /// The copy is in the photo library.
  final bool inPhotos;

  /// Set when a picture or video went to the Files sheet only because Photos
  /// would not take it from Hollow.
  final PhotosRefusal? notPhotos;

  /// Nothing saved: every image check slot was taken, and a moment later
  /// Photos would take the picture. Not sent to the Files sheet for that.
  final bool busy;

  bool get saved => inPhotos || document != null;
}

const kSavedToPhotos = 'Saved to Photos';
const kPhotosOff =
    'Photos access is off. Turn it on in Settings > Privacy & Security > Photos.';
const kPhotosOffSaved =
    'Saved to Files because Photos access is off. Turn it on in Settings > Privacy & Security > Photos.';
const kPhotosRestricted = "This device doesn't allow saving to Photos.";
const kPhotosRestrictedSaved =
    "Saved to Files because this device doesn't allow saving to Photos.";
const kPreparingPicture = 'Preparing the picture...';

/// What an iPhone's Save says while the copy its sheet or Photos needs is made.
const kPreparingFile = 'Preparing the file...';

/// What a Save says while the copy is written where the person chose.
const kSavingFile = 'Saving the file...';

/// Rust's `SAVE_BUSY` (node/image_gate.rs).
const kSaveBusy =
    'Hollow is busy checking other pictures. Try saving again in a moment.';

/// The toast for a finished phone Save; null when there is nothing to say.
String? phoneSaveMessage(PhoneSave save) {
  if (save.inPhotos) return kSavedToPhotos;
  if (save.busy) return kSaveBusy;
  return switch (save.notPhotos) {
    PhotosRefusal.off => save.saved ? kPhotosOffSaved : kPhotosOff,
    PhotosRefusal.restricted =>
      save.saved ? kPhotosRestrictedSaved : kPhotosRestricted,
    null => save.saved ? 'File saved' : null,
  };
}

/// Told what a slow step of a Save is doing, then null once that step ended.
typedef SaveBusy = void Function(String? message);

/// How long a step of a Save runs before it says it is busy.
const kPreparingAfter = Duration(seconds: 1);

/// Starts the [kPreparingAfter] timer. A test takes the callback and runs it
/// itself, since a real second under load says nothing about the code.
@visibleForTesting
Timer Function(Duration after, void Function() callback) debugPreparingTimer =
    Timer.new;

/// Runs [work], a step of a Save, and has [onBusy] say [message] once it has
/// taken [kPreparingAfter].
Future<T> sayingWhenSlow<T>(
    String message, SaveBusy? onBusy, Future<T> Function() work) async {
  if (onBusy == null) return work();
  var said = false;
  final slow = debugPreparingTimer(kPreparingAfter, () {
    said = true;
    onBusy(message);
  });
  try {
    return await work();
  } finally {
    slow.cancel();
    if (said) onBusy(null);
  }
}

/// Saves [attachment] through the phone's Save sheet, or into Photos on an
/// iPhone when it is a picture or a video Photos can take. Nothing when
/// cancelled, or when the app is locked.
///
/// Photos takes a picture only as Hollow's own re-encode, made by the image
/// gate: PNG, JPEG for a photo sent as one, GIF for one that moves. A picture
/// the gate refuses, or one that fails to convert, goes to the Files sheet as
/// before. [onBusy] hears of each step that takes longer than [kPreparingAfter].
///
/// Only a stored WebP bound for the Files sheet goes through memory, because
/// it may have to change format. Anything else, a video above all or a WebP
/// over the send limit, is copied a piece at a time as it is.
Future<PhoneSave> saveFromPhone(
  ProviderContainer container,
  FileAttachment attachment, {
  SaveBusy? onBusy,
}) async {
  // The media budget may run while a sheet is open, and Android reads the file
  // only once the person has chosen a folder.
  final letGo = AtRest.keep(attachment.diskPath!);
  try {
    return await _saveFromPhone(container, attachment, onBusy);
  } finally {
    letGo();
  }
}

Future<PhoneSave> _saveFromPhone(
  ProviderContainer container,
  FileAttachment attachment,
  SaveBusy? onBusy,
) async {
  if (await _coveredByLock(container)) return PhoneSave.nothing;
  final video = _photosVideo(attachment);
  var access = _Photos.unknown;
  if (video != null) {
    // Asked before anything is decrypted: the first ask is a system prompt.
    final asked = await _photosAccess(container);
    if (asked == null) return PhoneSave.nothing;
    access = asked;
  }
  if (video == false && access == _Photos.allowed) {
    final tried = await _pictureIntoPhotos(container, attachment, onBusy);
    if (tried.done != null) return tried.done!;
    access = tried.access;
  }
  final refusal = access.refusal;
  final path = attachment.diskPath!;
  final webp =
      attachment.isImage && attachment.fileExt.toLowerCase() == 'webp';
  if (webp && AtRest.fitsRead(path)) {
    final copy = await phoneSaveCopy(attachment);
    return _savePhoneFile(container, copy.name,
        piece: _pieceOf(copy.bytes),
        export: (dest) => File(dest).writeAsBytes(copy.bytes),
        notPhotos: refusal,
        onBusy: onBusy);
  }
  return _savePhoneFile(
    container,
    webp ? _named(_baseName(attachment.fileName), 'webp') : attachment.fileName,
    piece: (offset) => AtRest.readRange(path, offset, _pieceBytes),
    export: (dest) => AtRest.exportTo(path, dest),
    photosVideo: video == true && access == _Photos.allowed,
    notPhotos: refusal,
    onBusy: onBusy,
  );
}

/// The format Photos gets [attachment] in: GIF when it moves, JPEG for a photo
/// sent as one, else PNG. Judged from the stored file's head, never read whole.
Future<String> _photosFormat(FileAttachment attachment) async {
  final head = await AtRest.readRange(attachment.diskPath!, 0, _headBytes);
  if (isAnimatedImageBytes(head)) return 'gif';
  final name = attachment.fileName.toLowerCase();
  if (name.endsWith('.jpg') || name.endsWith('.jpeg')) return 'jpg';
  return 'png';
}

/// Enough of a picture to see whether it moves: the WebP and GIF marks sit in
/// the first bytes and an APNG's `acTL` before its first frame.
const _headBytes = 64 * 1024;

/// A picture into Photos as Hollow's own re-encode, through a stage Rust writes
/// straight to. `done` is null when the Files sheet should take over, with
/// what Photos said in `access`.
Future<({PhoneSave? done, _Photos access})> _pictureIntoPhotos(
  ProviderContainer container,
  FileAttachment attachment,
  SaveBusy? onBusy,
) async {
  final format = await _photosFormat(attachment);
  final name = storage_api.safeSaveName(
      raw: _named(_baseName(attachment.fileName), format));
  final stage = await _newStage();
  try {
    final copy = p.join(stage.path, name);
    try {
      await sayingWhenSlow(kPreparingPicture, onBusy,
          () => AtRest.exportConverted(attachment.diskPath!, copy, format));
    } catch (e) {
      if (e.toString().contains(kSaveBusy)) {
        return (done: const PhoneSave._(busy: true), access: _Photos.allowed);
      }
      return (done: null, access: _Photos.allowed);
    }
    if (await _coveredByLock(container)) {
      return (done: PhoneSave.nothing, access: _Photos.allowed);
    }
    final answer = await _intoPhotos(copy, video: false);
    if (answer == _Photos.allowed) {
      return (done: const PhoneSave._(inPhotos: true), access: answer);
    }
    if (await _coveredByLock(container)) {
      return (done: PhoneSave.nothing, access: answer);
    }
    return (done: null, access: answer);
  } finally {
    await _dropStage(stage);
  }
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
) async =>
    (await _savePhoneFile(
      container,
      fileName,
      piece: _pieceOf(bytes),
      export: (dest) => File(dest).writeAsBytes(bytes),
    ))
        .document;

/// The phone Save sheet for the file at [path] (plaintext, or sealed under the
/// data root) under [fileName]; null when cancelled, or when the app is locked.
/// Read a piece at a time, so a backup or an archive never sits in memory.
Future<String?> saveFileFromPhone(
  ProviderContainer container,
  String fileName,
  String path,
) async =>
    (await _savePhoneFile(
      container,
      fileName,
      piece: (offset) => AtRest.readRange(path, offset, _pieceBytes),
      export: (dest) => AtRest.exportTo(path, dest),
    ))
        .document;

/// The formats a desktop Save dialog offers for [attachment].
List<String> saveAsExtensions(FileAttachment attachment) => attachment.isImage
    ? {'png', 'jpg', 'jpeg', 'webp', 'gif', attachment.fileExt.toLowerCase()}
        .toList()
    : [attachment.fileExt];

/// Whether the App Lock covers the app, asked once it is on screen again (a
/// phone locks as it comes back). A save that is about to decrypt or write
/// something asks this first.
Future<bool> coveredByLock(ProviderContainer container) =>
    _coveredByLock(container);

Future<Uint8List> Function(int offset) _pieceOf(Uint8List bytes) =>
    (offset) async => Uint8List.sublistView(
        bytes, offset, min(offset + _pieceBytes, bytes.length));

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

/// Photos access, as iOS answers it: `unknown` when it could not say.
enum _Photos {
  allowed,
  off,
  restricted,
  unknown;

  PhotosRefusal? get refusal => switch (this) {
        off => PhotosRefusal.off,
        restricted => PhotosRefusal.restricted,
        _ => null,
      };

  static _Photos of(String? answer) => switch (answer) {
        'granted' || 'saved' => allowed,
        'denied' => off,
        'restricted' => restricted,
        _ => unknown,
      };
}

/// Video containers worth offering Photos; iOS still judges each file.
const _photosVideoExts = {'mp4', 'm4v', 'mov', '3gp', '3g2'};

/// Whether [attachment] is a video (true) or a picture (false) an iPhone saves
/// to Photos; null for anything that keeps to the Files sheet.
bool? _photosVideo(FileAttachment attachment) {
  if (defaultTargetPlatform != TargetPlatform.iOS) return null;
  if (attachment.isImage) return false;
  final ext = attachment.fileExt.toLowerCase();
  return _photosVideoExts.contains(ext) ? true : null;
}

/// Photos access, asking the person the first time; null when the lock covers
/// the app once the answer is in.
Future<_Photos?> _photosAccess(ProviderContainer container) async {
  final answer = await _saveSheet
      .invokeMethod<String>('photosAccess')
      .catchError((_) => null);
  if (await _coveredByLock(container)) return null;
  return _Photos.of(answer);
}

/// Hands the staged [copy] to Photos: `allowed` once it took it, `off` or
/// `restricted` when access went, `unknown` when Photos would not take it.
Future<_Photos> _intoPhotos(String copy, {required bool video}) async =>
    _Photos.of(await _saveSheet.invokeMethod<String>('photos', {
      'path': copy,
      'video': video,
    }).catchError((_) => null));

Future<PhoneSave> _savePhoneFile(
  ProviderContainer container,
  String fileName, {
  required Future<Uint8List> Function(int offset) piece,
  required Future<void> Function(String dest) export,
  bool photosVideo = false,
  PhotosRefusal? notPhotos,
  SaveBusy? onBusy,
}) async {
  final name = storage_api.safeSaveName(raw: fileName);
  if (await _coveredByLock(container)) return PhoneSave.nothing;
  if (defaultTargetPlatform == TargetPlatform.iOS) {
    return _saveStaged(container, name, export,
        photosVideo: photosVideo, notPhotos: notPhotos, onBusy: onBusy);
  }
  return PhoneSave._(
      document: await _saveIntoDocument(container, name, piece, onBusy));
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
  SaveBusy? onBusy,
) async {
  final document =
      await _saveSheet.invokeMethod<String>('pick', {'name': name});
  if (document == null) return null;
  try {
    await sayingWhenSlow(kSavingFile, onBusy, () async {
      for (var offset = 0;;) {
        if (await _coveredByLock(container)) await untilUnlocked(container);
        final bytes = await piece(offset);
        if (bytes.isEmpty) break;
        await _saveSheet.invokeMethod<void>('write', bytes);
        offset += bytes.length;
      }
      await _saveSheet.invokeMethod<void>('finish');
    });
    return document;
  } catch (_) {
    await _saveSheet.invokeMethod<void>('drop').catchError((_) {});
    rethrow;
  }
}

/// iOS: Photos and the sheet both copy a real file, so [export] puts a
/// decrypted one in the app's private temp folder, which a wipe empties too. It
/// goes once Photos took it or the sheet closed, and the sheet closes when the
/// lock rises.
///
/// A video ([photosVideo]) is offered to Photos first; what Photos will not
/// take, or may not, goes to the sheet instead.
Future<PhoneSave> _saveStaged(
  ProviderContainer container,
  String name,
  Future<void> Function(String dest) export, {
  bool photosVideo = false,
  PhotosRefusal? notPhotos,
  SaveBusy? onBusy,
}) async {
  final stage = await _newStage();
  try {
    final copy = p.join(stage.path, name);
    await sayingWhenSlow(kPreparingFile, onBusy, () => export(copy));
    if (await _coveredByLock(container)) return PhoneSave.nothing;
    if (photosVideo) {
      final answer = await _intoPhotos(copy, video: true);
      if (answer == _Photos.allowed) return const PhoneSave._(inPhotos: true);
      notPhotos = answer.refusal;
      if (await _coveredByLock(container)) return PhoneSave.nothing;
    }
    final lock = container.listen<bool>(appLockedProvider, (_, locked) {
      if (locked) {
        _saveSheet.invokeMethod<void>('close').catchError((_) {});
      }
    });
    try {
      final document =
          await _saveSheet.invokeMethod<String>('save', {'path': copy});
      return PhoneSave._(document: document, notPhotos: notPhotos);
    } finally {
      lock.close();
    }
  } finally {
    await _dropStage(stage);
  }
}

/// A fresh stage folder. A phone's sits in its own temp folder, after sweeping
/// what a killed app left there (loose files wait while a pick an earlier
/// version stored by path may lie among them). A computer's temp folder is
/// shared with its other programs, and with another Hollow profile running
/// beside this one, so a computer stages in the data root's `temp`, which
/// every start empties and every wipe takes.
Future<Directory> _newStage() async {
  final String parent;
  if (_isPhone) {
    await sweepStaleSaveStages(
        stagesOnly: !await PickedCopies.storedPicksKept());
    parent = (await getTemporaryDirectory()).path;
  } else {
    parent = p.join(hollowDataDir, 'temp');
  }
  final stage = Directory(p.join(
      parent, '.save_${DateTime.now().microsecondsSinceEpoch}${_stages++}'));
  _liveStages.add(p.basename(stage.path));
  await stage.create(recursive: true);
  return stage;
}

var _stages = 0;

/// Stages a Save of this run still uses, which no sweep takes.
final _liveStages = <String>{};

/// A new run, as far as the sweep can tell: no stage is in use.
@visibleForTesting
void debugForgetLiveStages() => _liveStages.clear();

Future<void> _dropStage(Directory stage) async {
  try {
    await stage.delete(recursive: true);
  } catch (_) {}
  _liveStages.remove(p.basename(stage.path));
}

/// A file [write] puts at the path it gets, inside a fresh stage (see
/// [_newStage]), for [use]; the stage goes when [use] returns, and a kill
/// before then leaves nothing the next launch misses (a sticker pack shared
/// into a chat).
Future<T> withStagedFile<T>(
  String fileName,
  Future<void> Function(String path) write,
  Future<T> Function(String path) use,
) async {
  final stage = await _newStage();
  try {
    final path = p.join(stage.path, storage_api.safeSaveName(raw: fileName));
    await write(path);
    return await use(path);
  } finally {
    await _dropStage(stage);
  }
}

/// A file Rust writes for the phone's Save sheet: [write] puts it at the path
/// it gets, inside a fresh Save stage, so a kill while the sheet is open
/// leaves nothing the next launch misses. Null when cancelled, or when the
/// lock covers the app.
Future<String?> saveExportFromPhone(
  ProviderContainer container,
  String fileName,
  Future<void> Function(String path) write,
) async {
  if (await _coveredByLock(container)) return null;
  final stage = await _newStage();
  try {
    final path = p.join(stage.path, storage_api.safeSaveName(raw: fileName));
    await write(path);
    return await saveFileFromPhone(container, fileName, path);
  } finally {
    await _dropStage(stage);
  }
}

final _saveStageName = RegExp(r'^\.save_\d+$');

bool get _isPhone =>
    defaultTargetPlatform == TargetPlatform.iOS ||
    defaultTargetPlatform == TargetPlatform.android;

/// Whether [path] is a loose file [sweepStaleSaveStages] deletes.
Future<bool> takenByStaleSweep(String path) async {
  try {
    if (await FileSystemEntity.type(path, followLinks: false) !=
        FileSystemEntityType.file) {
      return false;
    }
    // Resolved: the picker and Dart may name one folder two ways.
    final parent = p.dirname(PickedCopies.resolved(path));
    String dir(Directory d) => PickedCopies.resolvedFolder(d.path);
    if (parent == dir(await getTemporaryDirectory()) &&
        _looseExportExts.any(p.basename(path).toLowerCase().endsWith)) {
      return true;
    }
    return defaultTargetPlatform == TargetPlatform.iOS &&
        parent == dir(await getApplicationDocumentsDirectory());
  } catch (_) {
    return false;
  }
}

/// What exports through 0.15.2 wrote loose into the temp folder for the
/// phone's sheet, deleted after it closed unless the app was killed first.
const _looseExportExts = ['.hollow-archive', '.hollow-shards', '.hollow-pack'];

/// Removes iOS Save staging folders a killed app left behind, each holding a
/// plaintext copy of a received file. Runs at launch, before every stage and
/// with every wipe. Through 0.15.1 they sat in the documents folder.
///
/// Also every plain file directly in the iOS documents folder: Hollow keeps
/// nothing there itself (its data, push log and picks sit in folders), but
/// through 0.15.2 the file picker's Save wrote each copy there first and never
/// deleted it (a backup, an archive export, debug logs, a template, a sticker
/// pack, and before 0.12.1 a received file).
///
/// And an export a killed app left loose in the temp folder through 0.15.2;
/// nothing writes one there any more.
///
/// [stagesOnly] spares those loose files while a pick an earlier version
/// stored by path may still lie among them (`PickedCopies.storedPicksKept`).
Future<void> sweepStaleSaveStages({bool stagesOnly = false}) async {
  // A computer's temp folder holds other programs' files and the live stages
  // of another Hollow profile; its stages sit in the data root.
  if (!_isPhone) return;
  for (final parent in [
    getTemporaryDirectory,
    getApplicationDocumentsDirectory,
  ]) {
    try {
      final docs = parent == getApplicationDocumentsDirectory &&
          defaultTargetPlatform == TargetPlatform.iOS;
      final temp = parent == getTemporaryDirectory;
      await for (final entry in (await parent()).list(followLinks: false)) {
        final name = p.basename(entry.path);
        final stage = entry is Directory &&
            _saveStageName.hasMatch(name) &&
            !_liveStages.contains(name);
        final loose = temp &&
            entry is File &&
            _looseExportExts.any(name.toLowerCase().endsWith);
        if (stage || (!stagesOnly && (loose || (docs && entry is File)))) {
          try {
            await entry.delete(recursive: true);
          } catch (_) {}
        }
      }
    } catch (_) {}
  }
}
