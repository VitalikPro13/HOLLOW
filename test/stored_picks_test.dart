import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/archive_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/services/picked_copies.dart';
import 'package:hollow/src/core/services/stored_picks.dart';
import 'package:hollow/src/rust/api/archive.dart' as archive_api;
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:path/path.dart' as p;

import 'helpers/fake_seal.dart';

/// A phone that ran a version through 0.15.2 stored its ringtone and imported
/// archives by the path the file picker gave them, inside the folders this
/// version's launch sweep empties: the first launch seals them into the data
/// root (`kept/`), and both still work afterwards.
class _Api implements RustLibApi {
  final settings = <String, String>{};
  final closed = <String>[];
  Future<archive_api.ArchiveData> Function()? load;

  /// When set, the next load of [gateKey] reads the value at call time and
  /// answers only once the gate opens (an FFI call still in flight).
  Completer<void>? gate;
  String? gateKey;

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async {
    final value = settings[key];
    final g = gate;
    if (g != null && key == gateKey) {
      gate = null;
      await g.future;
    }
    return value;
  }

  @override
  Future<void> crateApiStorageSaveSetting({
    required String key,
    required String value,
  }) async => settings[key] = value;

  /// What Rust's unfinished large sends read; null when it cannot say.
  List<String>? sources = [];

  @override
  Future<List<node_api.LargeSendFfi>>
  crateApiStorageNodeStorageNodeLargeSends() async => [
    for (final path in sources ?? (throw 'locked'))
      node_api.LargeSendFfi(
        messageId: path,
        peerId: 'ada',
        text: '',
        fileName: p.basename(path),
        fileExt: '',
        isImage: false,
        sizeBytes: BigInt.one,
        timestamp: 1,
        path: path,
        running: false,
        previewDue: false,
      ),
  ];

  ({String? documents, String? temp})? folders;

  @override
  void crateApiStorageNodeStorageNodePickFolders({
    String? documents,
    String? temp,
  }) => folders = (documents: documents, temp: temp);

  @override
  Future<archive_api.ArchiveData> crateApiArchiveLoadArchive({
    required String archivePath,
  }) => load!();

  @override
  Future<void> crateApiArchiveCloseArchiveView({
    required String filesDir,
  }) async => closed.add(filesDir);

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

const _oldUuid = '0B1E5C1A-1111-4222-8333-944455556666';
const _newUuid = '7A9F2D3C-AAAA-4BBB-8CCC-DDDDEEEEFFFF';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  late Directory base;
  late String cache, docs, support;
  late FakeSeal seal;

  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api.settings.clear();
    api.closed.clear();
    api.gate = null;
    api.sources = [];
    base = Directory.systemTemp.createTempSync('stored_picks');
    seal = FakeSeal(p.join(base.path, 'hollow'));
    PickedCopies.debugForgetPicked();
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
    PickedCopies.debugIosTemp = null;
    seal.dispose();
    base.deleteSync(recursive: true);
  });

  String seed(String path) {
    File(path)
      ..createSync(recursive: true)
      ..writeAsBytesSync([7, 7]);
    return path;
  }

  Future<(String?, List<String>)> whatTheAppReads() async {
    final c = ProviderContainer();
    try {
      return (
        await c.read(ringtonePathProvider.future),
        await c.read(importedArchivePathsProvider.future),
      );
    } finally {
      c.dispose();
    }
  }

  void android() {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    cache = p.join(base.path, 'cache');
    docs = p.join(base.path, 'app_flutter');
    support = p.join(base.path, 'files');
  }

  test('Android: a ringtone and an archive picked before this version survive '
      'the first launch sealed in the data root and play and open after it',
      () async {
    android();
    final ring = seed(
      p.join(cache, 'file_picker', '1765000000001', 'bell.mp3'),
    );
    final archive = seed(
      p.join(cache, 'file_picker', '1765000000002', 'chat.hollow-archive'),
    );
    // An archive export 0.15.2 left loose in the temp folder, imported as is.
    final loose = seed(p.join(cache, 'old.hollow-archive'));
    api.settings[kRingtonePathSetting] = ring;
    api.settings[kImportedArchivePathsSetting] = jsonEncode([archive, loose]);

    await sweepAtLaunch();
    expect(
      File(ring).existsSync(),
      isTrue,
      reason: 'the launch swept the ringtone before it was kept',
    );
    expect(
      File(archive).existsSync(),
      isTrue,
      reason: 'the launch swept an imported archive before it was kept',
    );
    expect(File(loose).existsSync(), isTrue);

    expect(await settleStoredPicks(), isTrue);
    final (tone, archives) = await whatTheAppReads();
    expect(p.isWithin(seal.kept, tone!), isTrue, reason: tone);
    expect(FakeSeal.isSealed(tone), isTrue, reason: 'kept in plain');
    expect(await AtRest.read(tone), [7, 7]);
    expect(archives, hasLength(2));
    for (final kept in archives) {
      expect(p.isWithin(seal.kept, kept), isTrue, reason: kept);
      expect(FakeSeal.isSealed(kept), isTrue);
    }
    expect(
      [ring, archive, loose].where((f) => File(f).existsSync()),
      isEmpty,
      reason: 'the plain copies stayed beside the sealed ones',
    );
    expect(
      Directory(p.join(cache, 'file_picker')).listSync(),
      isEmpty,
      reason: 'the sweep the launch held back ran',
    );
    expect(await PickedCopies.storedPicksKept(), isTrue);

    // Every later launch sweeps again, and keeps what the settings name.
    final stray = seed(p.join(cache, 'file_picker', '1765000000009', 'x.png'));
    await sweepAtLaunch();
    expect(File(stray).existsSync(), isFalse);
    expect(await settleStoredPicks(), isFalse);
    final (toneAgain, archivesAgain) = await whatTheAppReads();
    expect(toneAgain, tone);
    expect(archivesAgain, archives);
    expect(File(tone).existsSync(), isTrue);
    expect(seal.removed, isEmpty);
  });

  test('iPhone: picks stored under an earlier container are found in this one '
      'and sealed', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final apps = p.join(base.path, 'Containers', 'Data', 'Application');
    final home = p.join(apps, _newUuid);
    PickedCopies.debugIosTemp = Directory(p.join(home, 'tmp'))
      ..createSync(recursive: true);
    cache = p.join(home, 'Library', 'Caches');
    docs = p.join(home, 'Documents');
    support = p.join(home, 'Library', 'Application Support');
    seed(p.join(home, 'tmp', 'ring.m4a'));
    seed(p.join(home, 'Documents', 'picked_images', 'a.hollow-archive'));
    api.settings[kRingtonePathSetting] = p.join(
      apps,
      _oldUuid,
      'tmp',
      'ring.m4a',
    );
    api.settings[kImportedArchivePathsSetting] = jsonEncode([
      p.join(apps, _oldUuid, 'Documents', 'picked_images', 'a.hollow-archive'),
    ]);

    await sweepAtLaunch();
    expect(await settleStoredPicks(), isTrue);
    final (tone, archives) = await whatTheAppReads();
    expect(p.isWithin(seal.kept, tone!), isTrue);
    expect(FakeSeal.isSealed(tone), isTrue);
    expect(p.isWithin(seal.kept, archives.single), isTrue);
    expect(FakeSeal.isSealed(archives.single), isTrue);
    expect(PickedCopies.debugIosTemp!.listSync(), isEmpty);
  });

  test('a kept pick in a data root whose container moved is found again, and '
      'nothing is saved over the setting', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final apps = p.join(base.path, 'Containers', 'Data', 'Application');
    final home = p.join(apps, _newUuid);
    PickedCopies.debugIosTemp = Directory(p.join(home, 'tmp'))
      ..createSync(recursive: true);
    cache = p.join(home, 'Library', 'Caches');
    docs = p.join(home, 'Documents');
    support = p.join(home, 'Library', 'Application Support');
    // No App Group: the data root is in the app's own Documents.
    seal.dispose();
    seal = FakeSeal(p.join(docs, 'hollow'));
    final now = seed(p.join(seal.kept, '1_0', 'ring.m4a'));
    final archive = seed(p.join(seal.kept, '2_0', 'b.hollow-archive'));
    final storedRing =
        p.join(apps, _oldUuid, 'Documents', 'hollow', 'kept', '1_0', 'ring.m4a');
    api.settings[kRingtonePathSetting] = storedRing;
    // A rest that climbs out of the container is never followed.
    seed(p.join(base.path, 'Containers', 'outside', 'a.hollow-archive'));
    final storedList = jsonEncode([
      p.join(apps, _oldUuid, 'Documents', 'hollow', 'kept', '2_0',
          'b.hollow-archive'),
      '${p.join(apps, _oldUuid)}/tmp/../../../../outside/a.hollow-archive',
    ]);
    api.settings[kImportedArchivePathsSetting] = storedList;
    await PickedCopies.markStoredPicksKept();

    await settleStoredPicks();
    final (tone, archives) = await whatTheAppReads();
    expect(tone, now);
    expect(archives, [archive]);
    expect(api.settings[kRingtonePathSetting], storedRing);
    expect(api.settings[kImportedArchivePathsSetting], storedList);
    expect(File(now).existsSync() && File(archive).existsSync(), isTrue,
        reason: 'a kept pick a setting names through a moved container went');
  });

  test('a launch cut short between the seal and the setting finds the sealed '
      'pick', () async {
    android();
    final ring = seed(
      p.join(cache, 'file_picker', '1765000000001', 'bell.mp3'),
    );
    api.settings[kRingtonePathSetting] = ring;
    // The crashed run sealed the file and never rewrote the setting.
    final moved = await PickedCopies.keepStored(ring, ringtone: true);
    expect(moved.failed, isFalse);
    expect(File(ring).existsSync(), isFalse);

    await sweepAtLaunch();
    expect(await settleStoredPicks(), isTrue);
    expect(api.settings[kRingtonePathSetting], moved.path);
    final (tone, _) = await whatTheAppReads();
    expect(tone, moved.path);
    expect(FakeSeal.isSealed(moved.path), isTrue);
  });

  test('only a pick inside a folder the sweep empties moves', () async {
    android();
    final elsewhere = seed(p.join(base.path, 'Music', 'mine.mp3'));
    final gone = p.join(cache, 'file_picker', '1', 'gone.mp3');
    api.settings[kRingtonePathSetting] = elsewhere;
    api.settings[kImportedArchivePathsSetting] = jsonEncode([gone]);
    expect(await keepPicksStoredBeforeThisVersion(), isTrue);
    expect(api.settings[kRingtonePathSetting], elsewhere);
    expect(File(elsewhere).existsSync(), isTrue);
    expect(api.settings[kImportedArchivePathsSetting], jsonEncode([gone]));
    expect(seal.sealed, isEmpty);
  });

  // Review rr3 F1: a failed keep wrote the marker, and the held-back sweep
  // deleted the very file the setting names.
  test('a pick the migration could not keep is never swept, and the next '
      'launch keeps it', () async {
    android();
    final ring = seed(p.join(cache, 'file_picker', '1765000000001', 'bell.mp3'));
    final archive = seed(
      p.join(cache, 'file_picker', '1765000000002', 'chat.hollow-archive'),
    );
    api.settings[kRingtonePathSetting] = ring;
    api.settings[kImportedArchivePathsSetting] = jsonEncode([archive]);
    seal.failSeal = true;

    await sweepAtLaunch();
    expect(await settleStoredPicks(), isTrue);
    expect(api.settings[kRingtonePathSetting], ring);
    expect(File(ring).existsSync() && File(archive).existsSync(), isTrue,
        reason: 'the migration failed to keep a pick and swept it anyway');
    expect(await PickedCopies.storedPicksKept(), isFalse,
        reason: 'marked done after a failure: no launch tries again');

    await sweepAtLaunch();
    expect(File(ring).existsSync(), isTrue, reason: 'the next launch swept it');
    seal.failSeal = false;
    expect(await settleStoredPicks(), isTrue);
    expect(FakeSeal.isSealed(api.settings[kRingtonePathSetting]!), isTrue);
    expect(await PickedCopies.storedPicksKept(), isTrue);
  });

  test('one pick kept and one not: the kept one is rewritten, nothing is '
      'swept', () async {
    android();
    final ring = seed(p.join(cache, 'file_picker', '1765000000001', 'bell.mp3'));
    final archive = seed(
      p.join(cache, 'file_picker', '1765000000002', 'chat.hollow-archive'),
    );
    api.settings[kRingtonePathSetting] = ring;
    api.settings[kImportedArchivePathsSetting] = jsonEncode([archive]);
    final realSeal = AtRest.debugSealFrom!;
    AtRest.debugSealFrom = (src, dest) => src == archive
        ? Future.error(const FileSystemException('I/O error'))
        : realSeal(src, dest);

    await sweepAtLaunch();
    await settleStoredPicks();
    expect(FakeSeal.isSealed(api.settings[kRingtonePathSetting]!), isTrue);
    expect(api.settings[kImportedArchivePathsSetting], jsonEncode([archive]));
    expect(File(archive).existsSync(), isTrue);
    expect(await PickedCopies.storedPicksKept(), isFalse);
  });

  // Review rr3 F4: the archive page read the old list while the migration ran
  // and saved its filtered copy over the migrated one.
  test('an archive list read while the migration runs never overwrites what '
      'the migration wrote', () async {
    android();
    final archive = seed(
      p.join(cache, 'file_picker', '1765000000002', 'chat.hollow-archive'),
    );
    api.settings[kImportedArchivePathsSetting] = jsonEncode([archive]);
    await sweepAtLaunch();

    final gate = Completer<void>();
    api
      ..gate = gate
      ..gateKey = kImportedArchivePathsSetting;
    final c = ProviderContainer();
    final listing = c.read(importedArchivePathsProvider.future);

    expect(await settleStoredPicks(), isTrue);
    final migrated = api.settings[kImportedArchivePathsSetting];
    gate.complete();
    await listing;
    c.dispose();
    expect(api.settings[kImportedArchivePathsSetting], migrated);
    expect(migrated, contains('/kept/'));
  });

  test('the held-back sweep spares what this run picked before it', () async {
    android();
    final old = seed(p.join(cache, 'file_picker', '1765000000001', 'x.png'));
    api.settings[kRingtonePathSetting] = '';
    await sweepAtLaunch();
    final picked = seed(p.join(cache, 'file_picker', '1765000000500', 'a.jpg'));
    final photo = seed(p.join(cache, 'file_picker', '1765000000600', 'b.mp4'));
    FilePicker.platform = _Picker([picked]);
    await PickedCopies.pickFiles();
    PickedCopies.notePicked([photo]);

    await settleStoredPicks();
    expect(File(old).existsSync(), isFalse);
    expect(File(picked).existsSync() && File(photo).existsSync(), isTrue,
        reason: 'the held-back sweep deleted a pick staged in this launch');
    await PickedCopies.sweep();
    expect(File(picked).existsSync(), isFalse, reason: 'a wipe takes all');
  });

  group('the pick of a large send that a kill cut short', () {
    for (final phone in ['Android', 'iPhone']) {
      test('$phone: outlives the launches while its row names it', () async {
        android();
        late String mine, stray;
        if (phone == 'Android') {
          mine = p.join(cache, 'file_picker', '1765000000001', 'film.mov');
          stray = p.join(cache, 'file_picker', '1765000000002', 'x.png');
        } else {
          debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
          PickedCopies.debugIosTemp = Directory(cache)..createSync();
          mine = p.join(cache, 'pick_1_0', 'film.mov');
          stray = p.join(docs, 'picked_images', 'x.png');
        }
        await PickedCopies.markStoredPicksKept();
        seed(mine);
        await PickedCopies.noteLargeSend('m1', mine);
        await PickedCopies.largeSendOver('none');

        // Killed; two launches, the row still there.
        api.sources = [mine];
        for (var launch = 0; launch < 2; launch++) {
          PickedCopies.debugForgetPicked();
          seed(stray);
          await sweepAtLaunch();
          expect(File(mine).existsSync(), isTrue,
              reason: 'swept before Rust could name it');
          await settleStoredPicks();
          expect(File(mine).existsSync(), isTrue);
          expect(File(stray).existsSync(), isFalse,
              reason: 'nothing else is spared');
        }
        // Rust cannot say: nothing is judged.
        api.sources = null;
        seed(stray);
        await sweepAtLaunch();
        await settleStoredPicks();
        expect(File(mine).existsSync() && File(stray).existsSync(), isTrue);
        // Its row went: the pick goes, and launches sweep at once again.
        api.sources = [];
        await sweepAtLaunch();
        await settleStoredPicks();
        expect(File(mine).existsSync() || File(stray).existsSync(), isFalse);
        expect(await PickedCopies.sendsHoldPicks(), isFalse);
        seed(stray);
        await sweepAtLaunch();
        expect(File(stray).existsSync(), isFalse);
      });
    }

    test('failed after the restart it stays for Try again until its chat was '
        'opened and closed', () async {
      android();
      String pick(String name) =>
          seed(p.join(cache, 'file_picker', name, 'film.mov'));
      final (told, now, own) = (pick('1'), pick('2'), pick('3'));
      PickedCopies.restoreLargeSend('r1', path: told, peer: 'ada', failed: true);
      PickedCopies.restoreLargeSend('r2', path: now, peer: 'ada', failed: false);
      await PickedCopies.largeSendFailed('r2', 'ada');
      expect(File(told).existsSync() && File(now).existsSync(), isTrue);
      // A send of this run whose chat is closed is no use to anyone.
      await PickedCopies.noteLargeSend('r3', own);
      await PickedCopies.largeSendFailed('r3', 'ada');
      expect(File(own).existsSync(), isFalse);
      PickedCopies.chatOpened('ada');
      await PickedCopies.chatClosed('ada');
      expect(File(told).existsSync() || File(now).existsSync(), isFalse);
    });

    test('Rust hears where the picks lie before it reads a row', () async {
      android();
      await namePickFolders();
      expect(api.folders, (documents: null, temp: cache));
      debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
      PickedCopies.debugIosTemp = Directory(cache);
      await namePickFolders();
      expect(api.folders, (documents: docs, temp: cache));
      final main = File('lib/main.dart').readAsStringSync();
      final named = main.indexOf('await namePickFolders();');
      expect(named, greaterThan(main.indexOf('await RustLib.init();')));
      expect(named, lessThan(main.indexOf('runApp(')));
    });
  });

  // Review rr3 F5: a relink, a link landing or a restore left kept picks no
  // setting names.
  test('a kept pick no setting names goes at launch, with its key', () async {
    android();
    await PickedCopies.markStoredPicksKept();
    final named = seed(p.join(seal.kept, '1_0', 'bell.mp3'));
    final archive = seed(p.join(seal.kept, 'from_ab', 'chat.hollow-archive'));
    final orphan = seed(p.join(seal.kept, '2_0', 'old.mp3'));
    final orphanArchive = seed(p.join(seal.kept, 'from_cd', 'x.hollow-archive'));
    api.settings[kRingtonePathSetting] = named;
    api.settings[kImportedArchivePathsSetting] = jsonEncode([archive]);

    await settleStoredPicks();
    expect(File(named).existsSync() && File(archive).existsSync(), isTrue);
    expect(File(orphan).existsSync() || File(orphanArchive).existsSync(),
        isFalse);
    expect(seal.removed.toSet(), {orphan, orphanArchive},
        reason: 'a kept pick goes with its key row');
    expect(Directory(p.join(seal.kept, '2_0')).existsSync(), isFalse);

    // An unreadable list judges nothing unnamed.
    api.settings[kImportedArchivePathsSetting] = '{oops';
    await settleStoredPicks();
    expect(File(archive).existsSync(), isTrue);
  });

  test('a launch that finds no identity sweeps from then on', () async {
    android();
    expect(await PickedCopies.storedPicksKept(), isFalse);
    await PickedCopies.markStoredPicksKept();
    expect(await PickedCopies.storedPicksKept(), isTrue);
    final stray = seed(p.join(cache, 'file_picker', '9', 'x.png'));
    await sweepAtLaunch();
    expect(File(stray).existsSync(), isFalse);
  });

  // Review rr4 F3: a pick that can never be sealed held the sweep back on
  // every launch, and copied the whole pick each time.
  test('after three launches that could not keep a pick, its entry goes, the '
      'person is told once, and the sweep takes the plain copy', () async {
    android();
    final ring = seed(p.join(cache, 'file_picker', '1765000000001', 'bell.mp3'));
    final bad = seed(
      p.join(cache, 'file_picker', '1765000000002', 'huge.hollow-archive'),
    );
    final good = seed(
      p.join(cache, 'file_picker', '1765000000003', 'chat.hollow-archive'),
    );
    api.settings[kRingtonePathSetting] = ring;
    api.settings[kImportedArchivePathsSetting] = jsonEncode([bad, good]);
    final realSeal = AtRest.debugSealFrom!;
    AtRest.debugSealFrom = (src, dest) => src == bad || src == ring
        ? Future.error(const FileSystemException('No space left on device'))
        : realSeal(src, dest);

    for (var launch = 1; launch < kStoredPickTries; launch++) {
      await sweepAtLaunch();
      expect(await settleStoredPicks(), isTrue);
      expect(await PickedCopies.storedPicksKept(), isFalse, reason: '$launch');
      expect(File(bad).existsSync() && File(ring).existsSync(), isTrue);
      expect(takeStoredPicksNotice(), isNull, reason: 'told before giving up');
    }
    await sweepAtLaunch();
    expect(await settleStoredPicks(), isTrue);
    expect(await PickedCopies.storedPicksKept(), isTrue,
        reason: 'a pick that never seals holds the sweep back for good');
    expect(api.settings[kRingtonePathSetting], '');
    final list = (jsonDecode(api.settings[kImportedArchivePathsSetting]!)
            as List)
        .cast<String>();
    expect(list, hasLength(1));
    expect(FakeSeal.isSealed(list.single), isTrue, reason: 'the good one stays');
    expect(File(bad).existsSync() || File(ring).existsSync(), isFalse,
        reason: 'the plain copy outside the root was spared');
    final notice = takeStoredPicksNotice();
    expect(notice, allOf(contains('ringtone'), contains('huge.hollow-archive')));
    expect(notice, isNot(contains('\u2014')));
    expect(takeStoredPicksNotice(), isNull, reason: 'told more than once');
    expect(
        Directory(support)
            .listSync()
            .map((e) => p.basename(e.path))
            .where((n) => n.contains('failed')),
        isEmpty,
        reason: 'the failed-launch count outlived the marker');
  });

  test('a launch that keeps the pick on its second try starts the count over',
      () async {
    android();
    final ring = seed(p.join(cache, 'file_picker', '1765000000001', 'bell.mp3'));
    api.settings[kRingtonePathSetting] = ring;
    seal.failSeal = true;
    await settleStoredPicks();
    seal.failSeal = false;
    await settleStoredPicks();
    expect(FakeSeal.isSealed(api.settings[kRingtonePathSetting]!), isTrue);
    expect(await PickedCopies.noteFailedSettle(), 1,
        reason: 'a count from before the marker carried over');
  });

  // Review rr4 F1: the migration saved what it read before the seal, over a
  // ringtone the person picked meanwhile.
  test('a ringtone picked while the first launch seals the old one stays',
      () async {
    android();
    final ring = seed(p.join(cache, 'file_picker', '1765000000001', 'bell.mp3'));
    api.settings[kRingtonePathSetting] = ring;
    final inner = AtRest.debugSealFrom!;
    final slow = Completer<void>();
    var sealing = false;
    AtRest.debugSealFrom = (src, dest) async {
      if (src == ring) {
        sealing = true;
        await slow.future;
      }
      return inner(src, dest);
    };
    final settle = settleStoredPicks();
    while (!sealing) {
      await Future<void>.delayed(Duration.zero);
    }
    final pick = seed(p.join(cache, 'file_picker', '1766000000001', 'new.mp3'));
    final kept = await PickedCopies.keepRingtone(
        PlatformFile(path: pick, name: 'new.mp3', size: 2));
    final c = ProviderContainer();
    await c.read(ringtonePathProvider.notifier).setPath(kept);
    c.dispose();
    slow.complete();
    await settle;
    expect(api.settings[kRingtonePathSetting], kept,
        reason: 'the migration wrote the old ringtone over the new one');
    expect(File(kept!).existsSync(), isTrue);
  });

  test('a pick kept while the launch settles survives its sweep before any '
      'setting names it', () async {
    android();
    final old = seed(
        p.join(cache, 'file_picker', '1765000000002', 'old.hollow-archive'));
    api.settings[kImportedArchivePathsSetting] = jsonEncode([old]);
    final inner = AtRest.debugSealFrom!;
    final slow = Completer<void>();
    var sealing = false;
    AtRest.debugSealFrom = (src, dest) async {
      if (src == old) {
        sealing = true;
        await slow.future;
      }
      return inner(src, dest);
    };
    final settle = settleStoredPicks();
    while (!sealing) {
      await Future<void>.delayed(Duration.zero);
    }
    final pick = seed(
        p.join(cache, 'file_picker', '1766000000001', 'new.hollow-archive'));
    final kept = await PickedCopies.keep(pick);
    slow.complete();
    await settle;
    expect(File(kept).existsSync(), isTrue,
        reason: 'the sweep took a pick before its import could name it');
  });

  test('the archive list adds to and removes from what is stored, never a '
      'list read before the launch rewrote it', () async {
    android();
    await PickedCopies.markStoredPicksKept();
    final a = seed(p.join(seal.kept, 'from_aa', 'a.hollow-archive'));
    final b = seed(p.join(seal.kept, '1_0', 'b.hollow-archive'));
    final c0 = seed(p.join(seal.kept, '2_0', 'c.hollow-archive'));
    api.settings[kImportedArchivePathsSetting] = jsonEncode([a]);
    final c = ProviderContainer();
    addTearDown(c.dispose);
    expect(await c.read(importedArchivePathsProvider.future), [a]);
    // Written behind the notifier's back, as the launch's migration does.
    api.settings[kImportedArchivePathsSetting] = jsonEncode([a, b]);
    await c.read(importedArchivePathsProvider.notifier).addPath(c0);
    expect(jsonDecode(api.settings[kImportedArchivePathsSetting]!), [a, b, c0]);
    expect(c.read(importedArchivePathsProvider).value, [a, b, c0]);
    api.settings[kImportedArchivePathsSetting] = jsonEncode([b, c0]);
    await c.read(importedArchivePathsProvider.notifier).removePath(c0);
    expect(jsonDecode(api.settings[kImportedArchivePathsSetting]!), [b]);
  });

  // Review rr4 F4: the loopback server plays only the ringtone's own folder.
  test('a ringtone is kept in its own folder, which the sweep reads too',
      () async {
    android();
    final ring = seed(p.join(cache, 'file_picker', '1765000000001', 'bell.mp3'));
    api.settings[kRingtonePathSetting] = ring;
    await settleStoredPicks();
    final tone = api.settings[kRingtonePathSetting]!;
    expect(p.isWithin(p.join(seal.kept, 'ringtone'), tone), isTrue, reason: tone);
    final orphan = seed(p.join(seal.kept, 'ringtone', '9_0', 'old.mp3'));
    await settleStoredPicks();
    expect(File(tone).existsSync(), isTrue);
    expect(File(orphan).existsSync(), isFalse,
        reason: 'an unnamed kept ringtone outlived the launch');
    final pick = seed(p.join(cache, 'file_picker', '1766000000001', 'new.mp3'));
    final kept = await PickedCopies.keepRingtone(
        PlatformFile(path: pick, name: 'new.mp3', size: 2));
    expect(p.isWithin(p.join(seal.kept, 'ringtone'), kept!), isTrue);
    await PickedCopies.forget([kept]);
    expect(Directory(p.dirname(kept)).existsSync(), isFalse,
        reason: 'a forgotten ringtone left its folder');
  });

  // Review rr4 F6: nothing capped a ringtone, which a player may read whole.
  test('a ringtone over the cap is refused and its copy forgotten', () async {
    android();
    final pick = seed(p.join(cache, 'file_picker', '1766000000001', 'mix.flac'));
    RandomAccessFile big = File(pick).openSync(mode: FileMode.append);
    big.setPositionSync(PickedCopies.ringtoneMaxBytes);
    big.writeByteSync(1);
    big.closeSync();
    final kept = await PickedCopies.keepRingtone(
        PlatformFile(path: pick, name: 'mix.flac', size: 2));
    expect(kept, isNull);
    expect(File(pick).existsSync(), isFalse, reason: 'the refused copy stayed');
    expect(seal.sealed, isEmpty);
    final small = seed(p.join(cache, 'file_picker', '1766000000002', 'a.mp3'));
    expect(
        await PickedCopies.keepRingtone(
            PlatformFile(path: small, name: 'a.mp3', size: 2)),
        isNotNull);
  });

  group('archive viewer copies', () {
    archive_api.ArchiveData data(String? dir) => archive_api.ArchiveData(
      archiveType: 'dm',
      exporterPeerId: 'x',
      exportTimestamp: 0,
      fileMode: 'full',
      channels: const [],
      participants: const [],
      messages: const [],
      edits: const [],
      deletions: const [],
      reactionRemovals: const [],
      pubkeys: const [],
      files: const [],
      verification: const archive_api.ArchiveVerifyResult(
        archiveType: 'dm',
        exporterPeerId: 'x',
        exportTimestamp: 0,
        messageCount: 0,
        archiveSignatureValid: true,
        messagesWithValidSig: 0,
        messagesWithInvalidSig: 0,
        messagesWithoutSig: 0,
        participantIds: [],
        channels: [],
      ),
      filesDir: dir,
    );

    test('closing the viewer deletes the copies its load made', () async {
      api.load = () async => data('/root/temp/archive_view_1');
      final c = ProviderContainer();
      final sub = c.listen(
        importedArchiveDataProvider('/a.hollow-archive'),
        (_, _) {},
      );
      await c.read(importedArchiveDataProvider('/a.hollow-archive').future);
      expect(api.closed, isEmpty);
      sub.close();
      await pumpEventQueue();
      expect(api.closed, ['/root/temp/archive_view_1']);
      c.dispose();
    });

    test(
      'a viewer closed while its archive loaded deletes the copies at once',
      () async {
        final loaded = Completer<archive_api.ArchiveData>();
        api.load = () => loaded.future;
        final c = ProviderContainer();
        final sub = c.listen(
          importedArchiveDataProvider('/b.hollow-archive'),
          (_, _) {},
        );
        await pumpEventQueue();
        sub.close();
        await pumpEventQueue();
        loaded.complete(data('/root/temp/archive_view_2'));
        await pumpEventQueue();
        expect(api.closed, ['/root/temp/archive_view_2']);
        c.dispose();
      },
    );
  });
}

class _Picker extends FilePicker {
  _Picker(this.files);
  final List<String> files;

  @override
  Future<FilePickerResult?> pickFiles({
    String? dialogTitle,
    String? initialDirectory,
    FileType type = FileType.any,
    List<String>? allowedExtensions,
    Function(FilePickerStatus)? onFileLoading,
    bool allowCompression = false,
    int compressionQuality = 0,
    bool allowMultiple = false,
    bool withData = false,
    bool withReadStream = false,
    bool lockParentWindow = false,
    bool readSequential = false,
  }) async =>
      FilePickerResult([
        for (final f in files)
          PlatformFile(path: f, name: p.basename(f), size: 2),
      ]);
}
