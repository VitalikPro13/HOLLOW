// Reviewer proof (v2-ui): the stored preset NAME is trusted over the stored
// values, and an edit after a failed first load overwrites with defaults.
import 'dart:convert';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/rust/frb_generated.dart';

class _Api implements RustLibApi {
  final settings = <String, String>{};
  var failLoads = 0;

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    settings[key] = value;
  }

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async {
    if (failLoads > 0) {
      failLoads--;
      throw 'Message store is not open';
    }
    return settings[key];
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api.settings.clear();
    api.failLoads = 0;
  });

  test('a value saved as "default" by a build with other Default numbers '
      'is not called Default here', () {
    // What an older/newer build (retuned Default), or a linked device on
    // another build, leaves in voice_chain.
    final stored = VoiceChainSettings.defaults.toJson()
      ..['comp'] = {...VoiceChainSettings.defaults.comp.toJson(), 'ratio': 5.0};
    final s = VoiceChainSettings.fromJsonString(jsonEncode(stored));
    expect(s.preset, s.matchingPreset(),
        reason: 'UI says "Using the Default preset" and disables Reset, '
            'but the values are not Default');
  });

  test('an edit after a failed first load keeps the old settings', () async {
    api.settings['voice_enhance'] = 'false'; // pre-v2: enhancement off
    api.failLoads = 1;
    final c = ProviderContainer();
    addTearDown(c.dispose);
    await expectLater(c.read(voiceChainSettingsProvider.future), throwsA(anything));
    await c
        .read(voiceChainSettingsProvider.notifier)
        .edit((s) => s.copyWith(hpf: s.hpf.copyWith(hz: 100)));
    final saved = VoiceChainSettings.fromJsonString(api.settings[kVoiceChainKey]);
    expect(saved.eq.on, isFalse,
        reason: 'the migration of the old keys must not be skipped for good');
  });

  test('an edit while storage still fails saves nothing', () async {
    api.failLoads = 100;
    final c = ProviderContainer();
    addTearDown(c.dispose);
    await expectLater(c.read(voiceChainSettingsProvider.future), throwsA(anything));
    await expectLater(
        c
            .read(voiceChainSettingsProvider.notifier)
            .edit((s) => s.copyWith(gainDb: 4)),
        throwsA(anything));
    expect(api.settings, isEmpty);
  });
}
