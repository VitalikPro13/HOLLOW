// The files this device keeps for its servers stay out of a backup or a link
// past Rust's bound. The dialog says so before the button is pressed, and what
// is asked of Rust matches what it says.
import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/device_link_sync_provider.dart';
import 'package:hollow/src/core/providers/storage_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/dialogs/device_link_dialog.dart';
import 'package:hollow/src/ui/settings/backup_section.dart';

import '../helpers/test_app.dart';

const _mb = 1024 * 1024;

class _Api implements RustLibApi {
  bool? backupTookVault;

  @override
  String crateApiStorageSafeSaveName({required String raw}) => raw;

  @override
  Future<BigInt> crateApiStorageExportBackup({
    required String outputPath,
    required bool includeVault,
    required bool includeFiles,
    required String passphrase,
  }) async {
    backupTookVault = includeVault;
    return BigInt.from(2 * _mb);
  }

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}

class _Picker extends FilePicker {
  @override
  Future<String?> saveFile({
    String? dialogTitle,
    String? fileName,
    String? initialDirectory,
    FileType type = FileType.any,
    List<String>? allowedExtensions,
    Uint8List? bytes,
    bool lockParentWindow = false,
  }) async =>
      '/home/me/$fileName';
}

class _Link extends DeviceLinkSyncNotifier {
  static bool? tookVault;

  @override
  DeviceLinkState build() {
    super.build();
    return const DeviceLinkState(phase: LinkPhase.confirmPush, peerId: 'dev2');
  }

  @override
  Future<void> acceptPush(
    String targetPeer, {
    required bool includeVault,
    required bool includeFiles,
  }) async {
    tookVault = includeVault;
  }
}

storage_api.StorageBreakdown _held(int bytes) => storage_api.StorageBreakdown(
      totalDbBytes: BigInt.zero,
      totalDiskBytes: BigInt.zero,
      vaultCacheBytes: BigInt.zero,
      vaultShardBytes: BigInt.from(bytes),
      assetBlobBytes: BigInt.zero,
      assetBlobCount: 0,
      serverMessageCount: 0,
      contexts: const [],
      partialBytes: BigInt.zero,
      partialCount: 0,
      serverMediaBytes: BigInt.zero,
      keptMediaBytes: BigInt.zero,
      mediaLimitMb: null,
    );

final _api = _Api();
final _keptSwitch = find.byWidgetPredicate((w) =>
    w is HollowToggle &&
    w.semanticLabel == 'Include files you keep for your servers');

Future<BuildContext> _pump(
  WidgetTester tester,
  Size size, {
  required Future<storage_api.StorageBreakdown> Function() usage,
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  late BuildContext host;
  await tester.pumpWidget(ProviderScope(
    overrides: hollowTestOverrides(extra: [
      storageBreakdownProvider.overrideWith((ref) => usage()),
      deviceLinkSyncProvider.overrideWith(_Link.new),
    ]),
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      home: Scaffold(
        body: Builder(builder: (context) {
          host = context;
          return const BackupFileRow();
        }),
      ),
    ),
  ));
  return host;
}

Future<void> _tick(WidgetTester tester) async {
  await tester.ensureVisible(_keptSwitch);
  await tester.tap(_keptSwitch);
  await tester.pump();
  await tester.pump(const Duration(milliseconds: 300));
}

void main() {
  setUpAll(() => RustLib.initMock(api: _api));
  setUp(() {
    _api.backupTookVault = null;
    _Link.tookVault = null;
    FilePicker.platform = _Picker();
  });

  Future<void> exportWith(WidgetTester tester, {required Future<storage_api.StorageBreakdown> Function() usage, required bool said}) async {
    await _pump(tester, const Size(900, 900), usage: usage);
    await tester.tap(find.widgetWithText(HollowButton, 'Export'));
    await tester.pumpAndSettle();
    expect(find.textContaining('so this one leaves them out'), findsNothing);
    await _tick(tester);
    expect(
        find.text('The files you keep for your servers take 1.2 GB. A backup '
            'holds up to 512 MB of them, so this one leaves them out.'),
        said ? findsOneWidget : findsNothing);
    final fields = find.byType(TextField);
    await tester.enterText(fields.at(0), 'a long enough passphrase');
    await tester.enterText(fields.at(1), 'a long enough passphrase');
    await tester.pump();
    await tester.tap(find.widgetWithText(HollowButton, 'Export').last);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 500));
    expect(
        find.text(said
            ? 'Backup exported without the files you keep for your servers (2.0 MB)'
            : 'Backup exported (2.0 MB)'),
        findsOneWidget);
    // The toast's own timer.
    await tester.pump(const Duration(seconds: 10));
    await tester.pumpAndSettle();
  }

  testWidgets('a backup past the bound says so and leaves them out',
      (tester) async {
    await exportWith(tester,
        usage: () async => _held(1229 * _mb), said: true);
    expect(_api.backupTookVault, isFalse);
  });

  testWidgets('a backup at the bound takes them', (tester) async {
    await exportWith(tester,
        usage: () async => _held(kBackupVaultLimitMb * _mb), said: false);
    expect(_api.backupTookVault, isTrue);
  });

  testWidgets('an unknown size leaves it to Rust', (tester) async {
    await exportWith(tester,
        usage: () async => throw 'Message store is not open', said: false);
    expect(_api.backupTookVault, isTrue);
  });

  for (final (name, size) in [
    ('desktop', const Size(1280, 900)),
    ('phone', const Size(390, 844)),
  ]) {
    for (final (held, out) in [
      (kLinkVaultLimitMb * _mb + 1, true),
      (kLinkVaultLimitMb * _mb, false),
    ]) {
      testWidgets('$name: a link with $held bytes held', (tester) async {
        final host = await _pump(tester, size, usage: () async => _held(held));
        showDeviceLinkDialog(host, mode: DeviceLinkMode.showCode);
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 500));
        await _tick(tester);
        expect(
            find.text('The files you keep for your servers take 256 MB. A link '
                'carries up to 256 MB of them, so they stay on this device.'),
            out ? findsOneWidget : findsNothing);
        await tester.ensureVisible(find.text('Add device'));
        await tester.tap(find.text('Add device'));
        await tester.pump();
        expect(_Link.tookVault, !out);
        expect(tester.takeException(), isNull);
      });
    }
  }

  test('Rust holds the same bounds', () {
    final storage =
        File('rust/hollow_core/src/api/storage.rs').readAsStringSync();
    expect(storage,
        contains('BACKUP_VAULT_LIMIT: u64 = $kBackupVaultLimitMb << 20;'));
    expect(
        storage, contains('LINK_VAULT_LIMIT: u64 = $kLinkVaultLimitMb << 20;'));
  });
}
