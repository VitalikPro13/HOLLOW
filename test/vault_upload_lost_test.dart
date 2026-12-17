import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/vault_status_provider.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;

import 'helpers/test_app.dart';

class _Api implements RustLibApi {
  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Transfers extends FileTransferNotifier {
  @override
  Map<String, FileTransferState> build() => {
        'm1': FileTransferState(
          fileId: 'm1',
          fileName: 'm1.webp',
          sizeBytes: 0,
          totalChunks: 0,
          contentId: 'cid',
          videoThumb: network_api.VideoThumbRef(
            cid: 'cid',
            ext: 'mp4',
            name: 'holiday.mp4',
            size: BigInt.from(9),
            durMs: 9,
          ),
        ),
      };
}

/// A channel restricted while its file was on the way to the vault: the file reaches
/// nobody, so the sender is told instead of seeing a card that looks sent.
void main() {
  setUpAll(() => RustLib.initMock(api: _Api()));

  Future<void> fail(WidgetTester tester, String cid, String error) async {
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(
          extra: [fileTransferProvider.overrideWith(_Transfers.new)]),
      child: MaterialApp(
        navigatorKey: hollowNavigatorKey,
        theme: HollowThemeData.dark(),
        home: const Scaffold(body: SizedBox()),
      ),
    ));
    ProviderScope.containerOf(tester.element(find.byType(Scaffold)))
        .read(eventStreamProvider.notifier)
        .debugDispatch(network_api.NetworkEvent.vaultUploadFailed(
            serverId: 's', contentId: cid, error: error));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 300));
  }

  Future<void> drain(WidgetTester tester) async {
    await tester.pump(const Duration(seconds: 5));
    await tester.pump(const Duration(seconds: 1));
  }

  testWidgets('the sender is told which file was lost', (tester) async {
    await fail(tester, 'cid', kVaultUploadLost);
    expect(find.text('Members can\'t open "holiday.mp4". Send it again.'),
        findsOneWidget);
    await drain(tester);
  });

  testWidgets('a file whose transfer is not known is still reported',
      (tester) async {
    await fail(tester, 'other', kVaultUploadLost);
    expect(find.text("Members can't open the file you sent. Send it again."),
        findsOneWidget);
    await drain(tester);
  });

  testWidgets('a file the sender still holds for members says nothing',
      (tester) async {
    await fail(tester, 'cid',
        'Files in a restricted channel are not stored in the vault');
    expect(find.textContaining('Send it again'), findsNothing);
    await drain(tester);
  });

  test('the text is the one Rust sends', () {
    expect(
        File('rust/hollow_core/src/node/vault_ops.rs').readAsStringSync(),
        contains('UPLOAD_LOST: &str = "$kVaultUploadLost";'));
  });
}
