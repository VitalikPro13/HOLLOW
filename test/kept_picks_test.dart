import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/archive_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/services/picked_copies.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:path/path.dart' as p;

import 'helpers/fake_seal.dart';

/// A ringtone and the imported archives are picks Hollow uses after a
/// relaunch: on a phone they are sealed into the data root, the picker's copy
/// deleted, and the sealed copy goes (with its key) once nothing names it.
class _Api implements RustLibApi {
  final settings = <String, String>{};

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      settings[key];

  @override
  Future<void> crateApiStorageSaveSetting(
          {required String key, required String value}) async =>
      settings[key] = value;

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  late Directory cache;
  late FakeSeal seal;

  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api.settings.clear();
    cache = Directory.systemTemp.createTempSync('kept_picks');
    seal = FakeSeal(p.join(cache.path, 'hollow'));
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            const MethodChannel('plugins.flutter.io/path_provider'),
            (_) async => cache.path);
  });
  tearDown(() {
    debugDefaultTargetPlatformOverride = null;
    seal.dispose();
    cache.deleteSync(recursive: true);
  });

  Future<String> keptPick(String name) async {
    final f = File('${cache.path}/file_picker/1766/$name')
      ..createSync(recursive: true)
      ..writeAsBytesSync([1]);
    final kept = await PickedCopies.keep(f.path);
    expect(p.isWithin(seal.kept, kept), isTrue, reason: kept);
    expect(FakeSeal.isSealed(kept), isTrue);
    expect(f.existsSync(), isFalse, reason: 'the plain copy stayed');
    return kept;
  }

  test('a new ringtone deletes the kept copy of the one it replaces', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    final c = ProviderContainer();
    final first = await keptPick('bell.mp3');
    final second = await keptPick('gong.mp3');
    await c.read(ringtonePathProvider.future);
    await c.read(ringtonePathProvider.notifier).setPath(first);
    await c.read(ringtonePathProvider.notifier).setPath(second);
    await pumpEventQueue();
    expect(File(first).existsSync(), isFalse);
    expect(File(second).existsSync(), isTrue);
    await c.read(ringtonePathProvider.notifier).setPath(null);
    await pumpEventQueue();
    expect(File(second).existsSync(), isFalse, reason: 'removed, so it goes');
    expect(seal.removed, [first, second], reason: 'with their key rows');
    c.dispose();
  });

  test('a phone ringtone whose copy is gone rings as the default', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    api.settings['ringtone_path'] = '${cache.path}/gone/old.mp3';
    final c = ProviderContainer();
    expect(await c.read(ringtonePathProvider.future), isNull);
    c.dispose();
  });

  test('a pick that cannot be sealed stays where it is', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    seal.failSeal = true;
    final f = File('${cache.path}/file_picker/1766/bell.mp3')
      ..createSync(recursive: true)
      ..writeAsBytesSync([1]);
    expect(await PickedCopies.keep(f.path), f.path);
    expect(f.existsSync(), isTrue);
  });

  test('an archive taken off the list takes its kept copy with it', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    final c = ProviderContainer();
    final kept = await keptPick('club.hollow-archive');
    await c.read(importedArchivePathsProvider.future);
    await c.read(importedArchivePathsProvider.notifier).addPath(kept);
    await PickedCopies.sweep();
    expect(File(kept).existsSync(), isTrue, reason: 'the launch sweep spares it');
    await c.read(importedArchivePathsProvider.notifier).removePath(kept);
    await pumpEventQueue();
    expect(File(kept).existsSync(), isFalse);
    c.dispose();
  });

  test('a picked archive and ringtone are kept before they are used', () {
    final archive =
        File('lib/src/ui/archive/imported_archives_view.dart').readAsStringSync();
    final keep = archive.indexOf('await PickedCopies.keep(path)');
    expect(keep, greaterThan(-1));
    expect(archive.indexOf('loadImportedArchive(context, ref, kept)'),
        greaterThan(keep));
    final audio =
        File('lib/src/ui/settings/audio_section.dart').readAsStringSync();
    final kept = audio.indexOf('await PickedCopies.keepRingtone(result.files.single');
    expect(kept, greaterThan(-1));
    expect(audio.indexOf('ringtonePathProvider.notifier).setPath(path)', kept),
        greaterThan(kept));
  });
}
