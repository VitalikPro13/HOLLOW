/// An Android push wake beside the live node stays silent only when the app has
/// already posted the DM's banner: judged by the live node's own note of it,
/// never by a row in the store (catch-up lands rows with no banner) nor by the
/// message's own time, which is its sender's.
library;

import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/push_notification_service.dart';
import 'package:hollow/src/rust/api/storage.dart';
import 'package:hollow/src/rust/frb_generated.dart';

class _Api implements RustLibApi {
  /// The ask from which Rust has noted a live DM of this friend (null: never,
  /// as catch-up never does).
  int? notedAt;
  bool failsFirst = false;
  final asked = <(String, int)>[];

  @override
  bool crateApiNetworkDmLandedLiveWithin(
      {required String peerId, required int withinMs}) {
    asked.add((peerId, withinMs));
    if (failsFirst && asked.length == 1) throw StateError('not ready');
    return notedAt != null && asked.length >= notedAt!;
  }

  @override
  Future<void> crateApiStorageOpenMessageStore() async {}

  /// A friend's new row at every read: what catch-up lands during the wait.
  int rows = 7;
  @override
  Future<List<StoredMessage>> crateApiStorageLoadMessages(
          {required String peerId, required int limit}) async =>
      [_row(rows++)];

  // No identity: the push log stays off.
  @override
  Future<bool> crateApiStorageHasIdentity() async => false;

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

StoredMessage _row(int id) => StoredMessage(
      id: id,
      peerId: 'ann',
      text: 'hi',
      isMine: false,
      timestamp: DateTime.now().millisecondsSinceEpoch,
    );

void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() => api
    ..notedAt = null
    ..failsFirst = false
    ..asked.clear());

  Future<bool> arrived({int waitMs = 60}) => waitForLiveDmArrivalForTest('ann',
      wait: Duration(milliseconds: waitMs),
      poll: const Duration(milliseconds: 10));

  test('a DM the live node announced a moment ago keeps the wake silent',
      () async {
    api.notedAt = 1;
    expect(await arrived(), isTrue);
    expect(api.asked, [('ann', 60 * 1000)],
        reason: 'no wait for a message that is here');
  });

  test('rows catch-up lands during the wait had no banner: the wake shows one',
      () async {
    expect(await arrived(), isFalse);
    expect(api.asked.length, greaterThan(1), reason: 'it waited for a live one');
  });

  test('a DM announced while the wake waits keeps it silent', () async {
    api.notedAt = 4;
    expect(await arrived(waitMs: 30000), isTrue);
    expect(api.asked, hasLength(4), reason: 'it stops at the note');
  });

  test('a DM announced as the wait ends keeps the wake silent', () async {
    api.notedAt = 2;
    expect(await arrived(waitMs: 1), isTrue,
        reason: 'one more look after the last pause');
  });

  test('one failed ask does not end the wait', () async {
    api
      ..failsFirst = true
      ..notedAt = 2;
    expect(await arrived(waitMs: 30000), isTrue);
  });
}
