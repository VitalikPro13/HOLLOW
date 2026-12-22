import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/core/services/attachment_export.dart';

FileAttachment _file(String name, String ext, {bool image = true}) =>
    FileAttachment(
      fileId: 'f-$name',
      fileName: name,
      fileExt: ext,
      mimeType: 'application/octet-stream',
      sizeBytes: 10,
      isImage: image,
      totalChunks: 1,
      isComplete: true,
      diskPath: '/data/files/$name',
    );

/// A WebP header whose VP8X flags carry the animation bit (or not).
Uint8List _webp({required bool animated}) {
  final b = Uint8List(40);
  b.setAll(0, 'RIFF'.codeUnits);
  b.setAll(8, 'WEBPVP8X'.codeUnits);
  b[16] = 10;
  b[20] = animated ? 0x02 : 0;
  return b;
}

void main() {
  group('desktop Save default name (#195)', () {
    test('a stored WebP keeps the format its name was sent in', () {
      expect(saveAsDefaultName(_file('cat.gif', 'webp')), 'cat.gif');
      expect(saveAsDefaultName(_file('Cat.GIF', 'webp')), 'Cat.gif');
      expect(saveAsDefaultName(_file('frames.png', 'webp')), 'frames.png');
      expect(saveAsDefaultName(_file('clip.webp', 'webp')), 'clip.webp');
      expect(saveAsDefaultName(_file('photo.jpg', 'webp')), 'photo.jpg');
      expect(saveAsDefaultName(_file('Photo.JPEG', 'jpeg')), 'Photo.jpeg');
      expect(saveAsDefaultName(_file('photo.jpg', 'jpg')), 'photo.jpg');
    });

    test('a large photo stored as it was sent keeps its own format', () {
      expect(saveAsDefaultName(_file('scan.HEIC', 'heic')), 'scan.heic');
      expect(saveAsDefaultName(_file('scan.bmp', 'bmp')), 'scan.bmp');
      expect(saveAsDefaultName(_file('scan.png', 'png')), 'scan.png');
      expect(saveAsExtensions(_file('scan.heic', 'heic')), contains('heic'));
    });

    test('anything else defaults as before', () {
      expect(saveAsDefaultName(_file('noext', 'webp')), 'noext.png');
      expect(saveAsDefaultName(_file('raw.gif', 'gif')), 'raw.gif');
      expect(saveAsDefaultName(_file('notes.txt', 'txt', image: false)),
          'notes.txt');
    });
  });

  group('a long name keeps the extension Save suggests', () {
    // Rust's safe_file_name keeps 200 UTF-8 bytes and may prefix one `_`; a
    // longer suggestion lost its end there, so "A...A.exe.gif" became "A...A.exe".
    final long = '${'A' * 196}.exe.gif';
    final wide = '${'\u0436' * 120}.webp';

    test('desktop default', () {
      final name = saveAsDefaultName(_file(long, 'webp'));
      expect(name, endsWith('A.gif'));
      expect(utf8.encode(name).length, lessThanOrEqualTo(199));
      final cyr = saveAsDefaultName(_file(wide, 'webp'));
      expect(cyr, endsWith('\u0436.webp'));
      expect(utf8.encode(cyr).length, lessThanOrEqualTo(199));
      expect(saveAsDefaultName(_file('${'B' * 300}.jpg', 'webp')),
          '${'B' * 195}.jpg');
      expect(saveAsDefaultName(_file('cat.gif', 'webp')), 'cat.gif');
    });

    test('phone copy', () async {
      AtRest.debugRead = (_) async => _webp(animated: true);
      final moving = await phoneSaveCopy(_file(long, 'webp'));
      expect(moving.name, endsWith('A.webp'));
      expect(utf8.encode(moving.name).length, lessThanOrEqualTo(199));
      AtRest.debugRead = (_) async => _webp(animated: false);
      final still = await phoneSaveCopy(_file(wide, 'webp'),
          toPng: (_) async => Uint8List(1));
      expect(still.name, endsWith('\u0436.png'));
      expect(utf8.encode(still.name).length, lessThanOrEqualTo(199));
      AtRest.debugRead = null;
    });
  });

  group('phone Save copy (#195 review)', () {
    tearDown(() => AtRest.debugRead = null);

    test('a moving WebP leaves as its own bytes, never converted', () async {
      final stored = _webp(animated: true);
      AtRest.debugRead = (_) async => stored;
      var converted = 0;
      final copy = await phoneSaveCopy(_file('clip.png', 'webp'),
          toPng: (_) async {
        converted++;
        return Uint8List(0);
      });
      expect(copy.name, 'clip.webp');
      expect(identical(copy.bytes, stored), isTrue);
      expect(converted, 0);
    });

    test('a still WebP becomes a PNG', () async {
      AtRest.debugRead = (_) async => _webp(animated: false);
      final png = Uint8List.fromList([0x89, 0x50, 0x4E, 0x47]);
      final copy = await phoneSaveCopy(_file('photo.jpg', 'webp'),
          toPng: (_) async => png);
      expect(copy.name, 'photo.png');
      expect(copy.bytes, png);
    });

    test('a still the conversion refuses still saves, as WebP', () async {
      final stored = _webp(animated: false);
      AtRest.debugRead = (_) async => stored;
      final copy = await phoneSaveCopy(_file('photo.jpg', 'webp'),
          toPng: (_) async => throw 'Hollow is busy checking other pictures.');
      expect(copy.name, 'photo.webp');
      expect(copy.bytes, stored);
    });

  });

  // A channel only Dart knows ends every phone Save in an error.
  test('both phones register the save sheet', () {
    for (final (file, text) in [
      (
        'android/app/src/main/kotlin/com/anonlisten/hollow/SaveSheet.kt',
        '"hollow/save_sheet"'
      ),
      (
        'android/app/src/main/kotlin/com/anonlisten/hollow/MainActivity.kt',
        'saveSheet.register('
      ),
      ('ios/Runner/SaveSheet.swift', '"hollow/save_sheet"'),
      for (final method in ['"pick"', '"write"', '"finish"', '"drop"'])
        ('android/app/src/main/kotlin/com/anonlisten/hollow/SaveSheet.kt', method),
      // The lock closes an open sheet; one that goes unanswered still answers.
      ('ios/Runner/SaveSheet.swift', 'call.method == "close"'),
      ('ios/Runner/SaveSheet.swift', 'deinit {'),
      // Photos: add-only access, the OS judges a video, the file goes by URL.
      ('ios/Runner/SaveSheet.swift', 'call.method == "photosAccess"'),
      ('ios/Runner/SaveSheet.swift', 'call.method == "photos"'),
      ('ios/Runner/SaveSheet.swift', 'for: .addOnly'),
      (
        'ios/Runner/SaveSheet.swift',
        'UIVideoAtPathIsCompatibleWithSavedPhotosAlbum('
      ),
      ('ios/Runner/SaveSheet.swift', 'fileURL: url'),
      ('ios/Runner/Info.plist', 'NSPhotoLibraryAddUsageDescription'),
      ('ios/Runner/AppDelegate.swift', 'SaveSheet.channelName'),
      ('ios/Runner.xcodeproj/project.pbxproj', 'SaveSheet.swift in Sources'),
    ]) {
      expect(File(file).readAsStringSync(), contains(text), reason: file);
    }
  });

  group('one Save per file', () {
    test('a second tap while the first runs does nothing', () async {
      final gate = Completer<void>();
      var runs = 0;
      final first = oneSavePerFile('m1', () async {
        runs++;
        await gate.future;
      });
      expect(await oneSavePerFile('m1', () async => runs++), isFalse);
      expect(await oneSavePerFile('m2', () async => runs++), isTrue,
          reason: 'another file saves meanwhile');
      gate.complete();
      expect(await first, isTrue);
      expect(await oneSavePerFile('m1', () async => runs++), isTrue,
          reason: 'free again once the first ended');
      expect(runs, 3);
    });

    test('a failed Save frees its file', () async {
      await expectLater(
          oneSavePerFile('m3', () async => throw StateError('x')),
          throwsStateError);
      expect(await oneSavePerFile('m3', () async {}), isTrue);
    });
  });
}
