// An OS notification's picture is the PNG Rust drew for the sender
// (`getPushProfile`), cached per person. A new picture shows on the next
// notification once their profile changes, a missing one is asked again, and
// one Rust has not drawn yet is never kept.
import 'dart:async';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/duress_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/system_notification_provider.dart';
import 'package:hollow/src/rust/api/identity.dart' as identity_api;
import 'package:hollow/src/rust/api/network.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/test_app.dart';

const _x = 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx';
const _y = 'yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy';
const _xPhone = 'x-phone';

class _Api implements RustLibApi {
  /// The picture each person has now; absent = none yet.
  static final pictures = <String, int>{};
  static final asked = <String>[];
  static bool fail = false;

  /// Holds a read after it took the picture, as a slow Rust draw would.
  static Completer<void>? hold;

  /// People whose picture Rust has not drawn yet (no slot, check under way).
  static final pending = <String>{};

  @override
  Future<PushProfile?> crateApiNetworkGetPushProfile({
    required String peerId,
    required bool withAvatar,
  }) async {
    asked.add(peerId);
    if (fail) throw StateError('store busy');
    final p = pictures[peerId];
    await hold?.future;
    final waiting = pending.contains(peerId);
    return PushProfile(
      displayName: peerId,
      avatarBytes: p == null || waiting ? null : Uint8List.fromList([p]),
      avatarPending: waiting,
    );
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _Sink extends OsNotificationSink {
  /// The picture each banner carried, as the person's picture number.
  final shown = <int?>[];

  @override
  bool get isMobile => true;

  @override
  Future<void> mobileDm({
    required String personKey,
    required String displayName,
    required String messageId,
    required String text,
    Uint8List? avatarBytes,
  }) async => shown.add(avatarBytes?.single);
}

class _Links extends DeviceLinkNotifier {
  @override
  DeviceLinkState build() => const DeviceLinkState(links: {_xPhone: _x});
}

void main() {
  setUpAll(() => RustLib.initMock(api: _Api()));
  setUp(() {
    _Api.pictures
      ..clear()
      ..addAll({_x: 1, _y: 7});
    _Api.asked.clear();
    _Api.fail = false;
    _Api.hold = null;
    _Api.pending.clear();
  });

  late _Sink sink;

  Future<ProviderContainer> pump(WidgetTester tester) async {
    sink = _Sink();
    await tester.pumpWidget(
      ProviderScope(
        overrides: hollowTestOverrides(
          extra: [
            osNotificationSinkProvider.overrideWithValue(sink),
            deviceLinkProvider.overrideWith(() => _Links()),
            identityProtectionProvider.overrideWith(
              (ref) async => const identity_api.ProtectionStatus(
                isEncrypted: false,
                hasPassword: false,
                hasOsKeychain: false,
                osKeychainAvailable: false,
              ),
            ),
          ],
        ),
        child: const MaterialApp(home: SizedBox()),
      ),
    );
    final c = ProviderScope.containerOf(tester.element(find.byType(SizedBox)));
    await c.read(identityProtectionProvider.future);
    c.read(appLifecycleProvider.notifier).state = AppLifecycleState.paused;
    return c;
  }

  Future<void> dm(ProviderContainer c, String from) => c
      .read(systemNotificationProvider.notifier)
      .notifyDm(fromPeerId: from, text: 'hi', replyToMid: null);

  testWidgets(
    'a new picture shows on the next notification, others stay cached',
    (tester) async {
      final c = await pump(tester);
      await dm(c, _x);
      await dm(c, _y);
      await dm(c, _x);
      expect(_Api.asked, [_x, _y], reason: 'a burst asks once per person');

      _Api.pictures[_x] = 2;
      c
          .read(eventStreamProvider.notifier)
          .debugDispatch(const NetworkEvent.profileUpdated(peerId: _x));
      await dm(c, _x);
      await dm(c, _y);

      expect(sink.shown, [1, 7, 1, 2, 7]);
      expect(_Api.asked, [_x, _y, _x], reason: 'only X changed');
    },
  );

  testWidgets(
    'a profile update named by a device forgets the person\'s picture',
    (tester) async {
      final c = await pump(tester);
      await dm(c, _x);
      _Api.pictures[_x] = 3;
      c
          .read(eventStreamProvider.notifier)
          .debugDispatch(const NetworkEvent.profileUpdated(peerId: _xPhone));
      await dm(c, _x);
      expect(sink.shown, [1, 3]);
    },
  );

  testWidgets('no picture yet is asked again, not kept for good', (
    tester,
  ) async {
    final c = await pump(tester);
    final notes = c.read(systemNotificationProvider.notifier);
    var now = DateTime(2026, 11, 25, 12);
    notes.clock = () => now;
    _Api.pictures.remove(_x);

    await dm(c, _x);
    await dm(c, _x);
    expect(_Api.asked, [_x], reason: 'a burst still asks once');

    // Drawn by now (Rust was busy, or the picture arrived without a profile
    // change of its own).
    _Api.pictures[_x] = 4;
    now = now.add(SystemNotificationNotifier.avatarMissRetry);
    await dm(c, _x);
    expect(sink.shown, [null, null, 4]);

    now = now.add(const Duration(hours: 1));
    await dm(c, _x);
    expect(_Api.asked, [_x, _x], reason: 'a picture we have is kept');
  });

  testWidgets('a picture not drawn yet is asked for on the very next banner', (
    tester,
  ) async {
    final c = await pump(tester);
    final notes = c.read(systemNotificationProvider.notifier);
    final now = DateTime(2026, 11, 25, 12);
    notes.clock = () => now;
    _Api.pending.add(_x);
    await dm(c, _x);
    _Api.pending.clear();
    await dm(c, _x);
    await dm(c, _x);
    expect(sink.shown, [null, 1, 1]);
    expect(_Api.asked, [
      _x,
      _x,
    ], reason: 'pending is never kept, a drawn one is');
  });

  testWidgets('a person with no picture is kept as a miss', (tester) async {
    final c = await pump(tester);
    final notes = c.read(systemNotificationProvider.notifier);
    final now = DateTime(2026, 11, 25, 12);
    notes.clock = () => now;
    _Api.pictures.remove(_x);
    await dm(c, _x);
    await dm(c, _x);
    expect(_Api.asked, [_x], reason: 'a final none opens no store again');
  });

  testWidgets('a failed read is asked again', (tester) async {
    final c = await pump(tester);
    final notes = c.read(systemNotificationProvider.notifier);
    var now = DateTime(2026, 11, 25, 12);
    notes.clock = () => now;
    _Api.fail = true;

    await dm(c, _x);
    _Api.fail = false;
    now = now.add(SystemNotificationNotifier.avatarMissRetry);
    await dm(c, _x);
    expect(sink.shown, [null, 1]);
  });

  testWidgets('the cache holds a bounded number of people', (tester) async {
    final c = await pump(tester);
    for (var i = 0; i <= 256; i++) {
      await dm(c, 'peer-$i');
    }
    _Api.asked.clear();
    await dm(c, 'peer-256');
    await dm(c, 'peer-0');
    expect(_Api.asked, ['peer-0'], reason: 'the oldest entry made room');
  });

  testWidgets('a read that crossed a profile update is not kept', (
    tester,
  ) async {
    final c = await pump(tester);
    final hold = _Api.hold = Completer<void>();
    final first = dm(c, _x);
    await tester.pump();
    _Api.pictures[_x] = 5;
    c
        .read(eventStreamProvider.notifier)
        .debugDispatch(const NetworkEvent.profileUpdated(peerId: _x));
    hold.complete();
    await first;
    _Api.hold = null;
    await dm(c, _x);
    expect(sink.shown, [1, 5], reason: 'the old picture outlived the update');
  });
}
