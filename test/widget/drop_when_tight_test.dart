import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/ui/components/drop_when_tight.dart';
import 'package:hollow/src/ui/components/first_that_fits.dart';

/// The trailing word beside a call timer goes whole when the row is short:
/// never painted, tapped or read aloud, and the lead keeps the room.
void main() {
  Future<void> pumpAt(WidgetTester tester, double width,
      {required void Function() onExtra}) async {
    await tester.pumpWidget(Directionality(
      textDirection: TextDirection.ltr,
      child: Align(
        alignment: Alignment.topLeft,
        child: SizedBox(
          width: width,
          child: DropWhenTight(
            gap: 8,
            lead: const SizedBox(width: 40, height: 20),
            extra: GestureDetector(
              behavior: HitTestBehavior.opaque,
              onTap: onExtra,
              child: Semantics(
                label: 'extra',
                child: const SizedBox(width: 80, height: 20),
              ),
            ),
          ),
        ),
      ),
    ));

  }

  testWidgets('shows the extra when lead, gap and extra all fit',
      (tester) async {
    var taps = 0;
    await pumpAt(tester, 128, onExtra: () => taps++);
    final box = tester.renderObject<RenderDropWhenTight>(
        find.byType(DropWhenTight));
    expect(box.showsExtra, isTrue);
    await tester.tapAt(const Offset(48 + 40, 10));
    expect(taps, 1);
    expect(find.bySemanticsLabel('extra'), findsOneWidget);
  });

  testWidgets('drops the extra whole when it would not fit', (tester) async {
    var taps = 0;
    // A tight width: the box is wider than the lead, so the dropped extra
    // would sit inside it.
    await pumpAt(tester, 127, onExtra: () => taps++);
    final box = tester.renderObject<RenderDropWhenTight>(
        find.byType(DropWhenTight));
    expect(box.showsExtra, isFalse);
    expect(box.size.width, 127);
    await tester.tapAt(const Offset(48 + 40, 10));
    expect(taps, 0, reason: 'a dropped extra takes no taps');
    expect(find.bySemanticsLabel('extra'), findsNothing);
  });

  group('when the extra matters more', () {
    late _CountingPainter leadPaints;
    setUp(() => leadPaints = _CountingPainter());

    Future<void> pumpLeadFirst(WidgetTester tester, double width,
        {required void Function() onLead}) async {
      await tester.pumpWidget(Directionality(
        textDirection: TextDirection.ltr,
        child: Align(
          alignment: Alignment.topLeft,
          child: SizedBox(
            width: width,
            child: DropWhenTight(
              gap: 8,
              dropLead: true,
              lead: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onTap: onLead,
                child: Semantics(
                  label: 'lead',
                  child: CustomPaint(
                    painter: leadPaints,
                    child: const SizedBox(width: 40, height: 20),
                  ),
                ),
              ),
              extra: Semantics(
                label: 'extra',
                child: const SizedBox(width: 80, height: 20),
              ),
            ),
          ),
        ),
      ));
    }

    testWidgets('both show when they fit', (tester) async {
      var taps = 0;
      await pumpLeadFirst(tester, 128, onLead: () => taps++);
      final box = tester.renderObject<RenderDropWhenTight>(
          find.byType(DropWhenTight));
      expect(box.showsExtra, isTrue);
      expect(box.showsLead, isTrue);
      expect(tester.getTopLeft(find.bySemanticsLabel('extra')).dx, 48);
      expect(leadPaints.count, greaterThan(0));
    });

    testWidgets('the lead goes whole and the extra takes its place',
        (tester) async {
      var taps = 0;
      await pumpLeadFirst(tester, 127, onLead: () => taps++);
      final box = tester.renderObject<RenderDropWhenTight>(
          find.byType(DropWhenTight));
      expect(box.showsExtra, isTrue);
      expect(box.showsLead, isFalse);
      expect(tester.getTopLeft(find.bySemanticsLabel('extra')).dx, 0);
      expect(leadPaints.count, 0, reason: 'a dropped lead is never painted');
      await tester.tapAt(const Offset(20, 10));
      expect(taps, 0, reason: 'a dropped lead takes no taps');
      expect(find.bySemanticsLabel('lead'), findsNothing);
    });

    Widget shed({required double width}) => Directionality(
          textDirection: TextDirection.ltr,
          child: Align(
            alignment: Alignment.topLeft,
            child: SizedBox(
              width: width,
              child: DropWhenTight(
                gap: 8,
                dropLead: true,
                lead: const SizedBox(width: 40, height: 20),
                // 80 wide with its icon, 50 without.
                extra: const FirstThatFits(children: [
                  SizedBox(key: ValueKey('full'), width: 80, height: 20),
                  SizedBox(key: ValueKey('plain'), width: 50, height: 20),
                ]),
              ),
            ),
          ),
        );

    testWidgets('the lead stays while the plainest form fits beside it',
        (tester) async {
      await tester.pumpWidget(shed(width: 98));
      final box = tester.renderObject<RenderDropWhenTight>(
          find.byType(DropWhenTight));
      expect(box.showsLead, isTrue);
      expect(box.showsExtra, isTrue);
      expect(
          tester.renderObject<RenderFirstThatFits>(find.byType(FirstThatFits))
              .chosenIndex,
          1,
          reason: 'the full form does not fit beside the lead: shed first');
    });

    testWidgets('past that, the extra stands alone and gets the whole row',
        (tester) async {
      await tester.pumpWidget(shed(width: 97));
      final box = tester.renderObject<RenderDropWhenTight>(
          find.byType(DropWhenTight));
      expect(box.showsLead, isFalse);
      expect(
          tester.renderObject<RenderFirstThatFits>(find.byType(FirstThatFits))
              .chosenIndex,
          0,
          reason: 'alone, the full form fits again');
      expect(tester.getSize(find.byKey(const ValueKey('full'))).width, 80);
    });
  });
}

class _CountingPainter extends CustomPainter {
  int count = 0;

  @override
  void paint(Canvas canvas, Size size) => count++;

  @override
  bool shouldRepaint(covariant CustomPainter oldDelegate) => false;
}
