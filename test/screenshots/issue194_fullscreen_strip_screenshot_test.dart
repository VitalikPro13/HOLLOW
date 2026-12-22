import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/call/call_stage.dart';
import 'package:hollow/src/ui/call/call_stage_bar.dart';
import 'package:hollow/src/ui/call/call_stage_data.dart';

import '../helpers/test_app.dart';

/// Before|after of #194 part C: the people hidden in the pane came back in
/// full screen. Full-screen stage focused on Mira's share, our own share and
/// three people in the strip, "Hide the people" chosen. 1440x900, dark and
/// light.
///
/// Run with SHOT_MODE=before against the base `call_stage.dart`, then
/// SHOT_MODE=after; the after run's last test pairs them. Output:
/// $HOLLOW_SHOT_DIR/issue194, else build/ui_screenshots/issue194.
final _desktop = TargetPlatformVariant.only(TargetPlatform.windows);

final _quiet = Provider<bool>((_) => false);

CallPerson _person(String id, String name, {bool self = false}) => CallPerson(
      id: id,
      master: id,
      isSelf: self,
      name: name,
      cameraOn: false,
      muted: false,
      speaking: _quiet,
    );

class _Source extends CallStageSource {
  const _Source();

  static final _people = [
    _person('me', 'You', self: true),
    _person('mira', 'Mira'),
    _person('juno', 'Juno'),
  ];
  static const _shares = [
    CallShare(
        owner: 'mira', master: 'mira', isMine: false, name: 'Mira', watched: true,
        quality: '1440p60'),
    CallShare(
        owner: 'me', master: 'me', isMine: true, name: 'You', watched: true,
        quality: '1080p30'),
  ];

  @override
  CallStageData? watchData(BuildContext context, WidgetRef ref) =>
      CallStageData(
        people: _people,
        shares: _shares,
        focus: const CallSourceId.screen('mira'),
        gridOn: false,
        onFocus: (_) {},
        onGrid: (_) {},
        onWatch: (_) {},
        onStopWatching: (_) {},
        onStopSharing: () {},
      );

  @override
  CallBarModel? watchBar(BuildContext context, WidgetRef ref,
          CallStageData data,
          {required bool fullscreen, required VoidCallback? onFullscreen}) =>
      CallBarModel(
        startedAt: DateTime.now(),
        muted: false,
        deafened: false,
        onMute: () {},
        onDeafen: () {},
        cameraOn: false,
        onCamera: () {},
        sharing: true,
        onShare: () {},
        layout: CallLayoutAction.showEveryone,
        onLayout: () {},
        fullscreen: fullscreen,
        onFullscreen: onFullscreen,
        watched: data.watchedShares,
        leaveLabel: 'Leave the room',
        onLeave: () {},
      );
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final sep = Platform.pathSeparator;
  final outDir =
      '${Platform.environment['HOLLOW_SHOT_DIR'] ?? '${Directory.current.path}${sep}build${sep}ui_screenshots'}'
      '${sep}issue194';
  final mode = Platform.environment['SHOT_MODE'] ?? 'after';
  final after = mode == 'after';

  setUpAll(() async {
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

  Future<void> shoot(WidgetTester tester, String name,
      {required bool light, required bool hidden}) async {
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    final container = ProviderContainer(overrides: hollowTestOverrides());
    addTearDown(container.dispose);
    container.read(callStripCollapsedProvider.notifier).state = hidden;
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: RepaintBoundary(
        key: shotKey,
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
          home: const Scaffold(
              body: CallStage(source: _Source(), fullscreen: true)),
        ),
      ),
    ));
    for (var i = 0; i < 4; i++) {
      await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 120)));
      await tester.pump(const Duration(milliseconds: 100));
    }
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      final image = await boundary.toImage();
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      final out = File('$outDir$sep$mode$sep$name.png');
      out.parent.createSync(recursive: true);
      out.writeAsBytesSync(data!.buffer.asUint8List());
    });
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 5));
  }

  testWidgets('$mode dark, people hidden',
      (t) => shoot(t, 'dark_hidden', light: false, hidden: true),
      variant: _desktop);
  testWidgets('$mode light, people hidden',
      (t) => shoot(t, 'light_hidden', light: true, hidden: true),
      variant: _desktop);
  testWidgets('$mode dark, people shown',
      (t) => shoot(t, 'dark_shown', light: false, hidden: false),
      variant: _desktop);

  Future<ui.Image?> load(String m, String name) async {
    final f = File('$outDir$sep$m$sep$name.png');
    if (!f.existsSync()) return null;
    final codec = await ui.instantiateImageCodec(f.readAsBytesSync());
    return (await codec.getNextFrame()).image;
  }

  testWidgets('combine before|after', (t) async {
    if (!after) return;
    await t.runAsync(() async {
      const gap = 24.0;
      final rows = <List<ui.Image>>[];
      for (final name in ['dark_hidden', 'light_hidden', 'dark_shown']) {
        final b = await load('before', name);
        final a = await load('after', name);
        if (b != null && a != null) rows.add([b, a]);
      }
      if (rows.isEmpty) return;
      final w = rows.first[0].width * 2 + gap;
      final h = rows.fold<double>(0, (s, r) => s + r[0].height + gap) - gap;
      final recorder = ui.PictureRecorder();
      final canvas = Canvas(recorder);
      // design-ignore: a neutral mat between screenshots, not app UI
      canvas.drawRect(Rect.fromLTWH(0, 0, w, h), Paint()..color = const Color(0xFF808080));
      var y = 0.0;
      for (final r in rows) {
        canvas.drawImage(r[0], Offset(0, y), Paint());
        canvas.drawImage(r[1], Offset(r[0].width + gap, y), Paint());
        y += r[0].height + gap;
      }
      final image =
          await recorder.endRecording().toImage(w.toInt(), h.toInt());
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      File('$outDir${sep}issue194_fullscreen_strip_before_after.png')
          .writeAsBytesSync(data!.buffer.asUint8List());
    });
  });
}
