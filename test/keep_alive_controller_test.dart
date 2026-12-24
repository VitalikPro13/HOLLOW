// e16-s7 (D15, A-S7-9): the keep-alive runs while a node-only upload or a
// large pass runs and stops once none does; the notification names one file at
// a time; a binding that throws never reaches the event handler. Fix round:
// a wipe latches, a hold Rust no longer backs (or silent too long) ends, and a
// Task Manager stop never re-holds what it stopped.
import 'package:fake_async/fake_async.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/keep_alive_controller.dart';

class _Log implements KeepAliveBinding {
  final calls = <String>[];
  final views = <KeepAliveView>[];
  bool throws = false;
  void _add(String c) {
    calls.add(c);
    if (throws) throw StateError('platform');
  }

  @override
  void start(KeepAliveView v) {
    views.add(v);
    _add('start ${v.name} ${v.percent}');
  }

  @override
  void update(KeepAliveView v) {
    views.add(v);
    _add('update ${v.name} ${v.percent}');
  }

  @override
  void stop() => _add('stop');
  @override
  void wipe() => _add('wipe');
}

void main() {
  final k = KeepAliveController.instance;
  late _Log log;
  late DateTime now;
  setUp(() {
    k.resetForTest();
    log = _Log();
    k.binding = log;
    now = DateTime(2026, 12, 11, 12);
    k.clock = () => now;
  });
  tearDown(k.resetForTest);

  void placement(String id, String state, int sent, int total) =>
      k.onNodeOnlyPlacement(
          fileId: id,
          fileName: '$id.zip',
          state: state,
          sent: BigInt.from(sent),
          total: BigInt.from(total));

  Map<String, String> Function(List<String>) truthOf(Map<String, String> m) =>
      (ids) => {
            for (final id in ids)
              if (m[id] != null) id: m[id]!,
          };

  test('starts with the first upload, follows progress, stops after the last',
      () {
    placement('a', 'queued', 0, 100);
    placement('a', 'uploading', 40, 100);
    k.onLargePass('pass', 'big.iso', 10);
    placement('a', 'placed', 100, 100);
    expect(k.runningCount, 1);
    k.onLargePassEnded('pass');
    expect(log.calls, [
      'start a.zip 0',
      'update a.zip 40',
      'update big.iso 10',
      'stop',
    ]);
    expect(k.runningCount, 0);
  });

  test("Rust's large pass event holds the app from its start to its end", () {
    void pass(int sent, int total, {bool done = false}) => k.onLargePassEvent(
        messageId: 'm1',
        name: 'film.mkv',
        sent: BigInt.from(sent),
        total: BigInt.from(total),
        done: done);
    pass(0, 0);
    pass(50, 200);
    pass(0, 0, done: true);
    k.onLargeSendFailed('m1');
    expect(log.calls, ['start film.mkv 0', 'update film.mkv 25', 'stop']);
    expect(k.runningCount, 0);
  });

  // Android refuses a new hold asked for in the background, so letting go
  // between two steps of one send freezes the app until it is opened again.
  group('no gap between the steps of a send', () {
    late Map<String, String> truth;
    late List<String> queued;
    setUp(() {
      truth = {};
      queued = [];
      k.placementTruth = truthOf(truth);
      k.queuedFiles = () => {for (final id in queued) id: '$id.zip'};
    });

    void pass(String mid, int percent, {bool done = false}) =>
        k.onLargePassEvent(
            messageId: mid,
            name: '$mid.mkv',
            sent: BigInt.from(percent),
            total: BigInt.from(done ? 0 : 100),
            done: done);

    test('a finished pass holds until its upload runs, with no second start',
        () {
      pass('m1', 97);
      pass('m1', 0, done: true);
      expect(log.calls, ['start m1.mkv 97'],
          reason: 'no stop, no "done", no jump back');
      truth['f1'] = 'queued'; // the row is written before the file is stored
      k.onFileStored('f1');
      expect(log.calls, ['start m1.mkv 97']);
      k.onNodeOnlyPlacement(
          fileId: 'f1',
          fileName: 'file', // all a fresh send of ours is called by then
          state: 'uploading',
          sent: BigInt.from(3),
          total: BigInt.from(100));
      expect(log.calls, ['start m1.mkv 97', 'update m1.mkv 3']);
      truth['f1'] = 'placed';
      placement('f1', 'placed', 100, 100);
      expect(log.calls.last, 'stop');
      expect(k.runningCount, 0);
    });

    test('it says copying only once bytes go to the node', () {
      pass('m1', 40);
      pass('m1', 97);
      expect(log.views.map((v) => v.preparing), [true, true]);
      pass('m1', 0, done: true);
      truth['f1'] = 'queued';
      k.onFileStored('f1');
      placement('f1', 'uploading', 97, 100);
      expect(log.views.map((v) => v.preparing), [true, true, false],
          reason: 'a new title at the same percent is shown too');
    });

    test('with two sends it speaks of the one it names', () {
      pass('m1', 97);
      pass('m1', 0, done: true);
      truth['f1'] = 'queued';
      k.onFileStored('f1');
      placement('f1', 'uploading', 5, 100);
      pass('m2', 10);
      expect((log.views.last.name, log.views.last.preparing), ('m1.mkv', false));
      truth['f1'] = 'placed';
      placement('f1', 'placed', 100, 100);
      expect((log.views.last.name, log.views.last.preparing), ('m2.mkv', true));
    });

    test('nothing after the pass: it lets go after the grace', () {
      fakeAsync((async) {
        pass('m1', 97);
        pass('m1', 0, done: true);
        async.elapse(
            KeepAliveController.handoverGrace - const Duration(seconds: 1));
        expect(log.calls, ['start m1.mkv 97']);
        async.elapse(const Duration(seconds: 2));
        expect(log.calls, ['start m1.mkv 97', 'stop']);
        expect(k.runningCount, 0);
      });
    });

    test('a queued upload that starts long after the grace is still held', () {
      fakeAsync((async) {
        pass('m1', 97);
        pass('m1', 0, done: true);
        truth['f1'] = 'queued';
        k.onFileStored('f1');
        async.elapse(KeepAliveController.handoverGrace * 4);
        placement('f1', 'uploading', 1, 100);
        expect(log.calls.where((c) => c == 'stop'), isEmpty);
        expect(log.calls.where((c) => c.startsWith('start')), hasLength(1));
      });
    });

    test('a node that does not answer ends the hold at once', () {
      pass('m1', 97);
      pass('m1', 0, done: true);
      truth['f1'] = 'queued';
      k.onFileStored('f1');
      placement('f1', 'waiting', 0, 100);
      expect(log.calls, ['start m1.mkv 97', 'stop']);
    });

    test('a failed send lets go at once, before and after its pass ended', () {
      pass('m1', 40);
      k.onLargeSendFailed('m1');
      expect(log.calls, ['start m1.mkv 40', 'stop']);
      pass('m2', 97);
      pass('m2', 0, done: true);
      k.onLargeSendFailed('m2');
      expect(log.calls.last, 'stop');
      expect(k.runningCount, 0);
    });

    test('a file that is not on its way to our node takes no hold over', () {
      pass('m1', 97);
      pass('m1', 0, done: true);
      k.onFileStored('a-download');
      expect(k.runningCount, 1);
      k.onLargeSendFailed('m1');
      expect(log.calls.last, 'stop', reason: 'the pass is still its own hold');
    });

    test('the person\'s stop and the wipe end the grace', () {
      fakeAsync((async) {
        pass('m1', 97);
        pass('m1', 0, done: true);
        k.onStoppedByUser();
        expect(k.runningCount, 0);
        truth['f1'] = 'queued';
        k.onFileStored('f1');
        async.elapse(KeepAliveController.handoverGrace * 2);
        expect(log.calls, ['start m1.mkv 97']);

        pass('m2', 50);
        pass('m2', 0, done: true);
        k.stopAll();
        k.onFileStored('f1');
        async.elapse(KeepAliveController.handoverGrace * 2);
        expect(log.calls, ['start m1.mkv 97', 'start m2.mkv 50', 'wipe']);
      });
    });

    test('App Lock can still re-post a hold in its grace', () {
      pass('m1', 97);
      pass('m1', 0, done: true);
      k.refresh();
      expect(log.calls, ['start m1.mkv 97', 'update m1.mkv 97']);
    });

    test('the last unsent post is reported once, with how it ended', () {
      final settled = <bool>[];
      k.onPostsSettled = settled.add;
      pass('m1', 97);
      pass('m2', 10);
      expect(k.hasUnsentPost, isTrue);
      pass('m1', 0, done: true);
      truth['f1'] = 'queued';
      k.onFileStored('f1');
      expect(settled, isEmpty, reason: 'm2 is still unsent');
      pass('m2', 0, done: true);
      expect(k.hasUnsentPost, isTrue, reason: 'prepared, not sent yet');
      truth['f2'] = 'queued';
      k.onFileStored('f2');
      expect(settled, [true]);
      expect(k.hasUnsentPost, isFalse, reason: 'the upload is no post');
      placement('f1', 'placed', 100, 100);
      expect(settled, [true]);

      pass('m3', 10);
      k.onLargeSendFailed('m3');
      pass('m4', 10);
      k.onStoppedByUser();
      expect(settled, [true, false, false]);
      pass('m5', 10);
      k.stopAll();
      expect(settled, [true, false, false],
          reason: "a wipe closes no socket: the destroy's receipt goes first");
      expect(k.hasUnsentPost, isFalse);
    });

    test('two passes in a row: each upload keeps its own name', () {
      pass('m1', 97);
      pass('m1', 0, done: true);
      pass('m2', 10);
      truth['f1'] = 'queued';
      k.onFileStored('f1');
      placement('f1', 'uploading', 5, 100);
      expect(log.views.last.name, 'm1.mkv');
      pass('m2', 0, done: true);
      truth['f2'] = 'queued';
      k.onFileStored('f2');
      truth['f1'] = 'placed';
      placement('f1', 'placed', 100, 100);
      expect(k.runningCount, 1, reason: 'the second one is next');
      expect(log.views.last.name, 'm2.mkv');
      expect(log.calls.where((c) => c == 'stop'), isEmpty);
    });

    test('one upload ends and another is queued: the hold goes on to it', () {
      truth['a'] = 'uploading';
      placement('a', 'uploading', 60, 100);
      queued.addAll(['a', 'c', 'b']); // what the cards last read
      truth.addAll({'a': 'placed', 'b': 'queued', 'c': 'failed'});
      placement('a', 'placed', 100, 100);
      expect(log.calls, ['start a.zip 60', 'update b.zip 0']);
      truth['b'] = 'placed';
      placement('b', 'placed', 100, 100);
      expect(log.calls.last, 'stop');
    });

    test('an upload the node put off does not hold for the ones behind it',
        () {
      truth['a'] = 'uploading';
      placement('a', 'uploading', 60, 100);
      queued.add('b');
      truth['b'] = 'queued';
      placement('a', 'waiting', 60, 100);
      expect(log.calls, ['start a.zip 60', 'stop']);
    });
  });

  test('a waiting or failed upload ends its hold; unknown ends are ignored',
      () {
    placement('a', 'uploading', 1, 2);
    placement('a', 'waiting', 1, 2);
    placement('b', 'failed', 0, 2);
    expect(log.calls, ['start a.zip 50', 'stop']);
  });

  test('a binding that throws never reaches the caller', () {
    log.throws = true;
    expect(() => placement('a', 'uploading', 1, 2), returnsNormally);
    expect(() => placement('a', 'placed', 2, 2), returnsNormally);
    expect(k.stopAll, returnsNormally);
  });

  test('two uploads at once: the notification stays on the first one', () {
    placement('a', 'uploading', 10, 100);
    placement('b', 'uploading', 50, 100);
    placement('b', 'uploading', 60, 100);
    placement('a', 'uploading', 10, 100);
    placement('a', 'uploading', 20, 100);
    placement('a', 'placed', 100, 100);
    // The repeats re-post the hold's byte progress; the name moves only once
    // the first upload ended.
    expect(log.calls, [
      'start a.zip 10',
      'update a.zip 10',
      'update a.zip 10',
      'update a.zip 20',
      'update b.zip 60',
    ]);
  });

  test('the view carries the network bytes of the whole hold, passes none',
      () {
    placement('a', 'uploading', 10, 100);
    placement('b', 'uploading', 0, 300);
    k.onLargePass('pass', 'big.iso', 50);
    placement('a', 'dropped', 40, 100);
    placement('b', 'uploading', 150, 300);
    expect(log.views.first.sentBytes, 10);
    expect(log.views.first.totalBytes, 100);
    // a sent 40 bytes before it ended: they count as sent, its rest never
    // will.
    expect(log.views.last.sentBytes, 40 + 150);
    expect(log.views.last.totalBytes, 40 + 300);
  });

  test('refresh re-posts what is shown; release ends every hold, no latch',
      () {
    k.refresh();
    expect(log.calls, isEmpty, reason: 'nothing runs, nothing to show');
    placement('a', 'uploading', 1, 2);
    k.onLargePass('pass', 'big.iso', 10);
    k.refresh();
    k.release();
    expect(k.runningCount, 0);
    placement('a', 'placed', 2, 2);
    placement('c', 'uploading', 1, 4);
    expect(log.calls, [
      'start a.zip 50',
      'update a.zip 50',
      'stop',
      'start c.zip 25',
    ]);
  });

  test('the default binding holds nothing', () {
    k.resetForTest();
    expect(k.binding, isA<NoKeepAlive>());
    expect(() => placement('a', 'uploading', 1, 2), returnsNormally);
  });

  // Review proof R1 (F2): Rust may report progress for a moment after the
  // wipe, and the event channel holds what was queued before it.
  test('R1: an upload event after the wipe never holds again', () {
    placement('secret', 'uploading', 1, 2);
    k.stopAll();
    placement('secret', 'uploading', 1, 2);
    k.onLargePass('pass', 'big.iso', 10);
    k.onLargePassEvent(
        messageId: 'm',
        name: 'x.iso',
        sent: BigInt.one,
        total: BigInt.two,
        done: false);
    k.refresh();
    k.check();
    k.onStoppedByUser();
    k.release();
    expect(log.calls, ['start secret.zip 50', 'wipe'],
        reason: 'a wipe must latch: nothing may start after stopAll');
    expect(k.runningCount, 0);
  });

  test('a wipe tells the binding even when nothing runs', () {
    k.stopAll();
    expect(log.calls, ['wipe']);
  });

  // Review proof R2 (F1): a hide mid-upload left Rust with no job, and its end
  // was lost; the next event checks Rust's queue.
  test('R2: an upload whose end never comes pins no later hold', () {
    final truth = {'hidden': 'uploading'};
    k.placementTruth = truthOf(truth);
    placement('hidden', 'uploading', 1, 2);
    truth.remove('hidden'); // the post is hidden here; nothing more comes
    truth['b'] = 'uploading';
    placement('b', 'uploading', 1, 2);
    truth['b'] = 'placed';
    placement('b', 'placed', 2, 2);
    expect(log.calls.last, 'stop',
        reason: 'the last real upload ended, yet the process stays held');
    expect(k.runningCount, 0);
  });

  test('the timer lets go of a hold Rust no longer runs', () {
    final truth = {'a': 'uploading'};
    k.placementTruth = truthOf(truth);
    placement('a', 'uploading', 1, 2);
    k.check();
    expect(log.calls, ['start a.zip 50'], reason: 'Rust still runs it');
    truth['a'] = 'dropped';
    k.check();
    expect(log.calls, ['start a.zip 50', 'stop']);
  });

  test('a store that cannot answer lets nothing go', () {
    k.placementTruth = (_) => null;
    placement('a', 'uploading', 1, 2);
    k.check();
    k.placementTruth = (_) => throw StateError('locked');
    k.check();
    expect(log.calls, ['start a.zip 50']);
  });

  test('a large pass is never judged by the placement queue', () {
    List<String>? asked;
    k.placementTruth = (ids) {
      asked = ids;
      return {};
    };
    k.onLargePass('pass:m', 'big.iso', 10);
    k.check();
    expect(log.calls, ['start big.iso 10']);
    expect(asked, isNull);
  });

  test('a key silent past the limit is let go, one under it is not', () {
    placement('a', 'uploading', 1, 2);
    k.onLargePass('pass:m', 'big.iso', 10);
    now = now.add(KeepAliveController.staleAfter);
    k.check();
    expect(k.runningCount, 2, reason: 'not past the limit yet');
    placement('a', 'uploading', 1, 2);
    now = now.add(const Duration(seconds: 1));
    k.check();
    expect(k.runningCount, 1, reason: 'the silent pass goes, a stays');
    now = now.add(KeepAliveController.staleAfter);
    k.check();
    expect(log.calls.last, 'stop');
    expect(k.runningCount, 0);
  });

  test('progress events ask Rust at most once per gap; new keys always ask',
      () {
    var asks = 0;
    k.placementTruth = (ids) {
      asks++;
      return {for (final id in ids) id: 'uploading'};
    };
    placement('a', 'uploading', 1, 100);
    final first = asks;
    expect(first, greaterThan(0));
    placement('a', 'uploading', 2, 100);
    placement('a', 'uploading', 3, 100);
    expect(asks, first, reason: 'progress inside the gap asks nothing');
    placement('b', 'uploading', 1, 100);
    expect(asks, greaterThan(first));
    final second = asks;
    now = now.add(KeepAliveController.askGap + const Duration(seconds: 1));
    placement('a', 'uploading', 4, 100);
    expect(asks, second + 1);
  });

  test('a late report of a job Rust let go never holds again', () {
    final truth = <String, String>{'x': 'uploading'};
    k.placementTruth = truthOf(truth);
    placement('x', 'uploading', 1, 4);
    truth.remove('x'); // pruned or killed while its body still streams
    k.check();
    placement('x', 'uploading', 2, 4);
    placement('x', 'uploading', 3, 4);
    expect(log.calls, ['start x.zip 25', 'stop'],
        reason: 'no start and stop with every report');
    truth['x'] = 'uploading'; // Rust runs it again later
    placement('x', 'uploading', 1, 4);
    expect(log.calls.last, 'start x.zip 25');
  });

  test('a Task Manager stop never re-holds what it stopped; a new upload holds',
      () {
    placement('a', 'uploading', 1, 4);
    k.onStoppedByUser();
    placement('a', 'uploading', 2, 4);
    expect(k.runningCount, 0);
    placement('b', 'uploading', 1, 4);
    placement('a', 'uploading', 3, 4);
    placement('b', 'placed', 4, 4);
    placement('a', 'placed', 4, 4);
    placement('a', 'uploading', 1, 4); // the same file sent again later
    expect(log.calls, [
      'start a.zip 25',
      'start b.zip 25',
      'stop',
      'start a.zip 25',
    ]);
  });
}
