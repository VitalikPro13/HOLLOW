import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_scroll_behavior.dart';

void main() {
  testWidgets('a desktop list that was never middle-pressed unmounts cleanly',
      variant: TargetPlatformVariant.only(TargetPlatform.windows),
      (tester) async {
    await tester.pumpWidget(MaterialApp(
      theme: HollowThemeData.dark(),
      scrollBehavior: const HollowScrollBehavior(),
      home: Scaffold(
        body: ListView(children: [
          for (var i = 0; i < 50; i++) SizedBox(height: 50, child: Text('row $i')),
        ]),
      ),
    ));
    await tester.pumpAndSettle();
    // Leave the page (a route pop, a place switch): the list's State disposes.
    await tester.pumpWidget(const SizedBox());
    expect(tester.takeException(), isNull);
  });
}
