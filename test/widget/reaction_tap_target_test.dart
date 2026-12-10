
import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/ui/chat/reaction_bar.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';

import '../helpers/test_app.dart';

/// A reaction chip on a phone is a 44 px target around its 32 px painting; the
/// painted chips keep their size and gaps, and no target covers another's chip.
void main() {
  testWidgets('reaction chips meet the iOS 44 px tap target on a phone', (tester) async {
    tester.view.physicalSize = const Size(375, 300);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    final handle = tester.ensureSemantics();
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Center(
            child: ReactionBar(
              reactions: const {'👍': ['a'], '🔥': ['b', 'c']},
              localPeerId: 'me',
              onToggleReaction: (_) {},
            ),
          ),
        ),
      ),
    ));
    await tester.pump();
    await expectLater(tester, meetsGuideline(iOSTapTargetGuideline));
    handle.dispose();
  });

  final reactions = {for (var i = 0; i < 14; i++) String.fromCharCode(0x1F600 + i): ['p$i']};

  Future<List<String>> pumpMany(WidgetTester tester) async {
    tester.view.physicalSize = const Size(375, 400);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    final taps = <String>[];
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Padding(
            padding: const EdgeInsets.only(top: 40),
            child: Align(
              alignment: Alignment.topLeft,
              child: ReactionBar(reactions: reactions, localPeerId: 'me', onToggleReaction: taps.add),
            ),
          ),
        ),
      ),
    ));
    await tester.pump();
    return taps;
  }

  Rect painted(WidgetTester tester, String emoji) => tester.getRect(
      find.ancestor(of: find.text(emoji), matching: find.byType(HollowPressable)).first);

  testWidgets('a tap just outside the painted chip still reacts on a phone', (tester) async {
    final taps = await pumpMany(tester);
    final first = reactions.keys.first;
    final last = reactions.keys.last;
    final top = painted(tester, first);
    final bottom = painted(tester, last);
    expect(top.height, 32, reason: 'the painting keeps its size');
    expect(bottom.top, greaterThan(top.bottom), reason: 'the fixture must wrap');
    await tester.tapAt(Offset(top.center.dx, top.top - 5));
    await tester.tapAt(Offset(bottom.center.dx, bottom.bottom + 5));
    expect(taps, [first, last]);
  });

  testWidgets('wrapped rows keep their painted gap and every chip keeps its own painting', (tester) async {
    final taps = await pumpMany(tester);
    final rects = {for (final e in reactions.keys) e: painted(tester, e)};
    final tops = rects.values.map((r) => r.top).toSet().toList()..sort();
    expect(tops.length, greaterThan(1), reason: 'the fixture must wrap');
    final rowGap = tops[1] - (tops[0] + 32);
    expect(rowGap, inInclusiveRange(HollowSpacing.xs, HollowSpacing.sm), reason: 'painted row gap $rowGap');
    // The painted edge of a first-row chip belongs to it, not to the chip below.
    for (final e in reactions.keys.where((e) => rects[e]!.top == tops[0])) {
      taps.clear();
      await tester.tapAt(Offset(rects[e]!.center.dx, rects[e]!.bottom - 0.5));
      expect(taps, [e]);
    }
  });

  testWidgets('desktop chips keep their size and the old 4 px gaps', (tester) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.windows;
    addTearDown(() => debugDefaultTargetPlatformOverride = null);
    await pumpMany(tester);
    final rects = reactions.keys.map((e) => painted(tester, e)).toList();
    final tops = rects.map((r) => r.top).toSet().toList()..sort();
    expect(tops[1] - (tops[0] + 32), HollowSpacing.xs);
    debugDefaultTargetPlatformOverride = null;
  });
}
