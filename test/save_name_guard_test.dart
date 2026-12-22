import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// CI guard: a Save dialog suggests a name someone else chose only through
/// `attachment_export.dart` (`pickSavePathFor`, `saveBytesFromPhone`).
///
/// iOS's picker writes `Documents/<name>` before its sheet opens, deleting
/// whatever is already there, so a received file named `hollow` or
/// `../Library/...` reached our own data with one tap on Save. The files listed
/// here suggest names built from constants or scrubbed on the spot.
void main() {
  // Every other Save goes through pickSavePathFor, saveBytesFromPhone or
  // saveFileFromPhone: they keep the App Lock rule (HOL-SEC-297), and on iOS
  // the picker's own Save left each copy in Documents for good.
  const ownNames = {
    'lib/src/core/services/attachment_export.dart',
  };

  bool callsPicker(File f) => f
      .readAsStringSync()
      .replaceAll(RegExp(r'\s'), '')
      .contains('FilePicker.platform.saveFile(');

  test('only own-named saves call the picker directly', () {
    final lib = Directory('lib');
    expect(lib.existsSync(), isTrue,
        reason: 'expected to run from the project root');
    final offenders = <String>[];
    for (final f in lib.listSync(recursive: true).whereType<File>()) {
      final path = f.path.replaceAll(r'\', '/');
      if (!path.endsWith('.dart') || path.startsWith('lib/src/rust/')) continue;
      if (!ownNames.contains(path) && callsPicker(f)) offenders.add(path);
    }
    expect(offenders, isEmpty,
        reason: 'a Save dialog seeded with a sender\'s name goes through '
            'pickSavePathFor or saveBytesFromPhone');
  });

  // It copies whatever name it is handed, so the name is scrubbed before it.
  test('only attachment_export.dart opens our own phone save sheet', () {
    final callers = [
      for (final f in Directory('lib').listSync(recursive: true).whereType<File>())
        if (f.path.endsWith('.dart') &&
            f.readAsStringSync().contains("'hollow/save_sheet'"))
          f.path.replaceAll(r'\', '/'),
    ];
    expect(callers, ['lib/src/core/services/attachment_export.dart']);
  });

  // A gallery plugin would write a decrypted copy past the lock and stage
  // rules our sheet keeps; Photos saves go through its `photos` method.
  test('no gallery plugin saves around our own sheet', () {
    final deps = File('pubspec.yaml').readAsStringSync();
    for (final plugin in [
      'gal',
      'image_gallery_saver',
      'image_gallery_saver_plus',
      'saver_gallery',
      'gallery_saver',
      'gallery_saver_plus',
      'photo_manager',
      'media_store_plus',
    ]) {
      expect(deps, isNot(contains(RegExp('^\\s+$plugin:', multiLine: true))),
          reason: plugin);
    }
  });

  test('every listed file still calls the picker', () {
    final stale =
        ownNames.where((p) => !File(p).existsSync() || !callsPicker(File(p)));
    expect(stale, isEmpty, reason: 'drop stale entries from ownNames');
  });
}
