// Under UIScene one hollow:// link reaches Dart twice (app_links' scene handler,
// then Flutter's fallback to app_links' app-delegate openURL). A link the OS
// repeats within a second opens one dialog; a deliberate replay is never taken
// for a repeat.
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/deep_link_service.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;

import '../helpers/test_app.dart';

const _invite = 'hollow://join?server=8f3d5c37a26835ddf04b07f2c91da556';

Future<void> _app(WidgetTester tester) async {
  final container = ProviderContainer(overrides: hollowTestOverrides());
  addTearDown(() {
    DeepLinkService.instance.dispose();
    container.dispose();
    DeepLinkService.clock = DateTime.now;
  });
  await tester.pumpWidget(
    UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        navigatorKey: hollowNavigatorKey,
        debugShowCheckedModeBanner: false,
        theme: HollowThemeData.dark(),
        home: const Scaffold(body: SizedBox.expand()),
      ),
    ),
  );
  DeepLinkService.instance.attachContainer(container);
  DeepLinkService.instance.notifyShellReady();
}

void main() {
  var now = DateTime(2026, 12, 11, 18);

  setUp(() {
    now = DateTime(2026, 12, 11, 18);
    DeepLinkService.clock = () => now;
  });

  testWidgets('the same OS link twice within a second opens one dialog', (
    tester,
  ) async {
    await _app(tester);
    DeepLinkService.instance.debugOsLink(Uri.parse(_invite));
    now = now.add(const Duration(milliseconds: 300));
    DeepLinkService.instance.debugOsLink(Uri.parse(_invite));
    await tester.pumpAndSettle();
    expect(find.text('Join Server?'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();

    // Later, the same link is a new tap.
    now = now.add(const Duration(seconds: 2));
    DeepLinkService.instance.debugOsLink(Uri.parse(_invite));
    await tester.pumpAndSettle();
    expect(find.text('Join Server?'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
  });

  testWidgets('a replay right after the OS link still opens it', (
    tester,
  ) async {
    await _app(tester);
    DeepLinkService.instance.debugOsLink(Uri.parse(_invite));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    DeepLinkService.instance.handleUrl(_invite);
    await tester.pumpAndSettle();
    expect(find.text('Join Server?'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
  });
}
