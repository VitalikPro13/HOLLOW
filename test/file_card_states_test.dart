import 'dart:io';

import 'package:flutter/gestures.dart' show PointerDeviceKind;
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/file_attachment_widget.dart';
import 'package:hollow/src/ui/chat/file_card_status.dart';
import 'package:hollow/src/ui/chat/message_action_bar.dart';

import 'helpers/test_app.dart';

/// Honest file card states (tmp.txt item 1).
///
/// A file whose bytes are not on disk used to show one Download button that
/// could silently do nothing. These are the four things the card may now say
/// instead, and the control that goes with each. The strings are a contract:
/// the fleet journey asserts them verbatim, so they are written out here in
/// full rather than composed from the constants they came from.
void main() {
  const fileId = 'file-1';
  const holder = 'a1b2c3d4e5f6a7b8c9d0';

  FileAttachment attachment({int? expiredAt, bool nodePinned = false}) =>
      FileAttachment(
        fileId: fileId,
        fileName: 'report.pdf',
        fileExt: 'pdf',
        mimeType: 'application/pdf',
        sizeBytes: 620000,
        isImage: false,
        totalChunks: 0,
        expiredAt: expiredAt,
        nodePinned: nodePinned,
      );

  FileTransferState transfer({
    FileAvailabilityState? availability,
    bool isComplete = false,
  }) =>
      FileTransferState(
        fileId: fileId,
        fileName: 'report.pdf',
        sizeBytes: 620000,
        totalChunks: 0,
        isComplete: isComplete,
        availability: availability,
      );

  // The real resolver, with no profiles loaded: this is how a MASTER id
  // becomes a name, and how it falls back when we have never seen a profile.
  String realNameOf(String master) => displayNameFor(const {}, master);

  FileCardStatus statusFor(FileTransferState? t,
          {int? expiredAt,
          String Function(String) nameOf = _namedHolder}) =>
      fileCardStatus(
        attachment: attachment(expiredAt: expiredAt),
        transfer: t,
        nameOf: nameOf,
      );

  group('fileCardStatus: the four states', () {
    test('1. nothing known is the Download button, with no caption', () {
      final s = statusFor(null);
      expect(s.control, FileCardControl.download);
      expect(s.caption, isNull);
    });

    test('R. a request out and unanswered is a busy control', () {
      final s = statusFor(transfer(
        availability: const FileAvailabilityState(
            state: FileAvailabilityState.requesting, peerId: holder),
      ));
      expect(s.control, FileCardControl.busy);
      expect(s.caption, 'Requesting...');
    });

    test('2. a queued ask in a channel names no one', () {
      final s = statusFor(transfer(
        availability: const FileAvailabilityState(
            state: FileAvailabilityState.waiting, peerId: ''),
      ));
      expect(s.control, FileCardControl.none);
      expect(s.caption, 'Waiting for a peer who has this file');
    });

    test('2. a queued ask in a DM names the one person who can serve it', () {
      final s = statusFor(
        transfer(
          availability: const FileAvailabilityState(
              state: FileAvailabilityState.waiting, peerId: holder),
        ),
        nameOf: (_) => 'probe-a',
      );
      expect(s.control, FileCardControl.none);
      expect(s.caption,
          'probe-a is offline. Hollow will fetch it when they return.');
    });

    test('2. an unresolved DM peer falls back to its short id', () {
      final s = statusFor(
        transfer(
          availability: const FileAvailabilityState(
              state: FileAvailabilityState.waiting, peerId: holder),
        ),
        nameOf: realNameOf,
      );
      expect(s.caption,
          'a1b2…f6a7b8c9d0 is offline. Hollow will fetch it when they return.');
    });

    test('3. a holder that answered "I do not have it" is named', () {
      final s = statusFor(
        transfer(
          availability: const FileAvailabilityState(
              state: FileAvailabilityState.gone, peerId: holder),
        ),
        nameOf: (_) => 'probe-a',
      );
      expect(s.control, FileCardControl.none);
      expect(s.caption, 'probe-a no longer has this file');
    });

    test('3. an unresolved holder falls back to its short id', () {
      final s = statusFor(
        transfer(
          availability: const FileAvailabilityState(
              state: FileAvailabilityState.gone, peerId: holder),
        ),
        nameOf: realNameOf,
      );
      expect(s.caption, 'a1b2…f6a7b8c9d0 no longer has this file');
    });

    test('4. retention removal is final, and says whose policy it was', () {
      final s = statusFor(null, expiredAt: 1757000000);
      expect(s.control, FileCardControl.none);
      expect(s.caption, "Removed by this server's retention policy");
    });

    test('4. the event says expired before the row is reloaded', () {
      // The row's own flag lands a beat later (the event reloads the chat).
      final s = statusFor(transfer(
        availability: const FileAvailabilityState(
            state: FileAvailabilityState.expired, peerId: ''),
      ));
      expect(s.control, FileCardControl.none);
      expect(s.caption, "Removed by this server's retention policy");
    });

    test('an unknown state from a newer Rust reads as nothing known', () {
      final s = statusFor(transfer(
        availability:
            const FileAvailabilityState(state: 'teleporting', peerId: holder),
      ));
      expect(s.control, FileCardControl.download);
      expect(s.caption, isNull);
    });
  });

  group('fileCardStatus: precedence', () {
    // A node-pinned file (a newer Hollow also put it on a storage node) is an
    // ordinary pullable card: only once a pull found no holder does it ask for
    // an update, with the control and bar action that state always has.
    FileCardStatus pinned(FileTransferState? t, {int? expiredAt}) =>
        fileCardStatus(
          attachment: attachment(expiredAt: expiredAt, nodePinned: true),
          transfer: t,
          nameOf: _namedHolder,
        );
    FileBarAction pinnedBar(FileTransferState? t) => fileBarAction(
        attachment: attachment(nodePinned: true), transfer: t);
    FileTransferState walk(String state) => transfer(
        availability: FileAvailabilityState(state: state, peerId: holder));

    test('a node-pinned file with nothing known is the Download button', () {
      expect(pinned(null), const FileCardStatus(control: FileCardControl.download));
      expect(pinnedBar(null), FileBarAction.download);
    });

    test('a node-pinned file being asked for is busy', () {
      expect(pinned(walk(FileAvailabilityState.requesting)).control,
          FileCardControl.busy);
      expect(pinned(walk(FileAvailabilityState.requesting)).caption,
          'Requesting...');
    });

    test('a node-pinned file whose author is offline asks for an update', () {
      final s = pinned(walk(FileAvailabilityState.waiting));
      expect(s.control, FileCardControl.none);
      expect(s.caption, 'Update Hollow to download this file');
      expect(pinnedBar(walk(FileAvailabilityState.waiting)),
          FileBarAction.stopWaiting,
          reason: 'the queued ask still fetches it when the author returns');
    });

    test('a node-pinned file its author no longer has asks for an update', () {
      final s = pinned(walk(FileAvailabilityState.gone));
      expect(s.control, FileCardControl.none);
      expect(s.caption, 'Update Hollow to download this file');
      expect(pinnedBar(walk(FileAvailabilityState.gone)), FileBarAction.tryAgain);
    });

    test('expired beats node-pinned', () {
      expect(pinned(null, expiredAt: 1757000000).caption,
          "Removed by this server's retention policy");
      expect(pinned(walk(FileAvailabilityState.expired)).caption,
          "Removed by this server's retention policy");
    });

    test('a file that is not node-pinned never asks for an update', () {
      expect(statusFor(walk(FileAvailabilityState.waiting)).caption,
          isNot('Update Hollow to download this file'));
    });

    test('a message menu offers Download for any file but an expired one', () {
      expect(attachmentDownloadable(attachment()), isTrue);
      expect(attachmentDownloadable(attachment(nodePinned: true)), isTrue);
      expect(attachmentDownloadable(attachment(expiredAt: 1757000000)), isFalse);
    });

    test('every message menu asks attachmentDownloadable before offering Download',
        () {
      for (final (path, fn) in [
        ('lib/src/ui/chat/chat_pane.dart', 'VoidCallback? _downloadFor('),
        ('lib/src/ui/chat/channel_chat_pane.dart', 'VoidCallback? _downloadFor('),
        ('lib/src/ui/mobile/mobile_chat_route.dart',
            'VoidCallback? _downloadActionFor('),
      ]) {
        final src = File(path).readAsStringSync().replaceAll('\r\n', '\n');
        final start = src.indexOf(fn);
        expect(start, isNonNegative, reason: '$path lost $fn');
        final body = src.substring(start, src.indexOf('return () ', start));
        expect(body, contains('!attachmentDownloadable(attachment)'),
            reason: '$path offers Download for an expired file');
      }
    });

    test('expired beats an availability state', () {
      final s = statusFor(
        transfer(
          availability: const FileAvailabilityState(
              state: FileAvailabilityState.requesting, peerId: holder),
        ),
        expiredAt: 1757000000,
      );
      expect(s.control, FileCardControl.none);
      expect(s.caption, "Removed by this server's retention policy");
    });
  });

  group('the transfer row', () {
    ProviderContainer container() {
      final c = ProviderContainer();
      addTearDown(c.dispose);
      return c;
    }

    test('an availability event creates a row when there is none', () {
      final c = container();
      c
          .read(fileTransferProvider.notifier)
          .onFileAvailability(fileId, FileAvailabilityState.waiting, holder);
      final row = c.read(fileTransferProvider)[fileId];
      expect(row?.availability?.state, FileAvailabilityState.waiting);
      expect(row?.availability?.peerId, holder);
    });

    test('progress clears it: bytes are moving, the explanation is over', () {
      final c = container();
      final n = c.read(fileTransferProvider.notifier);
      n.onFileHeaderReceived(
          fileId: fileId, fileName: 'report.pdf', sizeBytes: 620000,
          isImage: false);
      n.onFileAvailability(fileId, FileAvailabilityState.requesting, holder);
      n.onFileProgress(fileId, 1, 4);
      n.onFileProgress(fileId, 2, 4);
      expect(c.read(fileTransferProvider)[fileId]?.availability, isNull);
    });

    test('completion clears it', () {
      final c = container();
      final n = c.read(fileTransferProvider.notifier);
      n.onFileAvailability(fileId, FileAvailabilityState.waiting, holder);
      n.onFileCompleted(fileId, 'C:/files/report.pdf');
      expect(c.read(fileTransferProvider)[fileId]?.availability, isNull);
    });

    test('a header for a file we were asking about is the positive answer', () {
      final c = container();
      final n = c.read(fileTransferProvider.notifier);
      n.onFileAvailability(fileId, FileAvailabilityState.requesting, holder);
      n.onFileHeaderReceived(
          fileId: fileId, fileName: 'report.pdf', sizeBytes: 620000,
          isImage: false);
      expect(c.read(fileTransferProvider)[fileId]?.availability, isNull);
    });

    test('asking again lifts a stale auto-download-gate pin', () {
      final c = container();
      final n = c.read(fileTransferProvider.notifier);
      n.markDeclined(fileId);
      expect(c.read(fileTransferProvider)[fileId]?.declined, isTrue);
      n.onFileAvailability(fileId, FileAvailabilityState.requesting, holder);
      expect(c.read(fileTransferProvider)[fileId]?.declined, isFalse);
    });

    test('a completed file is never re-explained', () {
      final c = container();
      final n = c.read(fileTransferProvider.notifier);
      n.onFileCompleted(fileId, 'C:/files/report.pdf');
      n.onFileAvailability(fileId, FileAvailabilityState.gone, holder);
      expect(c.read(fileTransferProvider)[fileId]?.availability, isNull);
    });
  });

  group('a download that stops coming', () {
    late ProviderContainer c;
    late FileTransferNotifier n;
    FileTransferState row() => c.read(fileTransferProvider)[fileId]!;
    setUp(() {
      c = ProviderContainer();
      addTearDown(c.dispose);
      n = c.read(fileTransferProvider.notifier);
      n.onFileHeaderReceived(
          fileId: fileId, fileName: 'report.pdf', sizeBytes: 620000,
          isImage: false);
      n.onFileProgress(fileId, 2, 4);
      expect(row().isDownloading, isTrue);
    });

    for (final state in [
      FileAvailabilityState.waiting,
      FileAvailabilityState.gone,
      FileAvailabilityState.expired,
      FileAvailabilityState.cut,
    ]) {
      test('"$state" ends it, and bytes that come after all start it again', () {
        n.onFileAvailability(fileId, state, '');
        expect(row().isDownloading, isFalse);
        expect(row().progress, 0);
        expect(row().totalChunks, 0, reason: 'a video reads it as under way');
        expect(row().fileName, 'report.pdf');

        n.onFileProgress(fileId, 1, 8);
        expect(row().isDownloading, isTrue);
        expect(row().progress, 1 / 8);
        expect(row().availability, isNull);
      });

      test('"$state" changes nothing for a file that landed', () {
        n.onFileCompleted(fileId, '/files/report.pdf');
        final landed = row();
        n.onFileAvailability(fileId, state, '');
        expect(row(), same(landed));
      });
    }

    test('a request on its way keeps the download as it stands', () {
      n.onFileAvailability(fileId, FileAvailabilityState.requesting, holder);
      expect(row().isDownloading, isTrue);
      expect(row().progress, 0.5);
    });

    test('a failure ends it', () {
      n.onFileFailed(fileId, 'bad bytes');
      expect(row().isDownloading, isFalse);
      expect(row().totalChunks, 0, reason: 'a video reads it as under way');
    });

    test('one that was cut offers Download, on the card and in the bar', () {
      n.onFileAvailability(fileId, FileAvailabilityState.cut, '');
      final card = statusFor(row(),
          nameOf: (_) => fail('nobody is behind a cut download'));
      expect(card.control, FileCardControl.download);
      expect(card.caption, isNull);
      expect(fileBarAction(attachment: attachment(), transfer: row()),
          FileBarAction.download);
    });
  });

  group('the hover bar mirrors the card', () {
    FileBarAction actionFor(FileTransferState? t, {int? expiredAt}) =>
        fileBarAction(
          attachment: attachment(expiredAt: expiredAt),
          transfer: t,
        );

    test('nothing known offers Download', () {
      expect(actionFor(null), FileBarAction.download);
      expect(fileBarActionLabel(FileBarAction.download), 'Download');
    });


    test('requesting offers the stop control', () {
      expect(
        actionFor(transfer(
          availability: const FileAvailabilityState(
              state: FileAvailabilityState.requesting, peerId: holder),
        )),
        FileBarAction.stopWaiting,
      );
      expect(fileBarActionLabel(FileBarAction.stopWaiting),
          'Stop waiting for this file');
    });

    test('waiting offers the stop control, in a DM and in a channel', () {
      for (final peer in [holder, '']) {
        expect(
          actionFor(transfer(
            availability: FileAvailabilityState(
                state: FileAvailabilityState.waiting, peerId: peer),
          )),
          FileBarAction.stopWaiting,
        );
      }
    });

    test('gone offers Try again: an explicit ask re-walks the holders', () {
      expect(
        actionFor(transfer(
          availability: const FileAvailabilityState(
              state: FileAvailabilityState.gone, peerId: holder),
        )),
        FileBarAction.tryAgain,
      );
      expect(fileBarActionLabel(FileBarAction.tryAgain), 'Try again');
    });

    test('expired offers nothing at all', () {
      expect(actionFor(null, expiredAt: 1757000000), FileBarAction.none);
      expect(
        actionFor(transfer(
          availability: const FileAvailabilityState(
              state: FileAvailabilityState.expired, peerId: ''),
        )),
        FileBarAction.none,
      );
    });

    test('a surface may keep its own word for the plain action', () {
      expect(fileBarActionLabel(FileBarAction.download, download: 'Save File'),
          'Save File');
      // The two honest states read the same everywhere.
      expect(
          fileBarActionLabel(FileBarAction.stopWaiting, download: 'Save File'),
          'Stop waiting for this file');
    });
  });

  group('the More menu of the hover bar', () {
    Future<void> hoverMessage(
      WidgetTester tester, {
      FileTransferState? row,
      int? expiredAt,
      bool nodePinned = false,
    }) async {
      await tester.pumpWidget(
        ProviderScope(
          overrides: hollowTestOverrides(extra: [
            fileTransferProvider.overrideWith(
              () => _SeededTransfers(row == null ? {} : {fileId: row}),
            ),
          ]),
          child: MaterialApp(
            debugShowCheckedModeBanner: false,
            theme: HollowThemeData.dark(),
            home: Scaffold(
              body: Center(
                child: MessageHoverWrapper(
                  isMe: false,
                  messageId: 'm-1',
                  currentText: 'here is the file',
                  onDownload: () {},
                  fileAttachment:
                      attachment(expiredAt: expiredAt, nodePinned: nodePinned),
                  child: const Text('here is the file'),
                ),
              ),
            ),
          ),
        ),
      );
      await tester.pump();

      final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
      await mouse.addPointer(location: Offset.zero);
      addTearDown(mouse.removePointer);
      await tester.pump();
      await mouse.moveTo(tester.getCenter(find.text('here is the file')));
      // Not pumpAndSettle: the tooltip and the bar keep timers running.
      await tester.pump();
      // The file action lives on the card and in this menu, not on the bar.
      await tester.tap(find.bySemanticsLabel('More message actions'));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 300));
    }

    testWidgets('nothing known: the plain Download action', (tester) async {
      final handle = tester.ensureSemantics();
      await hoverMessage(tester);

      expect(find.bySemanticsLabel('Download'), findsWidgets);
      expect(find.bySemanticsLabel('Stop waiting for this file'), findsNothing);
      handle.dispose();
    });

    testWidgets('waiting: a stop control, and no Download to re-ask with',
        (tester) async {
      final handle = tester.ensureSemantics();
      await hoverMessage(
        tester,
        row: transfer(
          availability: const FileAvailabilityState(
              state: FileAvailabilityState.waiting, peerId: holder),
        ),
      );

      expect(find.bySemanticsLabel('Stop waiting for this file'), findsWidgets);
      expect(find.bySemanticsLabel('Download'), findsNothing);
      handle.dispose();
    });

    testWidgets('gone: Try again, because an explicit ask really re-walks',
        (tester) async {
      final handle = tester.ensureSemantics();
      await hoverMessage(
        tester,
        row: transfer(
          availability: const FileAvailabilityState(
              state: FileAvailabilityState.gone, peerId: holder),
        ),
      );

      expect(find.bySemanticsLabel('Try again'), findsWidgets);
      expect(find.bySemanticsLabel('Download'), findsNothing);
      handle.dispose();
    });

    testWidgets('node-pinned: Download, like any file', (tester) async {
      final handle = tester.ensureSemantics();
      await hoverMessage(tester, nodePinned: true);

      expect(find.bySemanticsLabel('Download'), findsWidgets);
      handle.dispose();
    });

    testWidgets('expired: no file action at all', (tester) async {
      final handle = tester.ensureSemantics();
      await hoverMessage(tester, expiredAt: 1757000000);

      expect(find.bySemanticsLabel('Download'), findsNothing);
      expect(find.bySemanticsLabel('Try again'), findsNothing);
      expect(find.bySemanticsLabel('Stop waiting for this file'), findsNothing);
      handle.dispose();
    });
  });

  group('the card itself', () {
    Future<void> pumpCard(
      WidgetTester tester, {
      FileTransferState? row,
      int? expiredAt,
      bool nodePinned = false,
    }) async {
      await tester.pumpWidget(
        ProviderScope(
          overrides: hollowTestOverrides(extra: [
            fileTransferProvider.overrideWith(
              () => _SeededTransfers(row == null ? {} : {fileId: row}),
            ),
          ]),
          child: MaterialApp(
            debugShowCheckedModeBanner: false,
            theme: HollowThemeData.dark(),
            home: Scaffold(
              body: Center(
                child: FileAttachmentWidget(
                    attachment:
                        attachment(expiredAt: expiredAt, nodePinned: nodePinned)),
              ),
            ),
          ),
        ),
      );
      // Not pumpAndSettle: the busy state runs a spinner that never settles.
      await tester.pump();
    }

    testWidgets('nothing known: the Download button, no caption',
        (tester) async {
      final handle = tester.ensureSemantics();
      await pumpCard(tester);

      expect(find.bySemanticsLabel('Download report.pdf'), findsWidgets);
      expect(find.text('Waiting for a peer who has this file'), findsNothing);
      expect(find.byType(CircularProgressIndicator), findsNothing);
      handle.dispose();
    });

    testWidgets('requesting: a busy indicator, and nothing to tap',
        (tester) async {
      final handle = tester.ensureSemantics();
      await pumpCard(
        tester,
        row: transfer(
          availability: const FileAvailabilityState(
              state: FileAvailabilityState.requesting, peerId: holder),
        ),
      );

      expect(find.text('Requesting...'), findsOneWidget);
      expect(find.byType(CircularProgressIndicator), findsOneWidget);
      expect(find.bySemanticsLabel('Download report.pdf'), findsNothing);
      handle.dispose();
    });

    testWidgets('waiting in a channel: the caption, and nothing to tap',
        (tester) async {
      final handle = tester.ensureSemantics();
      await pumpCard(
        tester,
        row: transfer(
          availability: const FileAvailabilityState(
              state: FileAvailabilityState.waiting, peerId: ''),
        ),
      );

      expect(find.text('Waiting for a peer who has this file'), findsOneWidget);
      expect(find.bySemanticsLabel('Download report.pdf'), findsNothing);
      handle.dispose();
    });

    testWidgets('waiting in a DM names the peer, short id when unresolved',
        (tester) async {
      final handle = tester.ensureSemantics();
      await pumpCard(
        tester,
        row: transfer(
          availability: const FileAvailabilityState(
              state: FileAvailabilityState.waiting, peerId: holder),
        ),
      );

      expect(
        find.text('a1b2…f6a7b8c9d0 is offline. Hollow will fetch it when they '
            'return.'),
        findsOneWidget,
      );
      expect(find.bySemanticsLabel('Download report.pdf'), findsNothing);
      handle.dispose();
    });

    testWidgets('gone: the holder is named, and nothing to tap',
        (tester) async {
      final handle = tester.ensureSemantics();
      await pumpCard(
        tester,
        row: transfer(
          availability: const FileAvailabilityState(
              state: FileAvailabilityState.gone, peerId: holder),
        ),
      );

      expect(find.text('a1b2…f6a7b8c9d0 no longer has this file'), findsOneWidget);
      expect(find.bySemanticsLabel('Download report.pdf'), findsNothing);
      handle.dispose();
    });

    testWidgets('expired: the retention wording, and nothing to tap',
        (tester) async {
      final handle = tester.ensureSemantics();
      await pumpCard(tester, expiredAt: 1757000000);

      expect(find.text("Removed by this server's retention policy"),
          findsOneWidget);
      expect(find.bySemanticsLabel('Download report.pdf'), findsNothing);
      handle.dispose();
    });

    testWidgets('node-pinned: the Download button before any pull',
        (tester) async {
      final handle = tester.ensureSemantics();
      await pumpCard(tester, nodePinned: true);
      expect(find.bySemanticsLabel('Download report.pdf'), findsOneWidget);
      expect(find.text('Update Hollow to download this file'), findsNothing);
      handle.dispose();
    });

    testWidgets('node-pinned: the update wording once its author is offline',
        (tester) async {
      final handle = tester.ensureSemantics();
      await pumpCard(
        tester,
        nodePinned: true,
        row: transfer(
          availability: const FileAvailabilityState(
              state: FileAvailabilityState.waiting, peerId: holder),
        ),
      );
      expect(find.text('Update Hollow to download this file'), findsOneWidget);
      expect(find.bySemanticsLabel('Download report.pdf'), findsNothing);
      handle.dispose();
    });

  });
}

/// The name a card shows when the profile IS known.
String _namedHolder(String master) => 'probe-a';

class _SeededTransfers extends FileTransferNotifier {
  final Map<String, FileTransferState> seed;
  _SeededTransfers(this.seed);

  @override
  Map<String, FileTransferState> build() => seed;
}
