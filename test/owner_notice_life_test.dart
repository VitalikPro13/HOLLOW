import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/owner_notice_provider.dart';

/// An owner notice ends with its reason: the node stops saying it, and it
/// lapses a [kOwnerNoticeLife] after the last time it was said.
void main() {
  const sid = 'server-1';

  // testWidgets runs in fake time, so the notice's timer moves with pump.
  Future<ProviderContainer> start(WidgetTester tester) async {
    final c = ProviderContainer();
    await tester.pumpWidget(const SizedBox());
    return c;
  }

  for (final notice in OwnerNotice.values) {
    testWidgets('$notice lapses once the node stops saying it',
        (tester) async {
      final c = await start(tester);
      c.read(ownerNoticeProvider.notifier).show(sid, notice);
      await tester.pump(kOwnerNoticeLife - const Duration(minutes: 1));
      expect(c.read(ownerNoticeForServerProvider(sid)), notice);
      await tester.pump(const Duration(minutes: 2));
      expect(c.read(ownerNoticeForServerProvider(sid)), isNull);
      expect(c.read(ownerNoticeProvider), isEmpty);
      c.dispose();
    });

    testWidgets('$notice said again while its reason holds stays',
        (tester) async {
      final c = await start(tester);
      final notices = c.read(ownerNoticeProvider.notifier);
      notices.show(sid, notice);
      for (var day = 0; day < 3; day++) {
        await tester.pump(const Duration(hours: 24));
        notices.show(sid, notice);
      }
      await tester.pump(kOwnerNoticeLife - const Duration(minutes: 1));
      expect(c.read(ownerNoticeForServerProvider(sid)), notice);
      c.dispose(); // cancels the notice's timer
    });
  }

  testWidgets('each notice keeps its own time', (tester) async {
    final c = await start(tester);
    final notices = c.read(ownerNoticeProvider.notifier);
    notices.show(sid, OwnerNotice.checkpointTooLarge);
    await tester.pump(const Duration(hours: 20));
    notices.show(sid, OwnerNotice.joinsWaiting);
    await tester.pump(const Duration(hours: 12));
    expect(c.read(ownerNoticeProvider)[sid], {OwnerNotice.joinsWaiting});
    c.dispose();
  });

  testWidgets('a dismissed notice leaves no timer behind', (tester) async {
    final c = await start(tester);
    final notices = c.read(ownerNoticeProvider.notifier);
    notices.show(sid, OwnerNotice.joinsWaiting);
    notices.dismiss(sid, OwnerNotice.joinsWaiting);
    expect(c.read(ownerNoticeProvider), isEmpty);
    // No dispose: a timer still pending here fails the test.
  });
}
