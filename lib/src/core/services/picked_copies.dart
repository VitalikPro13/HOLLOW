import 'dart:convert';
import 'dart:io';

import 'package:crypto/crypto.dart';
import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart'
    show TargetPlatform, defaultTargetPlatform, visibleForTesting;
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/core/services/import_kinds.dart';
import 'package:path/path.dart' as p;
import 'package:path_provider/path_provider.dart';

export 'package:hollow/src/core/services/import_kinds.dart';

/// The copies the file picker makes of what a person picks on a phone: plain
/// bytes outside the at-rest store, which the plugin never deletes. iOS puts a
/// library pick in `Documents/picked_images` (kept in device backups unless
/// excluded, `AppDelegate.excludeDataFromBackup`) and a Files pick in the temp
/// folder; Android copies every pick into `<cache>/file_picker/<ms>/`.
///
/// A copy goes once its use is over (a sent attachment the node has read, an
/// unstaged or refused one, a file read or imported), at every launch, and
/// with every wipe. A pick Hollow uses again later (a ringtone, an imported
/// archive) is sealed into the data root by [keep] and the copy deleted; it
/// goes with [forget], with the identity, or at a launch no setting names it.
class PickedCopies {
  PickedCopies._();

  /// Folders that hold nothing of Hollow's across launches, emptied whole.
  ///
  /// The whole iOS temp folder is one: it holds only Files picks. The data
  /// root (kept picks included), the Save stages and the push extension (its
  /// own container) live elsewhere.
  static Future<List<Directory>> _ownFolders() async {
    switch (defaultTargetPlatform) {
      case TargetPlatform.iOS:
        final docs = await getApplicationDocumentsDirectory();
        return [
          Directory(p.join(docs.path, 'picked_images')),
          ?_iosTemp,
        ];
      case TargetPlatform.android:
        final cache = await getTemporaryDirectory();
        return [Directory(p.join(cache.path, 'file_picker'))];
      default:
        return const [];
    }
  }

  /// iOS's temp folder; null in a test on a computer that has not set
  /// [debugIosTemp], whose own temp folder is never a pick's.
  static Directory? get _iosTemp =>
      debugIosTemp ?? (Platform.isIOS ? Directory.systemTemp : null);

  /// Stands in for iOS's temp folder in tests.
  @visibleForTesting
  static Directory? debugIosTemp;

  /// Where [keep] puts a pick: `kept/` in the data root, sealed as every
  /// content file is. It is out of device backups, every wipe takes it (the
  /// push extension's and the background fetch's remote kill included), and it
  /// moves with the identity. Null off a phone, where a pick is the person's
  /// own file.
  static Directory? _keptRoot() {
    if (defaultTargetPlatform != TargetPlatform.iOS &&
        defaultTargetPlatform != TargetPlatform.android) {
      return null;
    }
    return Directory(p.join(hollowDataDir, _keptFolder));
  }

  static const _keptFolder = 'kept';

  /// The kept ringtone's own folder in [_keptRoot], the one kept folder the
  /// loopback server plays from (`at_rest_server::CONTENT_FOLDERS`): a kept
  /// archive is never handed to a player.
  static const _ringtoneFolder = 'ringtone';

  static String? _keptFor({required bool ringtone}) {
    final kept = _keptRoot();
    if (kept == null) return null;
    return ringtone ? p.join(kept.path, _ringtoneFolder) : kept.path;
  }

  /// Kept picks this run sealed, which [sweepKept] spares: a pick kept while
  /// the launch settles may not be named by its setting yet.
  static final _keptThisRun = <String>{};

  /// Picks this run handed out, which the launch's held-back sweep spares.
  static final _handedOut = <String>{};

  /// Notes picks a picker other than [pickFiles] handed out (Android's photo
  /// picker), so the launch's held-back sweep spares them.
  static void notePicked(Iterable<String?> paths) {
    for (final path in paths) {
      if (path != null && path.isNotEmpty) _handedOut.add(resolved(path));
    }
  }

  /// Picks a send through our storage node is still reading, by message id:
  /// that send answers before it has read them.
  static final _largeSends = <String, String>{};

  /// Notes that the send of [messageId] reads the pick at [path] for a while,
  /// for the next launch too: it goes on with that send from the same pick.
  static Future<void> noteLargeSend(String messageId, String path) async {
    _largeSends[messageId] = path;
    try {
      final mark = await _sendMark();
      if (mark == null || mark.existsSync()) return;
      mark.parent.createSync(recursive: true);
      mark.writeAsStringSync('1', flush: true);
    } catch (_) {}
  }

  /// Takes up the large send [messageId] an earlier run left, as Rust's row
  /// names it. A failed one's pick waits for its chat to be opened and closed.
  static void restoreLargeSend(String messageId,
      {required String? path, required String peer, required bool failed}) {
    if (path == null ||
        _failedSends.containsKey(messageId) ||
        (_largeSends.containsKey(messageId) && !failed)) {
      return;
    }
    if (failed) {
      _largeSends.remove(messageId);
      _failedSends[messageId] = (path: path, peer: peer);
    } else {
      _largeSends[messageId] = path;
      _restoredSends.add(messageId);
    }
  }

  /// Pending sends of an earlier run: one that fails keeps its pick though its
  /// chat was never open, or its card could never offer Try again.
  static final _restoredSends = <String>{};

  /// Whether a send of an earlier run may still read its pick, so no launch
  /// empties the picker's folders before Rust says which ones. False off a
  /// phone.
  static Future<bool> sendsHoldPicks() async =>
      (await _sendMark())?.existsSync() ?? false;

  /// Notes that no large send reads a pick any more.
  static Future<void> clearSendMark() async {
    try {
      await (await _sendMark())?.delete();
    } catch (_) {}
  }

  static Future<File?> _sendMark() async {
    final kept = await _keptMarker();
    return kept == null
        ? null
        : File(p.join(kept.parent.path, 'large_send_picks'));
  }

  /// The folders the picker copies into, for the paths Rust keeps relative to
  /// them; both null off a phone.
  static Future<({String? documents, String? temp})> pickFolders() async =>
      switch (defaultTargetPlatform) {
        TargetPlatform.iOS => (
            documents: (await getApplicationDocumentsDirectory()).path,
            temp: _iosTemp?.path,
          ),
        TargetPlatform.android => (
            documents: null,
            temp: (await getTemporaryDirectory()).path,
          ),
        _ => (documents: null, temp: null),
      };

  static bool get hasLargeSends => _largeSends.isNotEmpty;

  /// Picks whose large send failed, by message id, each with its chat: held
  /// for Try again as a staged pick is, so no longer than that chat is open.
  static final _failedSends = <String, ({String path, String peer})>{};

  /// How many phone chats with each peer are open.
  static final _openChats = <String, int>{};

  static void chatOpened(String peer) =>
      _openChats.update(peer, (n) => n + 1, ifAbsent: () => 1);

  /// The last open chat with [peer] closed: the picks its failed sends held go.
  static Future<void> chatClosed(String peer) async {
    final left = (_openChats[peer] ?? 1) - 1;
    if (left > 0) {
      _openChats[peer] = left;
      return;
    }
    _openChats.remove(peer);
    final gone = [
      for (final MapEntry(:key, :value) in _failedSends.entries)
        if (value.peer == peer) key,
    ];
    await forget([for (final id in gone) _failedSends.remove(id)?.path]);
  }

  /// The send of [messageId] to [peer] failed: its pick waits for Try again
  /// while that chat is open, and goes now otherwise (one an earlier run left
  /// waits for the chat to open first).
  static Future<void> largeSendFailed(String messageId, String? peer) async {
    final path = _largeSends.remove(messageId);
    if (path == null) return;
    final restored = _restoredSends.remove(messageId);
    if (peer == null || !(restored || _openChats.containsKey(peer))) {
      return forget([path]);
    }
    _failedSends[messageId] = (path: path, peer: peer);
  }

  /// The failed send [messageId] goes out again as [again], from the same pick.
  static void largeSendAgain(String messageId, String again) {
    final held = _failedSends.remove(messageId);
    if (held != null) _largeSends[again] = held.path;
  }

  /// Whether the post [messageId] was sent from a pick still kept for it.
  static bool readsForLargeSend(String messageId) =>
      _largeSends.containsKey(messageId);

  /// Deletes the pick behind [messageId], if one is kept for it: the post's own
  /// copy is stored and the chat shows that one, or its failed card was deleted.
  static Future<void> largeSendOver(String messageId) => forget([
        _largeSends.remove(messageId),
        _failedSends.remove(messageId)?.path,
      ]);

  /// A new run, as far as [sweep] can tell: nothing was picked yet.
  @visibleForTesting
  static void debugForgetPicked() => _handedOut.clear();

  /// Empties the folders only picker copies live in, keeping the folders
  /// themselves (iOS marks `picked_images` out of backups at every start).
  /// At launch nothing has picked yet; the first launch of this version holds
  /// its sweep back until the picks an earlier version stored are kept, and
  /// then [spareThisRun] keeps what this run picked meanwhile, and [spare] the
  /// picks named there. A wipe takes all.
  static Future<void> sweep(
      {bool spareThisRun = false, Iterable<String> spare = const []}) async {
    final List<Directory> dirs;
    try {
      dirs = await _ownFolders();
    } catch (_) {
      return;
    }
    final spared = {
      if (spareThisRun) ..._handedOut,
      for (final path in spare) resolved(path),
    };
    for (final dir in dirs) {
      try {
        await for (final entry in dir.list(followLinks: false)) {
          final at = resolved(entry.path);
          if (spared.any((s) => s == at || p.isWithin(at, s))) continue;
          try {
            await entry.delete(recursive: true);
          } catch (_) {}
        }
      } catch (_) {}
    }
  }

  /// The file picker's `pickFiles`, the one way Hollow asks for files.
  ///
  /// iOS copies a Files pick to `tmp/<name>`, and the next pick of that name
  /// replaces it, so one chat's send could delete, or swap the bytes of, a
  /// file another open chat still stages. Each such copy moves into a folder
  /// of its own first.
  static Future<FilePickerResult?> pickFiles({
    String? dialogTitle,
    FileType type = FileType.any,
    List<String>? allowedExtensions,
    bool allowMultiple = false,
    bool withData = false,
  }) async {
    final result = await FilePicker.platform.pickFiles(
      dialogTitle: dialogTitle,
      type: type,
      allowedExtensions: allowedExtensions,
      allowMultiple: allowMultiple,
      withData: withData,
    );
    final iosTemp = _iosTemp;
    if (result == null ||
        defaultTargetPlatform != TargetPlatform.iOS ||
        iosTemp == null) {
      notePicked([for (final f in result?.files ?? <PlatformFile>[]) f.path]);
      return result;
    }
    final moved = FilePickerResult(
        [for (final f in result.files) await _intoOwnFolder(f, iosTemp.path)]);
    notePicked([for (final f in moved.files) f.path]);
    return moved;
  }

  /// [pickFiles] for one file of [kind], the one way Hollow asks for a file to
  /// import: filtered by the kind's endings wherever the platform can. A kind
  /// whose import does not check the bytes ([ImportKind.refusesByName]) is
  /// checked by name after the pick too, since Android shows every file for an
  /// ending it has no MIME type for: a file of another name comes back as
  /// [ImportPick.wrong] with its copy already deleted. Null = cancelled.
  static Future<ImportPick?> pickImport(
    ImportKind kind, {
    String? dialogTitle,
    bool withData = false,
  }) async {
    final result = await pickFiles(
      dialogTitle: dialogTitle,
      type: FileType.custom,
      allowedExtensions: kind.extensions,
      withData: withData,
    );
    final file = result?.files.firstOrNull;
    if (file == null) return null;
    if (kind.refusesByName && !kind.accepts(file.name)) {
      await forgetPick(result);
      return const ImportPick.wrong();
    }
    return ImportPick.picked(file);
  }

  static int _picks = 0;

  /// [file] moved from directly in [temp] into a new folder there; as it was
  /// when it lies anywhere else or cannot move.
  static Future<PlatformFile> _intoOwnFolder(
      PlatformFile file, String temp) async {
    final path = file.path;
    if (path == null || p.dirname(resolved(path)) != resolvedFolder(temp)) {
      return file;
    }
    final dir = Directory(p.join(
        temp, 'pick_${DateTime.now().microsecondsSinceEpoch}_${_picks++}'));
    try {
      if (await FileSystemEntity.type(path, followLinks: false) !=
          FileSystemEntityType.file) {
        return file;
      }
      await dir.create();
      final moved = await File(path).rename(p.join(dir.path, p.basename(path)));
      return PlatformFile(
        path: moved.path,
        name: file.name,
        size: file.size,
        bytes: file.bytes,
        identifier: file.identifier,
      );
    } catch (_) {
      try {
        await dir.delete();
      } catch (_) {}
      return file;
    }
  }

  /// Seals the pick at [path] into the data root for a pick Hollow uses again
  /// later, deletes the picker's copy, and returns where the pick now lies;
  /// [forget] or the identity's end takes it. Anything that is no picker copy
  /// (a desktop pick is the person's own file) stays where it is, as does a
  /// pick that cannot be sealed, which then goes at the next launch.
  static Future<String> keep(String path, {bool ringtone = false}) async {
    try {
      final kept = _keptFor(ringtone: ringtone);
      if (kept == null) return path;
      final root =
          _rootOf(path, [for (final d in await _ownFolders()) d.path]);
      if (root == null ||
          await FileSystemEntity.type(path, followLinks: false) !=
              FileSystemEntityType.file) {
        return path;
      }
      final dest = p.join(
          kept,
          '${DateTime.now().microsecondsSinceEpoch}_${_picks++}',
          p.basename(path));
      _keptThisRun.add(resolved(dest));
      await AtRest.sealFrom(path, dest);
      try {
        await File(path).delete();
      } catch (_) {}
      await _dropEmptyPickFolder(path, root);
      return dest;
    } catch (_) {
      return path;
    }
  }

  /// The largest ringtone a pick may be: a phone seals it into the data root,
  /// and a player that takes no URL reads it whole.
  static const ringtoneMaxBytes = 50 * 1024 * 1024;

  /// [file], a picked ringtone, kept as [keep] keeps one; null when it is over
  /// [ringtoneMaxBytes], and then its picker copy is forgotten.
  static Future<String?> keepRingtone(PlatformFile file) async {
    final path = file.path;
    if (path == null) return null;
    var size = file.size;
    try {
      size = await File(path).length();
    } catch (_) {}
    if (size > ringtoneMaxBytes) {
      await forget([path]);
      return null;
    }
    return keep(path, ringtone: true);
  }

  /// Whether [path] is a copy the picker made, in a folder a launch empties.
  static Future<bool> isPickerCopy(String path) async {
    try {
      return _rootOf(path, [for (final d in await _ownFolders()) d.path]) !=
          null;
    } catch (_) {
      return false;
    }
  }

  /// Deletes each of [paths] that is a picker copy or a kept pick (with its
  /// key), judged by where it lies: a path anywhere else (a desktop pick is the
  /// person's own file) is left alone. A pick's own folder goes with its last
  /// copy. Never throws: it runs behind the use of a pick, which has already
  /// succeeded or failed.
  static Future<void> forget(Iterable<String?> paths) async {
    final wanted = [for (final path in paths) ?path];
    if (wanted.isEmpty) return;
    final List<String> picker;
    final List<String> kept;
    try {
      picker = [for (final d in await _ownFolders()) d.path];
      kept = [
        ?_keptFor(ringtone: true),
        ?_keptFor(ringtone: false),
      ];
    } catch (_) {
      return;
    }
    for (final path in wanted) {
      final keptRoot = _rootOf(path, kept);
      final root = keptRoot ?? _rootOf(path, picker);
      if (root == null) continue;
      try {
        if (await FileSystemEntity.type(path, followLinks: false) ==
            FileSystemEntityType.file) {
          keptRoot != null
              ? await AtRest.remove(path)
              : await File(path).delete();
        }
      } catch (_) {}
      await _dropEmptyPickFolder(path, root);
    }
  }

  /// Deletes every kept pick [named] does not list: what a relink, a link
  /// landing or a backup restored over this identity left, which no setting
  /// names. Runs at launch, before anything can keep a new pick.
  static Future<void> sweepKept(Iterable<String> named) async {
    final kept = _keptRoot();
    if (kept == null) return;
    final keep = {for (final n in named) resolved(n), ..._keptThisRun};
    await _sweepKeptIn(kept, keep, nested: _ringtoneFolder);
  }

  /// [sweepKept] over the pick folders in [kept], and those in its [nested]
  /// folder.
  static Future<void> _sweepKeptIn(Directory kept, Set<String> keep,
      {String? nested}) async {
    try {
      if (!kept.existsSync()) return;
      await for (final dir in kept.list(followLinks: false)) {
        if (nested != null &&
            dir is Directory &&
            p.basename(dir.path) == nested) {
          await _sweepKeptIn(dir, keep);
          continue;
        }
        var left = false;
        if (dir is Directory) {
          await for (final f in dir.list(followLinks: false)) {
            if (f is File && keep.contains(resolved(f.path))) {
              left = true;
              continue;
            }
            try {
              f is File ? await AtRest.remove(f.path) : await f.delete();
            } catch (_) {
              left = true;
            }
          }
        }
        if (left) continue;
        try {
          dir is File ? await AtRest.remove(dir.path) : await dir.delete();
        } catch (_) {}
      }
    } catch (_) {}
  }

  /// Whether the picks an earlier version stored by the picker's own path
  /// are kept (`hollow_shell` runs [keepStored] once the database is open);
  /// until then no launch empties the picker's folders, where they lie.
  /// Always true off a phone.
  static Future<bool> storedPicksKept() async {
    final marker = await _keptMarker();
    return marker == null || marker.existsSync();
  }

  /// Notes that no setting names a pick inside a folder the sweep empties.
  static Future<void> markStoredPicksKept() async {
    final marker = await _keptMarker();
    if (marker == null) return;
    await marker.parent.create(recursive: true);
    await marker.writeAsString('1');
    try {
      await File('${marker.path}$_triesSuffix').delete();
    } catch (_) {}
  }

  /// Counts a launch whose [keepStored] failed, beside the marker (a count,
  /// never content), and returns how many have so far.
  static Future<int> noteFailedSettle() async {
    final marker = await _keptMarker();
    if (marker == null) return 0;
    final tries = File('${marker.path}$_triesSuffix');
    var n = 0;
    try {
      n = int.tryParse((await tries.readAsString()).trim()) ?? 0;
    } catch (_) {}
    n += 1;
    try {
      await tries.parent.create(recursive: true);
      await tries.writeAsString('$n');
    } catch (_) {}
    return n;
  }

  static const _triesSuffix = '_failed_launches';

  /// Outside every folder a sweep or a wipe empties: the app's support folder.
  static Future<File?> _keptMarker() async {
    if (defaultTargetPlatform != TargetPlatform.iOS &&
        defaultTargetPlatform != TargetPlatform.android) {
      return null;
    }
    return File(p.join(
        (await getApplicationSupportDirectory()).path, 'stored_picks_kept'));
  }

  /// Where [stored], a pick a setting names, lies now: sealed into the data
  /// root when it lay in a folder the sweep empties (the picker's own, or one
  /// [alsoSwept] names). The new place follows from [stored] alone, so a seal
  /// a crash cut short before its setting was rewritten is found again.
  /// Anything else comes back as [resolveStored] names it. [failed]: a pick
  /// that may lie in a swept folder was not kept, so nothing may sweep yet.
  static Future<({String path, bool failed})> keepStored(String stored,
      {Future<bool> Function(String path)? alsoSwept,
      bool ringtone = false}) async {
    final src = resolveStored(stored);
    try {
      final kept = _keptFor(ringtone: ringtone);
      if (kept == null) return (path: src, failed: false);
      final dest = p.join(
          kept,
          'from_${sha256.convert(utf8.encode(stored)).toString().substring(0, 16)}',
          p.basename(stored));
      final root = _rootOf(src, [for (final d in await _ownFolders()) d.path]);
      final swept =
          root != null || (alsoSwept != null && await alsoSwept(src));
      final isFile = await FileSystemEntity.type(src, followLinks: false) ==
          FileSystemEntityType.file;
      if (isFile && swept) {
        await AtRest.sealFrom(src, dest);
        try {
          await File(src).delete();
        } catch (_) {
          // Sealed already: the held-back sweep takes the copy.
        }
        if (root != null) await _dropEmptyPickFolder(src, root);
        return (path: dest, failed: false);
      }
      if (!isFile && File(dest).existsSync()) return (path: dest, failed: false);
      return (path: src, failed: false);
    } catch (_) {
      return (path: src, failed: true);
    }
  }

  /// [stored], an absolute path an earlier run saved, as this run names it:
  /// an update can move an iPhone app's container, and the file with it.
  static String resolveStored(String stored) {
    final temp = _iosTemp;
    if (defaultTargetPlatform != TargetPlatform.iOS || temp == null) {
      return stored;
    }
    try {
      if (FileSystemEntity.typeSync(stored, followLinks: false) !=
          FileSystemEntityType.notFound) {
        return stored;
      }
      final rest = _iosContainer.firstMatch(stored)?.group(1);
      if (rest == null) return stored;
      final home = p.dirname(_normal(temp.path));
      final moved = p.normalize(p.join(home, rest));
      final top = p.split(p.relative(moved, from: home)).first;
      if (!p.isWithin(home, moved) || !_containerFolders.contains(top)) {
        return stored;
      }
      return File(moved).existsSync() ? moved : stored;
    } catch (_) {
      return stored;
    }
  }

  static final _iosContainer =
      RegExp(r'/Containers/Data/Application/[0-9A-Fa-f-]{36}/(.+)$');
  static const _containerFolders = {'tmp', 'Documents', 'Library'};

  /// [forget] for every file of a pick, once it has been read.
  static Future<void> forgetPick(FilePickerResult? result) => forget([
        for (final f in result?.files ?? const <PlatformFile>[]) f.path,
      ]);

  /// The per-pick folder [path] lay in directly under [root] (a [_rootOf]
  /// answer), once empty.
  static Future<void> _dropEmptyPickFolder(String path, String root) async {
    final parent = p.dirname(resolved(path));
    if (p.dirname(parent) != root) return;
    try {
      await Directory(parent).delete();
    } catch (_) {}
  }

  /// The root [path] lies strictly inside, resolved, or null. `..` never
  /// climbs out, and a link's two names for one folder count as one.
  static String? _rootOf(String path, List<String> roots) {
    final at = resolved(path);
    for (final root in roots) {
      final r = resolvedFolder(root);
      if (p.isWithin(r, at)) return r;
    }
    return null;
  }

  /// [path] with every folder on the way resolved by the OS, the last name
  /// never followed: an iPhone names one folder `/var/...` and
  /// `/private/var/...`, and the picker and Dart need not agree on which.
  /// Normalized only when nothing on the way resolves.
  static String resolved(String path) {
    final normal = _normal(path);
    try {
      final tail = <String>[p.basename(normal)];
      var dir = p.dirname(normal);
      while (FileSystemEntity.typeSync(dir) == FileSystemEntityType.notFound) {
        final up = p.dirname(dir);
        if (up == dir) return normal;
        tail.add(p.basename(dir));
        dir = up;
      }
      return p.joinAll(
          [Directory(dir).resolveSymbolicLinksSync(), ...tail.reversed]);
    } catch (_) {
      return normal;
    }
  }

  /// [dir] resolved whole, as [resolved] resolves a path's folders.
  static String resolvedFolder(String dir) {
    try {
      return p.normalize(Directory(dir).resolveSymbolicLinksSync());
    } catch (_) {
      return resolved(dir);
    }
  }

  static String _normal(String path) => p.normalize(p.absolute(path));
}
