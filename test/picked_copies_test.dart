import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/core/services/attachment_export.dart';
import 'package:hollow/src/core/services/destroy_flow.dart';
import 'package:hollow/src/core/services/picked_copies.dart';
import 'package:path/path.dart' as p;

import 'helpers/fake_seal.dart';

/// file_picker copies every phone pick in plain outside the at-rest store and
/// never deletes it: iOS `Documents/picked_images` (in device backups, missed
/// by the wipe), Android `<cache>/file_picker/<ms>/`.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late Directory docs;
  late Directory cache;
  late Directory iosTemp;
  late FakeSeal seal;

  setUp(() {
    final base = Directory.systemTemp.createTempSync('picked_copies');
    docs = Directory('${base.path}/Documents')..createSync();
    cache = Directory('${base.path}/cache')..createSync();
    iosTemp = Directory('${base.path}/tmp')..createSync();
    PickedCopies.debugIosTemp = iosTemp;
    PickedCopies.debugForgetPicked();
    seal = FakeSeal('${docs.path}/hollow');
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            const MethodChannel('plugins.flutter.io/path_provider'),
            (call) async => switch (call.method) {
                  'getApplicationDocumentsDirectory' => docs.path,
                  'getTemporaryDirectory' => cache.path,
                  'getApplicationSupportDirectory' => '${docs.parent.path}/support',
                  _ => null,
                });
  });
  tearDown(() {
    debugDefaultTargetPlatformOverride = null;
    PickedCopies.debugIosTemp = null;
    seal.dispose();
    docs.parent.deleteSync(recursive: true);
  });

  File write(String path) =>
      File(path)..createSync(recursive: true)..writeAsBytesSync([1, 2, 3]);

  test('iOS: the launch sweep empties picked_images and keeps the folder',
      () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final a = write('${docs.path}/picked_images/image_A_1.jpg');
    final b = write('${docs.path}/picked_images/image_B_2.mov');
    final mine = write('${docs.path}/hollow/keep.db');
    await PickedCopies.sweep();
    expect(a.existsSync() || b.existsSync(), isFalse);
    expect(Directory('${docs.path}/picked_images').existsSync(), isTrue,
        reason: 'the folder keeps its no-backup mark');
    expect(mine.existsSync(), isTrue);
  });

  test('Android: the launch sweep empties the picker cache only', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    final a = write('${cache.path}/file_picker/1766/holiday.mp4');
    final other = write('${cache.path}/hollow_vthumb_1/p.webp');
    await PickedCopies.sweep();
    expect(a.existsSync(), isFalse);
    expect(Directory('${cache.path}/file_picker/1766').existsSync(), isFalse);
    expect(other.existsSync(), isTrue);
  });

  test('a desktop sweep and forget touch nothing', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.macOS;
    final a = write('${docs.path}/picked_images/image_A_1.jpg');
    final own = write('${docs.path}/Pictures/mine.jpg');
    await PickedCopies.sweep();
    await PickedCopies.forget([a.path, own.path]);
    expect(a.existsSync() && own.existsSync(), isTrue,
        reason: 'a desktop pick is the person\'s own file');
  });

  test('iOS: forget deletes only picker copies', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final library = write('${docs.path}/picked_images/image_A_1.jpg');
    final files = write('${iosTemp.path}/report.pdf');
    final own = write('${docs.path}/hollow/files/f1');
    final climb = write('${docs.path}/secret.txt');
    await PickedCopies.forget([
      library.path,
      files.path,
      own.path,
      '${docs.path}/picked_images/../secret.txt',
    ]);
    expect(library.existsSync(), isFalse);
    expect(files.existsSync(), isFalse, reason: 'a Files pick lands in tmp');
    expect(own.existsSync(), isTrue);
    expect(climb.existsSync(), isTrue, reason: '.. never climbs out');
  });

  test('Android: forget takes the pick\'s own folder with it', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    final a = write('${cache.path}/file_picker/1766/a.jpg');
    final b = write('${cache.path}/file_picker/1766/b.jpg');
    await PickedCopies.forget([a.path]);
    expect(a.existsSync(), isFalse);
    expect(b.existsSync(), isTrue);
    await PickedCopies.forget([b.path]);
    expect(Directory('${cache.path}/file_picker/1766').existsSync(), isFalse);
    expect(Directory('${cache.path}/file_picker').existsSync(), isTrue);
  });

  test('a launch that finds no identity takes a gone identity\'s picks',
      () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final a = write('${docs.path}/picked_images/image_A_1.jpg');
    expect(await PickedCopies.storedPicksKept(), isFalse);
    await clearTracesOfAGoneIdentity();
    expect(a.existsSync(), isFalse,
        reason: 'a wipe the push extension ran never reached it');
    expect(await PickedCopies.storedPicksKept(), isTrue,
        reason: 'no setting names a pick: every launch sweeps from now on');
  });

  test('every launch and every wipe sweeps the picker copies', () {
    final main = File('lib/main.dart').readAsStringSync();
    final sweep = main.indexOf('await sweepAtLaunch();');
    expect(sweep, greaterThan(-1), reason: 'awaited, before anything picks');
    final launch = File('lib/src/core/services/stored_picks.dart')
        .readAsStringSync()
        .split('Future<bool> keepPicksStoredBeforeThisVersion()');
    for (final part in launch) {
      final picks = part.indexOf('await PickedCopies.sweep(');
      expect(picks, greaterThan(-1));
      expect(part.indexOf('await sweepStaleSaveStages();', picks),
          greaterThan(picks));
    }
    // The held-back sweep runs once the database is open, before the shell
    // opens on it (review rr3 F4): nothing reads the ringtone or the archives
    // first.
    final shellSource =
        File('lib/src/ui/shell/hollow_shell.dart').readAsStringSync();
    final bootstrap = shellSource.indexOf('Future<void> _bootstrap()');
    final load = shellSource.indexOf(
        'await ref.read(identityProvider.notifier).load();', bootstrap);
    final settle = shellSource.indexOf('await _settleStoredPicks();', load);
    expect(settle, greaterThan(load));
    expect(settle,
        lessThan(shellSource.indexOf('await _afterIdentity(', bootstrap)));
    // Review rr4 F1: every launch, an update's first included, opens the shell
    // only once the picks are settled. One opened before that is only on a way
    // out that never loads (the identity unreadable, the unlock given up).
    final body = shellSource.substring(
        bootstrap, shellSource.indexOf('\n  }\n', bootstrap));
    var open = body.indexOf('_openShell();');
    var opensBefore = 0;
    while (open >= 0 && bootstrap + open < settle) {
      final next = body.substring(open + '_openShell();'.length).trimLeft();
      expect(next.startsWith('rethrow;') || next.startsWith('return;'), isTrue,
          reason: 'the shell opens before the picks settle: '
              '${body.substring(open, open + 60)}');
      opensBefore++;
      open = body.indexOf('_openShell();', open + 1);
    }
    expect(open, greaterThan(-1), reason: 'the launch never opens the shell');
    expect(bootstrap + open, greaterThan(settle));
    expect(opensBefore, lessThanOrEqualTo(2));
    expect(shellSource, contains('await settleStoredPicks()'));
    expect(shellSource, isNot(contains('keepPicksStoredBeforeThisVersion')));
    expect(sweep, lessThan(main.indexOf('await RustLib.init();')));
    expect(sweep, greaterThan(main.indexOf('IosLaunchGate.waitUntilOnScreen()')),
        reason: 'nothing runs before the iOS launch gate');
    final destroy =
        File('lib/src/core/services/destroy_flow.dart').readAsStringSync();
    final empty = destroy.substring(
        destroy.indexOf('Future<void> _emptyAppTempDirs() async {'));
    expect(empty.substring(0, empty.indexOf('\n}')),
        contains('await PickedCopies.sweep();'));
    for (final caller in [
      'Future<void> clearLocalSecretsAfterDestroy() async {',
      'Future<void> clearTracesOfAGoneIdentity() async {',
    ]) {
      final body = destroy.substring(destroy.indexOf(caller));
      expect(body.substring(0, body.indexOf('\n}')),
          contains('await _emptyAppTempDirs();'),
          reason: caller);
    }
    final shell = File('lib/src/ui/shell/hollow_shell.dart').readAsStringSync();
    expect(shell, contains('await clearTracesOfAGoneIdentity();'),
        reason: 'done before Welcome can pick into the folders it empties');
    final app = File('ios/Runner/AppDelegate.swift').readAsStringSync();
    expect(app, contains('appendingPathComponent("picked_images"'),
        reason: 'library picks stay out of device backups');
  });

  // Review R2-1: a Files pick no code forgot (an imported archive, a backup
  // to restore, a template) stayed in tmp across every launch.
  test('iOS: the launch sweep empties the whole temp folder', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final loose = write('${iosTemp.path}/backup.hollow');
    final inFolder = write('${iosTemp.path}/pick_1_0/club.hollow-archive');
    final unpacked = write('${iosTemp.path}/hollow-archive-2026/photo.png');
    final stage = write('${cache.path}/.save_1/x.png');
    final kept = write('${seal.kept}/1_0/ring.mp3');
    await PickedCopies.sweep();
    expect(iosTemp.listSync(), isEmpty,
        reason: '${[loose, inFolder, unpacked].map((f) => f.path)}');
    expect(iosTemp.existsSync(), isTrue);
    expect(stage.existsSync() && kept.existsSync(), isTrue,
        reason: 'the stages have their own sweep; kept picks stay');
  });

  test('iOS: each Files pick moves into a folder of its own', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final library = write('${docs.path}/picked_images/image_A_1.jpg');
    final files = write('${iosTemp.path}/report.pdf');
    final elsewhere = write('${docs.path}/Inbox/open.pdf');
    FilePicker.platform = _Picker([library, files, elsewhere]);
    final picked = (await PickedCopies.pickFiles(allowMultiple: true))!.files;
    expect(picked[0].path, library.path, reason: 'library picks are unique');
    expect(p.dirname(p.dirname(picked[1].path!)), p.normalize(iosTemp.path));
    expect(p.basename(picked[1].path!), 'report.pdf');
    expect(picked[1].name, 'report.pdf');
    expect(File(picked[1].path!).existsSync() && !files.existsSync(), isTrue);
    expect(picked[2].path, elsewhere.path);
  });

  test('Android and desktop picks keep their paths', () async {
    for (final platform in [TargetPlatform.android, TargetPlatform.macOS]) {
      debugDefaultTargetPlatformOverride = platform;
      final f = write('${cache.path}/file_picker/1766/a.jpg');
      FilePicker.platform = _Picker([f]);
      expect((await PickedCopies.pickFiles())!.files.single.path, f.path);
    }
  });

  // A ringtone or an imported archive is used again after a relaunch.
  test('a kept pick outlives the launch sweep until it is forgotten', () async {
    for (final (platform, pick) in [
      (TargetPlatform.iOS, () => write('${iosTemp.path}/pick_9_0/ring.mp3')),
      (TargetPlatform.android,
          () => write('${cache.path}/file_picker/1766/ring.mp3')),
    ]) {
      debugDefaultTargetPlatformOverride = platform;
      final picked = pick();
      final kept = await PickedCopies.keep(picked.path);
      expect(p.isWithin(seal.kept, kept), isTrue, reason: platform.name);
      expect(picked.existsSync(), isFalse);
      expect(picked.parent.existsSync(), isFalse,
          reason: 'the pick\'s own folder goes with it');
      await PickedCopies.sweep();
      await clearNothingElse();
      expect(FakeSeal.isSealed(kept), isTrue, reason: platform.name);
      expect(await AtRest.read(kept), [1, 2, 3], reason: platform.name);
      await PickedCopies.forget([kept]);
      expect(File(kept).existsSync(), isFalse);
      expect(seal.removed.last, kept, reason: 'with its key row');
      expect(Directory(seal.kept).listSync(), isEmpty);
    }
  });

  test('keep leaves anything but a picker copy where it is', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final own = write('${docs.path}/hollow/files/f1');
    expect(await PickedCopies.keep(own.path), own.path);
    expect(own.existsSync(), isTrue);
    debugDefaultTargetPlatformOverride = TargetPlatform.macOS;
    final desktop = write('${docs.path}/Music/ring.mp3');
    expect(await PickedCopies.keep(desktop.path), desktop.path);
    await PickedCopies.forget([desktop.path]);
    expect(desktop.existsSync(), isTrue, reason: 'the person\'s own file');
  });

  // Review rr3 F2/F3: in the data root, every wipe takes a kept pick (the
  // push extension's and the background fetch's too, `api::wipe`), and it
  // moves with the identity.
  test('a kept pick lies in the data root', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final kept =
        await PickedCopies.keep(write('${iosTemp.path}/pick_1_0/a.mp3').path);
    expect(p.isWithin(hollowDataDir, kept), isTrue, reason: kept);
  });

  // Review rr3 F6: the picker and Dart may name one folder by two paths (an
  // iPhone's /var and /private/var); a pick is judged by where it really is.
  test('a pick named through a link to its folder is still a pick', () async {
    final real = Directory('${docs.parent.path}/private/var')
      ..createSync(recursive: true);
    final link = Link('${docs.parent.path}/var')..createSync(real.path);
    for (final (platform, pickerTemp, dartTemp) in [
      (TargetPlatform.iOS, '${real.path}/tmp', '${link.path}/tmp'),
      (TargetPlatform.iOS, '${link.path}/tmp', '${real.path}/tmp'),
    ]) {
      debugDefaultTargetPlatformOverride = platform;
      Directory(pickerTemp).createSync(recursive: true);
      PickedCopies.debugIosTemp = Directory(dartTemp);
      final ring = write('$pickerTemp/pick_1_0/ring.mp3');
      final kept = await PickedCopies.keep(ring.path);
      expect(p.isWithin(seal.kept, kept), isTrue,
          reason: 'not kept, so the next launch sweeps the ringtone');
      final file = write('$pickerTemp/report.pdf');
      FilePicker.platform = _Picker([file]);
      final moved = (await PickedCopies.pickFiles())!.files.single.path!;
      expect(moved, isNot(file.path), reason: 'not moved into its own folder');
      await PickedCopies.forget([moved]);
      expect(File(moved).existsSync(), isFalse, reason: 'forget missed it');
      final stored = write('$pickerTemp/pick_2_0/old.hollow-archive');
      final again = await PickedCopies.keepStored(stored.path);
      expect(p.isWithin(seal.kept, again.path), isTrue);
    }
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final loose = write('${real.path}/docs/x.hollow-archive');
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            const MethodChannel('plugins.flutter.io/path_provider'),
            (call) async => switch (call.method) {
                  'getTemporaryDirectory' => '${link.path}/docs',
                  _ => docs.path,
                });
    expect(await takenByStaleSweep(loose.path), isTrue);
  });

  test('every file pick goes through PickedCopies and is forgotten or kept',
      () {
    final allowed = {
      'lib/src/core/services/picked_copies.dart',
    };
    // A path handed on: its caller forgets the copy; the stream overlay is a
    // desktop feature that keeps its draft's paths for the session.
    const handsOn = {
      'lib/src/core/services/image_pick.dart',
      'lib/src/ui/settings/stream_overlay/overlay_look_editor.dart',
    };
    final users = <String>[];
    for (final f in Directory('lib').listSync(recursive: true)) {
      if (f is! File || !f.path.endsWith('.dart')) continue;
      if (f.path.contains('lib/src/rust/')) continue;
      final src = f.readAsStringSync().replaceAll('\r\n', '\n');
      final path = p.posix.joinAll(p.split(f.path));
      if (RegExp(r'FilePicker\s*\.\s*platform\s*\.\s*pickFiles')
          .hasMatch(src)) {
        expect(allowed, contains(path),
            reason: '$path picks around PickedCopies.pickFiles');
      }
      if ((src.contains('PickedCopies.pickFiles(') ||
              src.contains('PickedCopies.pickImport(')) &&
          !handsOn.contains(path)) {
        users.add(path);
        expect(
            RegExp(r'PickedCopies\.(forget|forgetPick|keep)\(|forgetPickedCopies\(')
                .hasMatch(src),
            isTrue,
            reason: '$path never forgets its pick');
      }
    }
    expect(users.length, greaterThan(15));
    expect(File('lib/src/ui/chat/emoji_picker.dart').readAsStringSync(),
        contains('PickedCopies.forget([path])'),
        reason: 'pickImagePath\'s caller');
  });
}

/// Nothing else at launch may reach a kept pick.
Future<void> clearNothingElse() => sweepStaleSaveStages();

class _Picker extends FilePicker {
  _Picker(this.files);
  final List<File> files;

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
          PlatformFile(path: f.path, name: p.basename(f.path), size: 3),
      ]);
}
