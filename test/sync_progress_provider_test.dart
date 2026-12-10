// e15-fillbar: the "Loading older messages" lines Dart keeps per channel. The
// node ends a line itself; Dart keeps it through batch completions, ages every
// line of a server together (the node fills its channels in turn), and drops a
// line nothing touched for 30 s, on a timer as well as at the next event.
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/sync_progress_provider.dart';

void main() {
  late DateTime clock;
  setUp(() {
    clock = DateTime(2026, 12, 6, 12);
    SyncProgressNotifier.now = () => clock;
  });
  tearDown(() => SyncProgressNotifier.now = DateTime.now);

  Map<String, OlderProgress> older(ProviderContainer c, String sid) =>
      c.read(syncProgressProvider)[sid]?.older ?? const {};

  test('a batch completing keeps the older lines and starts the count over',
      () {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final n = c.read(syncProgressProvider.notifier);
    n.updateProgress('s', 5, 9);
    n.updateProgress('s', 200, 0, olderChannel: 'a', reached: 0.2);
    n.completed('s');
    final p = c.read(syncProgressProvider)['s']!;
    expect(p.receivedCount, 0);
    expect(p.totalCount, 0);
    expect(p.older['a']?.loaded, 200, reason: 'a completion hid the line');
    expect(p.older['a']?.reached, 0.2);

    n.updateProgress('s', 200, 0, olderChannel: 'a', done: true);
    n.completed('s');
    expect(c.read(syncProgressProvider).containsKey('s'), isFalse,
        reason: 'a server with no line left stayed after its completion');
  });

  test('done ends only its own line', () {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final n = c.read(syncProgressProvider.notifier);
    n.updateProgress('s', 1, 0, olderChannel: 'a');
    n.updateProgress('s', 2, 0, olderChannel: 'b');
    n.updateProgress('s', 3, 0, olderChannel: 'a', done: true);
    expect(older(c, 's').keys, ['b']);
  });

  test('a line the node still runs stays while a sibling channel reports', () {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final n = c.read(syncProgressProvider.notifier);
    n.updateProgress('s', 200, 0, olderChannel: 'a', reached: 0.2);
    n.updateProgress('t', 10, 0, olderChannel: 'x');
    // The fill takes one page per channel in turn: 'a' waits its turn.
    clock = clock.add(const Duration(seconds: 25));
    n.updateProgress('s', 200, 0, olderChannel: 'b', reached: 0.1);
    clock = clock.add(const Duration(seconds: 25));
    n.updateProgress('s', 400, 0, olderChannel: 'b', reached: 0.3);
    expect(older(c, 's')['a']?.loaded, 200,
        reason: "a's line vanished while its server's fill still runs");
    expect(older(c, 's')['a']?.reached, 0.2,
        reason: "a sibling's event changed a's figures");
    expect(older(c, 't'), isEmpty,
        reason: "another server's events kept a line nobody touched");
  });

  test('a line nothing touched goes at the next event', () {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final n = c.read(syncProgressProvider.notifier);
    n.updateProgress('s', 1, 0, olderChannel: 'a');
    clock = clock.add(SyncProgressNotifier.staleOlder -
        const Duration(milliseconds: 1));
    n.updateProgress('t', 1, 1);
    expect(older(c, 's').keys, ['a'], reason: 'a line went before 30 s');
    clock = clock.add(const Duration(milliseconds: 2));
    n.completed('t');
    expect(older(c, 's'), isEmpty, reason: 'a stale line stayed');
  });

  testWidgets('a line nothing touched goes on a timer, with no event at all',
      (tester) async {
    final c = ProviderContainer();
    final n = c.read(syncProgressProvider.notifier);
    n.updateProgress('s', 1, 0, olderChannel: 'a');
    clock = clock.add(const Duration(seconds: 10));
    n.updateProgress('t', 2, 0, olderChannel: 'b');

    // The timer wakes for the oldest line ('a', 30 s after its event).
    clock = clock.add(const Duration(seconds: 21));
    await tester.pump(const Duration(seconds: 21));
    expect(older(c, 's'), isEmpty,
        reason: 'a line the node forgot (a restart, a left server) stayed');
    expect(older(c, 't').keys, ['b'], reason: 'the timer took a line still fresh');

    // Then it wakes again for the next one.
    clock = clock.add(const Duration(seconds: 10));
    await tester.pump(const Duration(seconds: 10));
    expect(older(c, 't'), isEmpty, reason: 'the timer did not wake again');
    c.dispose();
  });
}
