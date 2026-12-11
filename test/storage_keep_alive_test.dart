// e16-keepalive (A-S7-9): Android holds the process for storage node uploads
// through its own job and service; every other platform holds nothing. The
// notification names a file only while a phone notification may show
// content, and a wipe ends the hold before anything else.
import 'dart:async';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/os_call_provider.dart';
import 'package:hollow/src/core/services/destroy_flow.dart';
import 'package:hollow/src/core/services/keep_alive_controller.dart';
import 'package:hollow/src/core/services/storage_keep_alive.dart';

String _read(String path) =>
    File(path).readAsStringSync().replaceAll('\r\n', '\n');

class _Log implements KeepAliveBinding {
  final calls = <String>[];
  @override
  void start(String fileName, int percent) => calls.add('start');
  @override
  void update(String fileName, int percent) => calls.add('update');
  @override
  void stop() => calls.add('stop');
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final k = KeepAliveController.instance;
  setUp(k.resetForTest);
  tearDown(k.resetForTest);

  test('Android gets its job and service, every other platform nothing', () {
    expect(keepAliveBindingFor(android: true), isA<AndroidKeepAlive>());
    expect(keepAliveBindingFor(android: false), isA<NoKeepAlive>());
  });

  test('the binding names the file only while content may show', () async {
    final calls = <String>[];
    var shown = true;
    final b = AndroidKeepAlive(
      invoke: (m, a) async => calls.add('$m ${a?['name']} ${a?['percent']}'),
      namesShown: () => shown,
    );
    b.start('film.mkv', 0);
    b.update('film.mkv', 30);
    shown = false;
    b.update('film.mkv', 31);
    b.stop();
    expect(calls, [
      'start film.mkv 0',
      'update film.mkv 30',
      'update  31',
      'stop null null',
    ]);
  });

  test(
    'a channel that fails, now or later, never reaches the caller',
    () async {
      final errors = <Object>[];
      await runZonedGuarded(() async {
        final later = AndroidKeepAlive(
          invoke: (_, _) => Future.error(PlatformException(code: 'x')),
          namesShown: () => true,
        );
        final now = AndroidKeepAlive(
          invoke: (_, _) => throw PlatformException(code: 'y'),
          namesShown: () => true,
        );
        for (final b in [later, now]) {
          b.start('a', 1);
          b.update('a', 2);
          b.stop();
        }
        await pumpEventQueue();
      }, (e, _) => errors.add(e));
      expect(errors, isEmpty);
    },
  );

  test(
    'the provider puts the Android binding in place and re-posts on a lock',
    () async {
      final messenger =
          TestWidgetsFlutterBinding.ensureInitialized().defaultBinaryMessenger;
      const channel = MethodChannel(AndroidKeepAlive.channelName);
      final calls = <String>[];
      messenger.setMockMethodCallHandler(channel, (call) async {
        final a = call.arguments as Map?;
        calls.add('${call.method} ${a?['name']} ${a?['percent']}');
        return null;
      });
      addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
      final allowed = StateProvider<bool>((_) => true);
      final c = ProviderContainer(
        overrides: [
          storageKeepAliveSupportedProvider.overrideWithValue(true),
          osContentAllowedProvider.overrideWith((ref) => ref.watch(allowed)),
        ],
      );
      c.read(storageKeepAliveProvider);
      expect(k.binding, isA<AndroidKeepAlive>());
      k.onLargePass('pass', 'big.iso', 10);
      c.read(allowed.notifier).state = false;
      await c.pump();
      k.onLargePass('pass', 'big.iso', 11);
      k.onLargePassEnded('pass');
      await pumpEventQueue();
      expect(calls, [
        'start big.iso 10',
        'update  10',
        'update  11',
        'stop null null',
      ]);
      c.dispose();
      expect(k.binding, isA<NoKeepAlive>());
    },
  );

  test('off Android the provider leaves the controller holding nothing', () {
    final c = ProviderContainer(
      overrides: [storageKeepAliveSupportedProvider.overrideWithValue(false)],
    );
    addTearDown(c.dispose);
    c.read(storageKeepAliveProvider);
    expect(k.binding, isA<NoKeepAlive>());
  });

  test('a wipe ends the hold first, before it waits on anything', () {
    final log = _Log();
    k.binding = log;
    k.onLargePass('pass', 'big.iso', 10);
    unawaited(clearLocalSecretsAfterDestroy().catchError((_) {}));
    expect(log.calls, ['start', 'stop']);
    expect(k.runningCount, 0);
  });

  test('Android registers the job, the service and the channel', () {
    final manifest = _read('android/app/src/main/AndroidManifest.xml');
    for (final line in [
      'android.permission.RUN_USER_INITIATED_JOBS',
      'android.permission.FOREGROUND_SERVICE_DATA_SYNC',
    ]) {
      expect(manifest, contains('<uses-permission android:name="$line" />'));
    }
    final job = RegExp(
      r'<service\s+android:name="\.StorageKeepAliveJob"[^>]*>',
    ).stringMatch(manifest);
    expect(job, isNotNull);
    expect(job, contains('android:exported="false"'));
    expect(
      job,
      contains('android:permission="android.permission.BIND_JOB_SERVICE"'),
    );
    final service = RegExp(
      r'<service\s+android:name="\.StorageKeepAliveService"[^>]*>',
    ).stringMatch(manifest);
    expect(service, isNotNull);
    expect(service, contains('android:exported="false"'));
    expect(service, contains('android:foregroundServiceType="dataSync"'));

    const kt = 'android/app/src/main/kotlin/com/anonlisten/hollow';
    expect(
      _read('$kt/StorageKeepAlive.kt'),
      contains('"${AndroidKeepAlive.channelName}"'),
    );
    expect(
      _read('$kt/MainActivity.kt'),
      contains('StorageKeepAlive.register(this, flutterEngine)'),
    );
  });

  test(
    'the app keeps the binding in place for as long as its triggers live',
    () {
      final triggers = _read('lib/src/core/services/relay_triggers.dart');
      final body = triggers.substring(
        triggers.indexOf('final relayTriggersProvider'),
      );
      expect(body, contains('ref.watch(storageKeepAliveProvider);'));
    },
  );
}
