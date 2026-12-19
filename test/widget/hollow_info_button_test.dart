// The settings "i" (Vitalik, Dec 13 + Dec 19): one short line under a setting,
// the rest behind an "i" that a click or tap opens. What a wrong build would
// get wrong silently: the "i" losing its keyboard path or its screen-reader
// name, the popover covering the line it explains, a phone opening a popover
// (or nothing) instead of a sheet, a tooltip on touch, and the name no longer
// reading as plain text.
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_info_button.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/components/hollow_tooltip.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';

const _title = 'Direct connections with non-friends';
const _line = "When on, people who aren't your friends can see your IP address.";
const _details = 'That covers server members and people in a meeting.';

Future<void> _pump(
  WidgetTester tester, {
  bool touch = false,
  double width = 720,
  String? info = _details,
  bool atBottom = false,
}) async {
  tester.view.physicalSize = Size(width + 32, 600);
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(
    MaterialApp(
      debugShowCheckedModeBanner: false,
      theme: HollowThemeData.dark(),
      home: Scaffold(
        body: Padding(
          padding: const EdgeInsets.all(16),
          child: SettingsDensity(
            touch: touch,
            child: Column(
              mainAxisAlignment:
                  atBottom ? MainAxisAlignment.end : MainAxisAlignment.start,
              children: [
                SettingsSwitchRow(
                  title: _title,
                  subtitle: _line,
                  info: info,
                  value: false,
                  onChanged: (_) {},
                ),
                const SettingsRow(title: 'Below', subtitle: 'Another row'),
              ],
            ),
          ),
        ),
      ),
    ),
  );
  await tester.pumpAndSettle();
}

bool _focusOnMark() {
  final ctx = FocusManager.instance.primaryFocus?.context;
  if (ctx == null) return false;
  var hit = false;
  ctx.visitAncestorElements((e) {
    if (e.widget is HollowInfoButton) {
      hit = true;
      return false;
    }
    return true;
  });
  return hit;
}

void main() {
  testWidgets('desktop: the name stays plain text, the "i" follows it', (
    tester,
  ) async {
    await _pump(tester);
    expect(find.text(_title), findsOneWidget);
    final mark = find.byType(HollowInfoButton);
    expect(mark, findsOneWidget);
    final title = tester.getRect(find.text(_title));
    final i = tester.getRect(mark);
    expect(i.width, HollowInfoButton.size);
    expect(i.left, greaterThan(title.right - 1));
    expect(i.left - title.right, lessThan(12));
    expect((i.center.dy - title.center.dy).abs(), lessThan(3));
    expect(
      tester.getTopLeft(find.byType(HollowToggle)).dx,
      greaterThan(i.right + 100),
    );
  });

  testWidgets('desktop: a wrapped name keeps the "i" after its last word', (
    tester,
  ) async {
    await _pump(tester, width: 160);
    final title = tester.getRect(find.text(_title));
    final i = tester.getRect(find.byType(HollowInfoButton));
    expect(title.height, greaterThan(30), reason: 'the name wraps');
    expect(i.center.dy, greaterThan(title.center.dy));
    expect(i.top, lessThan(title.bottom));
    expect(i.left, greaterThan(title.left));
  });

  testWidgets('a row without info has no "i"', (tester) async {
    await _pump(tester, info: null);
    expect(find.byType(HollowInfoButton), findsNothing);
  });

  testWidgets(
    'desktop keys: Tab reaches it, Enter opens, Esc closes, focus returns',
    (tester) async {
      await _pump(tester);
      for (var i = 0; i < 10 && !_focusOnMark(); i++) {
        await tester.sendKeyEvent(LogicalKeyboardKey.tab);
        await tester.pump();
      }
      expect(_focusOnMark(), isTrue, reason: 'Tab never reached the "i"');
      expect(find.text(_details), findsNothing);
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      await tester.pumpAndSettle();
      expect(find.text(_details), findsOneWidget);
      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      await tester.pumpAndSettle();
      expect(find.text(_details), findsNothing);
      expect(_focusOnMark(), isTrue, reason: 'focus did not come back');
      await tester.sendKeyEvent(LogicalKeyboardKey.space);
      await tester.pumpAndSettle();
      expect(find.text(_details), findsOneWidget);
    },
    variant: TargetPlatformVariant.only(TargetPlatform.macOS),
  );

  testWidgets('it reads as a button named after the setting', (tester) async {
    final handle = tester.ensureSemantics();
    await _pump(tester);
    expect(
      tester.getSemantics(find.bySemanticsLabel('About $_title')),
      matchesSemantics(
        label: 'About $_title',
        isButton: true,
        hasTapAction: true,
        isFocusable: true,
        hasEnabledState: true,
        isEnabled: true,
        hasFocusAction: true,
      ),
    );
    handle.dispose();
  });

  testWidgets('desktop: the popover opens under the row, never over its line', (
    tester,
  ) async {
    await _pump(tester);
    final line = tester.getRect(find.text(_line));
    await tester.tap(find.byType(HollowInfoButton));
    await tester.pumpAndSettle();
    final details = tester.getRect(find.text(_details));
    expect(details.top, greaterThan(line.bottom));
    final mark = tester.getRect(find.byType(HollowInfoButton));
    expect(details.left, lessThanOrEqualTo(mark.left + 16));
    expect(details.right, greaterThan(mark.right),
        reason: 'the popover runs under the "i", never beside it');
    // A click elsewhere closes it.
    await tester.tapAt(const Offset(4, 590));
    await tester.pumpAndSettle();
    expect(find.text(_details), findsNothing);
  });

  testWidgets('phone: the "i" sits before the switch with a 48 px target', (
    tester,
  ) async {
    await _pump(tester, touch: true, width: 358);
    final mark = tester.getRect(find.byType(HollowInfoButton));
    expect(mark.width, HollowInfoButton.touchTarget);
    expect(mark.height, HollowInfoButton.touchTarget);
    expect(mark.right, lessThanOrEqualTo(
        tester.getRect(find.byType(HollowToggle)).left + 1));
    expect(
      mark.left,
      greaterThan(tester.getRect(find.text(_title)).left + 100),
      reason: 'trailing, not after the name',
    );
  });

  testWidgets('phone: a tap opens a sheet named after the setting', (
    tester,
  ) async {
    await _pump(tester, touch: true, width: 358);
    await tester.tap(find.byType(HollowInfoButton));
    await tester.pumpAndSettle();
    expect(find.text(_details), findsOneWidget);
    expect(find.text(_title), findsNWidgets(2), reason: 'row + sheet title');
    final sheetTitle = tester.getRect(find.text(_title).last);
    expect(sheetTitle.top, greaterThan(300), reason: 'a bottom sheet');
  });

  testWidgets('phone: no tooltip, a hover-only label has no place there', (
    tester,
  ) async {
    await _pump(tester, touch: true, width: 358);
    expect(
      find.descendant(
        of: find.byType(HollowInfoButton),
        matching: find.byType(HollowTooltip),
      ),
      findsNothing,
    );
  });

  testWidgets('desktop: near the window bottom it opens above the row, '
      'never over it', (tester) async {
    await _pump(tester, atBottom: true);
    final name = tester.getRect(find.text(_title));
    final line = tester.getRect(find.text(_line));
    await tester.tap(find.byType(HollowInfoButton));
    await tester.pumpAndSettle();
    final details = tester.getRect(find.text(_details));
    expect(details.bottom, lessThanOrEqualTo(name.top),
        reason: 'flipped, the popover sits above the row: name $name, '
            'line $line, details $details');
  });

  testWidgets('screen readers: the sheet title is a header, the popover '
      'barrier is not called a menu', (tester) async {
    final handle = tester.ensureSemantics();
    await _pump(tester);
    await tester.tap(find.byType(HollowInfoButton));
    await tester.pumpAndSettle();
    expect(find.bySemanticsLabel('Dismiss menu'), findsNothing);
    expect(find.bySemanticsLabel('Close details'), findsOneWidget);
    await tester.tapAt(const Offset(4, 590));
    await tester.pumpAndSettle();

    await _pump(tester, touch: true, width: 358);
    await tester.tap(find.byType(HollowInfoButton));
    await tester.pumpAndSettle();
    expect(
      tester.getSemantics(find.text(_title).last),
      matchesSemantics(label: _title, isHeader: true),
    );
    handle.dispose();
  });
}
