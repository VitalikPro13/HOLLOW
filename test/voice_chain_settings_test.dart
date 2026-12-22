import 'dart:convert';
import 'dart:io';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/rust/frb_generated.dart';

/// The seam-1 defaults, as Rust's: the EQ (Gentle bands) and de-esser off
/// (Vitalik's blind test, Dec 13), the loud keep off.
const _seamDefaults = {
  'v': 1,
  'preset': 'default',
  'gain_db': 0.0,
  'ns': {'on': true, 'engine': 'auto', 'strength': 1.0, 'keep_loud': 0.0},
  'hpf': {'on': true, 'hz': 80},
  'eq': {
    'on': false,
    'bands': [
      {'kind': 'low_shelf', 'hz': 110.0, 'gain_db': 2.0, 'q': 0.7071},
      {'kind': 'peak', 'hz': 291.0, 'gain_db': -1.5, 'q': 1.5},
      {'kind': 'peak', 'hz': 3000.0, 'gain_db': 1.5, 'q': 1.5},
      {'kind': 'peak', 'hz': 7005.0, 'gain_db': 2.0, 'q': 2.0},
      {'kind': 'peak', 'hz': 12000.0, 'gain_db': 1.5, 'q': 2.0},
    ],
  },
  'deess': {'on': false, 'amount': 0.15},
  'leveler': {
    'on': true,
    'target_db': -18.0,
    'max_boost_db': 12.0,
    'max_cut_db': 12.0,
    'rate_db_s': 2.0,
  },
  'upward': {
    'on': true,
    'threshold_db': -29.0,
    'ratio': 0.7,
    'knee_db': 10.0,
    'attack_ms': 10.0,
    'release_ms': 100.0,
    'floor_db': null,
  },
  'comp': {
    'on': true,
    'threshold_db': -12.0,
    'ratio': 2.5,
    'attack_ms': 6.0,
    'release_ms': 120.0,
    'makeup_db': 0.0,
  },
  'limiter': {'on': true, 'ceiling_db': -1.0, 'release_ms': 60.0},
};

class _SettingsApi implements RustLibApi {
  final settings = <String, String>{};
  final writes = <String>[];

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    writes.add(key);
    settings[key] = value;
  }

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      settings[key];

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

VoiceChainSettings _parse(Object json) =>
    VoiceChainSettings.fromJsonString(jsonEncode(json));

void main() {
  group('model', () {
    test('the defaults are the seam-1 value', () {
      expect(VoiceChainSettings.defaults.toJson(), _seamDefaults);
      expect(_parse(_seamDefaults), VoiceChainSettings.defaults);
    });

    test('a stored value round-trips', () {
      final s = VoiceChainSettings.broadcast.edit((b) => b.copyWith(
            gainDb: -4.5,
            upward: b.upward.copyWith(floorDb: -50),
            comp: b.comp.copyWith(makeupDb: 3),
            eq: const EqSettings(bands: kWarmEqBands),
          ));
      expect(s.preset, VoicePreset.custom);
      expect(VoiceChainSettings.fromJsonString(s.toJsonString()), s);
      expect(VoiceChainSettings.fromJsonString(s.toJsonString()).toJson(),
          s.toJson());
    });

    test('missing fields take their defaults', () {
      expect(_parse({}), VoiceChainSettings.defaults);
      final s = _parse({
        'ns': {'on': false},
        'comp': {'ratio': 5},
      });
      expect(s.ns.on, isFalse);
      expect(s.ns.engine, NsEngine.auto);
      expect(s.ns.strength, 1.0);
      expect(s.comp.ratio, 5.0);
      expect(s.comp.thresholdDb, -12.0);
      expect(s.eq.bands.length, 5);
    });

    test('unknown fields and values are ignored', () {
      final s = _parse({
        ..._seamDefaults,
        'v': 7,
        'reverb': {'on': true},
        'ns': {'on': true, 'engine': 'dfn9', 'strength': 1.0, 'wet': 3},
        'preset': 'studio-x',
        'eq': {
          'on': true,
          'bands': [
            {'kind': 'notch', 'hz': 50, 'gain_db': -30, 'q': 9},
            {'kind': 'peak', 'hz': 1000, 'gain_db': 1, 'q': 1, 'slope': 2},
          ],
        },
      });
      expect(s.ns.engine, NsEngine.auto);
      expect(s.preset, VoicePreset.custom);
      expect(s.eq.bands.length, 1, reason: 'an unknown band kind is dropped');
      final noKind = _parse({
        'eq': {
          'bands': [
            {'hz': 500},
          ],
        },
      });
      expect(noKind.eq.bands.single.kind, EqKind.peak,
          reason: 'a band naming no kind is a peak, as in Rust');
      expect(noKind.eq.bands.single.gainDb, 0);
      expect(noKind.eq.bands.single.q, 1);
      expect(s.eq.bands.single.hz, 1000.0);
    });

    test('mistyped fields take their defaults', () {
      final s = _parse({
        'gain_db': 'loud',
        'ns': {'on': 'yes', 'strength': null},
        'hpf': {'hz': '80'},
        'eq': {'bands': 'studio'},
      });
      expect(s, VoiceChainSettings.defaults);
    });

    test('text that is not a JSON object gives the defaults', () {
      for (final raw in ['', 'not json', '[1,2]', '42', 'null', '{"ns":']) {
        expect(VoiceChainSettings.fromJsonString(raw),
            VoiceChainSettings.defaults,
            reason: raw);
      }
    });

    test('every number is clamped to its range', () {
      final s = _parse({
        'gain_db': 99,
        'ns': {'strength': -2, 'keep_loud': 5},
        'hpf': {'hz': 10000},
        'eq': {
          'bands': [
            {'kind': 'peak', 'hz': 5, 'gain_db': 40, 'q': 0},
          ],
        },
        'deess': {'amount': 3},
        'leveler': {
          'target_db': 0,
          'max_boost_db': 90,
          'max_cut_db': -5,
          'rate_db_s': 0,
        },
        'upward': {
          'threshold_db': -200,
          'ratio': 4,
          'knee_db': 50,
          'attack_ms': 0,
          'release_ms': 1e9,
          'floor_db': 0,
        },
        'comp': {
          'threshold_db': 12,
          'ratio': 0.2,
          'attack_ms': 0,
          'release_ms': 1,
          'makeup_db': -6,
        },
        'limiter': {'ceiling_db': 3, 'release_ms': 0},
      });
      expect(s.gainDb, 20);
      expect(s.ns.strength, 0);
      expect(s.ns.keepLoud, 1);
      expect(_parse({'ns': {'keep_loud': -1}}).ns.keepLoud, 0);
      expect(
          const NsSettings().copyWith(keepLoud: 7).keepLoud, 1, reason: 'copyWith clamps');
      expect(s.hpf.hz, 150);
      expect(s.eq.bands.single.hz, 20);
      expect(s.eq.bands.single.gainDb, 12);
      expect(s.eq.bands.single.q, 0.1);
      expect(s.deess.amount, 1);
      expect(s.leveler.targetDb, -6);
      expect(s.leveler.maxBoostDb, 24);
      expect(s.leveler.maxCutDb, 0);
      expect(s.leveler.rateDbS, 0.5);
      expect(s.upward.thresholdDb, -60);
      expect(s.upward.ratio, 1);
      expect(s.upward.kneeDb, 20);
      expect(s.upward.attackMs, 1);
      expect(s.upward.releaseMs, 1000);
      expect(s.upward.floorDb, -20);
      expect(s.comp.thresholdDb, 0);
      expect(s.comp.ratio, 1);
      expect(s.comp.attackMs, 0.5);
      expect(s.comp.releaseMs, 10);
      expect(s.comp.makeupDb, 0);
      expect(s.limiter.ceilingDb, 0);
      expect(s.limiter.releaseMs, 10);
    });

    test('the high-pass corner snaps to an allowed one', () {
      expect(_parse({'hpf': {'hz': 85}}).hpf.hz, 80);
      expect(_parse({'hpf': {'hz': 90}}).hpf.hz, 80, reason: 'ties go down');
      expect(_parse({'hpf': {'hz': 135.5}}).hpf.hz, 150);
      expect(_parse({'hpf': {'hz': 0}}).hpf.hz, 60);
    });

    test('at most eight EQ bands', () {
      final bands = [
        for (var i = 0; i < 12; i++)
          {'kind': 'peak', 'hz': 100 + i, 'gain_db': 0, 'q': 1},
      ];
      final s = _parse({'eq': {'bands': bands}});
      expect(s.eq.bands.length, VoiceRanges.eqMaxBands);
      expect(s.eq.bands.last.hz, 107);
    });

    test('null floor and makeup mean automatic, a number pins them', () {
      expect(_parse({'upward': {'floor_db': null}}).upward.floorDb, isNull);
      expect(_parse({'upward': {'floor_db': -40}}).upward.floorDb, -40);
      expect(VoiceChainSettings.defaults.upward.effectiveFloorDb, -44.5);
      expect(VoiceChainSettings.defaults.comp.makeupDb, 0.0,
          reason: 'Default pins the makeup at 0 dB (v2-tune)');
      expect(_parse({'comp': {'makeup_db': null}}).comp.makeupDb, isNull);
      expect(_parse({'comp': {'makeup_db': 4}}).comp.makeupDb, 4);
      final pinned = _parse({'comp': {'makeup_db': 4}});
      expect(pinned.comp.copyWith(autoMakeup: true).makeupDb, isNull);
    });

    test('native JSON sends no manual gain while the leveler runs', () {
      final s = VoiceChainSettings.defaults.copyWith(gainDb: 6);
      expect(jsonDecode(s.toNativeJson())['gain_db'], 0.0);
      expect(jsonDecode(s.toJsonString())['gain_db'], 6.0);
      final manual = s.copyWith(leveler: s.leveler.copyWith(on: false));
      expect(jsonDecode(manual.toNativeJson())['gain_db'], 6.0);
    });
  });

  group('presets', () {
    test('each named preset names itself', () {
      for (final p in VoicePreset.values) {
        final v = VoiceChainSettings.ofPreset(p);
        if (v == null) continue;
        expect(v.preset, p);
        expect(v.matchingPreset(), p);
      }
    });

    test('Natural is Default without the upward compressor', () {
      const n = VoiceChainSettings.natural;
      expect(
          n.ns.on && n.hpf.on && n.leveler.on && n.comp.on && n.limiter.on,
          isTrue);
      expect(n.eq.on || n.deess.on || n.upward.on || n.ns.keepsLaughter,
          isFalse);
      expect(
          n.sameStages(VoiceChainSettings.defaults
              .copyWith(upward: const UpwardSettings(on: false))),
          isTrue);
    });

    test('Default runs no EQ or de-esser; Broadcast runs Gentle and 0.15', () {
      const d = VoiceChainSettings.defaults;
      expect(d.eq.on || d.deess.on || d.ns.keepsLaughter, isFalse);
      const b = VoiceChainSettings.broadcast;
      expect(b.eq.on && b.deess.on, isTrue);
      expect(b.eq.curve, EqCurve.gentle);
      expect(b.deess.amount, 0.15);
      expect(b.ns.keepLoud, 0);
    });

    test('Broadcast compresses more than Default', () {
      const b = VoiceChainSettings.broadcast;
      const d = VoiceChainSettings.defaults;
      expect(b.comp.ratio, greaterThan(d.comp.ratio));
      expect(b.comp.thresholdDb, lessThan(d.comp.thresholdDb));
    });

    test('an edit makes it Custom, and undoing the edit names it again', () {
      const d = VoiceChainSettings.defaults;
      final edited =
          d.edit((s) => s.copyWith(comp: s.comp.copyWith(ratio: 3.5)));
      expect(edited.preset, VoicePreset.custom);
      final back =
          edited.edit((s) => s.copyWith(comp: s.comp.copyWith(ratio: 2.5)));
      expect(back.preset, VoicePreset.defaults);
    });

    test('the manual gain is not part of a preset', () {
      final s = VoiceChainSettings.natural
          .edit((s) => s.copyWith(gainDb: 5));
      expect(s.preset, VoicePreset.natural);
    });

    test('enhancement off then on is Default again', () {
      final s = VoiceChainSettings.defaults.withEnhancement(false);
      expect(s.preset, VoicePreset.custom);
      expect(s.enhancementOn, isFalse);
      expect(s.upward.on || s.comp.on, isFalse);
      final back = s.withEnhancement(true);
      expect(back.enhancementOn, isTrue);
      expect(back.preset, VoicePreset.defaults);
    });

    test('the laughter switch makes it Custom, off names it again', () {
      const d = VoiceChainSettings.defaults;
      final on = d.edit((s) =>
          s.copyWith(ns: s.ns.copyWith(keepLoud: kKeepLaughterAmount)));
      expect(on.preset, VoicePreset.custom);
      expect(on.ns.keepsLaughter, isTrue);
      expect(jsonDecode(on.toNativeJson())['ns']['keep_loud'],
          kKeepLaughterAmount);
      final off = on.edit((s) => s.copyWith(ns: s.ns.copyWith(keepLoud: 0)));
      expect(off.preset, VoicePreset.defaults);
    });

    test('EQ curves are named by their bands', () {
      for (final c in EqCurve.values) {
        if (c == EqCurve.custom) continue;
        expect(EqSettings(bands: c.bands).curve, c);
      }
      final moved = VoiceChainSettings.defaults.eq.bands.toList()
        ..[1] = kGentleEqBands[1].copyWith(gainDb: -2);
      expect(EqSettings(bands: moved).curve, EqCurve.custom);
      expect(VoiceChainSettings.defaults.eq.curve, EqCurve.gentle);
      expect(const EqSettings(bands: kStudioEqBands).curve, EqCurve.studio);
    });
  });

  group('stored value', () {
    String stored(VoiceChainSettings values, VoicePreset name) =>
        jsonEncode(values.toJson()..['preset'] = name.wire);

    test('a stored named preset follows this build\'s preset, gain kept', () {
      // Saved by a build whose Default compressed harder.
      final old = VoiceChainSettings.defaults.copyWith(
          gainDb: 3,
          comp: VoiceChainSettings.defaults.comp.copyWith(ratio: 5));
      final s = VoiceChainSettings.fromStored(stored(old, VoicePreset.defaults));
      expect(s.sameStages(VoiceChainSettings.defaults), isTrue);
      expect(s.preset, VoicePreset.defaults);
      expect(s.gainDb, 3);
      final b = VoiceChainSettings.fromStored(
          stored(VoiceChainSettings.defaults, VoicePreset.broadcast));
      expect(b.sameStages(VoiceChainSettings.broadcast), isTrue);
    });

    test('a stored Custom value keeps its values', () {
      final custom = VoiceChainSettings.defaults.edit(
          (x) => x.copyWith(comp: x.comp.copyWith(ratio: 5)));
      final s = VoiceChainSettings.fromStored(custom.toJsonString());
      expect(s, custom);
      expect(VoiceChainSettings.fromStored('junk'), VoiceChainSettings.defaults);
      expect(VoiceChainSettings.fromStored(null), VoiceChainSettings.defaults);
    });

    test('the wire parse never trusts the preset name', () {
      final s = _parse({'preset': 'broadcast'});
      expect(s.preset, VoicePreset.defaults, reason: 'named from the values');
    });
  });

  test('old strength moves into the gain only where it was heard', () {
    // Automatic level off with enhancement on: makeup 12 dB at 100%.
    expect(
        migrateLegacyVoiceSettings(
                voiceEnhanceDynamic: 'false', voiceEnhanceStrength: '80')
            .gainDb,
        closeTo(6.0, 1e-9));
    expect(
        migrateLegacyVoiceSettings(
                voiceEnhanceDynamic: 'false',
                voiceEnhanceStrength: '0',
                micGain: '2.00')
            .gainDb,
        closeTo(6.0206 - 3.6, 1e-3));
    // Automatic level on, or enhancement off: the strength was never heard.
    expect(migrateLegacyVoiceSettings(voiceEnhanceStrength: '150').gainDb, 0);
    expect(
        migrateLegacyVoiceSettings(
                voiceEnhance: 'false',
                voiceEnhanceDynamic: 'false',
                voiceEnhanceStrength: '150')
            .gainDb,
        0);
    expect(
        migrateLegacyVoiceSettings(
                voiceEnhanceDynamic: 'false', voiceEnhanceStrength: 'x')
            .gainDb,
        0);
  });

  group('migration from the pre-v2 settings', () {
    // (noise_suppress_ai, engine, voice_enhance, dynamic, mic_gain_v2) ->
    // (ns on, enhancement on, leveler on, gain dB)
    final table = <(List<String?>, (bool, bool, bool, double))>[
      ([null, null, null, null, null], (true, true, true, 0)),
      (['true', 'rnnoise', 'true', 'true', '1.00'], (true, true, true, 0)),
      (['true', 'dfn3', 'true', 'true', null], (true, true, true, 0)),
      (['false', 'dfn3', null, null, null], (false, true, true, 0)),
      ([null, null, 'false', null, null], (true, false, false, 0)),
      ([null, null, 'false', 'true', null], (true, false, false, 0)),
      ([null, null, 'true', 'false', '2.00'], (true, true, false, 6.0206)),
      ([null, null, 'true', 'false', '0.68'], (true, true, false, -3.3498)),
      ([null, null, 'true', 'false', 'junk'], (true, true, false, 0)),
      ([null, null, 'true', 'false', '0'], (true, true, false, 0)),
    ];
    for (final (input, (ns, enh, lev, gain)) in table) {
      test('$input', () {
        final s = migrateLegacyVoiceSettings(
          noiseSuppressAi: input[0],
          noiseSuppressEngine: input[1],
          voiceEnhance: input[2],
          voiceEnhanceDynamic: input[3],
          micGain: input[4],
        );
        expect(s.ns.on, ns);
        expect(s.ns.engine, NsEngine.auto, reason: 'every engine is Automatic');
        expect(s.enhancementOn, enh);
        expect(s.upward.on && s.comp.on, enh);
        expect(s.eq.on || s.deess.on, isFalse, reason: 'as Default');
        expect(s.leveler.on, lev);
        expect(s.gainDb, closeTo(gain, 1e-3));
        expect(s.hpf.on && s.limiter.on, isTrue);
        expect(s.preset, s.matchingPreset());
      });
    }

    test('enhancement and automatic level off keep only the cleanup stages',
        () {
      final s = migrateLegacyVoiceSettings(voiceEnhance: 'false');
      expect(s.preset, VoicePreset.custom);
      expect(s.leveler.on || s.comp.on || s.upward.on, isFalse);
      expect(migrateLegacyVoiceSettings().preset, VoicePreset.defaults);
    });
  });

  VoiceChainSettings stored(_SettingsApi api) =>
      VoiceChainSettings.fromJsonString(api.settings[kVoiceChainKey]);

  group('provider', () {
    final api = _SettingsApi();
    setUpAll(() => RustLib.initMock(api: api));
    setUp(() {
      api.settings.clear();
      api.writes.clear();
    });

    ProviderContainer container() {
      final c = ProviderContainer();
      addTearDown(c.dispose);
      return c;
    }

    test('the first load moves the old settings over once', () async {
      api.settings.addAll({
        'noise_suppress_ai': 'false',
        'voice_enhance_dynamic': 'false',
        'mic_gain_v2': '2.00',
      });
      final s = await container().read(voiceChainSettingsProvider.future);
      expect(s.ns.on, isFalse);
      expect(s.leveler.on, isFalse);
      expect(s.gainDb, closeTo(6.02, 0.01));
      expect(api.writes, [kVoiceChainKey]);

      // Old keys changing later do nothing: the stored value wins.
      api.settings['noise_suppress_ai'] = 'true';
      api.writes.clear();
      final again = await container().read(voiceChainSettingsProvider.future);
      expect(again.ns.on, isFalse);
      expect(api.writes, isEmpty);
    });

    test('edits write only the new key and name the preset', () async {
      final c = container();
      await c.read(voiceChainSettingsProvider.future);
      api.writes.clear();
      final n = c.read(voiceChainSettingsProvider.notifier);
      await n.edit((s) => s.copyWith(ns: s.ns.copyWith(strength: 0.5)));
      expect(c.read(voiceChainSettingsProvider).value!.preset,
          VoicePreset.custom);
      await n.applyPreset(VoicePreset.broadcast);
      expect(c.read(voiceChainSettingsProvider).value!.preset,
          VoicePreset.broadcast);
      await n.reset();
      expect(c.read(voiceChainSettingsProvider).value,
          VoiceChainSettings.defaults);
      expect(api.writes.toSet(), {kVoiceChainKey});
      expect(
          VoiceChainSettings.fromJsonString(api.settings[kVoiceChainKey]),
          VoiceChainSettings.defaults);
    });

    test('a moving slider updates without writing', () async {
      final c = container();
      await c.read(voiceChainSettingsProvider.future);
      api.writes.clear();
      await c.read(voiceChainSettingsProvider.notifier).edit(
          (s) => s.copyWith(gainDb: 3),
          persist: false);
      expect(c.read(voiceChainSettingsProvider).value!.gainDb, 3);
      expect(api.writes, isEmpty);
    });

    test('a drag that never ends is saved shortly after it stops',
        () async {
      final c = container();
      await c.read(voiceChainSettingsProvider.future);
      api.writes.clear();
      await c.read(voiceChainSettingsProvider.notifier).edit(
          (s) => s.copyWith(gainDb: -7), persist: false);
      expect(api.writes, isEmpty);
      await Future<void>.delayed(const Duration(milliseconds: 900));
      expect(stored(api).gainDb, -7);
    });

    test('a preset keeps the mic gain', () async {
      final c = container();
      await c.read(voiceChainSettingsProvider.future);
      final n = c.read(voiceChainSettingsProvider.notifier);
      await n.edit((s) => s.copyWith(gainDb: -6));
      await n.applyPreset(VoicePreset.natural);
      expect(c.read(voiceChainSettingsProvider).value!.gainDb, -6);
    });
  });

  // Rust and Dart read the same vectors (SEAM 1). v2-core writes the file;
  // until it lands in this tree the test skips.
  // HOLLOW_VOICE_VECTORS points at another tree's copy (before the merge).
  final vectors = File(Platform.environment['HOLLOW_VOICE_VECTORS'] ??
      'rust/hollow_voice/tests/settings_vectors.json');
  // Mirrors rust/hollow_voice/tests/settings.rs (v2-core fix round, Dec 13):
  // the UI-only fields never cost the settings, and a newer `v` reads field
  // by field. Dart never refuses a whole value (it never writes one Rust
  // would refuse): a mistyped field takes its default at any version.
  group('tolerant like Rust', () {
    const d = VoiceChainSettings.defaults;

    test('a wrong-typed preset or v never costs the settings', () {
      var s = VoiceChainSettings.fromJsonString(
          '{"preset": 5, "v": "one", "gain_db": 3}');
      expect(s.gainDb, 3.0);
      expect(jsonDecode(s.toNativeJson())['v'], kVoiceChainVersion);
      s = VoiceChainSettings.fromStored(
          '{"preset": 5, "v": "one", "gain_db": 3}');
      expect(s.gainDb, 3.0, reason: 'a stored odd preset is not a named one');
      s = VoiceChainSettings.fromJsonString('{"preset": {"x": 1}, "v": 1.5}');
      expect(s, d);
      expect(s.preset, VoicePreset.defaults);
    });

    test('a newer v reads field by field, still clamped', () {
      var s = VoiceChainSettings.fromJsonString(
          '{"v": 2, "gain_db": "loud", "ns": {"on": 1, "strength": 0.5}, '
          '"hpf": {"hz": 120}, "eq": {"on": false, "bands": "flat"}, '
          '"future": {"x": [1]}}');
      expect(s.gainDb, d.gainDb);
      expect(s.ns.on, d.ns.on);
      expect(s.ns.strength, 0.5);
      expect(s.hpf.hz, 120);
      expect(s.eq.on, isFalse);
      expect(s.eq.bands, d.eq.bands);
      s = VoiceChainSettings.fromJsonString(
          '{"v": 7, "gain_db": 99, "comp": {"on": "yes"}}');
      expect(s.gainDb, 20.0);
      expect(s.comp.on, d.comp.on);
    });

    test('what Rust refuses whole reads as defaults field by field here', () {
      expect(VoiceChainSettings.fromJsonString('[{"v": 2}]'), d);
      expect(
          VoiceChainSettings.fromJsonString('{"v": 1, "gain_db": "loud"}')
              .gainDb,
          d.gainDb);
    });
  });

  test('shared settings vectors parse alike in Rust and Dart', () {
    final doc = jsonDecode(vectors.readAsStringSync());
    final cases = (doc is Map ? doc['cases'] : doc) as List;
    expect(cases, isNotEmpty);
    for (final c in cases.cast<Map>()) {
      final input = c['input'];
      final raw = input is String ? input : jsonEncode(input);
      // `preset` is UI only; `v` is what each side writes (Dart always its
      // own version, Rust echoes the input's).
      final got = VoiceChainSettings.fromJsonString(raw).toJson()
        ..remove('preset')
        ..remove('v');
      final want = Map<String, dynamic>.from(c['expect'] as Map)
        ..remove('preset')
        ..remove('v');
      expect(jsonDecode(jsonEncode(got)), jsonDecode(jsonEncode(want)),
          reason: '${c['name']}');
    }
  }, skip: vectors.existsSync() ? false : 'pending: v2-core settings_vectors.json');
}
