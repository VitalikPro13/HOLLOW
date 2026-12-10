import 'dart:async';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/file_attachment_widget.dart';

import '../helpers/test_app.dart';

/// e15-w2: a DM file over the send limit whose author is offline as a plain card, then
/// as a node-pinned card (a newer Hollow also put it on a storage node) before any pull
/// and once the pull found no holder; dark above light, in one image.
/// Output: HOLLOW_SHOT_DIR, else build/ui_screenshots/node_pinned_card.
class _Api implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final sep = Platform.pathSeparator;
  final outDir = Platform.environment['HOLLOW_SHOT_DIR'] ??
      '${Directory.current.path}${sep}build${sep}ui_screenshots${sep}node_pinned_card';

  setUpAll(() async {
    RustLib.initMock(api: _Api());
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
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
      families
          .putIfAbsent(family, () => [])
          .add(ByteData.view(File(face.path).readAsBytesSync().buffer));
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

  const offline = FileAvailabilityState(
      state: FileAvailabilityState.waiting, peerId: 'a1b2c3d4e5f6a7b8c9d0');
  String idOf(bool video, bool pinned, bool waiting) => 'w2-$video-$pinned-$waiting';

  Widget cell(ThemeData theme, bool pinned, bool waiting, {bool video = false}) => Theme(
        data: theme,
        child: Builder(
          builder: (context) => ColoredBox(
            color: Theme.of(context).scaffoldBackgroundColor,
            child: SizedBox(
              width: 400,
              height: 120,
              child: Center(
                child: FileAttachmentWidget(
                  attachment: FileAttachment(
                    fileId: idOf(video, pinned, waiting),
                    fileName: video ? 'holiday film.mkv' : 'project backup.zip',
                    fileExt: video ? 'mkv' : 'zip',
                    mimeType: video ? 'video/x-matroska' : 'application/zip',
                    sizeBytes: 1400 * 1024 * 1024,
                    isImage: false,
                    totalChunks: 0,
                    nodePinned: pinned,
                  ),
                ),
              ),
            ),
          ),
        ),
      );

  testWidgets('before | after, video and file, dark then light', (tester) async {
    tester.view.physicalSize = const Size(1200, 360);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(RepaintBoundary(
      key: shotKey,
      child: ProviderScope(
        overrides: hollowTestOverrides(extra: [
          fileTransferProvider.overrideWith(() => _Seeded({
                for (final video in [true, false])
                  for (final pinned in [true, false])
                    idOf(video, pinned, true): FileTransferState(
                      fileId: idOf(video, pinned, true),
                      fileName: 'x',
                      sizeBytes: 1400 * 1024 * 1024,
                      totalChunks: 0,
                      availability: offline,
                    ),
              })),
        ]),
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: HollowThemeData.dark(),
          home: Material(
            type: MaterialType.transparency,
            child: Column(children: [
              for (final (theme, video) in [
                (HollowThemeData.dark(), true),
                (HollowThemeData.dark(), false),
                (HollowThemeData.light(), false),
              ])
                Row(children: [
                  cell(theme, false, true, video: video),
                  cell(theme, true, false, video: video),
                  cell(theme, true, true, video: video),
                ]),
            ]),
          ),
        ),
      ),
    ));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 300));
    await capture(tester, 'node_pinned_card_states');
    // The plain card's visibility detector schedules one last update as it goes.
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });
}

class _Seeded extends FileTransferNotifier {
  final Map<String, FileTransferState> seed;
  _Seeded(this.seed);

  @override
  Map<String, FileTransferState> build() => seed;
}
