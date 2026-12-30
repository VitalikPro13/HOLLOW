import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/vault_status_provider.dart';
import 'package:hollow/src/rust/api/network.dart' show VideoThumbRef;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/vault_fetch.dart';
import 'package:hollow/src/ui/chat/video_message_bubble.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import 'helpers/test_app.dart';

class _Api implements RustLibApi {
  String cached = '';
  final vault = <String>[];
  final cancelled = <String>[];

  @override
  Future<String> crateApiCrdtVaultDownloadFile({
    required String serverId,
    required String contentId,
  }) async {
    vault.add('$serverId/$contentId');
    return cached;
  }

  @override
  Future<void> crateApiNetworkCancelFileRequest({required String fileId}) async =>
      cancelled.add(fileId);

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api.cached = '';
    api.vault.clear();
    api.cancelled.clear();
  });

  test('the reasons are the words the node sends', () {
    final rust =
        File('rust/hollow_core/src/node/vault_ops.rs').readAsStringSync();
    for (final (name, word) in [
      ('AUTHOR_OFFLINE', kVaultAuthorOffline),
      ('AUTHOR_HAS_NONE', kVaultAuthorHasNone),
    ]) {
      expect(rust, contains('const $name: &str = "$word";'));
    }
  });

  test('a failure names the sender only when the sender is the reason', () {
    expect(vaultFailureLine('1/3 shard holders online, $kVaultAuthorOffline', 'Ann'),
        'Ann is offline, and too few others have this file. Try again later.');
    expect(vaultFailureLine('1/3 shard holders online, $kVaultAuthorHasNone', 'Ann'),
        'Ann no longer has this file, and too few others do.');
    expect(vaultFailureLine('1/3 shard holders online, author did not answer', 'Ann'),
        kVaultFetchFailed);
    expect(vaultFailureLine('', 'Ann'), kVaultFetchFailed);
    for (final mine in [kVaultAuthorOffline, kVaultAuthorHasNone]) {
      expect(vaultFailureLine(mine, null), startsWith('This device no longer has the file'));
    }
  });

  final poster = FileAttachment(
    fileId: 'f1',
    fileName: 'm1.webp',
    fileExt: 'webp',
    mimeType: 'image/webp',
    sizeBytes: 9000,
    isImage: true,
    totalChunks: 0,
    isComplete: true,
    width: 1280,
    height: 720,
    videoThumb: VideoThumbRef(
      cid: 'vid',
      ext: 'mp4',
      name: 'holiday.mp4',
      size: BigInt.from(30000000),
      durMs: 60000,
    ),
  );

  Future<ProviderContainer> pump(WidgetTester tester) async {
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Center(
              child: VideoMessageBubble(attachment: poster, senderId: 'ann', serverId: 'srv')),
        ),
      ),
    ));
    final c = ProviderScope.containerOf(
        tester.element(find.byType(VideoMessageBubble)));
    c.read(selectedServerProvider.notifier).state = 'elsewhere';
    await tester.pump(const Duration(seconds: 1));
    return c;
  }

  Future<void> press(WidgetTester tester) async {
    expect(find.byIcon(LucideIcons.play), findsOneWidget);
    await tester.tap(find.byType(VideoMessageBubble));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 600));
  }

  Future<void> end(WidgetTester tester) async {
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 2));
  }

  testWidgets('a video on its way shows how far it is, for as long as it takes',
      (tester) async {
    final handle = tester.ensureSemantics();
    final c = await pump(tester);
    final vault = c.read(vaultStatusProvider.notifier);
    await press(tester);
    expect(api.vault, ['srv/vid']);
    expect(find.text('Opening the video...'), findsOneWidget);

    vault.onDownloadProgress('srv', 'vid', 'fetching', 0);
    await tester.pump(const Duration(milliseconds: 600));
    expect(find.text('Getting the video...'), findsOneWidget);
    // Longer than either of the old fixed waits.
    for (var i = 1; i <= 5; i++) {
      await tester.pump(const Duration(minutes: 1));
      vault.onDownloadProgress('srv', 'vid', 'fetching', i / 10);
      await tester.pump(const Duration(milliseconds: 600));
      expect(find.text('Getting the video, ${i * 10}%'), findsOneWidget);
    }
    expect(tester.widget<HollowSpinner>(find.byType(HollowSpinner)).value, 0.5);
    await end(tester);
    handle.dispose();
  });

  testWidgets('Stop ends it here and in the node, without a word',
      (tester) async {
    final handle = tester.ensureSemantics();
    final c = await pump(tester);
    final vault = c.read(vaultStatusProvider.notifier);
    await press(tester);
    vault.onDownloadProgress('srv', 'vid', 'fetching', 0.25);
    await tester.pump(const Duration(milliseconds: 600));
    expect(find.bySemanticsLabel(RegExp('Stop getting this video')), findsOneWidget);
    await tester.tap(find.text('Stop'));
    await tester.pump(const Duration(milliseconds: 600));
    expect(api.cancelled, ['f1']);
    expect(find.byIcon(LucideIcons.play), findsOneWidget);
    expect(find.textContaining('Try again'), findsNothing);
    expect(c.read(vaultStatusProvider)['srv']!.activeDownloads, isEmpty);
    // What the node still says or lands changes nothing here.
    vault.onDownloadFailed('srv', 'vid', '1/3 shard holders online, $kVaultAuthorOffline');
    await tester.pump(const Duration(seconds: 1));
    expect(find.textContaining('is offline'), findsNothing);
    c.read(fileTransferProvider.notifier).onVaultDownloadComplete('vid', '/x/vid.mp4');
    await tester.pump(const Duration(seconds: 1));
    expect(find.byIcon(LucideIcons.play), findsOneWidget);
    await end(tester);
    handle.dispose();
  });

  testWidgets('a video that cannot come says why, and a tap tries again',
      (tester) async {
    final handle = tester.ensureSemantics();
    final c = await pump(tester);
    final vault = c.read(vaultStatusProvider.notifier);
    await press(tester);
    vault.onDownloadFailed('srv', 'vid', '1/3 shard holders online, $kVaultAuthorOffline');
    await tester.pump(const Duration(milliseconds: 600));
    expect(find.textContaining('is offline, and too few'), findsOneWidget);

    // The old failure is no answer to the new press.
    await press(tester);
    expect(api.vault, hasLength(2));
    expect(find.textContaining('is offline, and too few'), findsNothing);
    expect(find.text('Opening the video...'), findsOneWidget);
    vault.onDownloadFailed('srv', 'vid', 'x/3 shard holders online, $kVaultAuthorHasNone');
    await tester.pump(const Duration(milliseconds: 600));
    expect(find.textContaining('no longer has this file'), findsOneWidget);

    // Stopping the next try leaves no reason of an older one behind.
    await press(tester);
    vault.onDownloadProgress('srv', 'vid', 'fetching', 0.1);
    await tester.pump(const Duration(milliseconds: 600));
    await tester.tap(find.text('Stop'));
    await tester.pump(const Duration(milliseconds: 600));
    expect(find.textContaining('no longer has this file'), findsNothing);
    await end(tester);
    handle.dispose();
  });

  test('a path an earlier download left is not taken for the new one', () async {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final transfers = c.read(fileTransferProvider.notifier);
    transfers.onVaultDownloadComplete('vid', '/cache/dropped.mp4');
    Future<VaultFetch> fetch() => fetchFromVault(c,
        serverId: 'srv', contentId: 'vid', wanted: () => true);
    final got = fetch();
    await Future<void>.delayed(const Duration(milliseconds: 1200));
    transfers.onVaultDownloadComplete('vid', '/cache/fresh.mp4');
    expect((await got).path, '/cache/fresh.mp4');
  });

  // The node pulls since before the press, so nothing here asked the cache.
  test('nor when the node was pulling it already', () async {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final transfers = c.read(fileTransferProvider.notifier);
    transfers.onVaultDownloadComplete('vid', '/cache/dropped.mp4');
    final got = fetchFromVault(c,
        serverId: 'srv', contentId: 'vid', asked: false, wanted: () => true);
    await Future<void>.delayed(const Duration(milliseconds: 1200));
    transfers.onVaultDownloadComplete('vid', '/cache/fresh.mp4');
    expect((await got).path, '/cache/fresh.mp4');
    expect(api.vault, isEmpty);
  });

  testWidgets('a node that says nothing any more ends the wait', (tester) async {
    final handle = tester.ensureSemantics();
    await pump(tester);
    await press(tester);
    await tester.pump(kVaultIdle - const Duration(seconds: 5));
    expect(find.text('Opening the video...'), findsOneWidget);
    for (var i = 0; i < 20; i++) {
      await tester.pump(const Duration(milliseconds: 500));
    }
    expect(find.text(kVaultFetchFailed), findsOneWidget);
    await end(tester);
    handle.dispose();
  });
}
