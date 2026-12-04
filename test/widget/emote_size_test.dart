import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/emote_provider.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/chat/emote_image.dart';
import 'package:hollow/src/ui/chat/message_text_parser.dart';
import 'package:hollow/src/ui/chat/reaction_bar.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';

import '../helpers/test_app.dart';

const _hash = 'abababababababababababababababababababababababababababababababab';
const _emote = '[e:pog:$_hash]';

// A toggle makes the reactions chips; a bar without one shows read-only badges.
void _toggle(String _) {}

/// #82: custom emotes in reaction chips were too small to make out (16 px).
/// A chip's glyph is one box for both kinds, so an emote chip and an emoji chip
/// stand the same height and grow with the text scale; the count keeps its
/// label size. Inline emotes stay as tall as the text line around them.
void main() {
  final png = File('assets/hollow_logo_rounded.png').readAsBytesSync();

  Future<void> pump(WidgetTester tester, Widget child, {double scale = 1.0}) async {
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        emoteBytesProvider.overrideWith((ref, hash) async => png),
      ]),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        builder: (context, c) => MediaQuery(
          data: MediaQuery.of(context).copyWith(textScaler: TextScaler.linear(scale)),
          child: c!,
        ),
        home: Scaffold(body: Align(alignment: Alignment.topLeft, child: child)),
      ),
    ));
    await tester.pump();
    await tester.pump();
  }

  // The painted chip; on a phone its tap area is larger.
  Finder chipOf(String label) => find
      .ancestor(of: find.text(label), matching: find.byType(HollowPressable))
      .first;

  for (final scale in const [1.0, 1.5]) {
    testWidgets('a reaction emote and emoji share one glyph box at x$scale', (tester) async {
      await pump(
        tester,
        const ReactionBar(
          reactions: {
            _emote: ['a', 'b'],
            '👍': ['c'],
          },
          localPeerId: 'me',
          onToggleReaction: _toggle,
        ),
        scale: scale,
      );
      final glyph = kReactionGlyphSize * scale;
      final image = tester.getSize(find.byType(Image));
      expect(image, Size(glyph, glyph), reason: 'custom emote reaction size');
      final emoji = tester.getSize(find.ancestor(of: find.text('👍'), matching: find.byType(SizedBox)).first);
      expect(emoji.height, glyph, reason: 'the emoji takes the same box');

      final emoteChip = tester.getSize(chipOf('2'));
      final emojiChip = tester.getSize(chipOf('1'));
      expect(emoteChip.height, emojiChip.height, reason: 'the two kinds of chip line up');
      if (scale == 1.0) expect(emoteChip.height, 32, reason: 'a 32 px chip, the desktop control height');

      // The count is the chip's own label, untouched.
      final count = tester.widget<Text>(find.text('2'));
      expect(count.style?.fontSize, HollowTypography.label.fontSize);
    });
  }

  test('the reaction glyph is bigger than it was and within the stored 64 px', () {
    expect(kReactionGlyphSize, greaterThan(16));
    expect(kReactionGlyphSize, lessThanOrEqualTo(32));
  });

  for (final scale in const [1.0, 1.5]) {
    testWidgets('an inline emote is as tall as its text line at x$scale', (tester) async {
      final style = HollowTypography.body;
      await pump(
        tester,
        Builder(builder: (context) => buildMessageText('look $_emote here', context, baseStyle: style)),
        scale: scale,
      );
      final image = tester.getSize(find.byType(Image));
      final line = style.fontSize! * scale * style.height!;
      expect(image.height, closeTo(style.fontSize! * scale * 1.45, 0.01));
      // Within a pixel or two of the line: taller would open uneven gaps between
      // the lines of a paragraph.
      expect(image.height, lessThan(line + 2));
      expect(image.height, greaterThan(line - 2));
    });
  }

  testWidgets('a refused emote reaction still names itself', (tester) async {
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        emoteBytesProvider.overrideWith((ref, hash) async => png.sublist(0, 0)),
      ]),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: const Scaffold(
          body: ReactionBar(reactions: {_emote: ['a']}, localPeerId: 'me'),
        ),
      ),
    ));
    await tester.pump();
    await tester.pump();
    expect(find.text(':pog:'), findsOneWidget);
    expect(find.byType(EmoteImage), findsOneWidget);
  });
}
