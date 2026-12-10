import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/emote_provider.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/reaction_bar.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';

import '../helpers/test_app.dart';

const _hash = 'abababababababababababababababababababababababababababababababab';
/// The emoji face this host's app draws with, as the test runner can load it:
/// Apple Color Emoji on a Mac, Segoe UI Emoji on Windows (#183: its picture
/// hangs low, and the old line box clipped its bottom), the bundled Noto on
/// Linux. [family] is the name the app's fallback list asks for.
({File file, String family, String name})? _face() {
  if (Platform.isMacOS) {
    return (
      file: File('/System/Library/Fonts/Apple Color Emoji.ttc'),
      family: 'AppleColorEmoji',
      name: 'Apple'
    );
  }
  if (Platform.isWindows) {
    final root = Platform.environment['WINDIR'] ?? r'C:\Windows';
    return (
      file: File('$root\\Fonts\\seguiemj.ttf'),
      family: 'Segoe UI Emoji',
      name: 'Segoe'
    );
  }
  if (Platform.isLinux) {
    return (
      file: File('assets/fonts/NotoColorEmoji.ttf'),
      family: 'NotoColorEmoji',
      name: 'Noto'
    );
  }
  return null;
}

/// #82 review, #183: a reaction emoji's ink sits centred in its chip, whole,
/// and level with an emote's beside it, in the emoji face of the host it runs
/// on (each OS draws its own).
void main() {
  final png = File('assets/hollow_logo_rounded.png').readAsBytesSync();
  final face = _face();
  final skip = face != null && face.file.existsSync()
      ? null
      : 'needs this host\'s emoji face';
  setUpAll(() async {
    if (skip != null) return;
    final bytes = face!.file.readAsBytesSync();
    await (FontLoader(face.family)..addFont(Future.value(ByteData.view(bytes.buffer)))).load();
  });

  for (final emoji in const ['😂', '😕', '❤️', '👍']) {
  for (final scale in const [1.0, 2.0]) {
    testWidgets('a reaction $emoji sits centred and whole in its chip at x$scale (${face?.name})', skip: skip != null, (tester) async {
      const key = Key('b');
      tester.view.physicalSize = const Size(400, 200);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      await tester.pumpWidget(ProviderScope(
        overrides: hollowTestOverrides(extra: [emoteBytesProvider.overrideWith((ref, h) async => png)]),
        child: MaterialApp(
          theme: HollowThemeData.light(),
          builder: (context, c) => MediaQuery(
              data: MediaQuery.of(context).copyWith(textScaler: TextScaler.linear(scale)), child: c!),
          home: Scaffold(
            backgroundColor: const Color(0xFFFFFFFF),
            body: DefaultTextStyle.merge(
              style: TextStyle(fontFamilyFallback: [face!.family]),
              child: Align(
                alignment: Alignment.topLeft,
                child: RepaintBoundary(
                  key: key,
                  child: ColoredBox(
                    color: const Color(0xFFFFFFFF),
                    child: ReactionBar(
                      reactions: {'[e:pog:$_hash]': const ['a', 'b'], emoji: const ['c']},
                      localPeerId: 'me',
                      onToggleReaction: (_) {},
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
      ));
      await tester.pump();
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 300)));
      await tester.pump();
      final boundary = tester.renderObject<RenderRepaintBoundary>(find.byKey(key));
      final origin = tester.getTopLeft(find.byKey(key));
      late ByteData rgba;
      late int w;
      await tester.runAsync(() async {
        final img = await boundary.toImage();
        w = img.width;
        rgba = (await img.toByteData(format: ui.ImageByteFormat.rawRgba))!;
        img.dispose();
      });
      // The painted chip, not its touch area.
      Rect chip(String count) => tester.getRect(find
          .ancestor(of: find.text(count), matching: find.byType(HollowPressable))
          .first);
      (double, double) inkY(Rect r) {
        // The glyph's column span: from the chip's inner left edge to the count.
        final fill = [rgba.getUint8(((r.top.toInt() - origin.dy.toInt() + 3) * w + r.left.toInt() - origin.dx.toInt() + 3) * 4)];
        double? top, bottom;
        for (var y = r.top.toInt() + 2; y < r.bottom.toInt() - 2; y++) {
          for (var x = r.left.toInt() + 3; x < r.left.toInt() + 3 + (kReactionGlyphSize * scale).toInt(); x++) {
            final i = ((y - origin.dy.toInt()) * w + (x - origin.dx.toInt())) * 4;
            final d = (rgba.getUint8(i) - fill[0]).abs() + (rgba.getUint8(i + 1) - fill[0]).abs() + (rgba.getUint8(i + 2) - fill[0]).abs();
            if (d > 60) {
              top ??= y.toDouble();
              bottom = y.toDouble();
            }
          }
        }
        return (top! - r.top, bottom! - r.top);
      }
      final emojiChip = chip('1');
      final emoteChip = chip('2');
      final (et, eb) = inkY(emojiChip);
      final (mt, mb) = inkY(emoteChip);
      final emojiOff = (et + eb) / 2 - (emojiChip.height - 1) / 2;
      final emoteOff = (mt + mb) / 2 - (emoteChip.height - 1) / 2;
      final bottomGap = emojiChip.height - 1 - eb;
      expect(emojiOff.abs(), lessThanOrEqualTo(1.0 * scale),
          reason: 'emoji ink is ${emojiOff.toStringAsFixed(1)} px from the chip centre (top gap $et, bottom gap $bottomGap)');
      // Whole: the chip's inner padding shows on both sides of the picture.
      expect(et, greaterThanOrEqualTo(2.0 * scale), reason: 'the top of the emoji is cut or touches the chip edge');
      expect(bottomGap, greaterThanOrEqualTo(2.0 * scale), reason: 'the bottom of the emoji is cut or touches the chip edge');
      expect((emojiOff - emoteOff).abs(), lessThanOrEqualTo(1.0 * scale),
          reason: 'an emoji chip and an emote chip side by side hold their glyphs at different heights');
    });
  }
  }
}
