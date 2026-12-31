import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/storage_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/storage_section.dart';
import 'package:hollow/src/ui/settings/storage_settings_cards.dart';

import '../helpers/test_app.dart';

/// S10's server media limit row and the Storage Manager's two budget lines.
class _Api implements RustLibApi {
  BigInt? limitMb = BigInt.from(25600);
  bool isDefault = true;
  BigInt serverMedia = BigInt.zero;
  final setTo = <BigInt?>[];

  @override
  Future<storage_api.MediaBudget> crateApiStorageMediaBudget() async =>
      storage_api.MediaBudget(limitMb: limitMb, isDefault: isDefault);

  @override
  Future<void> crateApiStorageSetMediaBudget({BigInt? limitMb}) async {
    setTo.add(limitMb);
    this.limitMb = limitMb;
    isDefault = false;
  }

  @override
  Future<storage_api.StorageBreakdown> crateApiStorageGetStorageBreakdown() async =>
      _breakdown(serverMedia, BigInt.zero, limitMb);

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async => null;

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}

final _api = _Api();
const _gb = 1024 * 1024 * 1024;

storage_api.StorageBreakdown _breakdown(BigInt server, BigInt kept, BigInt? limitMb) =>
    storage_api.StorageBreakdown(
      totalDbBytes: BigInt.zero,
      totalDiskBytes: BigInt.zero,
      vaultCacheBytes: BigInt.zero,
      vaultShardBytes: BigInt.zero,
      assetBlobBytes: BigInt.zero,
      assetBlobCount: 0,
      serverMessageCount: 0,
      contexts: const [],
      partialBytes: BigInt.zero,
      partialCount: 0,
      serverMediaBytes: server,
      keptMediaBytes: kept,
      mediaLimitMb: limitMb,
    );

Future<void> _pump(WidgetTester tester, Widget child, {Size size = const Size(1280, 900)}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(const SizedBox());
  await tester.pumpWidget(
    ProviderScope(
      overrides: hollowTestOverrides(),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: SettingsScrollView(padding: const EdgeInsets.all(16), page: child),
        ),
      ),
    ),
  );
  await tester.pumpAndSettle();
}

void main() {
  setUpAll(() => RustLib.initMock(api: _api));
  setUp(() {
    _api.limitMb = BigInt.from(25600);
    _api.isDefault = true;
    _api.serverMedia = BigInt.zero;
    _api.setTo.clear();
  });

  test('a limit reads as whole GB, an off-menu value as itself', () {
    expect(mediaBudgetLabel(2048), '2 GB');
    expect(mediaBudgetLabel(102400), '100 GB');
    expect(mediaBudgetLabel(null), 'No limit');
    expect(mediaBudgetLabel(1), '1 MB');
    expect(mediaBudgetLabel(1500), '1.5 GB');
  });

  testWidgets('the row offers seven limits and saves No limit as none', (tester) async {
    await _pump(tester, const Column(children: [StorageDownloadsSection(), StorageAdvancedSettings()]));
    expect(find.text('Server media limit'), findsOneWidget);
    expect(find.text('Keep downloads up to'), findsNothing, reason: 'the old cap is gone');
    expect(find.text('Vault cache'), findsNothing, reason: 'the vault cache joined the budget');
    expect(find.text('25 GB'), findsOneWidget, reason: 'the platform default shows as itself');
    await tester.tap(find.text('25 GB'));
    await tester.pumpAndSettle();
    for (final label in ['2 GB', '5 GB', '10 GB', '50 GB', '100 GB', 'No limit']) {
      expect(find.text(label), findsOneWidget, reason: label);
    }
    await tester.tap(find.text('No limit'));
    await tester.pumpAndSettle();
    expect(_api.setTo, [null]);
    expect(find.text('No limit'), findsOneWidget, reason: 'the chip shows the choice');
  });

  testWidgets('lowering the limit below what is kept says what it trims to', (tester) async {
    _api.serverMedia = BigInt.from(12 * _gb);
    // The Storage Manager above the row has the breakdown loaded.
    await _pump(tester, Consumer(builder: (context, ref, _) {
      ref.watch(storageBreakdownProvider);
      return const StorageDownloadsSection();
    }));
    await tester.tap(find.text('25 GB'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('10 GB'));
    await tester.pumpAndSettle();
    expect(_api.setTo, [BigInt.from(10240)]);
    expect(find.text('Trimming server media to 10 GB'), findsOneWidget);
    await tester.pump(const Duration(seconds: 5));
  });

  testWidgets('the Storage Manager states use against the limit and what always stays', (tester) async {
    final server = BigInt.from((12.4 * _gb).round());
    final kept = BigInt.from((3.1 * _gb).round());
    await _pump(tester, MediaBudgetLines(breakdown: _breakdown(server, kept, BigInt.from(25600))),
        size: const Size(375, 600));
    expect(find.text('Server media uses 12.4 GB of 25 GB'), findsOneWidget);
    expect(find.text('Direct messages and your own posts use 3.1 GB'), findsOneWidget);
    await _pump(tester, MediaBudgetLines(breakdown: _breakdown(server, kept, null)), size: const Size(320, 600));
    expect(find.text('Server media uses 12.4 GB (no limit)'), findsOneWidget);
  });
}
