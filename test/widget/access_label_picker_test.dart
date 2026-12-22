import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/settings/access_label_picker.dart';

/// Gate picker contract:
///  - every label is offered, in two groups that say who hands it out,
///  - a chosen cosmetic label warns that anyone can get in, beside access
///    labels too, since one label is enough,
///  - toggling chips and pressing Apply returns the gate they make,
///  - clearing every chip leaves the Admin+ tier and says so, never "everyone"
///    or "by role", and an unchanged pick returns nothing to write, and
///  - only a server with no labels at all gets the empty state.
void main() {
  const serverId = 'srv-1';
  const labels = [
    crdt_api.LabelFfi(
        labelId: 'vip', name: 'VIP', color: '#ff00ff', access: true),
    crdt_api.LabelFfi(
        labelId: 'staff', name: 'Staff', color: '#00ff00', access: true),
    crdt_api.LabelFfi(
        labelId: 'fun', name: 'Fun', color: '#0000ff', access: false),
  ];

  // Whether a line fits is a question about the real face: the test font's
  // glyphs are twice as wide.
  setUpAll(() async {
    final onest = FontLoader('Onest');
    for (final face in Directory('assets/fonts').listSync().whereType<File>()) {
      if (!face.path.endsWith('.ttf') || !face.path.contains('Onest')) continue;
      onest.addFont(Future.value(ByteData.sublistView(face.readAsBytesSync())));
    }
    await onest.load();
  });

  Future<GateSetting? Function()> pumpPicker(
    WidgetTester tester, {
    List<crdt_api.LabelFfi> serverLabels = labels,
    Set<String> initial = const {},
    bool loadFails = false,
    AccessLabelGate gate = AccessLabelGate.see,
    Size size = const Size(800, 900),
    double textScale = 1,
  }) async {
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(() {
      tester.view.resetPhysicalSize();
      tester.view.resetDevicePixelRatio();
    });

    GateSetting? result;
    var completed = false;
    await tester.pumpWidget(
      ProviderScope(
        overrides: [
          serverLabelsProvider(serverId)
              .overrideWith((ref) async =>
                  loadFails ? throw StateError('boom') : serverLabels),
        ],
        child: MaterialApp(
          theme: HollowThemeData.dark(),
          builder: (context, child) => MediaQuery(
            data: MediaQuery.of(context)
                .copyWith(textScaler: TextScaler.linear(textScale)),
            child: child!,
          ),
          home: Builder(
            builder: (context) => Center(
              child: ElevatedButton(
                onPressed: () async {
                  result = await showAccessLabelPicker(
                    context: context,
                    serverId: serverId,
                    target: '#general',
                    gate: gate,
                    initial: initial,
                  );
                  completed = true;
                },
                child: const Text('open'),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();
    return () => completed ? result : throw StateError('dialog still open');
  }

  testWidgets('offers every label, grouped by who hands it out',
      (tester) async {
    await pumpPicker(tester);
    double y(String text) => tester.getTopLeft(find.text(text)).dy;
    expect(find.text('Staff hand these out'), findsOneWidget);
    expect(find.text('Anyone can pick these on their Profile page'),
        findsOneWidget);
    for (final access in ['VIP', 'Staff']) {
      expect(y(access), greaterThan(y('Access labels')));
      expect(y(access), lessThan(y('Cosmetic labels')));
    }
    expect(y('Fun'), greaterThan(y('Cosmetic labels')));
  });

  testWidgets('a group with no labels is not drawn', (tester) async {
    await pumpPicker(tester, serverLabels: [labels.last]);
    expect(find.text('Fun'), findsOneWidget);
    expect(find.text('Access labels'), findsNothing);
    expect(find.text('No labels yet'), findsNothing);
  });

  testWidgets('a cosmetic label warns that anyone can get in, alone or mixed',
      (tester) async {
    await pumpPicker(tester);
    final any = find.textContaining(RegExp('anyone can pick', caseSensitive: false));
    Future<void> tap(String label) async {
      await tester.tap(find.text(label));
      await tester.pump();
    }

    expect(find.text('Anyone can pick Fun and get in.'), findsNothing);
    await tap('VIP');
    expect(any, findsOneWidget, reason: 'the group heading; staff give VIP');
    await tap('Fun');
    expect(find.text('Anyone can pick Fun and get in.'), findsOneWidget,
        reason: 'one label is enough, whatever stands beside it');
    await tap('VIP');
    expect(find.text('Anyone can pick Fun and get in.'), findsOneWidget);
    await tap('Fun');
    expect(any, findsOneWidget);
  });

  testWidgets('an opt-in gate opened again still warns, on posting too',
      (tester) async {
    await pumpPicker(tester, initial: {'fun'}, gate: AccessLabelGate.post);
    // Posting asks for sight of the channel too, which may be staff's to give.
    expect(find.text('Anyone who can see it can pick Fun and post.'),
        findsOneWidget);
  });

  // However many labels a server has, what Apply does is said beside it.
  for (final (size, scale, count) in [
    (const Size(375, 667), 1.0, 30),
    (const Size(375, 667), 1.0, 5),
    (const Size(1280, 720), 1.0, 30),
    (const Size(1280, 720), 1.0, 60),
    (const Size(800, 700), 2.0, 30),
    (const Size(320, 640), 2.0, 30),
    (const Size(320, 640), 2.0, 5),
  ]) {
    testWidgets(
        'the warning stays in sight at ${size.width.toInt()}x'
        '${size.height.toInt()}, text x$scale, $count labels', (tester) async {
      await pumpPicker(tester,
          size: size,
          textScale: scale,
          initial: {'staff'},
          serverLabels: [
            labels[1],
            for (var i = 0; i < count; i++)
              crdt_api.LabelFfi(
                  labelId: 'g$i',
                  name: 'Game night $i',
                  color: '#22C55E',
                  access: false),
          ]);
      void inSight(String text) {
        final line = find.text(text);
        final rect = tester.getRect(line);
        expect(rect.bottom, lessThan(tester.getRect(find.text('Apply')).top));
        // Nothing of it is scrolled away, wherever the list stands.
        final own = Scrollable.maybeOf(tester.element(line));
        expect(own?.position.maxScrollExtent ?? 0, 0,
            reason: 'the whole line shows');
        expect(rect.top, greaterThan(0));
        expect(tester.takeException(), isNull);
      }

      await tester.ensureVisible(find.text('Game night 0'));
      await tester.tap(find.text('Game night 0'));
      await tester.pump();
      inSight('Anyone can pick Game night 0 and get in.');

      // The list still scrolls to its end above it.
      await tester.ensureVisible(find.text('Game night ${count - 1}'));
      await tester.pump();
      inSight('Anyone can pick Game night 0 and get in.');
      await tester.ensureVisible(find.text('Game night 0'));
      await tester.tap(find.text('Game night 0'));
      await tester.ensureVisible(find.text('Staff'));
      await tester.tap(find.text('Staff'));
      await tester.pump();
      inSight('With no label, only admins and the owner can see it.');
    });
  }

  testWidgets('long names never push the buttons off a small screen',
      (tester) async {
    await pumpPicker(tester,
        size: const Size(320, 640),
        textScale: 2,
        initial: {'a', 'b', 'c'},
        serverLabels: [
          for (final id in ['a', 'b', 'c'])
            crdt_api.LabelFfi(
                labelId: id,
                name: 'Weekend raid planning crew ($id)',
                color: '#22C55E',
                access: false),
        ]);
    expect(tester.takeException(), isNull);
    expect(tester.getRect(find.text('Apply')).bottom, lessThan(640));
  });

  testWidgets('apply returns the toggled selection', (tester) async {
    final result = await pumpPicker(tester);
    await tester.tap(find.text('VIP'));
    await tester.pump();
    await tester.tap(find.text('Staff'));
    await tester.pump();
    await tester.tap(find.text('Apply'));
    await tester.pumpAndSettle();
    expect(result()!.labels, unorderedEquals(['vip', 'staff']));
    expect(result()!.tier, 'admin');
  });

  testWidgets('clearing every chip returns an empty set and says who is left',
      (tester) async {
    final result = await pumpPicker(tester, initial: {'vip'});
    await tester.tap(find.text('VIP'));
    await tester.pump();
    expect(
        find.text('With no label, only admins and the owner can see it.'),
        findsOneWidget);
    await tester.tap(find.text('Apply'));
    await tester.pumpAndSettle();
    expect(result()!.labels, isEmpty);
    expect(result()!.tier, 'admin');
  });

  testWidgets('a pick that changes nothing returns null', (tester) async {
    final result = await pumpPicker(tester, initial: {'vip'});
    await tester.tap(find.text('Apply'));
    await tester.pumpAndSettle();
    expect(result(), isNull);
  });

  testWidgets('cancel returns null', (tester) async {
    final result = await pumpPicker(tester);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(result(), isNull);
  });

  testWidgets('the picker owns its title', (tester) async {
    await pumpPicker(tester);
    expect(find.text('Who can see #general'), findsOneWidget);
  });

  testWidgets('a server with no labels is sent to the Labels page',
      (tester) async {
    await pumpPicker(tester, serverLabels: const []);
    expect(find.text('No labels yet'), findsOneWidget);
    expect(find.textContaining('under Labels'), findsOneWidget);
  });

  testWidgets('a failed load says so instead of claiming there are none',
      (tester) async {
    await pumpPicker(tester, loadFails: true);
    expect(find.text("Couldn't load the labels"), findsOneWidget);
    expect(find.text('No labels yet'), findsNothing);
  });
}
