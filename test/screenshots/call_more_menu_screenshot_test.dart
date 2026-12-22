import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/call/call_stage_bar.dart';
import 'package:hollow/src/ui/call/call_stage_data.dart';
import 'package:hollow/src/ui/call/call_stage_sources.dart';

import '../helpers/test_app.dart';

/// The call bar's More menu while watching a share, both themes: the share
/// audio panel between the items, judged against the items' edges.
///
/// Output dir: $HOLLOW_SHOT_DIR, falling back to build/ui_screenshots.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('shot');
  final sep = Platform.pathSeparator;
  final outDir = Platform.environment['HOLLOW_SHOT_DIR'] ??
      '${Directory.current.path}${sep}build${sep}ui_screenshots';

  setUpAll(() async {
    final lucide = await rootBundle
        .load('packages/lucide_icons_flutter/assets/lucide.ttf');
    await (FontLoader('packages/lucide_icons_flutter/Lucide')
          ..addFont(Future.value(lucide)))
        .load();
    for (final family in ['Onest', 'GeistMono']) {
      final loader = FontLoader(family);
      for (final face in Directory('assets/fonts').listSync()) {
        final name = face.uri.pathSegments.last;
        if (!name.startsWith(family) || !name.endsWith('.ttf')) continue;
        final bytes = File(face.path).readAsBytesSync();
        loader.addFont(Future.value(ByteData.view(bytes.buffer)));
      }
      await loader.load();
    }
  });

  for (final dark in [true, false]) {
    final themeName = dark ? 'dark' : 'light';
    testWidgets('More menu while watching, $themeName', (tester) async {
      tester.view.physicalSize = const Size(1600, 900);
      tester.view.devicePixelRatio = 2.0;
      addTearDown(tester.view.reset);
      await tester.pumpWidget(ProviderScope(
        overrides: hollowTestOverrides(),
        child: RepaintBoundary(
          key: shotKey,
          child: MaterialApp(
            debugShowCheckedModeBanner: false,
            theme: dark ? HollowThemeData.dark() : HollowThemeData.light(),
            home: Builder(
              builder: (context) => Scaffold(
                backgroundColor: HollowTheme.of(context).background,
                body: Align(
                  alignment: Alignment.bottomCenter,
                  child: CallStageBar(
                    model: CallBarModel(
                      startedAt: DateTime.now(),
                      muted: false,
                      deafened: false,
                      onMute: () {},
                      onDeafen: () {},
                      cameraOn: false,
                      onCamera: () {},
                      sharing: false,
                      onShare: () {},
                      layout: null,
                      onLayout: null,
                      fullscreen: false,
                      onFullscreen: () {},
                      watched: const [
                        CallShare(
                          owner: 'mira',
                          master: 'mira',
                          isMine: false,
                          name: 'Mira',
                          watched: true,
                        ),
                      ],
                      leaveLabel: 'Leave the call',
                      onLeave: () {},
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
      ));
      await tester.pump();
      await tester.tap(find.byWidgetPredicate(
          (w) => w is CallToggleButton && w.label == 'More'));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 400));
      final boundary =
          tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
      await tester.runAsync(() async {
        final image = await boundary.toImage(pixelRatio: 2.0);
        final data = await image.toByteData(format: ui.ImageByteFormat.png);
        image.dispose();
        if (data == null) return;
        final file = File('$outDir${sep}call-more-menu-$themeName.png');
        file.parent.createSync(recursive: true);
        file.writeAsBytesSync(data.buffer.asUint8List());
      });
      // The More menu is desktop only: no touch padding on the switch.
    }, variant: TargetPlatformVariant.only(TargetPlatform.windows));
  }

  testWidgets('DM peer menu, dark', (tester) async {
    tester.view.physicalSize = const Size(1200, 700);
    tester.view.devicePixelRatio = 2.0;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(),
      child: RepaintBoundary(
        key: shotKey,
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: HollowThemeData.dark(),
          home: Builder(
            builder: (context) => Scaffold(
              backgroundColor: HollowTheme.of(context).background,
              body: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onTap: () => showDmPeerMenu(context, const Offset(150, 80),
                    onFocus: () {}),
                child: const SizedBox.expand(),
              ),
            ),
          ),
        ),
      ),
    ));
    await tester.tapAt(const Offset(10, 10));
    await tester.pump();
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      final image = await boundary.toImage(pixelRatio: 2.0);
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      if (data == null) return;
      final file = File('$outDir${sep}dm-peer-menu-dark.png');
      file.parent.createSync(recursive: true);
      file.writeAsBytesSync(data.buffer.asUint8List());
    });
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));
}
