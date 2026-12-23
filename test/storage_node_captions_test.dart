// e16-s7 (D02, D03, toasts): the line under our own post while its copy goes
// to our storage node, the receiver's "not there yet", and the four refusal
// toasts.

import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/storage_placement_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/file_attachment_widget.dart';
import 'package:hollow/src/ui/chat/file_card_status.dart';
import 'package:hollow/src/ui/chat/own_placement_line.dart';
import 'package:hollow/src/ui/components/hollow_text_link.dart';

import 'helpers/test_app.dart';

const _fid = 'f1';
const _friend = '12D3KooWFriendAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA0123456789';

class _Api implements RustLibApi {
  List<node_api.PlacementFfi> rows = const [];
  storage_api.StoredFileInfo? meta;
  final retried = <String>[];
  int placementReads = 0;

  @override
  List<node_api.PlacementFfi> crateApiStorageNodeStorageNodePlacements(
      {required List<String> fileIds}) {
    placementReads++;
    return [for (final r in rows) if (fileIds.contains(r.fileId)) r];
  }

  @override
  bool crateApiStorageNodeStorageNodeRetryPlacement({required String fileId}) {
    retried.add(fileId);
    return true;
  }

  @override
  Future<storage_api.StoredFileInfo?> crateApiStorageGetFileMetadata(
          {required String fileId}) async =>
      meta;

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  Future<Uint8List?> crateApiStorageGetAvatar({required String peerId}) async =>
      null;

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

node_api.PlacementFfi _row(String state,
        {String? why,
        int sent = 0,
        int total = 0,
        bool nodeOnly = false,
        bool declined = false,
        bool unanswered = false}) =>
    node_api.PlacementFfi(
      fileId: _fid,
      state: state,
      why: why,
      sent: BigInt.from(sent),
      total: BigInt.from(total),
      nodeOnly: nodeOnly,
      friendDeclined: declined,
      friendUnanswered: unanswered,
    );

storage_api.StoredFileInfo _meta() =>
    storage_api.StoredFileInfo(
      fileId: _fid,
      fileName: 'Archive.zip',
      fileExt: 'zip',
      mimeType: 'application/zip',
      sizeBytes: BigInt.from(200 << 20),
      chunkCount: 0,
      chunksReceived: 0,
      isImage: false,
      contextType: 'dm',
      contextId: _friend,
      senderId: 'me',
      isMine: true,
      createdAt: 1,
    );

const _attachment = FileAttachment(
  fileId: _fid,
  fileName: 'Archive.zip',
  fileExt: 'zip',
  mimeType: 'application/zip',
  sizeBytes: 200 << 20,
  isImage: false,
  totalChunks: 0,
);

OwnPlacementStatus? _status(String state,
        {String? why,
        int sent = 0,
        int total = 0,
        bool nodeOnly = false,
        bool declined = false,
        bool unanswered = false}) =>
    ownPlacementStatus(
      state: state,
      why: why,
      sent: BigInt.from(sent),
      total: BigInt.from(total),
      nodeOnly: nodeOnly,
      friendDeclined: declined,
      friendUnanswered: unanswered,
      friendName: () => 'Ada',
    );

void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api
      ..rows = const []
      ..meta = null
      ..retried.clear()
      ..placementReads = 0;
  });

  group('own post line (strings 1-9, 18)', () {
    test('copying, with progress while bytes move', () {
      expect(_status('queued')!.caption, 'Copying to your storage node');
      final up = _status('uploading', sent: 25, total: 100)!;
      expect(up.caption, 'Copying to your storage node');
      expect(up.progress, 0.25);
      expect(_status('uploading', nodeOnly: true)!.caption,
          "Copying to your storage node. Keep Hollow open until it's done.");
    });

    test('placed is the settled state', () {
      final s = _status('placed')!;
      expect(s.caption, 'On your storage node');
      expect(s.settled, isTrue);
      expect(s.action, OwnPlacementAction.none);
    });

    test('16: a node-only post waits for the friend to accept our node', () {
      final s = _status('placed', nodeOnly: true, unanswered: true)!;
      expect(s.caption,
          'On your storage node. Ada gets this file once they accept your offer.');
      expect(s.settled, isFalse);
      expect(s.action, OwnPlacementAction.none);
      expect(_status('uploading', nodeOnly: true, unanswered: true)!.caption,
          "Copying to your storage node. Keep Hollow open until it's done.",
          reason: 'the copy comes first');
      expect(_status('placed', unanswered: true)!.caption,
          'On your storage node',
          reason: 'a friend with their own copy needs no accept');
    });

    test('waiting names why and promises the retry', () {
      expect(_status('waiting', why: 'unreachable')!.caption,
          "Your storage node isn't answering. Hollow will try again.");
      expect(_status('waiting', why: 'full')!.caption,
          'Your storage node has no room right now. Hollow will try again.');
      expect(_status('waiting', why: 'daily')!.caption,
          "Your storage node's daily upload limit is used up. Hollow will try again tomorrow.");
      expect(_status('waiting', why: 'something_new')!.caption,
          'Copying to your storage node');
    });

    test('dead ends: too big, refused, failed with Try again', () {
      final big = _status('failed', why: 'too_big')!;
      expect(big.caption, 'This file is too big for your storage node');
      expect(big.action, OwnPlacementAction.none);
      expect(_status('waiting', why: 'refused')!.caption,
          "Your storage node doesn't accept uploads from this device");
      final failed = _status('failed', why: 'local')!;
      expect(failed.caption,
          "Hollow couldn't copy this file to your storage node");
      expect(failed.action, OwnPlacementAction.tryAgain);
    });

    test('a node-only dead end says why with no action', () {
      expect(_status('failed', why: 'too_big', nodeOnly: true)!.caption,
          'This file is too big for your storage node');
      for (final s in [
        _status('failed', why: 'too_big', nodeOnly: true)!,
        _status('failed', why: 'refused', nodeOnly: true)!,
        _status('waiting', why: 'refused', nodeOnly: true)!,
      ]) {
        expect(s.action, OwnPlacementAction.none, reason: s.caption);
      }
      // A retry can still work for a local failure.
      expect(_status('failed', why: 'local', nodeOnly: true)!.action,
          OwnPlacementAction.tryAgain);
    });

    test('a decline after the send (18) wins over the upload state', () {
      final s = _status('placed', nodeOnly: true, declined: true)!;
      expect(s.caption,
          "Ada doesn't use your storage node, so they can't get this file");
      expect(s.action, OwnPlacementAction.none);
      // A decline only matters for a node-only post.
      expect(_status('placed', declined: true)!.caption, 'On your storage node');
    });

    test("a new node key says S6's words; dropped says nothing", () {
      expect(_status('waiting', why: 'key_changed')!.caption,
          'Your storage node has a new key. Check it in Settings.');
      expect(_status('dropped'), isNull);
      expect(_status('unknown_state'), isNull);
    });

    test('a dropped node-only post shows why', () {
      final s = _status('dropped', why: 'node_changed', nodeOnly: true)!;
      expect(s.caption, "Hollow couldn't copy this file to your storage node");
      // A dropped job never resumes: no Try again.
      expect(s.action, OwnPlacementAction.none);
    });
  });

  group('receiver card (strings 10, 11)', () {
    FileCardStatus statusFor(String state) => fileCardStatus(
          attachment: _attachment,
          transfer: FileTransferState(
            fileId: _fid,
            fileName: 'Archive.zip',
            sizeBytes: 1,
            totalChunks: 0,
            availability:
                FileAvailabilityState(state: state, peerId: _friend),
          ),
          nameOf: (_) => 'Ada',
        );

    test('not on the node yet, named or ours', () {
      expect(statusFor(FileAvailabilityState.nodePending).caption,
          "Not on Ada's storage node yet. Hollow will try again.");
      expect(statusFor(FileAvailabilityState.ownNodePending).caption,
          'Not on your storage node yet. Hollow will try again.');
      expect(statusFor(FileAvailabilityState.nodePending).control,
          FileCardControl.none);
    });

    test("S9: a node on the author's home network says so, with Try again", () {
      expect(statusFor(FileAvailabilityState.nodeHome).caption,
          "Ada's storage node is on their home network, so you can't reach it from here.");
      expect(statusFor(FileAvailabilityState.nodeHome).control,
          FileCardControl.retry);
    });

    test('the hover bar offers Try again (a tap re-arms one ask)', () {
      const t = FileTransferState(
        fileId: _fid,
        fileName: 'Archive.zip',
        sizeBytes: 1,
        totalChunks: 0,
        availability: FileAvailabilityState(
            state: FileAvailabilityState.ownNodePending, peerId: ''),
      );
      expect(fileBarAction(attachment: _attachment, transfer: t),
          FileBarAction.tryAgain);
    });
  });

  group('refusal toasts (13, 13b, 15, 19)', () {
    test('each large-path code has its words; others none', () {
      String? t(String code) => storageNodeSendFailureToast(code, () => 'Ada');
      expect(t('storage_node:route_changed'),
          "Your storage node can't take this file right now, so it wasn't sent.");
      expect(t('storage_node:route_changed_friend'),
          "Ada can't get this file from your storage node right now, so it wasn't sent.");
      expect(t('storage_node:no_space'),
          'Not enough free space to send this file.');
      expect(t('storage_node:source_changed'),
          "This file changed before Hollow could send it, so it wasn't sent.");
      // M1: the in-memory bound has its own honest line, never "could not remove".
      expect(t('storage_node:too_big_to_clean'),
          "This file wasn't sent. Hollow can't remove location and camera details from photos over 256 MB.");
      expect(t('Transfer failed'), isNull);
      expect(t('auto_download_off'), isNull);
    });
  });

  group('the line on the card', () {
    Future<WidgetRef> pump(WidgetTester tester, Widget child) async {
      late WidgetRef captured;
      await tester.pumpWidget(ProviderScope(
        overrides: hollowTestOverrides(),
        child: MaterialApp(
          theme: HollowThemeData.dark(),
          home: Scaffold(
            body: Consumer(builder: (context, ref, _) {
              captured = ref;
              return Align(alignment: Alignment.topLeft, child: child);
            }),
          ),
        ),
      ));
      await tester.pump();
      await tester.pump();
      return captured;
    }

    testWidgets('our post shows its row, read once for the batch',
        (tester) async {
      api.rows = [_row('uploading', sent: 50, total: 100)];
      await pump(
          tester,
          const Column(children: [
            FileAttachmentWidget(attachment: _attachment, isMine: true),
            FileAttachmentWidget(attachment: _attachment, isMine: true),
          ]));
      expect(find.text('Copying to your storage node'), findsNWidgets(2));
      expect(api.placementReads, 1);
    });

    testWidgets("someone else's post never asks", (tester) async {
      api.rows = [_row('placed')];
      await pump(tester,
          const FileAttachmentWidget(attachment: _attachment, isMine: false));
      expect(find.text('On your storage node'), findsNothing);
      expect(api.placementReads, 0);
    });

    testWidgets('an event moves the line without a read', (tester) async {
      api.rows = [_row('queued')];
      final ref = await pump(tester, const OwnPlacementLine(attachment: _attachment));
      expect(find.text('Copying to your storage node'), findsOneWidget);
      ref.read(ownPlacementsProvider.notifier).onEvent(
          fileId: _fid,
          state: 'placed',
          sent: BigInt.one,
          total: BigInt.one,
          nodeOnly: false);
      await tester.pump();
      expect(find.text('On your storage node'), findsOneWidget);
      expect(api.placementReads, 1);
    });

    testWidgets('Try again re-arms the row and reads it back', (tester) async {
      api.rows = [_row('failed', why: 'local')];
      await pump(tester, const OwnPlacementLine(attachment: _attachment));
      api.rows = [_row('queued')];
      await tester.tap(find.text('Try again'));
      await tester.pump();
      expect(api.retried, [_fid]);
      expect(find.text('Copying to your storage node'), findsOneWidget);
    });

    testWidgets('a node-only local failure offers Try again alone',
        (tester) async {
      api.rows = [_row('failed', why: 'local', nodeOnly: true)];
      await pump(tester, const OwnPlacementLine(attachment: _attachment));
      expect(find.text('Try again'), findsOneWidget);
      expect(find.byType(HollowTextLink), findsOneWidget);
    });

    testWidgets('a decline names the friend from the post', (tester) async {
      api.rows = [_row('placed', nodeOnly: true, declined: true)];
      api.meta = _meta();
      await pump(tester, const OwnPlacementLine(attachment: _attachment));
      await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 20)));
      await tester.pump();
      final name = displayNameFor(const {}, _friend);
      expect(
          find.text(
              "$name doesn't use your storage node, so they can't get this file"),
          findsOneWidget);
      expect(find.byType(HollowTextLink), findsNothing,
          reason: 'nothing can bring it to them');
    });
  });
}
