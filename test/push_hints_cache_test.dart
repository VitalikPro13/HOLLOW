/// The iOS push hints keep a friend's picture through a moment Rust cannot draw
/// it, never hold an older build's file, and are written one pass at a time.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/push_hints_cache.dart';
import 'package:hollow/src/rust/api/identity.dart';
import 'package:hollow/src/rust/api/network.dart';
import 'package:hollow/src/rust/api/storage.dart';
import 'package:hollow/src/rust/frb_generated.dart';

const _ann = '12D3KooWAnnAnnAnnAnnAnnAnnAnnAnnAnnAnnAnnAnnAnn';
final _png = Uint8List.fromList([0x89, 0x50, 0x4E, 0x47, 1, 2, 3]);

class _Api implements RustLibApi {
  /// What Rust answers next for a picture; null = the read throws.
  NotificationAvatar? Function() answer = () =>
      const NotificationAvatar(pending: false, unchanged: false);
  final drawnFrom = <String?>[];
  Completer<void>? gate;
  int running = 0;
  int mostAtOnce = 0;

  @override
  Future<NotificationAvatar> crateApiStorageGetNotificationAvatar({
    required String peerId,
    String? drawnFrom,
  }) async {
    this.drawnFrom.add(drawnFrom);
    running++;
    if (running > mostAtOnce) mostAtOnce = running;
    try {
      await gate?.future;
      final a = answer();
      if (a == null) throw StateError('store closed');
      return a;
    } finally {
      running--;
    }
  }

  @override
  Future<UserProfile?> crateApiStorageGetProfileLight({
    required String peerId,
  }) async => null;

  @override
  Future<List<String>> crateApiStorageLoadBlockedPeers() async => const [];

  @override
  Future<List<DeviceLink>> crateApiNetworkGetDeviceLinks() async => const [];

  @override
  Future<ProtectionStatus>
  crateApiIdentityGetIdentityProtectionStatus() async => const ProtectionStatus(
    isEncrypted: true,
    hasPassword: false,
    hasOsKeychain: false,
    osKeychainAvailable: false,
  );

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  final api = _Api();
  late Directory root;
  late File picture;
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    root = Directory.systemTemp.createTempSync('hints');
    PushHintsCache.useDirForTest(root.path);
    picture = File('${root.path}/push_hints/$_ann.png');
    api
      ..answer = (() => NotificationAvatar(
        icon: _png,
        digest: 'd1',
        pending: false,
        unchanged: false,
      ))
      ..gate = null
      ..mostAtOnce = 0
      ..drawnFrom.clear();
  });
  tearDown(() {
    PushHintsCache.useDirForTest(null);
    root.deleteSync(recursive: true);
  });

  Map<String, dynamic> hint() =>
      (jsonDecode(File('${root.path}/push_hints/hints.json').readAsStringSync())
              as Map<String, dynamic>)[_ann]
          as Map<String, dynamic>;

  test('a drawn picture is our PNG, named in the hint', () async {
    await PushHintsCache.writeNow([_ann]);
    expect(picture.readAsBytesSync(), _png);
    expect(hint()['avatar'], picture.path);
    expect(PushHintsCache.retryDelay, isNull);
  });

  test('a picture not drawn yet keeps the last one and asks again', () async {
    await PushHintsCache.writeNow([_ann]);
    api.answer = () =>
        const NotificationAvatar(pending: true, unchanged: false);
    await PushHintsCache.writeNow([_ann]);
    expect(picture.readAsBytesSync(), _png);
    expect(hint()['avatar'], picture.path);
    expect(PushHintsCache.retryDelay, const Duration(seconds: 3));
  });

  test('a read that fails keeps the last picture and asks again', () async {
    await PushHintsCache.writeNow([_ann]);
    api.answer = () => null;
    await PushHintsCache.writeNow([_ann]);
    expect(picture.existsSync(), isTrue);
    expect(hint()['avatar'], picture.path);
    expect(PushHintsCache.retryDelay, isNotNull);
  });

  test('a removed or refused picture goes', () async {
    await PushHintsCache.writeNow([_ann]);
    api.answer = () =>
        const NotificationAvatar(pending: false, unchanged: false);
    await PushHintsCache.writeNow([_ann]);
    expect(picture.existsSync(), isFalse);
    expect(hint().containsKey('avatar'), isFalse);
    expect(PushHintsCache.retryDelay, isNull);
  });

  test('an older build\'s picture is never kept, even while waiting', () async {
    final old = File('${root.path}/push_hints/$_ann.img')
      ..createSync(recursive: true)
      ..writeAsBytesSync([0xFF, 0xD8, 0xFF]);
    api.answer = () =>
        const NotificationAvatar(pending: true, unchanged: false);
    await PushHintsCache.writeNow([_ann]);
    expect(old.existsSync(), isFalse);
    expect(hint().containsKey('avatar'), isFalse);
  });

  test('retries back off, and a drawn pass ends them', () async {
    api.answer = () =>
        const NotificationAvatar(pending: true, unchanged: false);
    await PushHintsCache.writeNow([_ann]);
    expect(PushHintsCache.retryDelay, const Duration(seconds: 3));
    await PushHintsCache.writeNow([_ann]);
    expect(PushHintsCache.retryDelay, const Duration(seconds: 10));
    api.answer = () => NotificationAvatar(
      icon: _png,
      digest: 'd1',
      pending: false,
      unchanged: false,
    );
    await PushHintsCache.writeNow([_ann]);
    expect(PushHintsCache.retryDelay, isNull);
    expect(picture.existsSync(), isTrue);
  });

  test(
    'an unchanged avatar keeps its picture and is not drawn again',
    () async {
      await PushHintsCache.writeNow([_ann]);
      expect(hint()['avatar_of'], 'd1');
      api.answer = () => const NotificationAvatar(
        digest: 'd1',
        pending: false,
        unchanged: true,
      );
      await PushHintsCache.writeNow([_ann]);
      expect(api.drawnFrom, [null, 'd1']);
      expect(picture.readAsBytesSync(), _png);
      expect(hint()['avatar'], picture.path);
      expect(hint()['avatar_of'], 'd1');
      expect(PushHintsCache.retryDelay, isNull);
    },
  );

  test('no file, no digest handed back: the picture is drawn', () async {
    await PushHintsCache.writeNow([_ann]);
    picture.deleteSync();
    await PushHintsCache.writeNow([_ann]);
    expect(api.drawnFrom, [null, null]);
    expect(picture.existsSync(), isTrue);
  });

  test('a wipe during a pass leaves no picture and no retry', () async {
    api.gate = Completer<void>();
    final pass = PushHintsCache.writeNow([_ann]);
    var passDone = false;
    unawaited(pass.then((_) => passDone = true));
    await Future<void>.delayed(Duration.zero);
    final wipe = PushHintsCache.forget().then((_) {
      expect(passDone, isTrue, reason: 'the pass ends before the delete');
    });
    final after = PushHintsCache.writeNow([_ann]);
    api.gate!.complete();
    await Future.wait([pass, wipe, after]);
    expect(Directory('${root.path}/push_hints').existsSync(), isFalse);
    expect(PushHintsCache.retryDelay, isNull);
  });

  test('clearing a gone identity drops the queued list', () async {
    const bob = '12D3KooWBobBobBobBobBobBobBobBobBobBobBobBobBob';
    api
      ..gate = Completer<void>()
      ..answer = () =>
          const NotificationAvatar(pending: true, unchanged: false);
    final pass = PushHintsCache.writeNow([_ann]);
    await Future<void>.delayed(Duration.zero);
    final queued = PushHintsCache.writeNow([_ann, bob]);
    final clear = PushHintsCache.forget(stopWriting: false);
    api.gate!.complete();
    await Future.wait([pass, queued, clear]);
    expect(Directory('${root.path}/push_hints').existsSync(), isFalse);
    expect(PushHintsCache.retryDelay, isNull, reason: 'no retry re-armed');
    api
      ..gate = null
      ..answer = () => NotificationAvatar(
        icon: _png,
        digest: 'd1',
        pending: false,
        unchanged: false,
      );
    await PushHintsCache.writeNow([_ann]);
    expect(picture.existsSync(), isTrue, reason: 'writing goes on afterwards');
  });

  test('writes never overlap, and the newest list is written last', () async {
    const bob = '12D3KooWBobBobBobBobBobBobBobBobBobBobBobBobBob';
    api.gate = Completer<void>();
    final first = PushHintsCache.writeNow([_ann]);
    final second = PushHintsCache.writeNow([_ann, bob]);
    final third = PushHintsCache.writeNow([_ann, bob]);
    await Future<void>.delayed(Duration.zero);
    api.gate!.complete();
    await Future.wait([first, second, third]);
    expect(api.mostAtOnce, 1);
    expect(picture.existsSync(), isTrue);
    final all =
        jsonDecode(
              File('${root.path}/push_hints/hints.json').readAsStringSync(),
            )
            as Map<String, dynamic>;
    expect(all.keys, containsAll([_ann, bob]));
  });
}
