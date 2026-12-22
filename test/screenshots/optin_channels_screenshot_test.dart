import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_chip.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/settings/access_label_picker.dart';

import '../helpers/optin_server.dart';
import '../helpers/test_data.dart';

/// Opt-in channels (#137) by eye: the gate dialog, the Labels page, its edit
/// dialog and the Profile page, on a computer and a phone. Output:
/// `$HOLLOW_SHOT_DIR/optin/` (default `build/ui_screenshots`).
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final outDir =
      '${Platform.environment['HOLLOW_SHOT_DIR'] ?? '${Directory.current.path}/build/ui_screenshots'}/optin';

  setUpAll(() async {
    final lucide = await rootBundle
        .load('packages/lucide_icons_flutter/assets/lucide.ttf');
    await (FontLoader('packages/lucide_icons_flutter/Lucide')
          ..addFont(Future.value(lucide)))
        .load();
    for (final (family, prefix) in [('Onest', 'Onest'), ('GeistMono', 'GeistMono')]) {
      final loader = FontLoader(family);
      for (final face in Directory('assets/fonts').listSync()) {
        final name = face.uri.pathSegments.last;
        if (!name.endsWith('.ttf') || !name.startsWith(prefix)) continue;
        final bytes = File(face.path).readAsBytesSync();
        loader.addFont(Future.value(ByteData.view(bytes.buffer)));
      }
      await loader.load();
    }
  });

  Future<void> capture(WidgetTester tester, String name) async {
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      final image = await boundary.toImage(pixelRatio: 2);
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      if (data == null) return;
      File('$outDir/$name.png')
        ..parent.createSync(recursive: true)
        ..writeAsBytesSync(data.buffer.asUint8List());
    });
  }

  Finder chip(String label) =>
      find.byWidgetPredicate((w) => w is HollowChip && w.label == label);

  for (final phone in [false, true]) {
    final on = phone ? 'phone' : 'desktop';
    final variant = TargetPlatformVariant.only(
        phone ? TargetPlatform.iOS : TargetPlatform.macOS);

    testWidgets('$on: profile', (tester) async {
      final server = optinServer()..mine.add('games');
      await pumpOptinPage(tester, server, ServerSettingsPage.profile,
          phone: phone, boundary: shotKey);
      await capture(tester, '${on}_profile');
    }, variant: variant);

    testWidgets('$on: labels and the edit dialog', (tester) async {
      final server = optinServer(role: 'owner');
      server.has['p_nova']!.addAll(['games', 'staff']);
      await pumpOptinPage(tester, server, ServerSettingsPage.labels,
          phone: phone, boundary: shotKey);
      await capture(tester, '${on}_labels');
      await tester.tap(find.bySemanticsLabel('More for Staff').first);
      await settle(tester);
      await tester.tap(find.text('Edit'));
      await settle(tester);
      await tester.tap(chip('Cosmetic'));
      await settle(tester);
      await capture(tester, '${on}_edit_flip');
      await tester.tap(find.text('Save'));
      await settle(tester);
      await capture(tester, '${on}_flip_save');
    }, variant: variant);

    testWidgets('$on: the gate dialog', (tester) async {
      final server = optinServer(role: 'owner');
      await pumpOptinPage(tester, server, ServerSettingsPage.channels,
          phone: phone, boundary: shotKey);
      await capture(tester, '${on}_channels');
      await tester.tap(find.textContaining('games', findRichText: true).first);
      await settle(tester);
      await capture(tester, '${on}_channel_row');
      await tester.tap(chip('Games').first);
      await settle(tester);
      await capture(tester, '${on}_gate_menu');
      final custom = find.text('Custom…');
      await tester.tap(
          custom.evaluate().isNotEmpty ? custom : find.text('Labels…'));
      await settle(tester);
      await capture(tester, '${on}_gate');
    }, variant: variant);
  }

  // The gate dialog with few labels and many: what Apply does stays beside it.
  for (final (name, phone, size, scale, count) in [
    ('phone_gate_5', true, const Size(375, 667), 1.0, 5),
    ('phone_gate_30', true, const Size(375, 667), 1.0, 30),
    ('desktop_gate_5', false, const Size(1280, 720), 1.0, 5),
    ('desktop_gate_30', false, const Size(1280, 720), 1.0, 30),
    ('phone_gate_30_x2', true, const Size(320, 640), 2.0, 30),
  ]) {
    testWidgets(name, (tester) async {
      final server = optinServer(role: 'owner');
      server.labels
        ..clear()
        ..['staff'] = optinLabel('staff', 'Staff', '#EF4444', access: true);
      for (var i = 1; i <= count; i++) {
        server.labels['g$i'] = optinLabel('g$i', 'Game night $i', '#22C55E');
      }
      OptinApi.use(server);
      tester.view.physicalSize = size;
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      await tester.pumpWidget(RepaintBoundary(
        key: shotKey,
        child: ProviderScope(
          overrides: optinOverrides(server),
          child: MaterialApp(
            debugShowCheckedModeBanner: false,
            theme: HollowThemeData.dark(),
            builder: (context, child) => MediaQuery(
              data: MediaQuery.of(context)
                  .copyWith(textScaler: TextScaler.linear(scale)),
              child: child!,
            ),
            home: Scaffold(
              body: Builder(
                builder: (context) => TextButton(
                  onPressed: () => showAccessLabelPicker(
                      context: context,
                      serverId: kServerId1,
                      target: '#mod-room',
                      initial: {'staff'}),
                  child: const Text('open'),
                ),
              ),
            ),
          ),
        ),
      ));
      await tester.tap(find.text('open'));
      await settle(tester);
      await tester.ensureVisible(find.text('Game night 1'));
      await tester.tap(find.text('Game night 1'));
      await settle(tester);
      await capture(tester, name);
    },
        variant: TargetPlatformVariant.only(
            phone ? TargetPlatform.iOS : TargetPlatform.macOS));
  }

  for (final phone in [false, true]) {
    final on = phone ? 'phone' : 'desktop';
    testWidgets('$on: a refused pick', (tester) async {
      final server = optinServer()..refuseWrites = true;
      await pumpOptinPage(tester, server, ServerSettingsPage.profile,
          phone: phone, boundary: shotKey);
      await tester.tap(find.byWidgetPredicate(
          (w) => w is HollowToggle && w.semanticLabel == 'Memes'));
      await tester.pump(const Duration(seconds: 3));
      await settle(tester);
      await capture(tester, '${on}_profile_refused');
      await tester.pump(const Duration(seconds: 10));
    },
        variant: TargetPlatformVariant.only(
            phone ? TargetPlatform.iOS : TargetPlatform.macOS));
  }

  testWidgets('light, and large text on a small phone', (tester) async {
    await pumpOptinPage(
        tester, optinServer()..mine.add('games'), ServerSettingsPage.profile,
        phone: true,
        size: const Size(320, 812),
        textScale: 1.5,
        theme: HollowThemeData.light(),
        boundary: shotKey);
    await capture(tester, 'phone_profile_light_320');
  }, variant: TargetPlatformVariant.only(TargetPlatform.iOS));
}
