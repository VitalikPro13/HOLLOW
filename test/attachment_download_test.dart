import 'dart:io';
import 'dart:typed_data';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_on_screen_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/download_manager_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' show MemberFfi;
import 'package:hollow/src/rust/api/storage.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/file_attachment_widget.dart';

import 'helpers/test_app.dart';

/// Getting a received file OUT of Hollow (#206): the Download press that ends
/// in an encrypted file nobody can find, and the file no person holds whole.
class _Api implements RustLibApi {
  String contextType = 'dm';
  String? contentId;
  String cached = '';
  final asked = <String>[];
  final vault = <String>[];
  final exported = <(String, String)>[];

  @override
  String crateApiStorageSafeSaveName({required String raw}) => raw;

  @override
  Future<BigInt> crateApiAtRestExportAtRest({
    required String srcPath,
    required String destPath,
  }) async {
    exported.add((srcPath, destPath));
    return BigInt.one;
  }

  @override
  Future<StoredFileInfo?> crateApiStorageGetFileMetadata({
    required String fileId,
  }) async =>
      StoredFileInfo(
        fileId: fileId,
        fileName: 'report.pdf',
        fileExt: 'pdf',
        mimeType: 'application/pdf',
        sizeBytes: BigInt.from(620000),
        chunkCount: 0,
        chunksReceived: 0,
        isImage: false,
        contextType: contextType,
        contextId: contextType == 'dm' ? 'friend' : 'srv:general',
        senderId: 'sender',
        isMine: false,
        createdAt: 0,
        nodePinned: false,
      );

  @override
  Future<String?> crateApiStorageGetContentIdForFile({
    required String fileId,
  }) async =>
      contentId;

  @override
  Future<String> crateApiCrdtVaultDownloadFile({
    required String serverId,
    required String contentId,
  }) async {
    vault.add('$serverId/$contentId');
    return cached;
  }

  @override
  Future<void> crateApiNetworkRequestFileFromPeer({
    required String fileId,
    required String peerId,
    required List<int> chunks,
  }) async =>
      asked.add(peerId);

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Channels extends ChannelListNotifier {
  _Channels(this.visibility);
  final String visibility;

  @override
  Map<String, ChannelInfo> build() => {
        'general': ChannelInfo(
            channelId: 'general', name: 'general', visibility: visibility),
      };
}

class _Picker extends FilePicker {
  final suggested = <String?>[];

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
    suggested.add(fileName);
    return '/home/me/Documents/$fileName';
  }
}

void main() {
  final api = _Api();
  late _Picker picker;

  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api
      ..contextType = 'dm'
      ..contentId = null
      ..cached = '';
    api.asked.clear();
    api.vault.clear();
    api.exported.clear();
    picker = _Picker();
    FilePicker.platform = picker;
  });

  Future<ProviderContainer> pump(WidgetTester tester,
      {String? diskPath, double width = 400}) async {
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Center(
            child: SizedBox(
              width: width,
              child: Align(
                child: FileAttachmentWidget(
                  attachment: FileAttachment(
                    fileId: 'f1',
                    fileName: 'report.pdf',
                    fileExt: 'pdf',
                    mimeType: 'application/pdf',
                    sizeBytes: 620000,
                    isImage: false,
                    totalChunks: 0,
                    isComplete: diskPath != null,
                    diskPath: diskPath,
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    ));
    await tester.pump();
    return ProviderScope.containerOf(
        tester.element(find.byType(FileAttachmentWidget)));
  }

  Future<void> settle(WidgetTester tester) async {
    for (var i = 0; i < 10; i++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
  }

  // The toast's own timers.
  Future<void> drain(WidgetTester tester) =>
      tester.pump(const Duration(seconds: 5)).then((_) => settle(tester));

  testWidgets('a file that landed offers Save on its card', (tester) async {
    final handle = tester.ensureSemantics();
    final c = await pump(tester, diskPath: '/hollow/files/f1.pdf');
    expect(find.bySemanticsLabel('Download report.pdf'), findsNothing);
    expect(find.bySemanticsLabel('Save report.pdf'), findsOneWidget);

    await tester.tap(find.bySemanticsLabel('Save report.pdf'));
    await settle(tester);
    expect(picker.suggested, ['report.pdf']);
    expect(api.exported,
        [('/hollow/files/f1.pdf', '/home/me/Documents/report.pdf')]);
    expect(find.text('Saved an unprotected copy to Documents'), findsOneWidget);
    expect(
        c.read(downloadManagerEntriesProvider).map((e) => e.displayName),
        ['report.pdf']);
    await drain(tester);
    handle.dispose();
  });

  testWidgets('Save appears the moment a pressed Download lands', (tester) async {
    final handle = tester.ensureSemantics();
    final c = await pump(tester);
    expect(find.bySemanticsLabel('Save report.pdf'), findsNothing);
    await tester.tap(find.bySemanticsLabel('Download report.pdf'));
    await settle(tester);
    expect(api.asked, ['friend']);

    c
        .read(fileTransferProvider.notifier)
        .onFileCompleted('f1', '/hollow/files/f1.pdf');
    await tester.pump();
    expect(find.bySemanticsLabel('Download report.pdf'), findsNothing);
    expect(find.bySemanticsLabel('Save report.pdf'), findsOneWidget);
    handle.dispose();
  });

  testWidgets('a channel file the vault does not hold is asked of its sender',
      (tester) async {
    final handle = tester.ensureSemantics();
    api.contextType = 'channel';
    await pump(tester);
    await tester.tap(find.bySemanticsLabel('Download report.pdf'));
    await settle(tester);
    expect(api.asked, ['sender']);
    expect(api.vault, isEmpty);
    handle.dispose();
  });

  testWidgets('a vaulted file is rebuilt and saved, never asked of a person',
      (tester) async {
    final handle = tester.ensureSemantics();
    api
      ..contextType = 'channel'
      ..contentId = 'cid'
      ..cached = '/hollow/vault_cache/cid.pdf';
    final c = await pump(tester);
    await tester.tap(find.bySemanticsLabel('Download report.pdf'));
    await settle(tester);
    expect(api.asked, isEmpty, reason: 'no member holds a vaulted file whole');
    expect(api.vault, ['srv/cid']);
    expect(api.exported,
        [('/hollow/vault_cache/cid.pdf', '/home/me/Documents/report.pdf')]);
    expect(c.read(fileTransferProvider)['f1']?.availability, isNull);
    await drain(tester);
    handle.dispose();
  });

  testWidgets('the card shows a vault rebuild and Stop waiting ends it',
      (tester) async {
    final handle = tester.ensureSemantics();
    api
      ..contextType = 'channel'
      ..contentId = 'cid';
    final c = await pump(tester);
    final transfers = c.read(fileTransferProvider.notifier);

    await tester.tap(find.bySemanticsLabel('Download report.pdf'));
    await settle(tester);
    expect(find.text('Requesting...'), findsOneWidget);
    transfers.onVaultDownloadComplete('cid', '/hollow/vault_cache/cid.pdf');
    await settle(tester);
    expect(api.exported, hasLength(1));
    expect(find.bySemanticsLabel('Download report.pdf'), findsOneWidget);
    await drain(tester);

    api.contentId = 'cid2';
    await tester.tap(find.bySemanticsLabel('Download report.pdf'));
    await settle(tester);
    expect(find.text('Requesting...'), findsOneWidget);
    transfers.clearAvailability('f1');
    await tester.pump(const Duration(seconds: 1));
    transfers.onVaultDownloadComplete('cid2', '/hollow/vault_cache/cid2.pdf');
    await tester.pump(const Duration(minutes: 2));
    expect(api.exported, hasLength(1), reason: 'the person stopped waiting');
    expect(find.textContaining('timed out'), findsNothing);
    handle.dispose();
  });

  group('the viewport sweep', () {
    Future<List<String>> swept(int members,
        {bool image = false, String visibility = 'everyone'}) async {
      final ids = ['sender', for (var i = 1; i < members; i++) 'm$i'];
      final c = ProviderContainer(overrides: hollowTestOverrides(extra: [
        channelsOnScreenProvider.overrideWithValue(
            {(serverId: 'srv', channelId: 'general')}),
        channelChatProvider.overrideWith(ChannelChatNotifier.new),
        channelListProvider.overrideWith(() => _Channels(visibility)),
        onlineMembersProvider('srv').overrideWithValue(ids.toSet()),
        serverMembersProvider('srv').overrideWith((ref) async => [
              for (final id in ids)
                MemberFfi(
                    peerId: id,
                    displayName: id,
                    role: 'member',
                    nickname: '',
                    twitchUsername: '',
                    labels: const []),
            ]),
      ]));
      addTearDown(c.dispose);
      await c.read(serverMembersProvider('srv').future);
      await c.read(channelChatProvider.notifier).requestVisibleFiles(
          'srv',
          'general',
          [
            ChannelChatMessage(
              senderId: 'sender',
              text: '[file:f1]',
              isMe: false,
              messageId: 'm1',
              fileAttachment: FileAttachment(
                fileId: 'f1',
                fileName: image ? 'a.webp' : 'a.pdf',
                fileExt: image ? 'webp' : 'pdf',
                mimeType: '',
                sizeBytes: 5000,
                isImage: image,
                totalChunks: 0,
              ),
            ),
          ],
          0,
          0);
      return api.asked.toList();
    }

    test('pulls a file while members hold it whole', () async {
      expect(await swept(5), ['sender']);
    });
    test('leaves a file the vault holds on its Download button', () async {
      expect(await swept(6), isEmpty);
    });
    test('still pulls a picture on a big server', () async {
      expect(await swept(6, image: true), ['sender']);
    });
    test('still pulls a restricted channel\'s file, which no vault takes',
        () async {
      expect(await swept(6, visibility: 'admin'), ['sender']);
    });
  });

  // A phone's action sheet once asked the sender for every file, so a vaulted
  // one could not be had on a phone at all.
  test('channel surfaces download only through startManualAttachmentDownload',
      () {
    for (final path in [
      'lib/src/ui/chat/channel_chat_pane.dart',
      'lib/src/ui/mobile/mobile_chat_route.dart',
    ]) {
      final src = File(path).readAsStringSync();
      expect(src, contains('startManualAttachmentDownload('), reason: path);
      expect(src, isNot(contains('requestFileFromPeer(')), reason: path);
    }
  });
}
