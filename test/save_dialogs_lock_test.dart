import 'dart:async';
import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart' show AppLifecycleState;
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/app_lock_provider.dart';
import 'package:hollow/src/core/services/attachment_export.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/ui/dialogs/export_to_file.dart';
import 'package:path/path.dart' as p;

import 'helpers/test_app.dart';

/// Exports and backups follow the attachment rule (HOL-SEC-297): nothing is
/// written, decrypted or opened while the App Lock covers the app, and on iOS
/// nothing is left in Documents, where the picker's own Save wrote each copy
/// first and never deleted it.
class _Api implements RustLibApi {
  @override
  String crateApiStorageSafeSaveName({required String raw}) => raw;

  @override
  Future<BigInt> crateApiAtRestExportAtRest({
    required String srcPath,
    required String destPath,
  }) async {
    await File(srcPath).copy(destPath);
    return BigInt.one;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Picker extends FilePicker {
  var opened = 0;

  @override
  Future<String?> saveFile({
    String? dialogTitle,
    String? fileName,
    String? initialDirectory,
    FileType type = FileType.any,
    List<String>? allowedExtensions,
    Uint8List? bytes,
    bool lockParentWindow = false,
  }) async {
    opened++;
    return '/home/me/$fileName';
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late Directory temp;
  late Directory docs;
  late _Picker picker;
  final calls = <MethodCall>[];

  setUpAll(() => RustLib.initMock(api: _Api()));
  setUp(() {
    calls.clear();
    picker = _Picker();
    FilePicker.platform = picker;
    temp = Directory.systemTemp.createTempSync('save_dialogs');
    docs = Directory.systemTemp.createTempSync('save_dialogs_docs');
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(
        const MethodChannel('plugins.flutter.io/path_provider'),
        (call) async => call.method == 'getApplicationDocumentsDirectory'
            ? docs.path
            : temp.path);
    messenger.setMockMethodCallHandler(const MethodChannel('hollow/save_sheet'),
        (call) async {
      calls.add(call);
      return call.method == 'save' ? '/private/var/Files/x' : null;
    });
    TestWidgetsFlutterBinding.instance
        .handleAppLifecycleStateChanged(AppLifecycleState.resumed);
  });
  tearDown(() {
    debugDefaultTargetPlatformOverride = null;
    temp.deleteSync(recursive: true);
    docs.deleteSync(recursive: true);
  });

  Future<int?> export(ProviderContainer c, List<String> written) =>
      exportToFile(
        container: c,
        fileName: 'club.hollow-archive',
        extension: 'hollow-archive',
        pickerTitle: 'Save archive',
        write: (path) async {
          written.add(path);
          File(path).writeAsStringSync('every message of the server');
          return BigInt.from(27);
        },
      );

  for (final platform in [
    TargetPlatform.macOS,
    TargetPlatform.android,
    TargetPlatform.iOS,
  ]) {
    test('${platform.name}: an export under the lock writes and opens nothing',
        () async {
      debugDefaultTargetPlatformOverride = platform;
      final c = ProviderContainer(overrides: hollowTestOverrides());
      c.read(appLockedProvider.notifier).setLocked(true);
      final written = <String>[];
      expect(await export(c, written), isNull);
      expect(written, isEmpty, reason: 'the archive was written while locked');
      expect(picker.opened, 0);
      expect(calls, isEmpty);
      c.dispose();
    });
  }

  test('iOS: an export goes through our sheet and leaves no copy', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final c = ProviderContainer(overrides: hollowTestOverrides());
    final written = <String>[];
    expect(await export(c, written), 27);
    expect(picker.opened, 0, reason: 'the picker writes Documents/<name> first');
    expect([for (final call in calls) call.method], ['save']);
    expect(temp.listSync(), isEmpty, reason: 'the temp and the stage go');
    c.dispose();
  });

  test('iOS: the sweep takes what the picker\'s Save left in Documents',
      () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final left = [
      for (final name in [
        'hollow-backup.hollow',
        'hollow_diagnostics.txt',
        'club.hollow-archive',
        'holiday.mp4',
      ])
        File('${docs.path}/$name')..writeAsStringSync('x'),
    ];
    final data = Directory('${docs.path}/hollow')..createSync();
    final picks = Directory('${docs.path}/picked_images')..createSync();
    await sweepStaleSaveStages();
    for (final f in left) {
      expect(f.existsSync(), isFalse, reason: f.path);
    }
    expect(data.existsSync() && picks.existsSync(), isTrue,
        reason: 'folders are not the picker\'s copies');
  });

  test('Android: the sweep never touches loose files', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    final f = File('${docs.path}/notes.txt')..writeAsStringSync('x');
    await sweepStaleSaveStages();
    expect(f.existsSync(), isTrue);
  });

  test('backup and sticker exports ask the lock before they write', () {
    final backup =
        File('lib/src/ui/settings/backup_section.dart').readAsStringSync();
    final lock = backup.indexOf('await coveredByLock(container)');
    expect(lock, greaterThan(-1));
    expect(lock, lessThan(backup.indexOf('storage_api.exportBackup(', lock)));
    final sticker =
        File('lib/src/ui/chat/sticker_pack_actions.dart').readAsStringSync();
    final save = sticker.substring(
        sticker.indexOf('Future<void> saveStickerPackToFile('),
        sticker.indexOf('Future<String?> addStickerPackFromFile('));
    expect(save, contains('saveExportFromPhone(container, fileName,'));
    expect(save, isNot(contains('getTemporaryDirectory')),
        reason: 'a loose temp export outlives a kill');
    final destroy =
        File('lib/src/core/services/destroy_flow.dart').readAsStringSync();
    expect(destroy, contains('await sweepStaleSaveStages();'),
        reason: 'a wipe takes what the picker left in Documents too');
  });

  // Review R2-2: the export Rust wrote sat beside the stage, not in it, so a
  // kill while the sheet was open left it for good.
  for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
    test('${platform.name}: an export is written inside a Save stage',
        () async {
      debugDefaultTargetPlatformOverride = platform;
      final c = ProviderContainer(overrides: hollowTestOverrides());
      final written = <String>[];
      final saving = export(c, written);
      await saving;
      expect(written, hasLength(1));
      expect(p.basename(p.dirname(written.single)), matches(r'^\.save_\d+$'));
      expect(p.dirname(p.dirname(written.single)), temp.path);
      expect(temp.listSync(), isEmpty, reason: 'the stage goes after');
      c.dispose();
    });
  }

  test('a kill mid-export leaves nothing the launch sweep misses', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final c = ProviderContainer(overrides: hollowTestOverrides());
    final sheet = Completer<String?>();
    final open = Completer<void>();
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(const MethodChannel('hollow/save_sheet'),
            (call) async {
      if (call.method != 'save') return null;
      open.complete();
      return sheet.future;
    });
    final written = <String>[];
    unawaited(export(c, written));
    await open.future;
    expect(File(written.single).existsSync(), isTrue);
    // The sheet is open; the app dies here. The next launch:
    await sweepStaleSaveStagesAfterKill();
    expect(temp.listSync(), isEmpty, reason: 'plaintext left: ${temp.listSync()}');
    sheet.complete(null);
    c.dispose();
  });

  test('a stage in use survives another Save\'s sweep', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final c = ProviderContainer(overrides: hollowTestOverrides());
    final sheet = Completer<String?>();
    final open = Completer<void>();
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(const MethodChannel('hollow/save_sheet'),
            (call) async {
      if (call.method != 'save') return null;
      open.complete();
      return sheet.future;
    });
    final written = <String>[];
    unawaited(export(c, written));
    await open.future;
    await sweepStaleSaveStages();
    expect(File(written.single).existsSync(), isTrue,
        reason: 'a second Save swept the first one\'s open stage');
    sheet.complete(null);
    await pumpEventQueue();
    c.dispose();
  });

  test('saveExportFromPhone under the lock writes nothing', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final c = ProviderContainer(overrides: hollowTestOverrides());
    c.read(appLockedProvider.notifier).setLocked(true);
    var wrote = false;
    expect(
        await saveExportFromPhone(c, 'pack.hollow-pack', (_) async => wrote = true),
        isNull);
    expect(wrote, isFalse);
    expect(temp.listSync(), isEmpty);
    c.dispose();
  });

  // The launch deletes every loose file in iOS Documents, which holds only
  // what file_picker's own Save left there: nothing of Hollow's may live there
  // loose, or the next launch deletes it.
  test('Hollow keeps no loose file in iOS Documents', () {
    const dart = {
      'lib/src/core/hollow_data_dir.dart',
      'lib/src/core/services/push_notification_service.dart',
      'lib/src/core/services/picked_copies.dart',
      'lib/src/core/services/attachment_export.dart',
    };
    final found = <String>{};
    for (final f in Directory('lib').listSync(recursive: true)) {
      if (f is! File || !f.path.endsWith('.dart')) continue;
      final src = f.readAsStringSync();
      if (src.contains('getApplicationDocumentsDirectory')) {
        found.add(p.posix.joinAll(p.split(f.path)));
      }
    }
    expect(found, dart, reason: 'a new Documents user must keep to a folder');
    final root = File('lib/src/core/hollow_data_dir.dart').readAsStringSync();
    expect(root, contains(r"'${appDir.path}${Platform.pathSeparator}hollow'"));
    final push =
        File('lib/src/core/services/push_notification_service.dart')
            .readAsStringSync();
    expect(push, contains(r"return '${dir.path}/hollow';"));
    final picks =
        File('lib/src/core/services/picked_copies.dart').readAsStringSync();
    expect(picks, contains("p.join(docs.path, 'picked_images')"));
    for (final dir in ['ios/Runner', 'ios/NotificationService']) {
      for (final f in Directory(dir).listSync(recursive: true)) {
        if (f is! File || !f.path.endsWith('.swift')) continue;
        final src = f.readAsStringSync();
        final uses = RegExp(r'\.documentDirectory|NSDocumentDirectory')
            .allMatches(src)
            .length;
        expect(uses, f.path.endsWith('ios/Runner/AppDelegate.swift') ? 1 : 0,
            reason: '${f.path}: AppDelegate only marks folders out of backups');
      }
    }
  });

}

/// What the next launch runs over the temp folder once the app was killed:
/// this run's stages are no longer in use.
Future<void> sweepStaleSaveStagesAfterKill() async {
  debugForgetLiveStages();
  await sweepStaleSaveStages();
}
