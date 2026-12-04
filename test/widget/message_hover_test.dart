// The message hover: the row paints its own highlight (no layout change, it
// scrolls with the row), and the action bar (#167) sits inside the row's own
// top-right corner, fits a one-line row, stays whole under the list top, rides
// the row through a scroll, never swallows a wheel or a trackpad scroll, and
// offers the recent reactions, Add reaction, Reply, Edit (own messages) and
// More (Add reaction and More beside a call).
import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart' show RenderParagraph, SelectedContent;
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/emoji_picker.dart';
import 'package:hollow/src/ui/chat/message_action_bar.dart';

import '../helpers/test_app.dart';

Future<void> _pumpList(
  WidgetTester tester,
  ScrollController controller, {
  double width = 900,
  bool reverse = false,
  double rowHeight = 40,
  void Function(SelectedContent? content)? onSelection,
  String Function(int i)? text,
  void Function(String emoji)? onReaction,
  bool isMe = false,
  VoidCallback? onReply,
  VoidCallback? onEditStart,
}) {
  final label = text ?? (i) => 'message $i';
  return tester.pumpWidget(
    ProviderScope(
      overrides: hollowTestOverrides(),
      child: MaterialApp(
        debugShowCheckedModeBanner: false,
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Align(
            alignment: Alignment.topLeft,
            child: Padding(
              // Room above the list: the header a bar must never cover.
              padding: const EdgeInsets.only(top: 50),
              child: MessageActionBarScope(
                child: SizedBox(
                  height: 300,
                  width: width,
                  child: ListView.builder(
                    controller: controller,
                    reverse: reverse,
                    itemCount: 40,
                    itemBuilder: (_, i) => MessageHoverWrapper(
                      key: ValueKey(i),
                      isMe: isMe,
                      messageId: 'm-$i',
                      currentText: label(i),
                      onReply: onReply ?? () {},
                      onEditStart: onEditStart,
                      onReaction: onReaction ?? (_) {},
                      child: SizedBox(
                        height: rowHeight,
                        child: Padding(
                          // A row's own top padding, as MessageRow has.
                          padding:
                              const EdgeInsets.only(top: HollowSpacing.xxs),
                          child: onSelection != null
                              ? SelectionArea(
                                  onSelectionChanged: onSelection,
                                  child: Text(label(i)))
                              : Text(label(i)),
                        ),
                      ),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    ),
  );
}

Color? _paintedBehind(WidgetTester tester, String text) {
  final box = tester.widget<DecoratedBox>(find
      .ancestor(of: find.text(text), matching: find.byType(DecoratedBox))
      .first);
  return (box.decoration as BoxDecoration).color;
}

Finder get _bar => find.byType(CompositedTransformFollower);

Rect _barRect(WidgetTester tester) => tester.getRect(find
    .descendant(of: _bar, matching: find.byType(Container))
    .first);

Rect _rowRect(WidgetTester tester, String t) => tester.getRect(find
    .ancestor(of: find.text(t), matching: find.byType(MessageHoverWrapper))
    .first);

Future<TestGesture> _hover(WidgetTester tester, String text) async {
  final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
  await mouse.addPointer(location: Offset.zero);
  addTearDown(mouse.removePointer);
  await mouse.moveTo(tester.getCenter(find.text(text)));
  await tester.pump();
  return mouse;
}

List<String> _barLabels(WidgetTester tester) => [
      for (final e in find
          .descendant(of: _bar, matching: find.byType(Semantics))
          .evaluate())
        if ((e.widget as Semantics).properties.label case final l?)
          if (l.isNotEmpty) l,
    ];

void main() {
  setUp(() => debugSetRecentReactions(null));
  tearDown(() => debugSetRecentReactions(null));

  testWidgets('hover highlights the row in place and the bar sits inside its '
      'top-right corner', (tester) async {
    final controller = ScrollController();
    addTearDown(controller.dispose);
    await _pumpList(tester, controller);

    final before = tester.getRect(find.text('message 3'));
    await _hover(tester, 'message 3');

    final hollow = HollowTheme.of(tester.element(find.text('message 3')));
    expect(_paintedBehind(tester, 'message 3'), hollow.rowHover);
    expect(_paintedBehind(tester, 'message 2'), isNull);
    expect(tester.getRect(find.text('message 3')), before,
        reason: 'the highlight must not move the layout');

    expect(_bar, findsOneWidget);
    final bar = _barRect(tester);
    final row = _rowRect(tester, 'message 3');
    expect(bar.top, closeTo(row.top, 0.5),
        reason: 'in the row\'s own corner, never over the row above');
    expect(bar.bottom, lessThanOrEqualTo(row.bottom),
        reason: 'never over the row below');
    expect(bar.height, kActionBarHeight);
    expect(bar.right, closeTo(row.right - HollowSpacing.lg, 0.5));

    // Scroll under a still pointer: the bar follows whichever row is under
    // it now, never staying at the old screen position.
    controller.jumpTo(60);
    await tester.pump();
    await tester.pump();
    final hovered = List.generate(40, (i) => 'message $i').firstWhere((t) =>
        find.text(t).evaluate().isNotEmpty &&
        _paintedBehind(tester, t) == hollow.rowHover);
    expect(_barRect(tester).top,
        closeTo(_rowRect(tester, hovered).top, 0.5));
  });

  testWidgets('a one-line row shorter than the bar gets a bar its own height',
      (tester) async {
    final controller = ScrollController();
    addTearDown(controller.dispose);
    // A one-line follow-up (23.6 at text scale 1) at a smaller chat text.
    await _pumpList(tester, controller, rowHeight: 21);
    await _hover(tester, 'message 3');
    final bar = _barRect(tester);
    final row = _rowRect(tester, 'message 3');
    expect(bar.top, closeTo(row.top, 0.5));
    expect(bar.bottom, lessThanOrEqualTo(row.bottom + 0.01),
        reason: 'the bar must not spill into the row below');
    expect(bar.height, closeTo(21, 0.01));
    expect(_barLabels(tester), contains('Add reaction'),
        reason: 'the buttons shrink with it, none is dropped');
  });

  testWidgets('a row partly under the list top keeps its bar whole at the '
      'list top', (tester) async {
    final controller = ScrollController();
    addTearDown(controller.dispose);
    await _pumpList(tester, controller);
    // Row 2 spans 80..120 in the list; 95 puts 15 px of it above the top.
    controller.jumpTo(95);
    await tester.pump();
    final list = tester.getRect(find.byType(ListView));
    final row = _rowRect(tester, 'message 2');
    expect(row.top, lessThan(list.top));
    final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
    await mouse.addPointer(location: Offset.zero);
    addTearDown(mouse.removePointer);
    await mouse.moveTo(Offset(row.center.dx, row.bottom - 5));
    await tester.pump();
    expect(_bar, findsOneWidget);
    expect(_barRect(tester).top, closeTo(list.top, 0.5),
        reason: 'pinned to max(row top, list top), never cut by the list');

    // A scroll under the shown bar re-pins it to the row's new top.
    controller.jumpTo(85);
    await tester.pump();
    await tester.pump();
    final moved = _rowRect(tester, 'message 2');
    expect(_barRect(tester).top, closeTo(list.top, 0.5));
    controller.jumpTo(70);
    await tester.pump();
    await tester.pump();
    expect(_paintedBehind(tester, 'message 2'), isNotNull);
    expect(_barRect(tester).top,
        closeTo(_rowRect(tester, 'message 2').top, 0.5),
        reason: 'once the whole row shows, back in its own corner');
    expect(moved.top, lessThan(list.top));
  });

  testWidgets('a selection drag from the row runs on under the bar',
      (tester) async {
    String? selected;
    final controller = ScrollController();
    addTearDown(controller.dispose);
    final long = 'the first line of this message is long enough to run under '
        'the hover bar at the right end';
    await _pumpList(tester, controller,
        width: 700,
        onSelection: (c) => selected = c?.plainText,
        text: (i) => i == 3 ? long : 'm $i');
    await _hover(tester, long);
    final bar = _barRect(tester);
    final text = tester.getRect(find.text(long));
    expect(bar.overlaps(text), isTrue,
        reason: 'the bar covers the end of the first line while hovered');
    final drag = await tester.startGesture(
        Offset(text.left + 2, text.center.dy),
        kind: PointerDeviceKind.mouse);
    await tester.pump();
    await drag.moveTo(Offset(bar.center.dx, text.center.dy));
    await tester.pump();
    await drag.moveTo(Offset(text.right - 1, text.center.dy));
    await tester.pump();
    await drag.up();
    await tester.pump();
    expect(selected, isNotNull);
    expect(selected!.endsWith('right end'), isTrue,
        reason: 'text under the bar is still selectable by a drag through it');
    await tester.pumpAndSettle(const Duration(seconds: 2));
  });

  for (final reverse in [false, true]) {
    testWidgets('a wheel over the bar scrolls the chat (reverse: $reverse)',
        (tester) async {
      final controller = ScrollController();
      addTearDown(controller.dispose);
      await _pumpList(tester, controller, reverse: reverse);
      // Mid-list, so the wheel moves it either way.
      controller.jumpTo(200);
      await tester.pump();
      final pointer = TestPointer(2, PointerDeviceKind.mouse);
      final onRow = tester.getCenter(find.text('message 8'));
      await tester.sendEventToBinding(pointer.addPointer(location: onRow));
      await tester.sendEventToBinding(pointer.hover(onRow));
      await tester.pump();
      expect(_bar, findsOneWidget);

      // The same wheel turn over the row itself, as the reference.
      await tester.sendEventToBinding(pointer.scroll(const Offset(0, 50)));
      await tester.pump();
      final step = controller.offset;
      expect(step, isNot(200));
      controller.jumpTo(200);
      await tester.pump();
      await tester.pump();

      await tester.sendEventToBinding(pointer.hover(onRow));
      await tester.pump();
      await tester.sendEventToBinding(pointer.hover(_barRect(tester).center));
      await tester.pump();
      expect(_bar, findsOneWidget, reason: 'the pointer rests on the bar');
      await tester.sendEventToBinding(pointer.scroll(const Offset(0, 50)));
      await tester.pump();
      expect(controller.offset, step,
          reason: 'over the bar the wheel scrolls exactly as over the row');
      await tester.sendEventToBinding(pointer.removePointer());
      // The dismiss and the tooltip's hover timers.
      await tester.pumpAndSettle(const Duration(seconds: 2));
    });
  }

  for (final reverse in [false, true]) {
    testWidgets('a trackpad scroll over the bar scrolls the chat '
        '(reverse: $reverse)', (tester) async {
      // macOS and precision touchpads send pan-zoom, hit-tested once at its
      // start: over the Overlay bar the list's drag never saw it (review F1).
      Future<void> pan(Offset at) async {
        final pad = TestPointer(7, PointerDeviceKind.trackpad);
        await tester.sendEventToBinding(pad.panZoomStart(at));
        for (var i = 1; i <= 5; i++) {
          await tester.sendEventToBinding(
              pad.panZoomUpdate(at, pan: Offset(0, -20.0 * i)));
          await tester.pump(const Duration(milliseconds: 16));
        }
        await tester.sendEventToBinding(pad.panZoomEnd());
        await tester.pumpAndSettle();
      }

      final controller = ScrollController();
      addTearDown(controller.dispose);
      await _pumpList(tester, controller, reverse: reverse);
      controller.jumpTo(200);
      await tester.pump();
      final mouse = TestPointer(2, PointerDeviceKind.mouse);
      final onRow = tester.getCenter(find.text('message 8'));
      await tester.sendEventToBinding(mouse.addPointer(location: onRow));
      await tester.sendEventToBinding(mouse.hover(onRow));
      await tester.pump();
      expect(_bar, findsOneWidget);

      await pan(onRow);
      final overRow = controller.offset;
      expect(overRow, isNot(200), reason: 'reference: over the row');

      controller.jumpTo(200);
      await tester.pump();
      await tester.sendEventToBinding(mouse.hover(onRow));
      await tester.pump();
      final onBar = _barRect(tester).center;
      await tester.sendEventToBinding(mouse.hover(onBar));
      await tester.pump();
      expect(_bar, findsOneWidget, reason: 'the pointer rests on the bar');
      await pan(onBar);
      expect(controller.offset, closeTo(overRow, 0.5),
          reason: 'over the bar a trackpad scroll moves the chat as over '
              'the row');
      await tester.sendEventToBinding(mouse.removePointer());
      await tester.pumpAndSettle(const Duration(seconds: 2));
    });
  }

  testWidgets('a wide chat offers the three recent reactions, Add reaction, '
      'Reply, Edit on your own message, then More', (tester) async {
    debugSetRecentReactions(['\u{1F389}', '\u{1F44D}']);
    final reacted = <String>[];
    var replies = 0;
    var edits = 0;
    final controller = ScrollController();
    addTearDown(controller.dispose);
    await _pumpList(tester, controller,
        isMe: true,
        onReaction: reacted.add,
        onReply: () => replies++,
        onEditStart: () => edits++);
    final mouse = await _hover(tester, 'message 3');
    expect(_barLabels(tester), [
      'React \u{1F389}',
      'React \u{1F44D}',
      // Padded from the defaults, without repeating a recent one.
      'React \u{2764}\u{FE0F}',
      'Add reaction',
      'Reply',
      'Edit message',
      'More message actions',
    ]);

    await tester.tap(find.bySemanticsLabel('React \u{1F389}'));
    await tester.pump();
    expect(reacted, ['\u{1F389}']);
    expect(_bar, findsNothing, reason: 'the bar closes after a reaction');

    await mouse.moveTo(tester.getCenter(find.text('message 4')));
    await tester.pump();
    await tester.tap(find.bySemanticsLabel('Reply'));
    await tester.pump();
    expect(replies, 1);
    expect(_bar, findsNothing, reason: 'the bar closes after Reply');

    await mouse.moveTo(tester.getCenter(find.text('message 5')));
    await tester.pump();
    await tester.tap(find.bySemanticsLabel('Edit message'));
    await tester.pump();
    expect(edits, 1);
    expect(_bar, findsNothing, reason: 'the bar closes after Edit');
  });

  testWidgets('a wide chat offers no Edit on someone else\'s message',
      (tester) async {
    final controller = ScrollController();
    addTearDown(controller.dispose);
    // A surface that wires Edit anyway still shows it only on our own rows.
    await _pumpList(tester, controller, onEditStart: () {});
    await _hover(tester, 'message 3');
    final labels = _barLabels(tester);
    expect(labels.sublist(labels.length - 3),
        ['Add reaction', 'Reply', 'More message actions']);
    expect(labels, isNot(contains('Edit message')));
  });

  testWidgets('the wide bar stays in its row\'s corner, clear of a short '
      'line\'s text', (tester) async {
    final controller = ScrollController();
    addTearDown(controller.dispose);
    await _pumpList(tester, controller,
        isMe: true, rowHeight: 21, onEditStart: () {});
    await _hover(tester, 'message 3');
    final bar = _barRect(tester);
    final row = _rowRect(tester, 'message 3');
    expect(bar.top, closeTo(row.top, 0.5));
    expect(bar.bottom, lessThanOrEqualTo(row.bottom + 0.01),
        reason: 'never into the row below');
    expect(bar.right, closeTo(row.right - HollowSpacing.lg, 0.5));
    expect(bar.left, greaterThan(row.left + row.width / 2),
        reason: 'all seven buttons fit in the right half of a wide row');
    // The glyphs' own extent: a Text box stretches to the row's width.
    final paragraph =
        tester.renderObject<RenderParagraph>(find.text('message 3'));
    final line = tester.getTopLeft(find.text('message 3')) &
        Size(paragraph.getMaxIntrinsicWidth(double.infinity),
            paragraph.size.height);
    expect(bar.overlaps(line), isFalse,
        reason: 'the bar never covers a short line\'s text');
    expect(_barLabels(tester), contains('Edit message'),
        reason: 'the buttons shrink with a short row, none is dropped');
  });

  testWidgets('a narrow chat, like the one beside a voice room, keeps only '
      'Add reaction and More, with Reply and Edit in More', (tester) async {
    final controller = ScrollController();
    addTearDown(controller.dispose);
    await _pumpList(tester, controller,
        width: 320, isMe: true, onEditStart: () {});
    await _hover(tester, 'message 3');
    expect(_barLabels(tester), ['Add reaction', 'More message actions']);
    expect(_barRect(tester).width, lessThan(80));

    await tester.tap(find.bySemanticsLabel('More message actions'));
    await tester.pumpAndSettle();
    expect(find.text('Reply'), findsOneWidget);
    expect(find.text('Edit message'), findsOneWidget);
  });

  test('recent reactions lead, then the defaults', () {
    debugSetRecentReactions(null);
    expect(recentReactions(3), kQuickReactionEmojis.take(3).toList(),
        reason: 'before anything was used');
    debugSetRecentReactions(['a', kQuickReactionEmojis[0]]);
    expect(recentReactions(3),
        ['a', kQuickReactionEmojis[0], kQuickReactionEmojis[1]]);
  });
}
