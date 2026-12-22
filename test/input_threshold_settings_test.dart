// #160: the input threshold's stored settings. A device that never touched
// the setting keeps today's behaviour: the gate is off and nothing is sent
// that switches it on.
import 'dart:async';
import 'dart:io';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/services/input_gate.dart';
import 'package:hollow/src/rust/frb_generated.dart';

final _stored = <String, String>{};

/// Holds every load until completed, as a slow first read of storage does.
Completer<void>? _loadGate;

class _Api implements RustLibApi {
  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async {
    final gate = _loadGate;
    if (gate == null) return _stored[key];
    final value = _stored[key];
    await gate.future;
    return value;
  }

  @override
  Future<void> crateApiStorageSaveSetting(
          {required String key, required String value}) async =>
      _stored[key] = value;

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

void main() {
  setUpAll(() => RustLib.initMock(api: _Api()));
  late List<(bool, double)> sent;
  setUp(() {
    _stored.clear();
    _loadGate = null;
    sent = [];
    InputGate.debugReset();
    InputGate.setter = (on, db) async => sent.add((on, db));
  });
  tearDown(InputGate.debugReset);

  test('never set: off, at the default line, and nothing turns the gate on',
      () async {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    expect(await c.read(inputThresholdEnabledProvider.future), isFalse);
    expect(await c.read(inputThresholdDbProvider.future),
        kInputThresholdDefaultDb);
    expect(InputGate.enabled, isFalse);
    expect(sent.any((s) => s.$1), isFalse);
  });

  test('a saved choice comes back and reaches the capture processor',
      () async {
    _stored['input_threshold'] = 'true';
    _stored['input_threshold_db'] = '-38';
    final c = ProviderContainer();
    addTearDown(c.dispose);
    expect(await c.read(inputThresholdEnabledProvider.future), isTrue);
    expect(await c.read(inputThresholdDbProvider.future), -38);
    expect(sent.last, (true, -38.0));
  });

  test('a stored line out of range is pulled back into it', () async {
    _stored['input_threshold_db'] = '-200';
    final c = ProviderContainer();
    addTearDown(c.dispose);
    expect(await c.read(inputThresholdDbProvider.future), kInputThresholdMinDb);
  });

  test('a moving slider applies at once and saves only on release', () async {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    await c.read(inputThresholdDbProvider.future);
    await c
        .read(inputThresholdDbProvider.notifier)
        .setThreshold(-30, persist: false);
    expect(InputGate.thresholdDb, -30);
    expect(_stored.containsKey('input_threshold_db'), isFalse);
    await c.read(inputThresholdDbProvider.notifier).setThreshold(-31);
    expect(_stored['input_threshold_db'], '-31');
  });

  // The mic test's "Play processed" says it is what others hear, so its
  // offline render carries the gate as set (REVIEW_GATE M3). The render
  // writes into the data root, so the call site is checked in the source.
  test('the mic test renders its processed take through the gate as set', () {
    final src = File('lib/src/ui/settings/voice_mic_test.dart')
        .readAsStringSync()
        .replaceAll('\r\n', '\n');
    final at = src.indexOf('webrtc.Helper.renderVoiceWav(');
    expect(at, isNonNegative);
    final call = src.substring(at, src.indexOf(');', at));
    expect(call, contains('inputGate: InputGate.enabled'));
    expect(call, contains('inputGateDb: InputGate.thresholdDb'));
  });

  // A switch flipped (or a line moved) while the stored value still loads
  // keeps the new value: the late load never writes the old one over it.
  test('a change made while the setting loads is kept', () async {
    _loadGate = Completer<void>();
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final on = c.read(inputThresholdEnabledProvider.notifier).setEnabled(true);
    final line =
        c.read(inputThresholdDbProvider.notifier).setThreshold(-30);
    await Future<void>.delayed(const Duration(milliseconds: 10));
    _loadGate!.complete();
    await on;
    await line;
    await Future<void>.delayed(const Duration(milliseconds: 10));
    expect(c.read(inputThresholdEnabledProvider).valueOrNull, isTrue);
    expect(c.read(inputThresholdDbProvider).valueOrNull, -30);
    expect(InputGate.enabled, isTrue);
    expect(InputGate.thresholdDb, -30);
    expect(_stored['input_threshold'], 'true');
  });
}
