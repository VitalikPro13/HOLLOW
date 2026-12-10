import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/earlier_engine.dart';

void main() {
  late List<String> calls;

  setUp(() {
    debugResetEarlierEngine();
    calls = [];
  });

  Future<EarlierEngine> settle({
    bool replaces = false,
    String? place,
    bool pending = false,
    bool pendingFails = false,
  }) => settleEarlierEngine(
    role: () async {
      calls.add('ask');
      return place ?? (replaces ? 'replaces' : 'first');
    },
    gatesPending: () async {
      calls.add('gates');
      if (pendingFails) throw 'unreadable';
      return pending;
    },
    stopNode: () async => calls.add('stop'),
  );

  // Review of round 2: a recreation during a first-run link left the wipe
  // stashed, the gate skipped it beside the open throwaway, and the takeover
  // started a node on that throwaway in the main app (#123).
  test(
    'gate work beside an earlier engine ends the process, node untouched',
    () async {
      expect(
        await settle(replaces: true, pending: true),
        EarlierEngine.endProcess,
      );
      expect(calls, ['ask', 'gates']);
    },
  );

  test('gate state that cannot be read counts as work', () async {
    expect(
      await settle(replaces: true, pendingFails: true),
      EarlierEngine.endProcess,
    );
    expect(calls, isNot(contains('stop')));
  });

  test('no gate work: the earlier node stops before the gates run', () async {
    expect(await settle(replaces: true), EarlierEngine.stoppedItsNode);
    expect(calls, ['ask', 'gates', 'stop']);
  });

  // API 37, cleared task: Flutter ran Dart in the forwarded instance's engine
  // too, which ran the boot gates and a node start beside the owner's.
  test('a forwarded engine stops before any gate or node', () async {
    expect(await settle(place: 'forwarded'), EarlierEngine.forwarded);
    expect(calls, ['ask']);
  });

  test('no answer (not Android, no channel) is a first engine', () async {
    expect(await settle(place: 'unknown'), EarlierEngine.none);
    expect(calls, ['ask']);
  });

  test('the first engine of a process does nothing', () async {
    expect(await settle(replaces: false), EarlierEngine.none);
    expect(calls, ['ask']);
  });

  // Another shell in the same engine must never stop this engine's own node.
  test('only the first launch step of an engine asks', () async {
    await settle(replaces: true);
    expect(await settle(replaces: true), EarlierEngine.none);
    expect(calls, ['ask', 'gates', 'stop']);
  });

  test('the shell settles the earlier engine before every boot gate', () {
    final shell = File(
      'lib/src/ui/shell/hollow_shell.dart',
    ).readAsStringSync().replaceAll('\r\n', '\n');
    final start = shell.indexOf('Future<void> _bootstrap() async {');
    final body = shell.substring(start);
    final settle = body.indexOf('await settleEarlierEngine()');
    expect(settle, isNonNegative);
    final exit = body.indexOf(
      'if (earlier == EarlierEngine.endProcess) await relaunchApp();',
    );
    expect(exit, greaterThan(settle));
    final stop = body.indexOf(
      'if (earlier == EarlierEngine.forwarded || !mounted) return;',
    );
    expect(stop, greaterThan(exit));
    for (final gate in [
      '_finishPendingWipe()',
      'settleRelink()',
      'hasPendingLink()',
      'importPendingLink()',
      'nodeProvider.notifier).start()',
    ]) {
      expect(body.indexOf(gate), greaterThan(stop), reason: gate);
    }
  });
}
