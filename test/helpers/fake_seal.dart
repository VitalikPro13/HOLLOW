import 'dart:io';
import 'dart:typed_data';

import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:path/path.dart' as p;

/// What a sealed file starts with on disk in these tests.
const fakeSealMagic = [0x48, 0x46, 0x45, 0x31];

/// Stands in for Rust's at-rest seal, read and remove under a data root of
/// [root]: a sealed file is the magic and the bytes, so a test can tell it
/// from the plain copy. [failSeal] makes the next seals throw, as a full disk.
class FakeSeal {
  FakeSeal(this.root) {
    overrideHollowDataDir(root);
    AtRest.debugSealFrom = (src, dest) async {
      if (failSeal) throw const FileSystemException('disk full');
      if (!p.isWithin(root, dest)) throw ArgumentError(dest);
      sealed.add(dest);
      File(dest)
        ..createSync(recursive: true)
        ..writeAsBytesSync([...fakeSealMagic, ...File(src).readAsBytesSync()]);
    };
    AtRest.debugRead = (path) async {
      final bytes = File(path).readAsBytesSync();
      return Uint8List.fromList(bytes.skip(fakeSealMagic.length).toList());
    };
    AtRest.debugRemove = (path) async {
      removed.add(path);
      File(path).deleteSync();
    };
  }

  final String root;
  bool failSeal = false;
  final sealed = <String>[];
  final removed = <String>[];

  String get kept => p.join(root, 'kept');

  /// Whether [path] holds a sealed file, never the plain bytes.
  static bool isSealed(String path) {
    final bytes = File(path).readAsBytesSync();
    return bytes.length >= 4 &&
        List.generate(4, (i) => bytes[i]).join() == fakeSealMagic.join();
  }

  void dispose() {
    AtRest.debugSealFrom = null;
    AtRest.debugRead = null;
    AtRest.debugRemove = null;
    forgetHollowDataDirForTest();
  }
}
