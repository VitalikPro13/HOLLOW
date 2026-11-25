import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/ui/components/first_that_fits.dart';

/// A status sheds detail on a narrow row instead of scaling: the first form
/// that fits whole shows, else the last at whatever width there is; only the
/// shown form is painted, hit or read aloud.
void main() {
  Future<RenderFirstThatFits> pumpAt(WidgetTester tester, double width,
      {void Function()? onFull}) async {
    await tester.pumpWidget(Directionality(
      textDirection: TextDirection.ltr,
      child: Align(
        alignment: Alignment.topLeft,
        child: SizedBox(
          width: width,
          height: 20,
          child: Align(
            alignment: Alignment.centerLeft,
            child: FirstThatFits(children: [
              GestureDetector(
                behavior: HitTestBehavior.opaque,
                onTap: onFull,
                child: Semantics(
                  label: 'full',
                  child: const SizedBox(width: 80, height: 20),
                ),
              ),
              Semantics(
                label: 'plain',
                child: const Text('Unstable connection',
                    maxLines: 1, overflow: TextOverflow.ellipsis),
              ),
            ]),
          ),
        ),
      ),
    ));
    return tester.renderObject<RenderFirstThatFits>(find.byType(FirstThatFits));
  }

  testWidgets('the first form shows when it fits whole', (tester) async {
    var taps = 0;
    final box = await pumpAt(tester, 120, onFull: () => taps++);
    expect(box.chosenIndex, 0);
    expect(box.size.width, 80);
    expect(find.bySemanticsLabel(RegExp('^full')), findsOneWidget);
    expect(find.bySemanticsLabel(RegExp('^plain')), findsNothing);
    await tester.tapAt(const Offset(10, 10));
    expect(taps, 1);
  });

  testWidgets('a narrower row takes the last form, which shortens itself',
      (tester) async {
    var taps = 0;
    final box = await pumpAt(tester, 60, onFull: () => taps++);
    expect(tester.takeException(), isNull);
    expect(box.chosenIndex, 1);
    expect(box.size.width, lessThanOrEqualTo(60));
    expect(find.bySemanticsLabel(RegExp('^full')), findsNothing);
    expect(find.bySemanticsLabel(RegExp('^plain')), findsOneWidget);
    await tester.tapAt(const Offset(10, 10));
    expect(taps, 0, reason: 'a form not shown takes no taps');
  });

  testWidgets('its minimum width is the last form whole', (tester) async {
    final box = await pumpAt(tester, 400);
    final plain = tester
        .renderObject<RenderParagraph>(find.text('Unstable connection'))
        .getMaxIntrinsicWidth(double.infinity);
    expect(box.getMinIntrinsicWidth(double.infinity), plain);
    expect(box.getMaxIntrinsicWidth(double.infinity), 80);
  });
}
