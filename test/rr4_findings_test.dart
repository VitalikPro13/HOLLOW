import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/providers/archive_provider.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/core/services/attachment_export.dart';
import 'package:hollow/src/core/services/picked_copies.dart';
import 'package:hollow/src/core/services/stored_picks.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:path/path.dart' as p;

import 'helpers/fake_seal.dart';

class _Api implements RustLibApi {
  final settings = <String, String>{};

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      settings[key];

  @override
  Future<void> crateApiStorageSaveSetting({
    required String key,
    required String value,
  }) async =>
      settings[key] = value;

  @override
  String crateApiStorageSafeSaveName({required String raw}) => raw;

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  late Directory base;
  late String cache, docs, support;

  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api.settings.clear();
    base = Directory.systemTemp.createTempSync('rr4');
    cache = p.join(base.path, 'cache');
    docs = p.join(base.path, 'app_flutter');
    support = p.join(base.path, 'files');
    Directory(cache).createSync(recursive: true);
    PickedCopies.debugForgetPicked();
    debugForgetLiveStages();
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
      const MethodChannel('plugins.flutter.io/path_provider'),
      (call) async => switch (call.method) {
        'getApplicationSupportDirectory' => support,
        'getApplicationDocumentsDirectory' => docs,
        _ => cache,
      },
    );
  });
  tearDown(() {
    debugDefaultTargetPlatformOverride = null;
    base.deleteSync(recursive: true);
  });

  String seed(String path) {
    File(path)
      ..createSync(recursive: true)
      ..writeAsBytesSync([7, 7]);
    return path;
  }

  // rr4-1: an existing identity's shell is open (hollow_shell.dart:1236)
  // while settleStoredPicks seals a 0.15.2 archive. An archive the person
  // imports in that window is overwritten out of the list by the migration,
  // and the same settle's sweepKept then deletes its sealed copy.
  test('rr4-1: an archive imported while the first launch seals an old one '
      'survives the launch', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    final seal = FakeSeal(p.join(base.path, 'hollow'));
    addTearDown(seal.dispose);
    final old = seed(
        p.join(cache, 'file_picker', '1765000000002', 'old.hollow-archive'));
    api.settings[kImportedArchivePathsSetting] = jsonEncode([old]);

    final inner = AtRest.debugSealFrom!;
    final slow = Completer<void>();
    var sealing = false;
    AtRest.debugSealFrom = (src, dest) async {
      if (src == old) {
        sealing = true;
        await slow.future; // a big archive takes seconds to seal
      }
      return inner(src, dest);
    };

    final settle = settleStoredPicks();
    while (!sealing) {
      await Future<void>.delayed(Duration.zero);
    }
    // The person imports another archive from the open shell meanwhile
    // (pickAndLoadImportedArchive -> keep -> addPath on the list it holds).
    final pick = seed(
        p.join(cache, 'file_picker', '1766000000001', 'new.hollow-archive'));
    final kept = await PickedCopies.keep(pick);
    expect(p.isWithin(seal.kept, kept), isTrue);
    api.settings[kImportedArchivePathsSetting] = jsonEncode([old, kept]);

    slow.complete();
    await settle;

    final list = (jsonDecode(api.settings[kImportedArchivePathsSetting]!)
            as List)
        .cast<String>();
    expect(File(kept).existsSync(), isTrue,
        reason: 'the launch sweep deleted the archive just imported');
    expect(list, contains(kept),
        reason: 'the migration overwrote the list the import saved');
  });

  // rr4-2: F7 sends a desktop sticker pack share through _newStage, whose
  // sweep was built for a phone's private temp folder. On a computer it
  // empties the OS temp folder of every loose .hollow-archive/-pack/-shards.
  test('rr4-2: sharing a sticker pack on a computer leaves the OS temp '
      'folder alone', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.linux;
    final root = p.join(base.path, 'hollow');
    overrideHollowDataDir(root);
    addTearDown(forgetHollowDataDirForTest);
    final mine = seed(p.join(cache, 'chat.hollow-archive'));
    final other = Directory(p.join(cache, '.save_1765000000000'))
      ..createSync();
    String? staged;
    await withStagedFile(
      'Cats.hollow-pack',
      (path) async => File(path).writeAsBytesSync([1]),
      (path) async => staged = path,
    );
    expect(File(mine).existsSync(), isTrue,
        reason: 'a computer\'s own archive in the temp folder was deleted');
    expect(other.existsSync(), isTrue,
        reason: 'another Hollow process\'s live stage was deleted');
    // The data root's temp: every start empties it and every wipe takes it.
    expect(p.isWithin(p.join(root, 'temp'), staged!), isTrue, reason: staged);
    expect(File(staged!).existsSync(), isFalse);
    await sweepStaleSaveStages();
    expect(File(mine).existsSync() && other.existsSync(), isTrue,
        reason: 'the phone sweep ran over a computer\'s temp folder');
  });
}
