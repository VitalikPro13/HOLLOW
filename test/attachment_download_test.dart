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
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/media/fullscreen_media_chrome.dart';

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

  /// Holds an export open until it completes.
  Completer<void>? exporting;

  @override
  Future<BigInt> crateApiAtRestExportAtRest({
    required String srcPath,
    required String destPath,
  }) async {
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

  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    HollowToast.lockedOut = false;
    api
      ..contextType = 'dm'
      ..contentId = null
      ..cached = '';
    api.asked.clear();
    api.exporting = null;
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
      overrides: hollowTestOverrides(),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Consumer(
            builder: (context, ref, _) => GestureDetector(
              onTap: () => fromMenu
                  ? saveOrDownloadAttachment(context, ref, attachment)
                  : saveAttachment(context, ref, attachment,
                      serverId: serverId),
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

    List<String> methods() => [for (final c in calls) c.method];
    int written() => [
          for (final c in calls)
            if (c.method == 'write') (c.arguments as Uint8List).length
        ].fold(0, (a, b) => a + b);

    setUp(() {
      debugMobileMediaPlatform = true;
      answer = 'content://documents/1';
      sheetOpen = null;
      failing = null;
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
        if (call.method != 'pick' && call.method != 'save') return null;
        await sheetOpen?.future;
        return sheetOpen != null && call.method == 'save' ? null : answer;
      });
    });
    tearDown(() {
      debugMobileMediaPlatform = null;
      temp.deleteSync(recursive: true);
    });

    /// Runs [body] as [platform], where real files and the fake clock both move.
    Future<void> phone(WidgetTester tester, TargetPlatform platform,
        Future<void> Function() body) async {
      debugDefaultTargetPlatformOverride = platform;
      try {
        await tester.runAsync(body);
        await settle(tester);
        saidSaved = find.text('File saved').evaluate().isNotEmpty;
        await drain(tester);
        // A fetch still polling ends once its overlay goes, so the next test's
        // Save of the same file is not taken for a second tap.
        await tester.pumpWidget(const SizedBox());
        await tester.runAsync(
            () => Future<void>.delayed(const Duration(milliseconds: 700)));
      } finally {
        debugDefaultTargetPlatformOverride = null;
      }
    }

    Future<void> until(WidgetTester tester, bool Function() done) async {
      for (var i = 0; i < 60 && !done(); i++) {
        await tester.pump(const Duration(milliseconds: 600));
        await Future<void>.delayed(const Duration(milliseconds: 20));
      }
    }

    Future<void> aWhile(WidgetTester tester) async {
      var n = 0;
      await until(tester, () => n++ > 15);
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
          await aWhile(tester);
        });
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
          final lock = AppLifecycleListener(
              onResume: () =>
                  c.read(appLockedProvider.notifier).setLocked(true));
          await aWhile(tester);
          expect(api.vault, ['srv/vid'], reason: 'the fetch ended');
          expect(calls, isEmpty, reason: 'a sheet opened behind the home screen');
          go(tester, returning);
          await aWhile(tester);
          lock.dispose();
        });
        expect(api.exported, isEmpty);
        expect(calls, isEmpty);
      });

      testWidgets('$on: a picture decoded while the lock rose opens no sheet',
          (tester) async {
        final read = Completer<Uint8List>();
        AtRest.debugRead = (_) => read.future;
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
          c.read(appLockedProvider.notifier).setLocked(true);
          read.complete(Uint8List(40));
          await aWhile(tester);
        });
        AtRest.debugRead = null;
        expect(calls, isEmpty);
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
              isNull);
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
              () => methods().contains(android ? 'finish' : 'save'));
          await Future<void>.delayed(const Duration(milliseconds: 200));
        });
        expect(saidSaved, isTrue);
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
          expect(methods(), ['save']);
          expect(calls.single.arguments, {'path': staged});
        }
        expect(temp.listSync(), isEmpty, reason: 'the plain copy goes');
      });

      testWidgets('$on: a cancelled sheet leaves no plain copy and no toast',
          (tester) async {
        answer = null;
        await phone(tester, platform, () async {
          await save(tester, pdf);
          await until(tester, () => calls.isNotEmpty);
          await aWhile(tester);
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
        go(tester, leaving);
        // The answer arrives before the resume that raises the lock.
        sheetOpen!.complete();
        await Future<void>.delayed(const Duration(milliseconds: 100));
        go(tester, returning);
        await aWhile(tester);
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
        await aWhile(tester);
      });
      expect(saidSaved, isFalse);
      expect(methods(), ['pick', 'write', 'drop']);
    });

    testWidgets('iOS: a lock that rose while the copy was decrypted opens no sheet',
        (tester) async {
      api.exporting = Completer<void>();
      await phone(tester, TargetPlatform.iOS, () async {
        final c = await save(tester, pdf);
        c.read(appLockedProvider.notifier).setLocked(true);
        api.exporting!.complete();
        await aWhile(tester);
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
        await aWhile(tester);
      });
      expect(methods(), ['save', 'close']);
      expect(temp.listSync(), isEmpty);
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
  test('channel and archive surfaces save only through saveAttachment', () {
    for (final path in [
      'lib/src/ui/chat/channel_chat_pane.dart',
      'lib/src/ui/mobile/mobile_chat_route.dart',
      'lib/src/ui/mobile/mobile_archive_viewer_route.dart',
      'lib/src/ui/mobile/mobile_imported_archive_viewer_route.dart',
      'lib/src/ui/archive/archive_message_viewer.dart',
      'lib/src/ui/archive/imported_archives_view.dart',
      'lib/src/ui/archive/shared/archive_file_actions.dart',
    ]) {
      final src = File(path).readAsStringSync();
      expect(src, contains('saveAttachment('), reason: path);
      for (final own in ['exportAttachmentTo(', 'phoneSaveCopy(', 'pickSavePathFor(']) {
        expect(src, isNot(contains(own)), reason: '$path $own');
      }
    }
  });
}
