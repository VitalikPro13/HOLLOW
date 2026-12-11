// e16-s7 (D15, A-S7-9 pending): the keep-alive runs while a node-only upload
// or a large pass runs and stops once none does; a binding that throws never
// reaches the event handler.
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/keep_alive_controller.dart';

class _Log implements KeepAliveBinding {
  final calls = <String>[];
  bool throws = false;
  void _add(String c) {
    calls.add(c);
    if (throws) throw StateError('platform');
  }

  @override
  void start(String fileName, int percent) => _add('start $fileName $percent');
  @override
  void update(String fileName, int percent) => _add('update $fileName $percent');
  @override
  void stop() => _add('stop');
}

void main() {
  final k = KeepAliveController.instance;
  late _Log log;
  setUp(() {
    k.resetForTest();
    log = _Log();
    k.binding = log;
  });
  tearDown(k.resetForTest);

  void placement(String id, String state, int sent, int total) =>
      k.onNodeOnlyPlacement(
          fileId: id,
          fileName: '$id.zip',
          state: state,
          sent: BigInt.from(sent),
          total: BigInt.from(total));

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
    expect(log.calls, ['start film.mkv 0', 'update film.mkv 25', 'stop']);
    expect(k.runningCount, 0);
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
  });

  test('the default binding holds nothing (A-S7-9 pending)', () {
    k.resetForTest();
    expect(k.binding, isA<NoKeepAlive>());
    expect(() => placement('a', 'uploading', 1, 2), returnsNormally);
  });
}
