// e15-fillbar: a chat header's status line gives way to the title. It takes
// only what the title leaves, ellipsizes inside it, and goes once even a short
// line won't fit; it never overflows the header.
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/sync_progress_provider.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/chat_pane_shared.dart';
import 'package:hollow/src/ui/chat/older_history_line.dart';

Future<void> _pump(WidgetTester tester, double width) async {
  tester.view.physicalSize = Size(width, 400);
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(MaterialApp(
    theme: HollowThemeData.dark(),
    home: Scaffold(
      body: Align(
        alignment: Alignment.topLeft,
        child: ChatHeaderBar(
          leading: const SizedBox.square(dimension: 20),
          title: 'a channel with a long name',
          status: OlderHistoryLine(
              progress: OlderProgress(
                  loaded: 123456, reached: 0.4, at: DateTime(2026, 12, 6))),
          actions: [
            for (var i = 0; i < 4; i++) const SizedBox.square(dimension: 32),
          ],
        ),
      ),
    ),
  ));
}

void main() {
  testWidgets('a header with no room for its status drops it', (tester) async {
    await _pump(tester, 360);
    expect(tester.takeException(), isNull, reason: 'the header overflowed');
    expect(find.byType(OlderHistoryLine), findsNothing,
        reason: 'a status with no room stayed');
  });

  testWidgets('a header with room shows its status beside the title',
      (tester) async {
    await _pump(tester, 520);
    expect(tester.takeException(), isNull, reason: 'the header overflowed');
    expect(find.byType(OlderHistoryLine), findsOneWidget);
    final title = tester.getRect(find.text('a channel with a long name'));
    final status = tester.getRect(find.byType(OlderHistoryLine));
    expect(title.width, greaterThanOrEqualTo(119.5),
        reason: 'the status squeezed the title under what it keeps');
    expect(title.right <= status.left, isTrue,
        reason: 'the status covered the title');
  });
}
