import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_scroll_behavior.dart';

Future<void> _frames(WidgetTester tester, int count) async {
  for (var i = 0; i < count; i++) {
    await tester.pump(const Duration(milliseconds: 16));
  }
}

Future<double> _holdOver(WidgetTester tester, ScrollController outer,
    Finder target) async {
  final at = tester.getCenter(target);
  final g = await tester.createGesture(
      kind: PointerDeviceKind.mouse, buttons: kMiddleMouseButton);
  await g.addPointer(location: at);
  await g.down(at);
  await tester.pump();
  await g.moveBy(const Offset(0, 100));
  await _frames(tester, 30);
  final off = outer.offset;
  await g.up();
  await tester.pump();
  return off;
}

void main() {
  testWidgets('a hold over a nested list that cannot scroll scrolls the page',
      variant: TargetPlatformVariant.only(TargetPlatform.windows),
      (tester) async {
    tester.view.physicalSize = const Size(600, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    final outer = ScrollController();
    await tester.pumpWidget(MaterialApp(
      theme: HollowThemeData.dark(),
      scrollBehavior: const HollowScrollBehavior(),
      home: Scaffold(
        body: ListView(
          controller: outer,
          children: [
            SizedBox(
              key: const Key('inner'),
              height: 300,
              // A short vertical list that fits: it cannot scroll.
              child: ListView(children: const [Text('a'), Text('b')]),
            ),
            for (var i = 0; i < 100; i++) SizedBox(height: 50, child: Text('row $i')),
          ],
        ),
      ),
    ));
    await tester.pumpAndSettle();
    final off = await _holdOver(tester, outer, find.byKey(const Key('inner')));
    expect(off, greaterThan(100), reason: 'the page stayed put: the inner list claimed the hold');
  });

  testWidgets('a hold over a multiline text field scrolls the page',
      variant: TargetPlatformVariant.only(TargetPlatform.windows),
      (tester) async {
    tester.view.physicalSize = const Size(600, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    final outer = ScrollController();
    await tester.pumpWidget(MaterialApp(
      theme: HollowThemeData.dark(),
      scrollBehavior: const HollowScrollBehavior(),
      home: Scaffold(
        body: ListView(
          controller: outer,
          children: [
            const TextField(key: Key('field'), maxLines: 6, minLines: 6),
            for (var i = 0; i < 100; i++) SizedBox(height: 50, child: Text('row $i')),
          ],
        ),
      ),
    ));
    await tester.pumpAndSettle();
    final off = await _holdOver(tester, outer, find.byKey(const Key('field')));
    expect(off, greaterThan(100), reason: 'the page stayed put: the field claimed the hold');
  });

  testWidgets('a hold over a sideways list (a code block) scrolls the page',
      variant: TargetPlatformVariant.only(TargetPlatform.windows),
      (tester) async {
    tester.view.physicalSize = const Size(600, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    final outer = ScrollController();
    await tester.pumpWidget(MaterialApp(
      theme: HollowThemeData.dark(),
      scrollBehavior: const HollowScrollBehavior(),
      home: Scaffold(
        body: ListView(
          controller: outer,
          children: [
            SizedBox(
              key: const Key('wide'),
              height: 200,
              child: ListView(
                scrollDirection: Axis.horizontal,
                children: [
                  for (var i = 0; i < 30; i++)
                    SizedBox(width: 100, child: Text('cell $i')),
                ],
              ),
            ),
            for (var i = 0; i < 100; i++) SizedBox(height: 50, child: Text('row $i')),
          ],
        ),
      ),
    ));
    await tester.pumpAndSettle();
    final off = await _holdOver(tester, outer, find.byKey(const Key('wide')));
    expect(off, greaterThan(100), reason: 'the sideways list claimed the hold');
  });
}
