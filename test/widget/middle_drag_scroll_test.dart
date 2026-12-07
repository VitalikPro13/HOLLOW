// #188: holding the middle mouse button scrolls a list, at a speed and in a
// direction set by the pointer's distance from the press point, and stops on
// release. A middle CLICK scrolls nothing: Linux pastes on it.
import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/chat_pane_shared.dart';
import 'package:hollow/src/ui/components/hollow_scroll_behavior.dart';
import 'package:hollow/src/ui/components/middle_drag_scroll.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:scrollable_positioned_list/scrollable_positioned_list.dart';

import '../helpers/test_app.dart';

late ItemPositionsListener _positions;

Future<void> _pumpChat(WidgetTester tester) async {
  tester.view.physicalSize = const Size(600, 800);
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  _positions = ItemPositionsListener.create();
  await tester.pumpWidget(ProviderScope(
    overrides: hollowTestOverrides(),
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      home: Scaffold(
        body: Builder(
          builder: (context) => reversedChatList(
            context: context,
            itemScrollController: ItemScrollController(),
            itemPositionsListener: _positions,
            scrollOffsetController: ScrollOffsetController(),
            itemCount: 300,
            indexByMessageId: {for (var i = 0; i < 300; i++) 'm$i': i},
            itemBuilder: (context, revIndex) => SizedBox(
              key: ValueKey('m${299 - revIndex}'),
              height: 60,
              child: Text('message ${299 - revIndex}'),
            ),
          ),
        ),
      ),
    ),
  ));
  await tester.pumpAndSettle();
}

/// The newest row on screen, as a reversed index: 0 = pinned to the bottom.
int _newestShown() => _positions.itemPositions.value
    .where((p) => p.itemTrailingEdge > 0 && p.itemLeadingEdge < 1)
    .map((p) => p.index)
    .reduce((a, b) => a < b ? a : b);

Future<void> _frames(WidgetTester tester, int count) async {
  for (var i = 0; i < count; i++) {
    await tester.pump(const Duration(milliseconds: 16));
  }
}

/// One mouse for the whole test, its middle button pressed at [at].
TestGesture? _mouse;

Future<TestGesture> _middleDown(WidgetTester tester, Offset at) async {
  var g = _mouse;
  if (g == null) {
    g = await tester.createGesture(
        kind: PointerDeviceKind.mouse, buttons: kMiddleMouseButton);
    await g.addPointer(location: at);
    _mouse = g;
  } else {
    await g.moveTo(at);
  }
  await g.down(at);
  await tester.pump();
  return g;
}

void main() {
  test('speed: nothing inside the dead zone, then faster further out', () {
    const dz = MiddleDragScroll.deadZone;
    expect(MiddleDragScroll.speedFor(0), 0);
    expect(MiddleDragScroll.speedFor(dz), 0);
    expect(MiddleDragScroll.speedFor(-dz), 0);
    expect(MiddleDragScroll.speedFor(dz + 1), greaterThan(0));
    expect(MiddleDragScroll.speedFor(-dz - 1), lessThan(0));
    expect(MiddleDragScroll.speedFor(150),
        greaterThan(2 * MiddleDragScroll.speedFor(60)));
    expect(MiddleDragScroll.speedFor(-5000), -MiddleDragScroll.speedFor(5000));
  });

  const centre = Offset(300, 400);
  setUp(() => _mouse = null);

  testWidgets('holding above the press point walks back through history',
      (tester) async {
    await _pumpChat(tester);
    expect(_newestShown(), 0);

    final g = await _middleDown(tester, centre);
    await g.moveBy(const Offset(0, -120));
    await _frames(tester, 30);
    final moved = _newestShown();
    expect(moved, greaterThan(3), reason: 'it scrolled toward older messages');

    await _frames(tester, 30);
    final further = _newestShown();
    expect(further, greaterThan(moved), reason: 'it keeps going while held');

    await g.up();
    await tester.pump();
    final released = _newestShown();
    await _frames(tester, 30);
    expect(_newestShown(), released, reason: 'release stops it');
  });

  testWidgets('holding below goes back toward the newest, faster further out',
      (tester) async {
    await _pumpChat(tester);
    var g = await _middleDown(tester, centre);
    await g.moveBy(const Offset(0, -200));
    await _frames(tester, 40);
    await g.up();
    await tester.pump();
    final start = _newestShown();
    expect(start, greaterThan(10));

    g = await _middleDown(tester, centre);
    await g.moveBy(const Offset(0, 40));
    await _frames(tester, 20);
    await g.up();
    await tester.pump();
    final slow = start - _newestShown();
    expect(slow, greaterThan(0), reason: 'below the press point = newer');

    final before = _newestShown();
    g = await _middleDown(tester, centre);
    await g.moveBy(const Offset(0, 150));
    await _frames(tester, 20);
    await g.up();
    await tester.pump();
    expect(before - _newestShown(), greaterThan(slow),
        reason: 'further from the press point = faster');
  });

  testWidgets('a middle click, or a hold inside the dead zone, scrolls nothing',
      (tester) async {
    await _pumpChat(tester);
    var g = await _middleDown(tester, centre);
    await g.up();
    await _frames(tester, 20);
    expect(_newestShown(), 0);

    g = await _middleDown(tester, centre);
    await g.moveBy(const Offset(0, -MiddleDragScroll.deadZone + 2));
    await _frames(tester, 40);
    expect(_newestShown(), 0);
    await g.up();
  });

  testWidgets('the left button is left to text selection', (tester) async {
    await _pumpChat(tester);
    final g = await tester.createGesture(kind: PointerDeviceKind.mouse);
    await g.addPointer(location: centre);
    await g.down(centre);
    await g.moveBy(const Offset(0, -120));
    await _frames(tester, 30);
    expect(_newestShown(), 0);
    await g.up();
  });

  testWidgets('any app list with a scrollbar scrolls the same way',
      variant: TargetPlatformVariant.only(TargetPlatform.windows),
      (tester) async {
    tester.view.physicalSize = const Size(600, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    final controller = ScrollController();
    await tester.pumpWidget(MaterialApp(
      theme: HollowThemeData.dark(),
      scrollBehavior: const HollowScrollBehavior(),
      home: Scaffold(
        body: ListView.builder(
          controller: controller,
          itemCount: 200,
          itemBuilder: (_, i) => SizedBox(height: 50, child: Text('row $i')),
        ),
      ),
    ));
    await tester.pumpAndSettle();

    final g = await _middleDown(tester, centre);
    await g.moveBy(const Offset(0, 100));
    await _frames(tester, 30);
    expect(controller.offset, greaterThan(100));
    await g.up();
    await tester.pump();
    final held = controller.offset;
    await _frames(tester, 20);
    expect(controller.offset, held);
  });

  testWidgets('a hold past the dead zone shows the anchor and the up-down '
      'cursor, and release takes both away', (tester) async {
    await _pumpChat(tester);
    final g = await tester.createGesture(
        kind: PointerDeviceKind.mouse, buttons: kMiddleMouseButton);
    await g.addPointer(location: centre);
    await g.down(centre);
    await tester.pump();
    MouseCursor cursor() => tester
        .widget<MouseRegion>(find
            .descendant(
                of: find.byType(MiddleDragScroll),
                matching: find.byType(MouseRegion))
            .first)
        .cursor;
    expect(find.byIcon(LucideIcons.chevronsUpDown), findsNothing,
        reason: 'a press alone flashed the anchor');
    await g.moveBy(const Offset(0, -80));
    await _frames(tester, 5);
    expect(find.byIcon(LucideIcons.chevronsUpDown), findsOneWidget);
    expect(tester.getCenter(find.byIcon(LucideIcons.chevronsUpDown)), centre,
        reason: 'the anchor marks the press point');
    expect(cursor(), SystemMouseCursors.resizeUpDown);
    await g.up();
    await tester.pump();
    expect(find.byIcon(LucideIcons.chevronsUpDown), findsNothing);
    expect(cursor(), isNot(SystemMouseCursors.resizeUpDown));
    await g.removePointer();
  });
}
