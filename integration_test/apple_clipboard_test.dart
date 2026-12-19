/// The Swift package behind paste on iOS and macOS, against the real
/// pasteboard of a Simulator or a Mac (`flutter test
/// integration_test/apple_clipboard_test.dart -d DEVICE`). Writes the
/// pasteboard: run on a Simulator or a throwaway Mac session only.
library;

import 'dart:io';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/chat_pane_shared.dart';
import 'package:hollow/src/ui/chat/clipboard_paste.dart';
import 'package:hollow/src/ui/chat/emote_composer.dart';
import 'package:hollow_apple_clipboard/hollow_apple_clipboard.dart';
import 'package:integration_test/integration_test.dart';

/// A 1x1 PNG.
final _png = Uint8List.fromList([
  0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, //
  0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
  0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00,
  0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
  0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00,
  0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
]);

Future<Object?> _debug(String method, Map<String, Object?> args) =>
    AppleClipboard.channel.invokeMethod<Object?>(method, args);

/// A [width] x [height] PNG; not [opaque] = half its pixels transparent.
Future<Uint8List> _pngOf(int width, int height, {required bool opaque}) async {
  final recorder = ui.PictureRecorder();
  final canvas = ui.Canvas(recorder);
  canvas.drawRect(ui.Rect.fromLTWH(0, 0, width.toDouble(), height.toDouble()),
      ui.Paint()..color = const ui.Color(0xff3366cc));
  if (!opaque) {
    canvas.drawRect(
        ui.Rect.fromLTWH(0, 0, width / 2, height.toDouble()),
        ui.Paint()
          ..blendMode = ui.BlendMode.clear
          ..color = const ui.Color(0x00000000));
  }
  final image = await recorder.endRecording().toImage(width, height);
  final data = await image.toByteData(format: ui.ImageByteFormat.png);
  return data!.buffer.asUint8List();
}

/// The width and height [bytes] decode to.
Future<(int, int)> _sizeOf(Uint8List bytes) async {
  final codec = await ui.instantiateImageCodec(bytes);
  final frame = await codec.getNextFrame();
  return (frame.image.width, frame.image.height);
}

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('an image goes onto the pasteboard and comes back, capped',
      (tester) async {
    expect(await AppleClipboard.write('public.png', _png), isTrue);
    final probe = await AppleClipboard.probe();
    expect(probe.imageTypes, contains('public.png'));
    final read = await AppleClipboard.read('public.png',
        item: 0, maxBytes: kMaxFileSendBytes);
    final got = read! as AppleClipboardBytes;
    expect(got.bytes, _png);
    expect(got.type, 'public.png');
    final capped =
        await AppleClipboard.read('public.png', item: 0, maxBytes: 10);
    expect((capped! as AppleClipboardTooLarge).size, _png.length);
    final raw = await AppleClipboard.channel.invokeMapMethod<String, Object?>(
        'read', {'item': 0, 'type': 'public.png', 'maxBytes': 10});
    expect(raw, {'tooLarge': true, 'size': _png.length},
        reason: 'past the cap no bytes cross to Dart');
  });

  group('iPhone photos (review P1, Dec 19)', () {
    late Map<String, Uint8List> written;
    late List<List<PastedFile>> staged;
    late List<String> notices;

    setUp(() {
      written = {};
      staged = [];
      notices = [];
      var n = 0;
      pastedImageWriter = (name, bytes) async {
        written['${n++}_$name'] = bytes;
        return '/memory/$name';
      };
    });

    Future<void> paste() => pasteFromSystemClipboard(
        onFiles: staged.add, onNotice: notices.add, onText: (_) {});

    test('a photo copied as a UIImage pastes as an upright JPEG', () async {
      // A 4x2 photo shown turned right: 2 wide, 4 high.
      expect(
          await _debug('debugSetImages', {
            'images': [
              {'bytes': await _pngOf(4, 2, opaque: true), 'orientation': 3},
            ],
          }),
          1);
      expect((await AppleClipboard.probe()).imageTypes,
          contains(AppleClipboard.uiImageType));
      await paste();
      expect(notices, isEmpty);
      final bytes = written.values.single;
      expect(staged.single.single.name, endsWith('.jpg'));
      expect(bytes.sublist(0, 2), [0xff, 0xd8], reason: 'a JPEG');
      expect(await _sizeOf(bytes), (2, 4));
    });

    test('an image with transparency stays a PNG', () async {
      await _debug('debugSetImages', {
        'images': [
          {'bytes': await _pngOf(4, 2, opaque: false), 'orientation': 0},
        ],
      });
      await paste();
      expect(staged.single.single.name, endsWith('.png'));
      expect(await _sizeOf(written.values.single), (4, 2));
    });

    test('several copied photos paste as several files, in order', () async {
      await _debug('debugSetImages', {
        'images': [
          for (final width in [4, 6, 8])
            {'bytes': await _pngOf(width, 2, opaque: true), 'orientation': 0},
        ],
      });
      await paste();
      expect(staged.single.length, 3);
      expect({for (final f in staged.single) f.name}.length, 3);
      expect([for (final b in written.values) (await _sizeOf(b)).$1], [4, 6, 8]);
    });

    test('a HEIC photo pastes as the upright JPEG made of it', () async {
      final heic = await _debug('debugSetHeic',
          {'bytes': await _pngOf(4, 2, opaque: true), 'orientation': 6});
      expect(heic, isTrue, reason: 'ImageIO encodes HEIC on this Simulator');
      await paste();
      expect(staged.single.single.name, endsWith('.jpg'));
      expect(await _sizeOf(written.values.single), (2, 4));
    });

    test('an image over the pixel cap is refused before it is encoded',
        () async {
      await _debug('debugSetImages', {
        'images': [
          {'bytes': await _pngOf(4, 2, opaque: true), 'orientation': 0},
        ],
      });
      final read = await AppleClipboard.read(AppleClipboard.uiImageType,
          item: 0, maxBytes: kMaxFileSendBytes, maxPixels: 7);
      expect(read, isA<AppleClipboardTooLarge>());
      final heic = await _debug('debugSetHeic',
          {'bytes': await _pngOf(4, 2, opaque: true), 'orientation': 1});
      expect(heic, isTrue);
      expect(
          await AppleClipboard.read('public.heic',
              item: 0, maxBytes: kMaxFileSendBytes, maxPixels: 7),
          isA<AppleClipboardTooLarge>());
    });
  }, skip: !Platform.isIOS);

  testWidgets('the composer menu offers Paste for that image and stages it',
      (tester) async {
    expect(await AppleClipboard.write('public.png', _png), isTrue);
    final staged = <List<PastedFile>>[];
    final written = <String, Uint8List>{};
    pastedImageWriter = (name, bytes) async {
      written[name] = bytes;
      return '/memory/$name';
    };
    final controller = EmoteComposerController();
    final focus = FocusNode();
    await tester.pumpWidget(ProviderScope(
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Align(
            alignment: Alignment.bottomCenter,
            child: ChatComposerRow(
              controller: controller,
              focusNode: focus,
              hintText: 'Message',
              onChanged: (_) {},
              onKey: (_) => KeyEventResult.ignored,
              layerLink: LayerLink(),
              onExpressions: (_) {},
              onSend: () {},
              autofocus: false,
              onPasteFiles: staged.add,
            ),
          ),
        ),
      ),
    ));
    focus.requestFocus();
    await tester.pump();
    tester.state<EditableTextState>(find.byType(EditableText)).showToolbar();
    await tester.pumpAndSettle(const Duration(milliseconds: 100));
    await tester.tap(find.text('Paste'));
    for (var i = 0; i < 50 && staged.isEmpty; i++) {
      await tester.pump(const Duration(milliseconds: 100));
    }
    expect(written.values.single, _png);
    expect(staged.single.single.name, endsWith('.png'));
  });
}
