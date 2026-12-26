import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/camera_blur_provider.dart';
import 'package:hollow/src/core/services/camera_blur.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/vc_pair.dart';

/// The saved blur choice and what a switch shows of it.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api
      ..row = null
      ..failures = 0
      ..saveFails = false
      ..beforeLoad = null
      ..saved.clear();
    mockNativeMic();
  });

  final ask = Provider((ref) => () => loadCameraBlur(ref));
  ProviderContainer open() {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    return c;
  }

  group('a camera about to open', () {
    for (final (row, blurred) in [
      (null, false),
      ('false', false),
      ('true', true),
      ('', true),
      ('nonsense', true),
    ]) {
      test('with "$row" stored is ${blurred ? '' : 'not '}blurred', () async {
        api.row = row;
        expect(await open().read(ask)(), blurred);
      });
    }

    test('is blurred when the choice cannot be read', () async {
      api
        ..row = 'false'
        ..failures = 99;
      final c = open();
      expect(await c.read(ask)(), isTrue);
      expect(c.read(cameraBlurViewProvider).on, isTrue,
          reason: 'the switch says what the camera does');
      api.failures = 0;
      expect(await c.read(ask)(), isFalse, reason: 'read again');
    });
  });

  group('a press', () {
    test('is in force before it is saved, and a failed save says so', () async {
      final c = open();
      await c.read(cameraBlurProvider.future);
      api.saveFails = true;
      final saving = c.read(cameraBlurProvider.notifier).choose(true);
      expect(c.read(cameraBlurProvider).value, isTrue);
      await expectLater(saving, throwsA(anything));
      expect(c.read(cameraBlurProvider).value, isTrue);
      api.saveFails = false;
      await c.read(cameraBlurProvider.notifier).choose(false);
      expect(api.saved, ['false']);
    });

    test('no read answers it back, one still under way neither', () async {
      final c = open();
      api
        ..row = 'false'
        ..beforeLoad = Completer<void>();
      final presses = <bool>[];
      final loads = <bool>[];
      c.listen(
          Provider((ref) => listenToCameraBlur(
              ref,
              (on, {required pressed}) async =>
                  (pressed ? presses : loads).add(on))),
          (_, _) {},
          fireImmediately: true);
      final choosing = c.read(cameraBlurProvider.notifier).choose(true);
      api.beforeLoad!.complete();
      await choosing;
      await pumpEventQueue();
      expect(c.read(cameraBlurProvider).value, isTrue);
      c.invalidate(cameraBlurProvider);
      expect(await c.read(cameraBlurProvider.future), isTrue);
      // The same press again still counts: a call may go on without blur.
      await c.read(cameraBlurProvider.notifier).choose(true);
      expect(presses, [true, true]);
      expect(loads, isEmpty);
    });

    test('counts whatever the store does after it', () async {
      final c = open();
      await c.read(cameraBlurProvider.notifier).choose(false);
      api.failures = 99;
      c.invalidate(cameraBlurProvider);
      expect(await c.read(ask)(), isFalse, reason: 'their word, not a guess');
    });

    test('a saved "on" read late reaches a running camera, an "off" does not',
        () async {
      for (final row in ['true', 'false']) {
        api
          ..row = row
          ..failures = 1;
        final c = open();
        final loads = <bool>[];
        c.listen(
            Provider((ref) => listenToCameraBlur(
                ref, (on, {required pressed}) async => loads.add(on))),
            (_, _) {},
            fireImmediately: true);
        await pumpEventQueue();
        expect(loads, isEmpty);
        c.invalidate(cameraBlurProvider);
        await pumpEventQueue();
        expect(loads, row == 'true' ? [true] : isEmpty);
      }
    });

    test('the last of two is the one saved last', () async {
      final c = open();
      await c.read(cameraBlurProvider.future);
      final slow = Completer<void>();
      api.beforeSave = (v) => v == 'true' ? slow.future : Future.value();
      final a = c.read(cameraBlurProvider.notifier).choose(true);
      final b = c.read(cameraBlurProvider.notifier).choose(false);
      await pumpEventQueue();
      slow.complete();
      await Future.wait([a, b]);
      api.beforeSave = null;
      expect(api.saved, ['true', 'false']);
    });
  });

  group('the switch', () {
    Future<CameraBlurView> view(ProviderContainer c) async {
      c.listen(cameraBlurViewProvider, (_, _) {});
      await pumpEventQueue();
      return c.read(cameraBlurViewProvider);
    }

    test('is offered where native knows the call', () async {
      expect((await view(open())).offered, isTrue);
    });

    test('is hidden where native does not', () async {
      final m =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      m.setMockMethodCallHandler(webrtcChannel, null);
      expect((await view(open())).offered, isFalse);
      m.setMockMethodCallHandler(webrtcChannel, (_) async => null);
      expect((await view(open())).offered, isFalse);
      m.setMockMethodCallHandler(
          webrtcChannel, (_) async => throw PlatformException(code: 'x'));
      expect((await view(open())).offered, isFalse);
      api.row = 'true';
      expect((await view(open())).offered, isTrue,
          reason: 'or nobody could turn it off');
    });

    test('shows native\'s word while a camera runs', () async {
      final c = open();
      await view(c);
      final live = c.read(cameraBlurLiveProvider.notifier);
      live.show('call', const CameraBlurLive(on: false));
      await c.read(cameraBlurProvider.notifier).choose(true);
      live.show('call', const CameraBlurLive(on: false, working: true));
      var now = c.read(cameraBlurViewProvider);
      expect((now.on, now.working, now.chosen), (false, true, true));
      live.show('call', const CameraBlurLive(on: true));
      now = c.read(cameraBlurViewProvider);
      expect((now.on, now.working), (true, false));
      live.show('preview', null);
      expect(c.read(cameraBlurLiveProvider), isNotNull,
          reason: 'not its camera');
      live.show('call', null);
      expect(c.read(cameraBlurLiveProvider), isNull);
      expect(c.read(cameraBlurViewProvider).on, isTrue);
    });

    test('shows off in the call that goes without, and on again after it',
        () async {
      api.row = 'true';
      final c = open();
      expect((await view(c)).on, isTrue);
      final waived = c.read(cameraBlurWaivedProvider.notifier);
      waived.show('call', true);
      final now = c.read(cameraBlurViewProvider);
      expect((now.on, now.chosen, now.offered), (false, false, true));
      waived.show('another room', false);
      expect(c.read(cameraBlurViewProvider).on, isFalse);
      waived.show('call', false);
      expect(c.read(cameraBlurViewProvider).on, isTrue);
    });
  });

  test('a camera refused during a press is the presser\'s to tell', () async {
    final c = open();
    final news = c.read(cameraBlurNewsProvider.notifier);
    expect(await news.refusedDuring(() async {
      // Two quick presses: both hear of it.
      final second = news.refusedDuring(pumpEventQueue);
      news.tell(CameraBlurProblem.notStarted);
      expect(await second, isTrue);
    }), isTrue);
    expect(c.read(cameraBlurNewsProvider), isNull);
    expect(await news.refusedDuring(() async {
      news.tell(CameraBlurProblem.tooSlow);
    }), isFalse);
    expect(c.read(cameraBlurNewsProvider)!.problem, CameraBlurProblem.tooSlow);
    news.tell(CameraBlurProblem.notStarted);
    expect(
        c.read(cameraBlurNewsProvider)!.problem, CameraBlurProblem.notStarted);
  });
}

class _Api implements RustLibApi {
  String? row;
  int failures = 0;
  bool saveFails = false;
  Future<void> Function(String value)? beforeSave;
  Completer<void>? beforeLoad;
  final saved = <String>[];

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async {
    await beforeLoad?.future;
    if (failures > 0) {
      failures--;
      throw 'Message store is not open';
    }
    return row;
  }

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    await beforeSave?.call(value);
    if (saveFails) throw 'Message store is not open';
    saved.add(value);
    row = value;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}
