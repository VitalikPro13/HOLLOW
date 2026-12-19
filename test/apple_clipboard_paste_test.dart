/// iOS and macOS paste and copy go through hollow_apple_clipboard (a Swift
/// package), never super_clipboard, whose Apple plugin is not built. The
/// native side is played by a mock channel here; the types each item offers
/// are what the iOS 26.5 Simulator showed for each way of copying (review,
/// Dec 19).
library;

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/ui/chat/chat_input_shortcuts.dart';
import 'package:hollow/src/ui/chat/clipboard_paste.dart';
import 'package:hollow_apple_clipboard/hollow_apple_clipboard.dart';
import 'package:super_clipboard/super_clipboard.dart';

/// `UIPasteboard.general.image = photo`, how most apps copy an image.
const _uiImage = ['com.apple.uikit.image', 'public.png', 'public.jpeg'];

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final messenger =
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;

  late List<MethodCall> calls;
  late Map<String, Object?> offerReply;
  late Map<String, Object?>? Function(Map<String, Object?> args) readReply;
  late List<List<PastedFile>> staged;
  late List<String> notices;
  late Map<String, Uint8List> written;
  final writer = pastedImageWriter;
  final kind = pastedPathKind;
  final size = pastedFileSize;

  setUp(() {
    calls = [];
    staged = [];
    notices = [];
    written = {};
    offerReply = {'items': <Object>[], 'files': <String>[]};
    readReply = (_) => null;
    var n = 0;
    pastedImageWriter = (name, bytes) async {
      // Several images can land in the same millisecond.
      final unique = '${n++}_$name';
      written[unique] = bytes;
      return '/data/temp/$unique';
    };
    pastedPathKind = (p) async => PastedPathKind.file;
    pastedFileSize = (p) async => 7;
    messenger.setMockMethodCallHandler(AppleClipboard.channel, (call) async {
      calls.add(call);
      final args = (call.arguments as Map?)?.cast<String, Object?>();
      return switch (call.method) {
        'offer' => offerReply,
        'read' => readReply(args!),
        'write' => true,
        _ => null,
      };
    });
  });

  tearDown(() {
    debugDefaultTargetPlatformOverride = null;
    messenger.setMockMethodCallHandler(AppleClipboard.channel, null);
    pastedImageWriter = writer;
    pastedPathKind = kind;
    pastedFileSize = size;
  });

  Future<void> paste() => pasteFromSystemClipboard(
      onFiles: staged.add, onNotice: notices.add, onText: (_) {});

  List<Map<String, Object?>> reads() => [
        for (final c in calls)
          if (c.method == 'read') (c.arguments as Map).cast<String, Object?>(),
      ];

  /// The native answer for a read: [type] is what the bytes are in.
  Map<String, Object?> bytesOf(String type, [int length = 3]) =>
      {'bytes': Uint8List(length), 'type': type};

  for (final platform in [TargetPlatform.iOS, TargetPlatform.macOS]) {
    group('$platform', () {
      setUp(() => debugDefaultTargetPlatformOverride = platform);

      test('a pasted image is read through the Swift package, capped', () async {
        offerReply = {
          'items': [
            ['public.tiff', 'public.png'],
          ],
          'files': <String>[],
        };
        readReply = (args) => bytesOf(args['type']! as String);
        await paste();
        expect(reads().single, {
          'item': 0,
          'type': 'public.png',
          'maxBytes': kMaxFileSendBytes,
          'maxPixels': kMaxPastePixels,
        });
        expect(written.keys.single, endsWith('.png'));
        expect(staged.single.single.size, 3);
        expect(notices, isEmpty);
      });

      test('copied files are staged as they are, no bytes read', () async {
        offerReply = {
          'items': [
            ['public.tiff'],
          ],
          'files': ['/Users/a/Desktop/report.pdf'],
        };
        await paste();
        expect(staged.single.single,
            (path: '/Users/a/Desktop/report.pdf', name: 'report.pdf', size: 7));
        expect(reads(), isEmpty);
      });

      test('an image over the send limit is refused with its notice', () async {
        offerReply = {
          'items': [
            ['public.png', 'public.tiff'],
          ],
          'files': <String>[],
        };
        readReply = (_) => {'tooLarge': true, 'size': kMaxFileSendBytes + 1};
        await paste();
        expect(staged, isEmpty);
        expect(written, isEmpty);
        expect(notices.single, startsWith('"clipboard_'));
        expect(notices.single, endsWith('Hollow sends files up to 34 MB.'));
        expect(reads().length, 1,
            reason: 'a bigger format of the same image is not tried');
      });

      test('an empty format gives way to the next one', () async {
        offerReply = {
          'items': [
            ['public.png', 'public.tiff'],
          ],
          'files': <String>[],
        };
        readReply = (args) => args['type'] == 'public.tiff'
            ? bytesOf('public.tiff', 1)
            : null;
        await paste();
        expect(written.keys.single, endsWith('.tiff'));
      });

      test('several copied images paste as several files, in order', () async {
        offerReply = {
          'items': [
            ['public.png'],
            ['public.png'],
            ['public.png'],
          ],
          'files': <String>[],
        };
        readReply = (args) =>
            bytesOf('public.png', 1 + (args['item']! as int));
        await paste();
        expect([for (final r in reads()) r['item']], [0, 1, 2]);
        expect([for (final f in staged.single) f.size], [1, 2, 3]);
        expect({for (final f in staged.single) f.name}.length, 3,
            reason: 'each needs its own name in the temp folder');
      });

      test('past the album cap the rest is left out, with a notice', () async {
        offerReply = {
          'items': [
            for (var i = 0; i < 12; i++) ['public.png'],
          ],
          'files': <String>[],
        };
        readReply = (_) => bytesOf('public.png');
        await paste();
        expect(reads().length, 10);
        expect(staged.single.length, 10);
        expect(notices, ['You can attach up to 10 files at a time']);
      });

      test('one image too large of two: the other is still staged', () async {
        offerReply = {
          'items': [
            ['public.png'],
            ['public.png'],
          ],
          'files': <String>[],
        };
        readReply = (args) => args['item'] == 0
            ? {'tooLarge': true, 'size': kMaxFileSendBytes + 1}
            : bytesOf('public.png');
        await paste();
        expect(staged.single.length, 1);
        expect(notices.single, endsWith('Hollow sends files up to 34 MB.'));
      });

      test('copied files that cannot be opened and nothing else say so',
          () async {
        offerReply = {
          'items': <Object>[],
          'files': ['/private/var/mobile/Containers/Shared/x/IMG_1.HEIC'],
        };
        pastedPathKind = (p) async => PastedPathKind.missing;
        await paste();
        expect(staged, isEmpty);
        expect(notices, ["The copied file can't be opened"]);
      });

      test('an image the pasteboard cannot hand over is not silent', () async {
        offerReply = {
          'items': [
            ['public.png'],
          ],
          'files': <String>[],
        };
        await paste();
        expect(staged, isEmpty);
        expect(notices, [kPasteUnreadableNotice]);
      });

      test('a copied image can be put back on the pasteboard', () {
        expect(canCopyImageToClipboard, isTrue);
      });
    });
  }

  group('iPhone photos', () {
    setUp(() => debugDefaultTargetPlatformOverride = TargetPlatform.iOS);

    // Review P1, Dec 19: the PNG UIKit makes of a 12 MP photo is 20 MB, and
    // a 24 MP one is past the send limit.
    test('a photo copied as a UIImage is encoded natively, never as PNG',
        () async {
      offerReply = {
        'items': [_uiImage],
        'files': <String>[],
      };
      readReply = (args) => bytesOf('public.jpeg');
      await paste();
      expect(reads().single['type'], 'com.apple.uikit.image');
      expect(written.keys.single, endsWith('.jpg'));
      expect(staged.single.single.name, endsWith('.jpg'));
    });

    test('a HEIC photo alone is pasted, as the JPEG made of it', () async {
      offerReply = {
        'items': [
          ['public.heic'],
        ],
        'files': <String>[],
      };
      readReply = (args) =>
          args['type'] == 'public.heic' ? bytesOf('public.jpeg') : null;
      await paste();
      expect(written.keys.single, endsWith('.jpg'));
    });

    test('a JPEG and its PNG twin: the JPEG', () async {
      offerReply = {
        'items': [
          ['public.png', 'public.jpeg'],
        ],
        'files': <String>[],
      };
      readReply = (args) => bytesOf(args['type']! as String);
      await paste();
      expect(reads().single['type'], 'public.jpeg');
    });

    test('a PNG with no photo beside it (a screenshot) stays a PNG', () async {
      offerReply = {
        'items': [
          ['public.png'],
        ],
        'files': <String>[],
      };
      readReply = (args) => bytesOf(args['type']! as String);
      await paste();
      expect(written.keys.single, endsWith('.png'));
    });

    // Review P2-1: the Files app lists file URLs in File Provider storage our
    // sandbox cannot open, with the image beside them.
    test('Files app: an unopenable file gives way to its image', () async {
      offerReply = {
        'items': [
          ['public.heic'],
        ],
        'files': ['/private/var/mobile/Containers/Shared/x/IMG_1.HEIC'],
      };
      pastedPathKind = (p) async => PastedPathKind.missing;
      readReply = (args) => bytesOf('public.jpeg');
      await paste();
      expect(staged.single.single.name, endsWith('.jpg'));
      expect(notices, isEmpty);
    });

    test('Files app: files the sandbox cannot open give way to the image',
        () async {
      offerReply = {
        'items': [
          ['public.heic'],
        ],
        'files': <String>[],
        'unopened': 1,
      };
      readReply = (args) => bytesOf('public.jpeg');
      await paste();
      expect(staged.single.single.name, endsWith('.jpg'));
    });

    test('Files app: unopenable files and no image say so', () async {
      offerReply = {
        'items': <Object>[],
        'files': <String>[],
        'unopened': 2,
      };
      await paste();
      expect(staged, isEmpty);
      expect(notices, ["The copied files can't be opened"]);
    });

    test('the native answer must name a type a file is sent as', () async {
      offerReply = {
        'items': [_uiImage],
        'files': <String>[],
      };
      readReply = (args) => bytesOf('public.html');
      await paste();
      expect(staged, isEmpty);
    });
  });

  test('macOS: a copied file that is gone never pastes the icon beside it',
      () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.macOS;
    offerReply = {
      'items': [
        ['public.tiff'],
      ],
      'files': ['/Users/a/Desktop/gone.pdf'],
    };
    pastedPathKind = (p) async => PastedPathKind.missing;
    await paste();
    expect(reads(), isEmpty);
    expect(notices, ["The copied file can't be opened"]);
  });

  group('the type each pasteboard item is read as', () {
    List<String> ios(List<String> types) => appleImageReads(types, ios: true);

    test('iOS: photos are never read as PNG', () {
      expect(ios(_uiImage).first, 'com.apple.uikit.image');
      expect(
          ios(['com.apple.uikit.image', 'public.heic', 'public.png',
                  'public.jpeg'])
              .first,
          'com.apple.uikit.image');
      expect(ios(['public.heic']), ['public.heic']);
      expect(ios(['public.heif']), ['public.heif']);
      expect(ios(['public.jpeg', 'public.png']).first, 'public.jpeg');
      expect(ios(['public.heic', 'public.png']).first, 'public.heic');
    });

    test('iOS: a PNG with no photo type beside it is the PNG', () {
      expect(ios(['public.png']), ['public.png']);
      expect(ios(['com.apple.uikit.image', 'public.png']).first, 'public.png');
    });

    test('iOS: an animation is never flattened', () {
      expect(ios(['com.compuserve.gif', ..._uiImage]).first,
          'com.compuserve.gif');
      expect(ios(['org.webmproject.webp', ..._uiImage]).first,
          'org.webmproject.webp');
    });

    test('every candidate is tried, best first, each once', () {
      expect(ios([..._uiImage, 'public.heic', 'public.tiff']), [
        'com.apple.uikit.image',
        'public.heic',
        'public.jpeg',
        'public.png',
        'public.tiff',
      ]);
    });

    test('macOS keeps its order and never converts', () {
      expect(
          appleImageReads(
              ['public.jpeg', 'public.png', 'public.heic', 'public.tiff'],
              ios: false),
          ['public.png', 'public.jpeg', 'public.tiff']);
    });

    test('nothing readable reads nothing', () {
      expect(ios(['public.html', 'public.utf8-plain-text']), isEmpty);
    });
  });

  group('the Dart side of the Swift package', () {
    test('bytes over the cap are never handed on', () async {
      readReply = (_) => bytesOf('public.png', 11);
      final read =
          await AppleClipboard.read('public.png', item: 0, maxBytes: 10);
      expect(read, isA<AppleClipboardTooLarge>());
      expect((read! as AppleClipboardTooLarge).size, 11);
    });

    test('only the image types are asked for or believed', () async {
      expect(await AppleClipboard.read('public.html', item: 0, maxBytes: 10),
          isNull);
      expect(await AppleClipboard.read('public.png', item: -1, maxBytes: 10),
          isNull);
      expect(await AppleClipboard.write('public.html', Uint8List(1)), isFalse);
      expect(
          await AppleClipboard.write('com.apple.uikit.image', Uint8List(1)),
          isFalse);
      expect(calls, isEmpty);
      offerReply = {
        'items': [
          ['public.html', 'public.jpeg', 7],
          'junk',
          ['com.apple.uikit.image'],
        ],
        'files': ['/a', 3, ''],
      };
      final offer = await AppleClipboard.offer();
      expect(offer.items, [
        ['public.jpeg'],
        <String>[],
        ['com.apple.uikit.image'],
      ]);
      expect(offer.filePaths, ['/a']);
    });

    test('a read answered in a type no file is sent as is dropped', () async {
      readReply = (_) => bytesOf('com.apple.uikit.image');
      expect(
          await AppleClipboard.read('com.apple.uikit.image',
              item: 0, maxBytes: 10),
          isNull);
    });

    test('every paste format has its own pasteboard type', () {
      expect(
          {for (final f in kPasteImageFormats) appleTypeForPasteFormat(f)}
              .toList(),
          AppleClipboard.imageTypes);
      expect(appleTypeForPasteFormat(Formats.gif), 'com.compuserve.gif');
    });
  });
}
