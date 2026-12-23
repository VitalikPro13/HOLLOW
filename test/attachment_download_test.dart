import 'dart:async';
import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/app_lock_provider.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_on_screen_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/download_manager_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/vault_status_provider.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/core/services/attachment_export.dart';
import 'package:hollow/src/rust/api/crdt.dart' show MemberFfi;
import 'package:hollow/src/rust/api/network.dart' show VideoThumbRef;
import 'package:hollow/src/rust/api/storage.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/attachment_actions.dart';
import 'package:hollow/src/ui/chat/file_attachment_widget.dart';
import 'package:hollow/src/ui/chat/vault_fetch.dart' show kVaultFetchFailed;
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/media/fullscreen_media_chrome.dart';

import 'package:lucide_icons_flutter/lucide_icons.dart';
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

  final cancelled = <String>[];

  @override
  Future<void> crateApiNetworkCancelFileRequest({required String fileId}) async =>
      cancelled.add(fileId);

  @override
  String crateApiStorageSafeSaveName({required String raw}) => raw;

  /// Holds an export open until it completes.
  Completer<void>? exporting;
  var exportStarted = false;

  @override
  Future<BigInt> crateApiAtRestExportAtRest({
    required String srcPath,
    required String destPath,
  }) async {
    exportStarted = true;
    await exporting?.future;
    exported.add((srcPath, destPath));
    return BigInt.one;
  }

  /// The plain bytes Android reads a piece at a time.
  Uint8List plain = Uint8List(0);

  @override
  Future<Uint8List> crateApiAtRestReadAtRestRange({
    required String path,
    required BigInt offset,
    required int len,
  }) async {
    final from = offset.toInt().clamp(0, plain.length);
    return Uint8List.sublistView(
        plain, from, (from + len).clamp(0, plain.length));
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
      );

  /// What the node pulls for a card that names no content yet (a manifest a
  /// member handed it), and the press's answer when it waits for one.
  String? pulling;
  Completer<void>? pressAnswer;
  final pressed = <String>[];

  @override
  Future<VaultCardPress> crateApiStoragePressVaultCard({
    required String fileId,
  }) async {
    pressed.add(fileId);
    await pressAnswer?.future;
    final linked = contentId;
    if (linked != null) return VaultCardPress.linked(contentId: linked);
    final pulled = pulling;
    if (pulled != null) return VaultCardPress.pulling(contentId: pulled);
    return const VaultCardPress.notVaulted();
  }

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
    required bool explicit,
  }) async {
    asked.add(peerId);
    // Only a tap may start a storage node's fill past the size setting.
    if (explicit) tapped++;
  }

  /// How many of [asked] said a person tapped.
  int tapped = 0;

  bool convertFails = false;
  String convertError = 'Hollow is busy checking other pictures.';

  /// The formats Save turned a stored picture into.
  final converted = <String>[];

  @override
  Future<Uint8List> crateApiNetworkConvertImageFormat({
    required String sourcePath,
    required String targetFormat,
  }) async {
    if (convertFails) throw 'Hollow is busy checking other pictures.';
    converted.add(targetFormat);
    return Uint8List(3);
  }

  /// Holds a conversion into a stage open until it completes.
  Completer<void>? converting;
  var convertStarted = false;

  @override
  Future<BigInt> crateApiAtRestExportAtRestConverted({
    required String srcPath,
    required String destPath,
    required String targetFormat,
  }) async {
    convertStarted = true;
    await converting?.future;
    if (convertFails) throw convertError;
    converted.add(targetFormat);
    File(destPath).writeAsBytesSync([1, 2, 3]);
    return BigInt.from(3);
  }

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

/// The app lock, telling [heard] when something starts (1) or stops (-1)
/// listening to it. A Save listens only while it waits for the unlock, or while
/// iOS's sheet is open.
class _WatchedLock extends AppLockedNotifier {
  _WatchedLock(this.heard);
  final void Function(int change) heard;

  @override
  bool build() {
    ref.onAddListener(() => heard(1));
    ref.onRemoveListener(() => heard(-1));
    return super.build();
  }
}

class _Picker extends FilePicker {
  final suggested = <String?>[];

  /// Holds the dialog open until it completes.
  Completer<void>? answer;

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
    await answer?.future;
    return '/home/me/Documents/$fileName';
  }
}

void main() {
  final api = _Api();
  late _Picker picker;

  /// The Saves [save] started that have not ended. One that ended has dropped
  /// its plain copy and raised its toast: nothing more comes of it.
  final openSaves = <Object>{};
  void track(Future<void> run) {
    final mine = Object();
    openSaves.add(mine);
    run.whenComplete(() => openSaves.remove(mine));
  }

  var lockListeners = 0;

  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    HollowToast.lockedOut = false;
    openSaves.clear();
    lockListeners = 0;
    api
      ..contextType = 'dm'
      ..contentId = null
      ..pulling = null
      ..pressAnswer = null
      ..cached = '';
    api.asked.clear();
    api.cancelled.clear();
    api.tapped = 0;
    api.pressed.clear();
    api
      ..exporting = null
      ..exportStarted = false;
    api.vault.clear();
    api.exported.clear();
    api.converted.clear();
    api
      ..converting = null
      ..convertStarted = false;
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

  // Left as downloading, the card keeps its progress for good and Download
  // only answers that the file is already downloading.
  testWidgets('stopping a node download gives the plain Download back',
      (tester) async {
    final c = await pump(tester);
    final n = c.read(fileTransferProvider.notifier);
    n.onFileAvailability('f1', FileAvailabilityState.ownNode, 'me');
    n.onFileProgress('f1', 2, 6);
    await tester.pump();
    expect(find.byIcon(LucideIcons.download), findsNothing);

    await n.stopWaitingForFile('f1');
    // The download hears of the cancel at its next window.
    n.onFileProgress('f1', 3, 6);
    await tester.pump();
    expect(api.cancelled, ['f1']);
    expect(find.byIcon(LucideIcons.download), findsOneWidget);

    await tester.tap(find.byIcon(LucideIcons.download));
    await tester.pump();
    await tester.pump();
    expect(api.asked, ['friend']);
    n.onFileAvailability('f1', FileAvailabilityState.ownNode, 'me');
    n.onFileProgress('f1', 3, 6);
    expect(c.read(fileTransferProvider)['f1']!.isDownloading, isTrue,
        reason: 'the new download shows its progress again');
  });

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
    expect(api.tapped, 1);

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
    expect(api.asked, isEmpty, reason: 'the node asks its sender, Dart does not');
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

  testWidgets('one press downloads a card whose manifest came by sync',
      (tester) async {
    final handle = tester.ensureSemantics();
    api
      ..contextType = 'channel'
      ..pulling = 'cid'
      ..pressAnswer = Completer<void>();
    final c = await pump(tester);
    final transfers = c.read(fileTransferProvider.notifier);

    await tester.tap(find.bySemanticsLabel('Download report.pdf'));
    await settle(tester);
    // A member is still handing the card its manifest: the card is at work,
    // never "unavailable".
    expect(api.pressed, ['f1']);
    expect(find.text('Requesting...'), findsOneWidget);
    expect(find.textContaining('no longer has'), findsNothing);
    api.pressAnswer!.complete();
    await settle(tester);
    expect(find.text('Requesting...'), findsOneWidget);

    transfers.onVaultDownloadComplete('cid', '/hollow/vault_cache/cid.pdf');
    await settle(tester);
    expect(api.vault, isEmpty, reason: 'the node already pulls it');
    expect(api.asked, isEmpty, reason: 'the node asks its sender, Dart does not');
    expect(api.exported,
        [('/hollow/vault_cache/cid.pdf', '/home/me/Documents/report.pdf')]);
    expect(api.pressed, ['f1'], reason: 'one press');
    expect(c.read(fileTransferProvider)['f1']?.availability, isNull);
    await drain(tester);
    handle.dispose();
  });

  testWidgets('a pull by a handed manifest that fails says so once',
      (tester) async {
    final handle = tester.ensureSemantics();
    api
      ..contextType = 'channel'
      ..pulling = 'cid';
    final c = await pump(tester);
    // An earlier try's failure is no answer to this press.
    c.read(vaultStatusProvider.notifier).onDownloadFailed('srv', 'cid', 'old');
    await tester.tap(find.bySemanticsLabel('Download report.pdf'));
    await settle(tester);
    expect(find.text(kVaultFetchFailed), findsNothing);
    c.read(vaultStatusProvider.notifier).onDownloadFailed('srv', 'cid', 'x/3 shard holders online');
    await tester.pump(const Duration(seconds: 1));
    await settle(tester);
    expect(find.text(kVaultFetchFailed), findsOneWidget);
    expect(api.exported, isEmpty);
    expect(api.asked, isEmpty);
    expect(find.bySemanticsLabel('Download report.pdf'), findsOneWidget);
    await drain(tester);
    handle.dispose();
  });

  testWidgets('a vaulted file its sender alone could give says who that is',
      (tester) async {
    final handle = tester.ensureSemantics();
    api
      ..contextType = 'channel'
      ..contentId = 'cid';
    final c = await pump(tester);
    await tester.tap(find.bySemanticsLabel('Download report.pdf'));
    await settle(tester);
    c.read(vaultStatusProvider.notifier).onDownloadFailed(
        'srv', 'cid', '1/3 shard holders online, author offline');
    await tester.pump(const Duration(seconds: 1));
    await settle(tester);
    expect(find.textContaining('is offline, and too few'), findsOneWidget);
    expect(find.bySemanticsLabel('Download report.pdf'), findsOneWidget);
    await drain(tester);
    await drain(tester);
    handle.dispose();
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
    diskPath: '/hollow/files/f1.webp',
    videoThumb: VideoThumbRef(
      cid: 'vid',
      ext: 'mp4',
      name: 'holiday.mp4',
      size: BigInt.from(30000000),
      durMs: 60000,
    ),
  );

  /// Runs Save on [attachment] from a bare button, as every surface does.
  Future<ProviderContainer> save(
    WidgetTester tester,
    FileAttachment attachment, {
    String? serverId,
    bool fromMenu = false,
  }) async {
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        appLockedProvider.overrideWith(
            () => _WatchedLock((change) => lockListeners += change)),
      ]),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Consumer(
            builder: (context, ref, _) => GestureDetector(
              onTap: () => track(fromMenu
                  ? saveOrDownloadAttachment(context, ref, attachment)
                  : saveAttachment(context, ref, attachment,
                      serverId: serverId)),
              child: const Text('save'),
            ),
          ),
        ),
      ),
    ));
    await tester.tap(find.text('save'));
    await settle(tester);
    return ProviderScope.containerOf(tester.element(find.text('save')));
  }

  group('a vaulted video behind its poster', () {
    setUp(() => api.contextType = 'channel');

    testWidgets('saves as the video, not as the picture on disk',
        (tester) async {
      api.cached = '/hollow/vault_cache/vid.mp4';
      final c = await save(tester, poster);
      expect(api.vault, ['srv/vid']);
      expect(picker.suggested, ['holiday.mp4']);
      expect(api.exported, [
        ('/hollow/vault_cache/vid.mp4', '/home/me/Documents/holiday.mp4')
      ]);
      expect(c.read(downloadManagerEntriesProvider).map((e) => e.displayName),
          ['holiday.mp4']);
      await drain(tester);
    });

    testWidgets('waits for the members that hold it', (tester) async {
      final c = await save(tester, poster);
      expect(find.text(kGettingVideo), findsOneWidget);
      expect(picker.suggested, isEmpty);
      c
          .read(fileTransferProvider.notifier)
          .onVaultDownloadComplete('vid', '/hollow/vault_cache/vid.mp4');
      await settle(tester);
      expect(api.exported.single.$1, '/hollow/vault_cache/vid.mp4');
      await drain(tester);
    });

    testWidgets('that nobody can serve says so at once and saves nothing',
        (tester) async {
      final c = await save(tester, poster);
      c
          .read(vaultStatusProvider.notifier)
          .onDownloadFailed('srv', 'vid', '1/3 shard holders online');
      await settle(tester);
      expect(find.text(kVaultFetchFailed), findsOneWidget);
      expect(picker.suggested, isEmpty, reason: 'never the preview instead');
      await drain(tester);

      // That failure is over: a later press asks again and can succeed.
      await tester.tap(find.text('save'));
      await settle(tester);
      c
          .read(fileTransferProvider.notifier)
          .onVaultDownloadComplete('vid', '/hollow/vault_cache/vid.mp4');
      await settle(tester);
      expect(api.exported, hasLength(1));
      await drain(tester);
    });

    testWidgets('saves from the message menu before its preview landed',
        (tester) async {
      api.cached = '/hollow/vault_cache/vid.mp4';
      await save(
          tester,
          FileAttachment(
            fileId: 'f1',
            fileName: 'm1.webp',
            fileExt: 'webp',
            mimeType: 'image/webp',
            sizeBytes: 9000,
            isImage: true,
            totalChunks: 0,
            videoThumb: poster.videoThumb,
          ),
          fromMenu: true);
      expect(api.asked, isEmpty, reason: 'the preview is not what was asked');
      expect(picker.suggested, ['holiday.mp4']);
      await drain(tester);
    });

    testWidgets('in an imported archive is asked of the server it names',
        (tester) async {
      api
        ..contextType = 'dm'
        ..cached = '/hollow/vault_cache/vid.mp4';
      await save(tester, poster, serverId: 'other');
      expect(api.vault, ['other/vid']);
      expect(picker.suggested, ['holiday.mp4']);
      await drain(tester);
    });

    // A DM has no vault, so there is nothing behind a poster a peer claims one for.
    testWidgets('claimed in a DM saves what is on disk', (tester) async {
      api.contextType = 'dm';
      await save(tester, poster);
      expect(api.vault, isEmpty);
      expect(api.exported.single.$1, '/hollow/files/f1.webp');
      await drain(tester);
    });
  });

  const pdf = FileAttachment(
    fileId: 'f1',
    fileName: 'report.pdf',
    fileExt: 'pdf',
    mimeType: 'application/pdf',
    sizeBytes: 620000,
    isImage: false,
    totalChunks: 0,
    isComplete: true,
    diskPath: '/hollow/files/f1.pdf',
  );
  final posterless = FileAttachment(
    fileId: 'f1',
    fileName: 'm1.webp',
    fileExt: 'webp',
    mimeType: 'image/webp',
    sizeBytes: 9000,
    isImage: true,
    totalChunks: 0,
    videoThumb: poster.videoThumb,
  );

  // Only a crafted direct message gets here: a DM has no vault to hold a video.
  testWidgets('a DM row claiming a video, its picture not here, asks the friend',
      (tester) async {
    api.contextType = 'dm';
    await save(tester, posterless, fromMenu: true);
    expect(api.asked, ['friend']);
    expect(api.vault, isEmpty);
    expect(picker.suggested, isEmpty);
  });

  // Merge with the storage node epic: a file whose bytes are only on a node, or
  // that the media budget took, has nothing to save until a tap fetches it.
  group('a file with no bytes here', () {
    FileAttachment gone(String name, String ext,
            {bool image = false, int? evictedAt}) =>
        FileAttachment(
          fileId: 'f1',
          fileName: name,
          fileExt: ext,
          mimeType: '',
          sizeBytes: 900 * 1024 * 1024,
          isImage: image,
          totalChunks: 0,
          evictedAt: evictedAt,
        );

    for (final (what, file) in [
      ('a node-only video', gone('trip.mp4', 'mp4')),
      ('a node-only photo', gone('scan.jpg', 'jpg', image: true)),
      ('an evicted photo', gone('old.webp', 'webp', image: true, evictedAt: 1)),
      ('an evicted video', gone('old.mov', 'mov', evictedAt: 1)),
    ]) {
      for (final phone in [false, true]) {
        testWidgets('$what is asked for by a tap, never saved, phone=$phone',
            (tester) async {
          debugMobileMediaPlatform = phone;
          addTearDown(() => debugMobileMediaPlatform = null);
          await save(tester, file, fromMenu: true);
          expect(api.asked, ['friend']);
          expect(api.tapped, 1, reason: 'or a large node file never starts');
          expect(picker.suggested, isEmpty);
          expect(api.exported, isEmpty);
          expect(api.converted, isEmpty);
        });
      }

      testWidgets('$what: Save itself says there is nothing to save',
          (tester) async {
        bool? saved;
        await tester.pumpWidget(ProviderScope(
          overrides: hollowTestOverrides(),
          child: MaterialApp(
            home: Scaffold(
              body: Consumer(
                builder: (context, ref, _) => GestureDetector(
                  onTap: () async =>
                      saved = await saveAttachment(context, ref, file),
                  child: const Text('save'),
                ),
              ),
            ),
          ),
        ));
        await tester.tap(find.text('save'));
        await settle(tester);
        expect(saved, isFalse);
        expect(picker.suggested, isEmpty);
      });
    }

    // The viewer opens on a node's stream and keeps the row it opened with.
    testWidgets('Save in the viewer says a node video is still downloading, then '
        'saves the finished file', (tester) async {
      final video = gone('trip.mp4', 'mp4');
      await tester.pumpWidget(ProviderScope(
        overrides: hollowTestOverrides(),
        child: MaterialApp(
          theme: HollowThemeData.dark(),
          home: Scaffold(
            body: Consumer(
              builder: (context, ref, _) => GestureDetector(
                onTap: () => saveFromViewer(context, ref, video),
                child: const Text('save'),
              ),
            ),
          ),
        ),
      ));
      await tester.tap(find.text('save'));
      await settle(tester);
      expect(find.text(kStillDownloading), findsOneWidget);
      expect(picker.suggested, isEmpty);
      ProviderScope.containerOf(tester.element(find.text('save')))
          .read(fileTransferProvider.notifier)
          .onFileCompleted('f1', '/hollow/files/f1.mp4');
      await drain(tester);
      await tester.tap(find.text('save'));
      await settle(tester);
      expect(api.exported,
          [('/hollow/files/f1.mp4', '/home/me/Documents/trip.mp4')]);
      await drain(tester);
    });

    // The media budget and "Clear vault cache" remove a rebuilt file without an
    // event, so its finished transfer went on naming a path with no file.
    testWidgets('a rebuilt vault file removed since is fetched again',
        (tester) async {
      api.contextType = 'channel';
      late ProviderContainer c;
      await tester.pumpWidget(ProviderScope(
        overrides: hollowTestOverrides(),
        child: MaterialApp(
          theme: HollowThemeData.dark(),
          home: Scaffold(
            body: Consumer(
              builder: (context, ref, _) => GestureDetector(
                onTap: () => saveAttachment(context, ref, poster),
                child: const Text('save'),
              ),
            ),
          ),
        ),
      ));
      c = ProviderScope.containerOf(tester.element(find.text('save')));
      c
          .read(fileTransferProvider.notifier)
          .onVaultDownloadComplete('vid', '/hollow/vault_cache/gone.mp4');
      await tester.tap(find.text('save'));
      await settle(tester);
      await tester.pump(const Duration(seconds: 1));
      await settle(tester);
      expect(api.vault, ['srv/vid']);
      expect(picker.suggested, isEmpty, reason: 'the old path has no file');
      c
          .read(fileTransferProvider.notifier)
          .onVaultDownloadComplete('vid', '/hollow/vault_cache/vid.mp4');
      await tester.pump(const Duration(seconds: 1));
      await settle(tester);
      expect(api.exported, [
        ('/hollow/vault_cache/vid.mp4', '/home/me/Documents/holiday.mp4')
      ]);
      await drain(tester);
    });
  });

  group('a desktop behind the app lock', () {
    testWidgets('a fetch that ends while locked opens no dialog',
        (tester) async {
      api.contextType = 'channel';
      final c = await save(tester, poster);
      c.read(appLockedProvider.notifier).setLocked(true);
      c
          .read(fileTransferProvider.notifier)
          .onVaultDownloadComplete('vid', '/hollow/vault_cache/vid.mp4');
      await drain(tester);
      expect(picker.suggested, isEmpty);
      expect(api.exported, isEmpty);

      // Still cached: the next press opens the dialog at once.
      c.read(appLockedProvider.notifier).setLocked(false);
      api.cached = '/hollow/vault_cache/vid.mp4';
      await tester.tap(find.text('save'));
      await settle(tester);
      expect(api.exported, hasLength(1));
      await drain(tester);
    });

    testWidgets('a dialog answered behind the lock writes after the unlock',
        (tester) async {
      picker.answer = Completer<void>();
      final c = await save(tester, pdf);
      c.read(appLockedProvider.notifier).setLocked(true);
      picker.answer!.complete();
      await settle(tester);
      expect(picker.suggested, ['report.pdf']);
      expect(api.exported, isEmpty, reason: 'decrypted while locked');
      c.read(appLockedProvider.notifier).setLocked(false);
      await settle(tester);
      expect(api.exported, hasLength(1));
      await drain(tester);
    });
  });

  group('on a phone', () {
    late Directory temp;
    final calls = <MethodCall>[];
    Object? answer;
    Completer<void>? sheetOpen;
    String? failing;
    var saidSaved = false;
    var shown = <String>[];
    // What iOS answers about Photos: its access, then whether it took the copy.
    var access = 'granted';
    Completer<void>? accessAsked;
    Object? intoPhotos = 'saved';
    Completer<void>? photosGate;

    /// Every [AppLifecycleListener] made and not disposed: a Save holds one
    /// while it waits for the app to be on screen again.
    final screenWaits = <Object>{};
    void onObject(ObjectEvent event) {
      if (event.object is! AppLifecycleListener) return;
      if (event is ObjectCreated) screenWaits.add(event.object);
      if (event is ObjectDisposed) screenWaits.remove(event.object);
    }

    List<String> methods() => [for (final c in calls) c.method];
    int written() => [
          for (final c in calls)
            if (c.method == 'write') (c.arguments as Uint8List).length
        ].fold(0, (a, b) => a + b);

    setUp(() {
      debugMobileMediaPlatform = true;
      shown = [];
      saidSaved = false;
      screenWaits.clear();
      FlutterMemoryAllocations.instance.addListener(onObject);
      answer = 'content://documents/1';
      sheetOpen = null;
      failing = null;
      access = 'granted';
      accessAsked = null;
      intoPhotos = 'saved';
      photosGate = null;
      calls.clear();
      api.plain = Uint8List(2500000);
      temp = Directory.systemTemp.createTempSync('phone_save');
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      messenger.setMockMethodCallHandler(
          const MethodChannel('plugins.flutter.io/path_provider'),
          (_) async => temp.path);
      messenger.setMockMethodCallHandler(
          const MethodChannel('hollow/save_sheet'), (call) async {
        calls.add(call);
        if (call.method == failing) throw PlatformException(code: 'save_failed');
        if (call.method == 'close') sheetOpen?.complete();
        if (call.method == 'photosAccess') {
          await accessAsked?.future;
          return access;
        }
        if (call.method == 'photos') {
          await photosGate?.future;
          return intoPhotos;
        }
        if (call.method != 'pick' && call.method != 'save') return null;
        await sheetOpen?.future;
        return sheetOpen != null && call.method == 'save' ? null : answer;
      });
    });
    tearDown(() {
      FlutterMemoryAllocations.instance.removeListener(onObject);
      debugMobileMediaPlatform = null;
      AtRest.debugRead = null;
      AtRest.debugReadRange = null;
      api.convertFails = false;
      temp.deleteSync(recursive: true);
    });

    /// Pumps until [done]. The fake clock moves at most 36 s; past that only real
    /// time does, as long as the file work behind [done] needs on a loaded machine.
    /// Fails for a step that never comes, at once when no Save is left to take it.
    Future<void> until(WidgetTester tester, bool Function() done) async {
      final real = Stopwatch()..start();
      for (var i = 0; !done(); i++) {
        if (openSaves.isEmpty) {
          fail('the save ended before the awaited step; calls: ${methods()}');
        }
        if (real.elapsed > const Duration(seconds: 60)) {
          fail('the awaited step never came; calls so far: ${methods()}');
        }
        await tester.pump(
            i < 60 ? const Duration(milliseconds: 600) : Duration.zero);
        await Future<void>.delayed(const Duration(milliseconds: 20));
      }
    }

    /// Runs [body] as [platform], where real files and the fake clock both move,
    /// then waits for the Saves it started to end and reads what they said.
    Future<void> phone(WidgetTester tester, TargetPlatform platform,
        Future<void> Function() body) async {
      debugDefaultTargetPlatformOverride = platform;
      try {
        await tester.runAsync(() async {
          await body();
          await until(tester, () => openSaves.isEmpty);
          // Read in the very frame that builds the toast: its few seconds run on
          // the real clock from there, which a loaded machine outlasts.
          await tester.pump();
          shown = [
            for (final m in [
              'File saved',
              kSavedToPhotos,
              kPhotosOff,
              kPhotosOffSaved,
              kPhotosRestricted,
              kPhotosRestrictedSaved,
              kSaveBusy,
            ])
              if (find.text(m).evaluate().isNotEmpty) m,
          ];
          saidSaved = shown.contains('File saved');
        });
        await drain(tester);
        await tester.pumpWidget(const SizedBox());
        // Only after a failure: a fetch still polling ends once its overlay
        // goes, so the next test's Save is not taken for a second tap.
        if (openSaves.isNotEmpty) {
          await tester.runAsync(
              () => Future<void>.delayed(const Duration(milliseconds: 700)));
        }
      } finally {
        debugDefaultTargetPlatformOverride = null;
      }
    }

    // Not on screen, though not paused: a paused test binding stops its clock.
    const leaving = [AppLifecycleState.inactive];
    const returning = [AppLifecycleState.resumed];
    void go(WidgetTester tester, List<AppLifecycleState> states) =>
        states.forEach(tester.binding.handleAppLifecycleStateChanged);

    for (final platform in [TargetPlatform.android, TargetPlatform.iOS]) {
      final android = platform == TargetPlatform.android;
      final on = platform.name;

      testWidgets('$on: no sheet and no plain copy over the lock cover',
          (tester) async {
        api.contextType = 'channel';
        await phone(tester, platform, () async {
          final c = await save(tester, poster);
          c.read(appLockedProvider.notifier).setLocked(true);
          c
              .read(fileTransferProvider.notifier)
              .onVaultDownloadComplete('vid', '/hollow/vault_cache/vid.mp4');
        });
        expect(api.vault, ['srv/vid']);
        expect(api.exported, isEmpty, reason: 'decrypted while locked');
        expect(calls, isEmpty, reason: 'a Save sheet over the lock cover');
      });

      // The phone locks as it comes back, after the fetch ended behind the
      // home screen.
      testWidgets('$on: a fetch that ends in the background waits for the screen',
          (tester) async {
        api
          ..contextType = 'channel'
          ..cached = '/hollow/vault_cache/vid.mp4';
        await phone(tester, platform, () async {
          go(tester, leaving);
          final c = await save(tester, poster);
          await until(tester, () => screenWaits.isNotEmpty);
          final lock = AppLifecycleListener(
              onResume: () =>
                  c.read(appLockedProvider.notifier).setLocked(true));
          expect(api.vault, ['srv/vid'], reason: 'the fetch ended');
          expect(calls, isEmpty, reason: 'a sheet opened behind the home screen');
          go(tester, returning);
          lock.dispose();
        });
        expect(api.exported, isEmpty);
        expect(calls, isEmpty);
      });

      testWidgets('$on: a picture decoded while the lock rose opens no sheet',
          (tester) async {
        final read = Completer<Uint8List>();
        var reading = false;
        Future<Uint8List> held() {
          reading = true;
          return read.future;
        }

        // Android reads the picture whole, iOS its head first.
        AtRest.debugRead = (_) => held();
        AtRest.debugReadRange = (_, _, _) => held();
        await phone(tester, platform, () async {
          final c = await save(
              tester,
              const FileAttachment(
                fileId: 'f1',
                fileName: 'cat.webp',
                fileExt: 'webp',
                mimeType: 'image/webp',
                sizeBytes: 9000,
                isImage: true,
                totalChunks: 0,
                isComplete: true,
                diskPath: '/hollow/files/f1.webp',
              ));
          await until(tester, () => reading);
          c.read(appLockedProvider.notifier).setLocked(true);
          read.complete(Uint8List(40));
        });
        AtRest.debugRead = null;
        // iOS asked about Photos before the lock rose; nothing came after it.
        expect(methods(), android ? isEmpty : ['photosAccess']);
        expect(temp.listSync(), isEmpty);
      });

      testWidgets('$on: a picture is not even read while locked', (tester) async {
        var reads = 0;
        AtRest.debugRead = (_) async {
          reads++;
          return Uint8List(40);
        };
        await phone(tester, platform, () async {
          await tester.pumpWidget(const SizedBox());
          final c = ProviderContainer(overrides: hollowTestOverrides());
          c.read(appLockedProvider.notifier).setLocked(true);
          expect(
              await saveFromPhone(
                  c,
                  const FileAttachment(
                    fileId: 'f1',
                    fileName: 'cat.webp',
                    fileExt: 'webp',
                    mimeType: 'image/webp',
                    sizeBytes: 9000,
                    isImage: true,
                    totalChunks: 0,
                    isComplete: true,
                    diskPath: '/hollow/files/f1.webp',
                  )),
              same(PhoneSave.nothing));
          c.dispose();
        });
        AtRest.debugRead = null;
        expect(reads, 0);
        expect(calls, isEmpty);
      });

      testWidgets('$on: a vaulted video leaves as a file, never through memory',
          (tester) async {
        api
          ..contextType = 'channel'
          ..cached = '/hollow/vault_cache/vid.mp4';
        // AtRest.read is not mocked: reading the video whole would throw here.
        await phone(tester, platform, () async {
          await save(tester, poster);
          await until(tester,
              () => methods().contains(android ? 'finish' : 'photos'));
        });
        expect(shown, [android ? 'File saved' : kSavedToPhotos]);
        expect(picker.suggested, isEmpty);
        if (android) {
          expect(calls.first.arguments, {'name': 'holiday.mp4'});
          expect(methods(), ['pick', 'write', 'write', 'write', 'finish']);
          expect(written(), api.plain.length);
          expect(api.exported, isEmpty, reason: 'a plain copy of our own');
        } else {
          final (from, staged) = api.exported.single;
          expect(from, '/hollow/vault_cache/vid.mp4');
          expect(staged, startsWith(temp.path));
          expect(staged, endsWith('/holiday.mp4'));
          expect(methods(), ['photosAccess', 'photos']);
          expect(calls.last.arguments, {'path': staged, 'video': true});
        }
        expect(temp.listSync(), isEmpty, reason: 'the plain copy goes');
      });

      testWidgets('$on: a cancelled sheet leaves no plain copy and no toast',
          (tester) async {
        answer = null;
        await phone(tester, platform, () async {
          await save(tester, pdf);
          await until(tester, () => calls.isNotEmpty);
        });
        expect(saidSaved, isFalse);
        expect(methods(), [android ? 'pick' : 'save']);
        expect(temp.listSync(), isEmpty);
      });
    }

    testWidgets('android: a lock that rose behind the picker holds the writing',
        (tester) async {
      sheetOpen = Completer<void>();
      await phone(tester, TargetPlatform.android, () async {
        final c = await save(tester, pdf);
        await until(tester, () => calls.isNotEmpty);
        final lock = AppLifecycleListener(
            onResume: () => c.read(appLockedProvider.notifier).setLocked(true));
        screenWaits.clear();
        go(tester, leaving);
        // The answer arrives before the resume that raises the lock.
        sheetOpen!.complete();
        await until(tester, () => screenWaits.isNotEmpty);
        go(tester, returning);
        await until(tester, () => lockListeners > 0);
        lock.dispose();
        expect(methods(), ['pick'], reason: 'decrypted while locked');
        c.read(appLockedProvider.notifier).setLocked(false);
        await until(tester, () => methods().contains('finish'));
        expect(written(), api.plain.length);
      });
    });

    testWidgets('android: a write that fails gives the document up',
        (tester) async {
      failing = 'write';
      await phone(tester, TargetPlatform.android, () async {
        await save(tester, pdf);
        await until(tester, () => methods().contains('drop'));
      });
      expect(saidSaved, isFalse);
      expect(methods(), ['pick', 'write', 'drop']);
    });

    // A file from a storage node can be gigabytes, a picture too.
    testWidgets('android: a large WebP is copied a piece at a time as it is',
        (tester) async {
      final big = File('${temp.path}/big.webp');
      big.openSync(mode: FileMode.write)
        ..truncateSync(40 * 1024 * 1024)
        ..closeSync();
      var whole = 0;
      AtRest.debugRead = (_) async {
        whole++;
        return Uint8List(40);
      };
      await phone(tester, TargetPlatform.android, () async {
        await save(
            tester,
            FileAttachment(
              fileId: 'big',
              fileName: 'scan.png',
              fileExt: 'webp',
              mimeType: 'image/webp',
              sizeBytes: 40 * 1024 * 1024,
              isImage: true,
              totalChunks: 0,
              isComplete: true,
              diskPath: big.path,
            ));
        await until(tester, () => methods().contains('finish'));
      });
      expect(whole, 0);
      expect(api.converted, isEmpty);
      expect(calls.first.arguments, {'name': 'scan.webp'});
      expect(written(), api.plain.length);
    });

    // The media budget may run while the sheet is open, and the bytes are read
    // only after it (merge review of the storage epic, finding 3).
    group('the file being saved is held', () {
      late List<(String, bool)> holds;
      setUp(() {
        holds = [];
        AtRest.debugHold = (path, held) {
          holds.add((path, held));
          calls.add(MethodCall(held ? 'hold' : 'let go'));
        };
      });
      tearDown(() => AtRest.debugHold = null);

      for (final (how, answered, fails, steps) in [
        ('to its last byte', true, null,
            ['hold', 'pick', 'write', 'write', 'write', 'finish', 'let go']),
        ('until the sheet is cancelled', false, null,
            ['hold', 'pick', 'let go']),
        ('until a write fails', true, 'write',
            ['hold', 'pick', 'write', 'drop', 'let go']),
        ('until the sheet fails', true, 'pick', ['hold', 'pick', 'let go']),
      ]) {
        testWidgets('android: $how', (tester) async {
          if (!answered) answer = null;
          failing = fails;
          await phone(tester, TargetPlatform.android, () async {
            await save(tester, pdf);
            await until(tester, () => methods().contains('let go'));
          });
          expect(methods(), steps);
          expect(holds.toSet(),
              {('/hollow/files/f1.pdf', true), ('/hollow/files/f1.pdf', false)});
        });
      }
    });

    testWidgets('iOS: a lock that rose while the copy was decrypted opens no sheet',
        (tester) async {
      api.exporting = Completer<void>();
      await phone(tester, TargetPlatform.iOS, () async {
        final c = await save(tester, pdf);
        await until(tester, () => api.exportStarted);
        c.read(appLockedProvider.notifier).setLocked(true);
        api.exporting!.complete();
      });
      expect(api.exported, hasLength(1));
      expect(calls, isEmpty, reason: 'a Save sheet over the lock cover');
      expect(temp.listSync(), isEmpty, reason: 'the plain copy goes');
    });

    testWidgets('iOS: the lock closes an open sheet', (tester) async {
      sheetOpen = Completer<void>();
      await phone(tester, TargetPlatform.iOS, () async {
        final c = await save(tester, pdf);
        await until(tester, () => calls.isNotEmpty);
        c.read(appLockedProvider.notifier).setLocked(true);
        await until(tester, () => methods().contains('close'));
      });
      expect(methods(), ['save', 'close']);
      expect(temp.listSync(), isEmpty);
    });

    /// A received picture stored as WebP, still or moving.
    FileAttachment picture(String name) => FileAttachment(
          fileId: 'p-$name',
          fileName: name,
          fileExt: 'webp',
          mimeType: 'image/webp',
          sizeBytes: 9000,
          isImage: true,
          totalChunks: 0,
          isComplete: true,
          diskPath: '/hollow/files/p.webp',
        );
    FileAttachment video(String name) => FileAttachment(
          fileId: 'v-$name',
          fileName: name,
          fileExt: name.split('.').last,
          mimeType: '',
          sizeBytes: 2500000,
          isImage: false,
          totalChunks: 0,
          isComplete: true,
          diskPath: '/hollow/files/v',
        );
    Uint8List webp({required bool animated}) {
      final b = Uint8List(40);
      b.setAll(0, 'RIFF'.codeUnits);
      b.setAll(8, 'WEBPVP8X'.codeUnits);
      b[16] = 10;
      b[20] = animated ? 0x02 : 0;
      return b;
    }

    /// The staged file [method] was handed.
    String stagedFor(String method) =>
        (calls.firstWhere((c) => c.method == method).arguments as Map)['path']
            as String;

    /// The stored file every read of [path] sees, whole or a piece at a time.
    void stored(Uint8List bytes) {
      AtRest.debugRead = (_) async => bytes;
      AtRest.debugReadRange = (_, offset, len) async => Uint8List.sublistView(
          bytes,
          offset.clamp(0, bytes.length),
          (offset + len).clamp(0, bytes.length));
    }

    // Photos takes a picture only as our own re-encode, which Rust writes
    // straight into the stage.
    for (final (name, animated, kept) in [
      ('cat.png', false, 'png'),
      ('cat.gif', true, 'gif'),
      ('cat.jpg', false, 'jpg'),
      ('cat.jpeg', false, 'jpg'),
      ('cat.jpg', true, 'gif'),
    ]) {
      final what = animated ? 'moving' : 'still';
      testWidgets(
          'iOS: a $what picture sent as $name goes to Photos as '
          '${kept.toUpperCase()}', (tester) async {
        stored(webp(animated: animated));
        await phone(tester, TargetPlatform.iOS, () async {
          await save(tester, picture(name));
          await until(tester, () => methods().contains('photos'));
        });
        expect(methods(), ['photosAccess', 'photos']);
        expect(stagedFor('photos'), endsWith('/cat.$kept'));
        expect((calls.last.arguments as Map)['video'], isFalse);
        expect(api.converted, [kept]);
        expect(api.exported, isEmpty, reason: 'the stored bytes never stage');
        expect(shown, [kSavedToPhotos]);
        expect(temp.listSync(), isEmpty, reason: 'the plain copy goes');
      });
    }

    testWidgets('iOS: a stored picture that is not WebP is re-encoded too',
        (tester) async {
      stored(Uint8List.fromList([0xFF, 0xD8, 0xFF, 0xE0, ...List.filled(40, 0)]));
      await phone(tester, TargetPlatform.iOS, () async {
        await save(
            tester,
            const FileAttachment(
              fileId: 'pj',
              fileName: 'photo.jpg',
              fileExt: 'jpg',
              mimeType: 'image/jpeg',
              sizeBytes: 9000,
              isImage: true,
              totalChunks: 0,
              isComplete: true,
              diskPath: '/hollow/files/pj.jpg',
            ));
        await until(tester, () => methods().contains('photos'));
      });
      expect(api.converted, ['jpg']);
      expect(api.exported, isEmpty);
      expect(stagedFor('photos'), endsWith('/photo.jpg'));
    });

    // REVIEW rr: Photos takes only bytes our image gate re-encoded.
    testWidgets('RR iOS: a still picture the gate refused never reaches Photos',
        (tester) async {
      AtRest.debugRead = (_) async => webp(animated: false);
      api.convertFails = true;
      await phone(tester, TargetPlatform.iOS, () async {
        await save(tester, picture('cat.jpg'));
        await until(tester, () => methods().contains('photos') || methods().contains('save'));
      });
      AtRest.debugRead = null;
      api.convertFails = false;
      expect(methods(), isNot(contains('photos')),
          reason: 'the sender raw bytes went to Photos after the gate refused them');
    });

    testWidgets('RR iOS: a moving picture the gate refused never reaches Photos',
        (tester) async {
      AtRest.debugRead = (_) async => webp(animated: true);
      api.convertFails = true;
      await phone(tester, TargetPlatform.iOS, () async {
        await save(tester, picture('cat.gif'));
        await until(tester, () => methods().contains('photos') || methods().contains('save'));
      });
      AtRest.debugRead = null;
      api.convertFails = false;
      expect(methods(), isNot(contains('photos')),
          reason: 'the sender raw WebP went to Photos after the gate refused it');
    });

    testWidgets('RR iOS: a stored non-WebP picture reaches Photos only re-encoded',
        (tester) async {
      await phone(tester, TargetPlatform.iOS, () async {
        await save(
            tester,
            const FileAttachment(
              fileId: 'pj',
              fileName: 'photo.jpg',
              fileExt: 'jpg',
              mimeType: 'image/jpeg',
              sizeBytes: 9000,
              isImage: true,
              totalChunks: 0,
              isComplete: true,
              diskPath: '/hollow/files/pj.jpg',
            ));
        await until(tester, () => methods().contains('photos') || methods().contains('save'));
      });
      final toPhotos = methods().contains('photos');
      expect(toPhotos && api.converted.isEmpty, isFalse,
          reason: 'raw sender JPEG handed to Photos, no gate re-encode');
    });

    // Refused or failed: the Files sheet takes what it took before Photos.
    for (final animated in [false, true]) {
      final what = animated ? 'moving' : 'still';
      testWidgets(
          'iOS: a $what picture that will not convert goes to the Files sheet '
          'as before', (tester) async {
        stored(webp(animated: animated));
        api.convertFails = true;
        await phone(tester, TargetPlatform.iOS, () async {
          await save(tester, picture('cat.gif'));
          await until(tester, () => methods().contains('save'));
        });
        api.convertFails = false;
        expect(methods(), ['photosAccess', 'save']);
        expect(stagedFor('save'), endsWith('/cat.webp'));
        expect(shown, ['File saved']);
        expect(temp.listSync(), isEmpty, reason: 'both stages go');
      });
    }

    // Review nit: every check slot taken is no reason to leave Photos, and
    // saying "File saved" for a Files save the person did not ask for misled.
    testWidgets('iOS: a picture the checks are too busy for says so and saves '
        'nothing', (tester) async {
      stored(webp(animated: false));
      api.convertFails = true;
      api.convertError = kSaveBusy;
      await phone(tester, TargetPlatform.iOS, () async {
        await save(tester, picture('cat.png'));
        await until(tester, () => api.convertStarted);
      });
      api.convertFails = false;
      api.convertError = 'Hollow is busy checking other pictures.';
      expect(methods(), ['photosAccess'], reason: 'no Files sheet, no Photos');
      expect(shown, [kSaveBusy]);
      expect(temp.listSync(), isEmpty);
    });

    testWidgets(
        'iOS: a stored picture that is not WebP and will not convert goes to '
        'the Files sheet as it is', (tester) async {
      stored(Uint8List.fromList([0xFF, 0xD8, 0xFF, 0xE0, ...List.filled(40, 0)]));
      api.convertFails = true;
      await phone(tester, TargetPlatform.iOS, () async {
        await save(
            tester,
            const FileAttachment(
              fileId: 'pj',
              fileName: 'photo.jpg',
              fileExt: 'jpg',
              mimeType: 'image/jpeg',
              sizeBytes: 9000,
              isImage: true,
              totalChunks: 0,
              isComplete: true,
              diskPath: '/hollow/files/pj.jpg',
            ));
        await until(tester, () => methods().contains('save'));
      });
      expect(methods(), ['photosAccess', 'save']);
      expect(stagedFor('save'), endsWith('/photo.jpg'));
      expect(shown, ['File saved']);
    });

    testWidgets('iOS: a lock that rose during the conversion opens nothing',
        (tester) async {
      stored(webp(animated: true));
      api.converting = Completer<void>();
      await phone(tester, TargetPlatform.iOS, () async {
        final c = await save(tester, picture('cat.gif'));
        await until(tester, () => api.convertStarted);
        c.read(appLockedProvider.notifier).setLocked(true);
        api.converting!.complete();
      });
      expect(methods(), ['photosAccess']);
      expect(shown, isEmpty);
      expect(temp.listSync(), isEmpty, reason: 'the converted copy goes');
    });

    testWidgets('iOS: a slow conversion says the picture is being prepared',
        (tester) async {
      stored(webp(animated: true));
      api.converting = Completer<void>();
      var preparing = false;
      // The threshold's timer is ours to run: a fixed real sleep raced it when
      // the machine was loaded.
      Duration? after;
      void Function()? elapse;
      debugPreparingTimer = (d, callback) {
        after = d;
        elapse = callback;
        return Timer(const Duration(days: 1), () {});
      };
      addTearDown(() => debugPreparingTimer = Timer.new);
      await phone(tester, TargetPlatform.iOS, () async {
        await save(tester, picture('cat.gif'));
        await until(tester, () => api.convertStarted && elapse != null);
        await tester.pump();
        expect(find.text(kPreparingPicture), findsNothing,
            reason: 'a quick conversion says nothing');
        expect(after, kPreparingAfter);
        elapse!();
        await until(
            tester, () => find.text(kPreparingPicture).evaluate().isNotEmpty);
        preparing = find.text(kPreparingPicture).evaluate().isNotEmpty;
        api.converting!.complete();
        await until(tester, () => methods().contains('photos'));
      });
      expect(preparing, isTrue);
      expect(shown, [kSavedToPhotos], reason: 'the result replaces it');
    });

    for (final (where, accessAnswer, photosAnswer) in [
      ('before the save', 'restricted', 'saved'),
      ('during the save', 'granted', 'restricted'),
    ]) {
      testWidgets(
          'iOS: Photos the device forbids ($where) goes to Files without '
          'pointing at a setting', (tester) async {
        access = accessAnswer;
        intoPhotos = photosAnswer;
        await phone(tester, TargetPlatform.iOS, () async {
          await save(tester, video('clip.mp4'));
          await until(tester, () => methods().contains('save'));
        });
        expect(methods().last, 'save');
        expect(shown, [kPhotosRestrictedSaved]);
        expect(kPhotosRestrictedSaved, isNot(contains('Settings')));
      });
    }

    for (final name in ['clip.webm', 'clip.mkv', 'notes.mp3']) {
      testWidgets('iOS: $name goes to the Files sheet without asking Photos',
          (tester) async {
        await phone(tester, TargetPlatform.iOS, () async {
          await save(tester, video(name));
          await until(tester, () => calls.isNotEmpty);
        });
        expect(methods(), ['save']);
        expect(shown, ['File saved']);
      });
    }

    testWidgets('iOS: a video Photos will not take goes to the Files sheet',
        (tester) async {
      intoPhotos = 'refused';
      await phone(tester, TargetPlatform.iOS, () async {
        await save(tester, video('clip.mp4'));
        await until(tester, () => methods().contains('save'));
      });
      expect(methods(), ['photosAccess', 'photos', 'save']);
      expect(stagedFor('save'), stagedFor('photos'), reason: 'one plain copy');
      expect(api.exported, hasLength(1));
      expect(shown, ['File saved']);
      expect(temp.listSync(), isEmpty);
    });

    for (final saved in [true, false]) {
      final cancelled = saved ? '' : ' (cancelled)';
      testWidgets(
          'iOS: Photos access off still saves through Files and says where '
          'to turn it on$cancelled', (tester) async {
        access = 'denied';
        if (!saved) answer = null;
        AtRest.debugRead = (_) async => webp(animated: true);
        await phone(tester, TargetPlatform.iOS, () async {
          await save(tester, picture('cat.gif'));
          await until(tester, () => methods().contains('save'));
        });
        AtRest.debugRead = null;
        expect(methods(), ['photosAccess', 'save']);
        expect(stagedFor('save'), endsWith('/cat.webp'),
            reason: 'Files keeps a moving WebP as it is');
        expect(api.converted, isEmpty);
        expect(shown, [saved ? kPhotosOffSaved : kPhotosOff]);
        expect(temp.listSync(), isEmpty);
      });
    }

    for (final what in ['a video', 'a picture']) {
      testWidgets(
          'iOS: a lock that rose behind the Photos prompt decrypts nothing ($what)',
          (tester) async {
        var reads = 0;
        AtRest.debugRead = (_) async {
          reads++;
          return webp(animated: true);
        };
        accessAsked = Completer<void>();
        await phone(tester, TargetPlatform.iOS, () async {
          final c = await save(
              tester, what == 'a video' ? video('clip.mp4') : picture('cat.gif'));
          await until(tester, () => calls.isNotEmpty);
          c.read(appLockedProvider.notifier).setLocked(true);
          accessAsked!.complete();
        });
        AtRest.debugRead = null;
        expect(methods(), ['photosAccess']);
        expect(api.exported, isEmpty, reason: 'decrypted while locked');
        expect(reads, 0, reason: 'read whole while locked');
        expect(api.converted, isEmpty);
        expect(shown, isEmpty);
        expect(temp.listSync(), isEmpty);
      });
    }

    testWidgets('iOS: a lock that rose while Photos refused opens no sheet',
        (tester) async {
      intoPhotos = 'refused';
      photosGate = Completer<void>();
      await phone(tester, TargetPlatform.iOS, () async {
        final c = await save(tester, video('clip.mp4'));
        await until(tester, () => methods().contains('photos'));
        c.read(appLockedProvider.notifier).setLocked(true);
        photosGate!.complete();
      });
      expect(methods(), ['photosAccess', 'photos']);
      expect(temp.listSync(), isEmpty);
    });

    testWidgets('android: a picture and a video never ask about Photos',
        (tester) async {
      AtRest.debugRead = (_) async => webp(animated: true);
      await phone(tester, TargetPlatform.android, () async {
        await save(tester, picture('cat.gif'));
        await until(tester, () => methods().contains('finish'));
      });
      AtRest.debugRead = null;
      expect(methods().where((m) => m.startsWith('photos')), isEmpty);
      expect(calls.first.arguments, {'name': 'cat.webp'});
      expect(api.converted, isEmpty);
    });

    testWidgets('the sweep takes only the stages a killed app left',
        (tester) async {
      final dead = Directory('${temp.path}/.save_5')..createSync();
      final other = Directory('${temp.path}/vthumb')..createSync();
      await tester.runAsync(sweepStaleSaveStages);
      expect(dead.existsSync(), isFalse);
      expect(other.existsSync(), isTrue);
      other.deleteSync();
    });

    for (final landed in [true, false]) {
      testWidgets(
          'the card\'s ${landed ? 'Save' : 'Download'} is a 44 px target that looks the same',
          (tester) async {
        final button = find.descendant(
            of: find.byType(FileAttachmentWidget),
            matching: find.byType(HollowPressable));
        final glyph =
            find.descendant(of: button, matching: find.byType(Icon));
        final path = landed ? '/hollow/files/f1.pdf' : null;

        debugMobileMediaPlatform = false;
        await pump(tester, diskPath: path);
        final desktopCard = tester.getRect(find.byType(FileAttachmentWidget));
        final desktopGlyph = tester.getRect(glyph);
        expect(tester.getSize(button), const Size(26, 26));

        debugMobileMediaPlatform = true;
        await tester.pumpWidget(const SizedBox());
        await pump(tester, diskPath: path);
        expect(tester.getSize(button), const Size(44, 44));
        expect(tester.getRect(find.byType(FileAttachmentWidget)), desktopCard);
        expect(tester.getRect(glyph), desktopGlyph);
      });
    }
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
  test('channel surfaces download only through saveOrDownloadAttachment', () {
    for (final path in [
      'lib/src/ui/chat/channel_chat_pane.dart',
      'lib/src/ui/mobile/mobile_chat_route.dart',
    ]) {
      final src = File(path).readAsStringSync();
      expect(src, contains('saveOrDownloadAttachment('), reason: path);
      expect(src, isNot(contains('requestFileFromPeer(')), reason: path);
    }
  });

  // Each of these once had a Save of its own, and a vaulted video left
  // through it as its preview picture.
  test('chat and archive surfaces save only through saveAttachment', () {
    for (final path in [
      'lib/src/ui/chat/chat_pane.dart',
      'lib/src/ui/chat/channel_chat_pane.dart',
      'lib/src/ui/mobile/mobile_chat_route.dart',
      'lib/src/ui/mobile/mobile_archive_viewer_route.dart',
      'lib/src/ui/mobile/mobile_imported_archive_viewer_route.dart',
      'lib/src/ui/archive/archive_message_viewer.dart',
      'lib/src/ui/archive/imported_archives_view.dart',
      'lib/src/ui/archive/shared/archive_file_actions.dart',
    ]) {
      final src = File(path).readAsStringSync();
      // `saveFromViewer` is saveAttachment that says when nothing is here yet.
      expect(src, matches(RegExp(r'\b(saveAttachment|saveFromViewer)\(')),
          reason: path);
      for (final own in ['exportAttachmentTo(', 'phoneSaveCopy(', 'pickSavePathFor(']) {
        expect(src, isNot(contains(own)), reason: '$path $own');
      }
    }
  });
}
