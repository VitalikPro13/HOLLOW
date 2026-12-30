import 'dart:async';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/saved_messages_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/chat/file_attachment_widget.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/ui/chat/file_card_status.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/dialogs/storage_node_exit_guard.dart';

import '../helpers/test_app.dart';

/// S7's own-post lines, the receiver's "not there yet", the refusal lines of a
/// large file our node does not carry (staging and toasts 13/13b) and the quit
/// guard. Invented content only; FFI mocked.
///
/// Output: build/ui_screenshots/s7/*.png
const _friend = '12D3KooWFriendAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAHx7Q2mPa';

class _Api implements RustLibApi {
  Map<String, node_api.PlacementFfi> rows = {};
  node_api.BusyFfi busy = const node_api.BusyFfi(sealing: 0, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 0);

  @override
  List<node_api.PlacementFfi> crateApiStorageNodeStorageNodePlacements(
          {required List<String> fileIds}) =>
      [for (final f in fileIds) if (rows[f] != null) rows[f]!];

  @override
  node_api.BusyFfi crateApiStorageNodeStorageNodeBusy() => busy;

  @override
  Future<storage_api.StoredFileInfo?> crateApiStorageGetFileMetadata(
          {required String fileId}) async =>
      storage_api.StoredFileInfo(
        fileId: fileId,
        fileName: 'x',
        fileExt: 'zip',
        mimeType: '',
        sizeBytes: BigInt.one,
        chunkCount: 0,
        chunksReceived: 0,
        isImage: false,
        contextType: 'dm',
        contextId: _friend,
        senderId: 'me',
        isMine: true,
        createdAt: 1,
      );

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      null;

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  Future<Uint8List?> crateApiStorageGetAvatar({required String peerId}) async =>
      null;

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

node_api.PlacementFfi _row(String fid, String state,
        {String? why,
        int sent = 0,
        int total = 0,
        bool nodeOnly = false,
        bool declined = false}) =>
    node_api.PlacementFfi(
      fileId: fid,
      state: state,
      why: why,
      sent: BigInt.from(sent),
      total: BigInt.from(total),
      nodeOnly: nodeOnly,
      friendDeclined: declined,
      friendUnanswered: false,
    );

FileAttachment _file(String fid, String name, int mb) => FileAttachment(
      fileId: fid,
      fileName: name,
      fileExt: name.split('.').last,
      mimeType: '',
      sizeBytes: mb << 20,
      isImage: false,
      totalChunks: 0,
      isComplete: true,
    );

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final sep = Platform.pathSeparator;
  final outDir =
      '${Directory.current.path}${sep}build${sep}ui_screenshots${sep}s7';
  final api = _Api();

  setUpAll(() async {
    RustLib.initMock(api: api);
    final lucide =
        await rootBundle.load('packages/lucide_icons_flutter/assets/lucide.ttf');
    await (FontLoader('packages/lucide_icons_flutter/Lucide')
          ..addFont(Future.value(lucide)))
        .load();
    final families = <String, List<ByteData>>{};
    for (final face in Directory('assets/fonts').listSync()) {
      final name = face.uri.pathSegments.last;
      if (!name.endsWith('.ttf')) continue;
      final family = name.startsWith('Onest')
          ? 'Onest'
          : name.startsWith('GeistMono')
              ? 'GeistMono'
              : null;
      if (family == null) continue;
      final bytes = File(face.path).readAsBytesSync();
      families.putIfAbsent(family, () => []).add(ByteData.view(bytes.buffer));
    }
    for (final e in families.entries) {
      final loader = FontLoader(e.key);
      for (final b in e.value) {
        loader.addFont(Future.value(b));
      }
      await loader.load();
    }
  });

  Future<void> capture(WidgetTester tester, String name) async {
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      final image = await boundary.toImage();
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      if (data == null) return;
      final file = File('$outDir$sep$name.png');
      file.parent.createSync(recursive: true);
      file.writeAsBytesSync(data.buffer.asUint8List());
    });
  }

  Future<void> settle(WidgetTester tester) async {
    for (var i = 0; i < 5; i++) {
      await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 40)));
      await tester.pump(const Duration(milliseconds: 100));
    }
  }

  late BuildContext host;
  Future<void> pump(WidgetTester tester, Size size, Widget body,
      {bool light = false}) async {
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(() {
      tester.view.resetPhysicalSize();
      tester.view.resetDevicePixelRatio();
    });
    await tester.pumpWidget(ProviderScope(
      key: UniqueKey(),
      overrides: hollowTestOverrides(extra: [
        savedMessagesPeerIdProvider.overrideWithValue('me'),
      ]),
      child: RepaintBoundary(
        key: shotKey,
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
          home: Scaffold(
            body: Builder(builder: (context) {
              host = context;
              final hollow = HollowTheme.of(context);
              return ColoredBox(
                color: hollow.background,
                child: SizedBox.expand(child: body),
              );
            }),
          ),
        ),
      ),
    ));
    await settle(tester);
  }

  /// A labelled grid of cards, one per state.
  Widget grid(List<(String, Widget)> cells) => Builder(builder: (context) {
        final hollow = HollowTheme.of(context);
        return Padding(
          padding: const EdgeInsets.all(HollowSpacing.lg),
          child: Wrap(
            spacing: HollowSpacing.xl,
            runSpacing: HollowSpacing.lg,
            children: [
              for (final (label, card) in cells)
                SizedBox(
                  width: 300,
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Text(label,
                          style: HollowTypography.monoSmall
                              .copyWith(color: hollow.textTertiary)),
                      const SizedBox(height: HollowSpacing.xs),
                      card,
                    ],
                  ),
                ),
            ],
          ),
        );
      });

  final ownStates = <(String, node_api.PlacementFfi Function(String))>[
    ('1 uploading', (f) => _row(f, 'uploading', sent: 38, total: 100)),
    ('2 node-only uploading',
        (f) => _row(f, 'uploading', sent: 71, total: 100, nodeOnly: true)),
    ('3 placed', (f) => _row(f, 'placed')),
    ('4 unreachable', (f) => _row(f, 'waiting', why: 'unreachable')),
    ('5 full', (f) => _row(f, 'waiting', why: 'full')),
    ('6 daily', (f) => _row(f, 'waiting', why: 'daily')),
    ('7 too big, node-only',
        (f) => _row(f, 'failed', why: 'too_big', nodeOnly: true)),
    ('8 refused', (f) => _row(f, 'waiting', why: 'refused')),
    ('9 failed', (f) => _row(f, 'failed', why: 'local')),
    ('9 failed, node-only',
        (f) => _row(f, 'failed', why: 'local', nodeOnly: true)),
    ('18 declined', (f) => _row(f, 'placed', nodeOnly: true, declined: true)),
    ('dropped, node-only',
        (f) => _row(f, 'dropped', why: 'node_changed', nodeOnly: true)),
    ('key changed', (f) => _row(f, 'waiting', why: 'key_changed')),
  ];

  for (final light in [false, true]) {
    testWidgets('own post lines (${light ? 'light' : 'dark'})', (tester) async {
      final cells = <(String, Widget)>[];
      api.rows = {};
      for (var i = 0; i < ownStates.length; i++) {
        final fid = 'own$i';
        api.rows[fid] = ownStates[i].$2(fid);
        cells.add((
          ownStates[i].$1,
          FileAttachmentWidget(
              attachment: _file(fid, 'Studio session raw takes.zip', 212),
              isMine: true),
        ));
      }
      await pump(tester, const Size(1340, 760), grid(cells), light: light);
      await capture(tester, 'own_lines_${light ? 'light' : 'dark'}');
    });
  }

  testWidgets('receiver lines', (tester) async {
    await pump(
        tester,
        const Size(720, 340),
        grid([
          for (final label in [
            '10 node pending',
            '11 own node pending',
            '12 our node waits for a friend',
            '13 our node is not set',
          ])
            (
              label,
              FileAttachmentWidget(
                attachment: FileAttachment(
                  fileId: 'r$label',
                  fileName: 'Studio session raw takes.zip',
                  fileExt: 'zip',
                  mimeType: '',
                  sizeBytes: 212 << 20,
                  isImage: false,
                  totalChunks: 0,
                ),
              ),
            ),
        ]));
    final c = ProviderScope.containerOf(host);
    c.read(fileTransferProvider.notifier)
      ..onFileAvailability(
          'r10 node pending', FileAvailabilityState.nodePending, _friend)
      ..onFileAvailability(
          'r11 own node pending', FileAvailabilityState.ownNodePending, '')
      ..onFileAvailability('r12 our node waits for a friend',
          FileAvailabilityState.waiting, _friend)
      ..onFileAvailability('r13 our node is not set',
          FileAvailabilityState.ownNodeUnset, _friend);
    await settle(tester);
    await capture(tester, 'receiver_lines');
  });

  const file = 'Studio session raw takes.zip';
  final refusals = <String, String>{
    for (final why in [
      'over_limit',
      'node_down',
      'node_full',
      'no_space',
      'declined',
      'not_offered',
      'home_only',
      'no_node',
    ])
      'refused_$why': largeFileRefusedNotice(
          fileName: file,
          why: why,
          limitBytes: 100 << 20,
          friendName: 'Ada Lovelace'),
    'refused_too_big_to_clean': largeFileRefusedNotice(
        fileName: 'Panorama, full size.tif',
        why: 'too_big_to_clean',
        limitBytes: 256 << 20,
        friendName: 'Ada Lovelace'),
    'refused_several': filesTooLargeNotice(3),
    'refused_several_node': nodeFilesRefusedNotice(3),
    'toast_too_big_to_clean': notSentLine(
        'storage_node:too_big_to_clean', friendName: () => 'Ada Lovelace'),
    'toast_13': notSentLine(
        'storage_node:route_changed', friendName: () => 'Ada Lovelace'),
    'toast_13b': notSentLine(
        'storage_node:route_changed_friend', friendName: () => 'Ada Lovelace'),
  };
  for (final (look, light, phone) in [
    ('desktop_dark', false, false),
    ('phone_light', true, true),
    ('desktop_light', true, false),
    ('phone_dark', false, true),
  ]) {
    for (final e in refusals.entries) {
      testWidgets('${e.key} $look', (tester) async {
        await pump(tester, phone ? const Size(375, 640) : const Size(900, 600),
            const SizedBox.expand(),
            light: light);
        HollowToast.show(host, e.value, duration: const Duration(seconds: 30));
        await settle(tester);
        await capture(tester, '${e.key}_$look');
        await tester.pump(const Duration(seconds: 31));
        await tester.pumpAndSettle();
      });
    }
  }

  for (final (name, busy, restart, phone) in [
    ('quit_copying', const node_api.BusyFfi(sealing: 0, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 1, firstPeer: _friend), false, false),
    ('quit_saved', const node_api.BusyFfi(sealing: 0, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 1, firstPeer: 'me'), false, false),
    ('quit_sealing', const node_api.BusyFfi(sealing: 1, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 0), false, false),
    ('quit_waiting', const node_api.BusyFfi(sealing: 0, sealingLastTry: 0, waiting: 1, nodeOnlyCopying: 0), false, false),
    ('update_sealing', const node_api.BusyFfi(sealing: 1, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 0), true, false),
    ('update_copying_narrow', const node_api.BusyFfi(sealing: 0, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 1, firstPeer: _friend), true, true),
  ]) {
    testWidgets('exit guard $name', (tester) async {
      api.busy = busy;
      await pump(tester, phone ? const Size(375, 640) : const Size(900, 600),
          const SizedBox.expand());
      unawaited(confirmExitWhileStorageBusy(host, restart: restart));
      await settle(tester);
      await capture(tester, 'exit_guard_$name');
    });
  }
}
