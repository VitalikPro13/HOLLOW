import 'dart:io';

import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/core/services/picked_copies.dart';
import 'package:path/path.dart' as p;

/// Unsent files nobody else has a copy of (a voice recording, a pasted picture,
/// a phone picker's copy), sealed until each is sent again or deleted.
///
/// Every launch empties the folders they came from. This one lies below `files/`,
/// which players may read from, while a backup, the storage limit and a cache
/// clear take only what lies in `files/` itself.
class UnsentCopies {
  UnsentCopies._();

  static String get _root => p.join(hollowDataDir, 'files', 'unsent');
  static var _count = 0;

  /// Kept by this run, whose entry the stored list may not name yet.
  static final _thisRun = <String>{};

  static bool holds(String path) => p.isWithin(_root, path);

  /// Whether [path] is Hollow's own to keep or delete, never the person's file.
  static Future<bool> isOurs(String path) async =>
      holds(path) || _isStaged(path) || await PickedCopies.isPickerCopy(path);

  static bool _isStaged(String path) =>
      p.isWithin(p.join(hollowDataDir, 'temp'), path);

  /// A sealed copy of [path], under its own name; [path] stays.
  static Future<String> keep(String path) async {
    final dest = p.join(
        _root,
        '${DateTime.now().microsecondsSinceEpoch}_${_count++}',
        p.basename(path));
    _thisRun.add(dest);
    await AtRest.write(dest, await AtRest.read(path));
    return dest;
  }

  /// Deletes [path] when it is Hollow's own ([isOurs]).
  static Future<void> forget(String path) async {
    await PickedCopies.forget([path]);
    if (!holds(path) && !_isStaged(path)) return;
    try {
      await AtRest.remove(path);
      if (holds(path)) await Directory(p.dirname(path)).delete();
    } catch (_) {}
  }

  /// Deletes what an earlier run kept and [named] does not list.
  static Future<void> sweep(Iterable<String> named) async {
    final keep = {...named, ..._thisRun};
    final root = Directory(_root);
    try {
      if (!root.existsSync()) return;
      await for (final dir in root.list(followLinks: false)) {
        if (dir is! Directory) continue;
        await for (final f in dir.list(followLinks: false)) {
          if (!keep.contains(f.path)) await AtRest.remove(f.path);
        }
        if (dir.listSync().isEmpty) await dir.delete();
      }
    } catch (_) {}
  }

  /// [path] as the stored list names it: a kept copy by its place in the data
  /// root, which a phone's update or a moved portable folder changes.
  static String toStored(String path) =>
      holds(path) ? p.posix.joinAll(p.split(p.relative(path, from: _root))) : path;

  static String fromStored(String stored) =>
      p.isAbsolute(stored) ? stored : p.normalize(p.join(_root, stored));
}
