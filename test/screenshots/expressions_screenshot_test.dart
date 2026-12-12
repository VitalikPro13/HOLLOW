// Screenshots of the real pack management and own-GIF surfaces (a18-packs):
// the picker on desktop and phone, Settings > Stickers, GIFs & emotes on
// desktop and phone, and Save to my GIFs on a message. Each overview puts the
// BEFORE (today's picker, or the approved mockup for a new surface) beside
// the AFTER.
//
// Run: flutter test test/screenshots/expressions_screenshot_test.dart
// Output: $HOLLOW_SHOT_DIR, else build/ui_screenshots/expressions (before
// images are read from <repo>/.team/before when a worktree has them).

import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:flutter/gestures.dart' show PointerDeviceKind, kSecondaryButton;
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/emote_provider.dart';
import 'package:hollow/src/core/providers/gif_library_provider.dart';
import 'package:hollow/src/core/providers/gif_provider.dart';
import 'package:hollow/src/core/providers/own_gif_provider.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/sticker_provider.dart';
import 'package:hollow/src/rust/api/emotes.dart';
import 'package:hollow/src/rust/api/gifs.dart' as gifs_api;
import 'package:hollow/src/rust/api/own_gifs.dart';
import 'package:hollow/src/rust/api/stickers.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_shadows.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_chip_tabs.dart';
import 'package:hollow/src/ui/chat/expression_picker.dart';
import 'package:hollow/src/ui/chat/message_action_bar.dart';
import 'package:hollow/src/ui/components/hollow_sheet.dart';
import 'package:hollow/src/ui/mobile/tabs/mobile_settings_tab.dart';
import 'package:hollow/src/ui/settings/pages/expressions_page.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/settings_place_frame.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import '../helpers/fake_vault_api.dart';
import '../helpers/test_app.dart' show hollowTestOverrides;
import 'expression_fixture_art.dart';

class _Autoplay extends GifAutoplayNotifier {
  @override
  bool build() => false;
}

class _EmptyCatalog extends GifCatalog {
  @override
  gifs_api.GifPage? peek(String query, int page, String rating) =>
      gifs_api.GifPage(items: const [], page: 1, hasNext: false, backoffUntil: 0);

  @override
  Future<gifs_api.GifPage> page(String query, int page, String rating) async =>
      gifs_api.GifPage(
          items: const [], page: page, hasNext: false, backoffUntil: 0);

  @override
  Future<List<String>> categories() async => const [];
}

final _api = FakeVaultApi();
final _bytes = <String, Uint8List>{};

String _hash(int seed) => seed.toRadixString(16).padLeft(2, '0') * 32;
String _gifHash(int seed) => (0x80 + seed).toRadixString(16) * 32;

const _packs = <(String, List<int>)>[
  ('', [20, 21]),
  ('Cats', [0, 4, 8, 12, 16, 1, 5, 9, 13, 17, 2, 6, 10, 14]),
  ('Hollow crew', [3, 7, 11, 15, 19]),
  ('Reactions', [2, 18, 22, 23]),
  ('Birds', [3, 7, 11]),
  ('Stars', [2, 6, 10, 14, 18]),
];
const _gifNames = [
  'dance', 'sigh', 'ok fine', 'party', 'nope', 'wave', 'yes', 'cheers',
  'sleepy',
];

void _seed() {
  _api.reset();
  _api.stickers = [
    for (final (pack, seeds) in _packs)
      for (final s in seeds)
        PersonalSticker(
            pack: pack,
            hash: _hash(s),
            name: 'sticker $s',
            animated: false,
            w: 192,
            h: 192,
            source: 'upload'),
  ];
  _api.gifs = [
    for (var i = 0; i < _gifNames.length; i++)
      PersonalGif(
          hash: _gifHash(i),
          name: _gifNames[i],
          w: MockArt.gifSizes[i].$1,
          h: MockArt.gifSizes[i].$2,
          source: 'upload'),
  ];
  _api.emotes = [
    for (final (i, name) in ['pog', 'catjam', 'wave'].indexed)
      PersonalEmote(
          name: name, hash: _hash(i), animated: false, source: 'upload'),
  ];
  _api.settings['sticker_pack_order'] =
      '["Cats","Hollow crew","Reactions","Birds","Stars"]';
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('shot-boundary');
  final sep = Platform.pathSeparator;
  final outDir = Platform.environment['HOLLOW_SHOT_DIR'] ??
      '${Directory.current.path}${sep}build${sep}ui_screenshots${sep}expressions';
  final beforeDir = '${Directory.current.path}$sep.team${sep}before';
  const pixelRatio = 2.0;

  setUpAll(() async {
    RustLib.initMock(api: _api);
    Future<void> family(String name, bool Function(String) pick) async {
      final loader = FontLoader(name);
      for (final face in Directory('assets/fonts').listSync()) {
        final file = face.uri.pathSegments.last;
        if (!pick(file)) continue;
        loader.addFont(Future.value(
            ByteData.view(File(face.path).readAsBytesSync().buffer)));
      }
      await loader.load();
    }

    final lucide = await rootBundle
        .load('packages/lucide_icons_flutter/assets/lucide.ttf');
    await (FontLoader('packages/lucide_icons_flutter/Lucide')
          ..addFont(Future.value(lucide)))
        .load();
    await family('Onest', (f) => f.startsWith('Onest') && f.endsWith('.ttf'));
    await family(
        'GeistMono', (f) => f.startsWith('GeistMono') && f.endsWith('.ttf'));
  });

  Future<void> makeArt(WidgetTester tester) async {
    if (_bytes.isNotEmpty) return;
    await tester.runAsync(() async {
      final art = await MockArt.make();
      for (var i = 0; i < art.stickers.length; i++) {
        final d = await art.stickers[i].toByteData(format: ui.ImageByteFormat.png);
        _bytes[_hash(i)] = d!.buffer.asUint8List();
      }
      for (var i = 0; i < art.gifs.length; i++) {
        final d = await art.gifs[i].toByteData(format: ui.ImageByteFormat.png);
        _bytes[_gifHash(i)] = d!.buffer.asUint8List();
      }
    });
  }

  List<Override> overrides() => [
        ...hollowTestOverrides(),
        emoteBytesProvider
            .overrideWith((ref, hash) async => _bytes[hash] ?? Uint8List(0)),
        gifAutoplayProvider.overrideWith(_Autoplay.new),
        gifCatalogProvider.overrideWithValue(_EmptyCatalog()),
      ];

  Future<void> capture(WidgetTester tester, String name,
      {double ratio = pixelRatio}) async {
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      final image = await boundary.toImage(pixelRatio: ratio);
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      final file = File('$outDir$sep$name.png');
      file.parent.createSync(recursive: true);
      file.writeAsBytesSync(data!.buffer.asUint8List());
      debugPrint('[shot] wrote ${file.path}');
    });
  }

  /// Lets Image.memory decode, then draws the result.
  Future<void> settleImages(WidgetTester tester) async {
    await tester.pumpAndSettle();
    await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 300)));
    await tester.pumpAndSettle();
  }

  late ProviderContainer container;

  Future<void> pumpApp(WidgetTester tester, Size size, Widget child,
      {bool dark = true, bool phone = false}) async {
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1.0;
    debugDefaultTargetPlatformOverride =
        phone ? TargetPlatform.android : null;
    _seed();
    container = ProviderContainer(overrides: overrides());
    await container.read(stickerPackOrderProvider.notifier).loadCached();
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: RepaintBoundary(
        key: shotKey,
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: dark ? HollowThemeData.dark() : HollowThemeData.light(),
          home: Builder(
            builder: (context) => Scaffold(
              backgroundColor: HollowTheme.of(context).background,
              body: child,
            ),
          ),
        ),
      ),
    ));
    await settleImages(tester);
  }

  Future<void> done(WidgetTester tester) async {
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 5));
    container.dispose();
    debugDefaultTargetPlatformOverride = null;
  }

  Widget desktopPicker() => Builder(builder: (context) {
        final hollow = HollowTheme.of(context);
        return Padding(
          padding: const EdgeInsets.all(HollowSpacing.lg),
          child: Container(
            width: 360,
            height: 440,
            decoration: BoxDecoration(
              color: hollow.overlay,
              borderRadius: BorderRadius.circular(hollow.radiusLg),
              border: Border.all(color: hollow.border),
              boxShadow: HollowShadows.float,
            ),
            child: ClipRRect(
              borderRadius: BorderRadius.circular(hollow.radiusLg),
              child: ExpressionPanel(
                serverId: null,
                assets: true,
                onEmoji: (_) {},
                onAsset: (_) {},
                onSharePack: (_, _) async {},
                onManage: (_) {},
              ),
            ),
          ),
        );
      });

  Widget phoneSheet(double width, double height) => Builder(builder: (context) {
        final hollow = HollowTheme.of(context);
        return SizedBox(
          width: width,
          height: height,
          child: Stack(children: [
            Positioned.fill(child: ColoredBox(color: hollow.scrim)),
            Positioned(
              left: 0,
              right: 0,
              bottom: 0,
              height: height * 0.85,
              child: Container(
                decoration: BoxDecoration(
                  color: hollow.overlay,
                  borderRadius:
                      BorderRadius.vertical(top: Radius.circular(hollow.radiusXl)),
                ),
                child: Column(children: [
                  const HollowSheetHandle(),
                  Expanded(
                    child: ExpressionPanel(
                      serverId: null,
                      assets: true,
                      onEmoji: (_) {},
                      onAsset: (_) {},
                      onSharePack: (_, _) async {},
                      onManage: (_) {},
                    ),
                  ),
                  const SizedBox(height: HollowSpacing.xl),
                ]),
              ),
            ),
          ]),
        );
      });

  Future<void> tapLabel(WidgetTester tester, String label) async {
    final f = find.bySemanticsLabel(label);
    await tester.ensureVisible(f.first);
    await tester.tap(f.first);
    await settleImages(tester);
  }

  /// The real Settings rail beside the real page, as the Settings place lays
  /// them out.
  Widget desktopSettings(double width, double height) => Builder(
        builder: (context) {
          final hollow = HollowTheme.of(context);
          SettingsRailItem item(IconData i, String l, {bool sel = false}) =>
              SettingsRailItem(icon: i, label: l, selected: sel, onTap: () {});
          return SizedBox(
            width: width,
            height: height,
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                SettingsRail(
                  header: Padding(
                    padding: const EdgeInsets.fromLTRB(HollowSpacing.xl,
                        HollowSpacing.xl, HollowSpacing.lg, HollowSpacing.sm),
                    child: Text('Settings',
                        style: HollowTypography.heading
                            .copyWith(color: hollow.textPrimary)),
                  ),
                  children: [
                    const SettingsRailGroupLabel('Account'),
                    item(LucideIcons.user, 'Profile'),
                    item(LucideIcons.shield, 'Security'),
                    item(LucideIcons.smartphone, 'Devices'),
                    const SettingsRailGroupLabel('App'),
                    item(LucideIcons.palette, 'Appearance'),
                    item(LucideIcons.sticker, kExpressionsTitle, sel: true),
                    item(LucideIcons.accessibility, 'Accessibility'),
                    item(LucideIcons.bell, 'Notifications'),
                  ],
                ),
                Expanded(
                  child: ColoredBox(
                    color: hollow.background,
                    child: SingleChildScrollView(
                      padding: const EdgeInsets.fromLTRB(HollowSpacing.xxl,
                          HollowSpacing.xl, HollowSpacing.xxxl, HollowSpacing.xxxl),
                      child: Align(
                        alignment: Alignment.topLeft,
                        child: ConstrainedBox(
                          constraints: const BoxConstraints(
                              maxWidth: kSettingsPageMaxWidth),
                          child: const ExpressionsSettingsPage(),
                        ),
                      ),
                    ),
                  ),
                ),
              ],
            ),
          );
        },
      );

  Widget phoneSettings() => MobileSettingsSubPage(
        title: kExpressionsTitle,
        child: SettingsDensity(
          touch: true,
          child: SingleChildScrollView(
            padding: const EdgeInsets.fromLTRB(HollowSpacing.lg,
                HollowSpacing.sm, HollowSpacing.lg, HollowSpacing.xl),
            child: const ExpressionsSettingsPage(),
          ),
        ),
      );

  /// One image per surface: BEFORE beside AFTER, under captions.
  Future<void> overview(WidgetTester tester, String name, String title,
      List<(String dir, String file, String caption)> cells,
      {int perRow = 4}) async {
    final images = <String, ui.Image>{};
    await tester.runAsync(() async {
      for (final (dir, file, _) in cells) {
        final bytes = File('$dir$sep$file.png').readAsBytesSync();
        final codec = await ui.instantiateImageCodec(bytes);
        images['$dir$sep$file'] = (await codec.getNextFrame()).image;
      }
    });
    final rows = <List<(String, String, String)>>[];
    for (var i = 0; i < cells.length; i += perRow) {
      rows.add(cells.sublist(i, (i + perRow).clamp(0, cells.length)));
    }
    double w(String f) => images[f]!.width / pixelRatio;
    double h(String f) => images[f]!.height / pixelRatio;
    String key((String, String, String) c) => '${c.$1}$sep${c.$2}';
    final width = rows
            .map((r) =>
                r.fold<double>(0, (a, c) => a + w(key(c))) +
                (r.length - 1) * HollowSpacing.xl)
            .reduce((a, b) => a > b ? a : b) +
        HollowSpacing.xl * 2;
    final height = rows.fold<double>(
            0,
            (a, r) =>
                a + r.map((c) => h(key(c))).reduce((x, y) => x > y ? x : y) + 72) +
        HollowSpacing.xl * 2 +
        64;
    tester.view.physicalSize = Size(width, height);
    tester.view.devicePixelRatio = 1.0;
    debugDefaultTargetPlatformOverride = null;
    await tester.pumpWidget(RepaintBoundary(
      key: shotKey,
      child: MaterialApp(
        debugShowCheckedModeBanner: false,
        theme: HollowThemeData.dark(),
        home: Builder(builder: (context) {
          final hollow = HollowTheme.of(context);
          return Scaffold(
            backgroundColor: hollow.surface,
            body: Padding(
              padding: const EdgeInsets.all(HollowSpacing.xl),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(title,
                      style: HollowTypography.heading
                          .copyWith(color: hollow.textPrimary)),
                  for (final row in rows) ...[
                    const SizedBox(height: HollowSpacing.xl),
                    Row(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        for (final (i, (dir, name, caption)) in row.indexed) ...[
                          if (i > 0) const SizedBox(width: HollowSpacing.xl),
                          Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              SizedBox(
                                width: w('$dir$sep$name'),
                                height: 32,
                                child: Text(caption,
                                    maxLines: 2,
                                    overflow: TextOverflow.ellipsis,
                                    style: HollowTypography.label
                                        .copyWith(color: hollow.accentText)),
                              ),
                              const SizedBox(height: HollowSpacing.sm),
                              RawImage(
                                  image: images['$dir$sep$name'],
                                  scale: pixelRatio,
                                  filterQuality: FilterQuality.medium),
                            ],
                          ),
                        ],
                      ],
                    ),
                  ],
                ],
              ),
            ),
          );
        }),
      ),
    ));
    await tester.pump();
    await capture(tester, name, ratio: 1.5);
  }

  testWidgets('pack management and own GIF screenshots', (tester) async {
    addTearDown(tester.view.reset);
    await makeArt(tester);
    final out = outDir;
    final before = beforeDir;

    // ── Picker, desktop ──
    for (final dark in [true, false]) {
      final t = dark ? '' : '_light';
      await pumpApp(tester, const Size(392, 472), desktopPicker(), dark: dark);
      await tapLabel(tester, 'Stickers');
      await tapLabel(tester, 'Mine stickers tab');
      await tapLabel(tester, 'Sticker pack Cats');
      await capture(tester, 'picker_stickers_cats_desktop$t');
      if (dark) {
        await tapLabel(tester, 'All packs');
        await capture(tester, 'picker_stickers_all_desktop');
      }
      await tapLabel(tester, 'GIFs');
      await tapLabel(tester, 'Mine GIFs tab');
      await capture(tester, 'picker_gifs_mine_desktop$t');
      if (dark) {
        _api.gifs = [];
        container.invalidate(personalGifsProvider);
        container.read(ownGifUploadsProvider.notifier).started();
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 300));
        await capture(tester, 'picker_gifs_converting_desktop');
        container.read(ownGifUploadsProvider.notifier).finished();
        await settleImages(tester);
        await capture(tester, 'picker_gifs_empty_desktop');
      }
      await done(tester);
    }

    // ── Picker, phone ──
    for (final width in [390.0, 320.0]) {
      await pumpApp(tester, Size(width, 844), phoneSheet(width, 844),
          phone: true);
      await tapLabel(tester, 'Stickers');
      await tapLabel(tester, 'Mine stickers tab');
      await tapLabel(tester, 'Sticker pack Cats');
      await capture(tester, 'picker_stickers_cats_phone${width.toInt()}');
      if (width == 390) {
        await tapLabel(tester, 'GIFs');
        await tapLabel(tester, 'Mine GIFs tab');
        await capture(tester, 'picker_gifs_mine_phone390');
      }
      await done(tester);
    }

    // ── Settings page, desktop ──
    for (final (w, dark) in [(1280.0, true), (800.0, true), (1280.0, false)]) {
      final t = '${w.toInt()}${dark ? '' : '_light'}';
      await pumpApp(tester, Size(w, 900), desktopSettings(w, 900), dark: dark);
      await capture(tester, 'manage_packs_desktop$t');
      if (w == 1280 && dark) {
        await tester.tap(find.text('Cats'));
        await settleImages(tester);
        await capture(tester, 'manage_pack_desktop');
        await tester.tap(find.text('Select'));
        await tester.pump();
        for (final s in [8, 12, 16]) {
          await tester.tap(find.bySemanticsLabel(RegExp('^sticker $s(\$|\n)')));
          await tester.pump();
        }
        await settleImages(tester);
        await capture(tester, 'manage_pack_select_desktop');
        await tester.tap(find.text('Cancel'));
        await tester.pump();
        await tester.tap(find.text('Sticker packs').first);
        await settleImages(tester);
        container.read(gifLibraryProvider.notifier)
          ..createCollection('Reactions')
          ..createCollection('Work chat');
        container.read(expressionsTabProvider.notifier).state =
            ExpressionsTab.gifs;
        await settleImages(tester);
        await capture(tester, 'manage_gifs_desktop');
        container.read(expressionsTabProvider.notifier).state =
            ExpressionsTab.emotes;
        await settleImages(tester);
        await capture(tester, 'manage_emotes_desktop');
      }
      await done(tester);
    }

    // ── Settings page, phone ──
    await pumpApp(tester, const Size(390, 844), phoneSettings(), phone: true);
    await capture(tester, 'manage_packs_phone');
    await tester.tap(find.text('Cats'));
    await settleImages(tester);
    await capture(tester, 'manage_pack_phone');
    await tester.longPress(find.bySemanticsLabel(RegExp('^sticker 1(\$|\n)')));
    await settleImages(tester);
    await capture(tester, 'manage_pack_hold_phone');
    await tester.tapAt(const Offset(200, 80));
    await settleImages(tester);
    await tester.tap(find.text('Arrange'));
    await settleImages(tester);
    await capture(tester, 'manage_pack_arrange_phone');
    await done(tester);
    await pumpApp(tester, const Size(390, 844), phoneSettings(), phone: true);
    container.read(expressionsTabProvider.notifier).state = ExpressionsTab.gifs;
    await settleImages(tester);
    await capture(tester, 'manage_gifs_phone');
    await done(tester);
    await pumpApp(tester, const Size(320, 700), phoneSettings(), phone: true);
    // With the real fonts a 320 px phone keeps the three tabs on one line.
    final tabTops = {
      for (final label in ['Stickers', 'GIFs', 'Emotes'])
        tester
            .getTopLeft(find.descendant(
                of: find.byWidgetPredicate((w) => w is HollowChipTabs),
                matching: find.text(label)))
            .dy,
    };
    expect(tabTops, hasLength(1), reason: 'one row, not three bars');
    // Up to 50 packs and 100 GIFs: the count hints go first on a small phone.
    Finder tabHint(String n) => find.descendant(
        of: find.byWidgetPredicate((w) => w is HollowChipTabs),
        matching: find.text(n));
    expect(tabHint('9'), findsNothing, reason: 'no count hints under 360');
    await capture(tester, 'manage_packs_phone320');
    await done(tester);
    await pumpApp(tester, const Size(412, 900), phoneSettings(), phone: true);
    expect(
        find.descendant(
            of: find.byWidgetPredicate((w) => w is HollowChipTabs),
            matching: find.text('9')),
        findsOneWidget,
        reason: 'the GIF count shows where it fits');
    await capture(tester, 'manage_packs_phone412');
    await done(tester);
    await pumpApp(tester, const Size(390, 844), phoneSettings(), phone: true);
    await tester.tap(find.text('Ungrouped'));
    await settleImages(tester);
    await tester.longPress(find.bySemanticsLabel(RegExp(r'^sticker \d+')).first);
    await settleImages(tester);
    await tester.tap(find.text('Remove from “Ungrouped”'));
    await settleImages(tester);
    await capture(tester, 'confirm_remove_ungrouped_phone');
    await done(tester);

    // ── Save to my GIFs on a message ──
    await pumpApp(
      tester,
      const Size(720, 420),
      MessageActionBarScope(
        child: Padding(
          padding: const EdgeInsets.all(HollowSpacing.xl),
          child: MessageHoverWrapper(
            isMe: false,
            messageId: 'm1',
            currentText: '[a:g:${_gifHash(3)}:240:240]',
            onReply: () {},
            onReaction: (_) {},
            child: SizedBox(
              height: 180,
              child: Align(
                alignment: Alignment.topLeft,
                child: Image.memory(_bytes[_gifHash(3)]!, width: 180),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.tapAt(const Offset(100, 100),
        buttons: kSecondaryButton, kind: PointerDeviceKind.mouse);
    await settleImages(tester);
    await capture(tester, 'save_gif_from_message_desktop');
    await done(tester);

    // ── One overview per surface: before | after ──
    // Only where the builder's before shots exist (a worktree's .team/, never
    // the main tree or CI), so the test itself never needs them.
    if (Directory(beforeDir).existsSync()) {
    await overview(tester, 'overview_picker_desktop',
        'Expression picker, desktop: before (left) and after', [
      (before, 'picker_before_stickers_desktop', 'Before: Mine, pack options'),
      (out, 'picker_stickers_cats_desktop', 'After: pack strip, one footer'),
      (out, 'picker_stickers_all_desktop', 'After: All packs'),
      (out, 'picker_stickers_cats_desktop_light', 'After: light'),
      (before, 'picker_before_gifs_desktop', 'Before: GIFs, no Mine'),
      (out, 'picker_gifs_mine_desktop', 'After: GIFs, Mine'),
      (out, 'picker_gifs_converting_desktop', 'After: converting an upload'),
      (out, 'picker_gifs_empty_desktop', 'After: Mine, empty'),
    ]);
    await overview(tester, 'overview_picker_phone',
        'Expression picker, phone: before (left) and after', [
      (before, 'picker_before_stickers_phone', 'Before'),
      (out, 'picker_stickers_cats_phone390', 'After: 390'),
      (out, 'picker_stickers_cats_phone320', 'After: 320'),
      (out, 'picker_gifs_mine_phone390', 'After: GIFs, Mine'),
    ]);
    await overview(tester, 'overview_manage_desktop',
        'Settings > Stickers, GIFs & emotes, desktop: approved mockup (left) and built',
        [
          (before, 'manage_packs_desktop', 'Mockup: sticker packs'),
          (out, 'manage_packs_desktop1280', 'Built: sticker packs'),
          (before, 'manage_pack_detail_desktop', 'Mockup: one pack'),
          (out, 'manage_pack_desktop', 'Built: one pack'),
          (before, 'manage_pack_select_desktop', 'Mockup: selecting'),
          (out, 'manage_pack_select_desktop', 'Built: selecting'),
          (before, 'manage_gifs_desktop', 'Mockup: GIFs'),
          (out, 'manage_gifs_desktop', 'Built: GIFs'),
          (out, 'manage_emotes_desktop', 'Built: emotes (not mocked)'),
          (out, 'manage_packs_desktop800', 'Built: 800 px'),
          (out, 'manage_packs_desktop1280_light', 'Built: light'),
        ],
        perRow: 2);
    await overview(tester, 'overview_manage_phone',
        'Settings > Stickers, GIFs & emotes, phone: approved mockup (left) and built',
        [
          (before, 'manage_packs_phone', 'Mockup: packs'),
          (out, 'manage_packs_phone', 'Built: packs'),
          (out, 'manage_pack_phone', 'Built: one pack'),
          (out, 'manage_pack_hold_phone', 'Built: hold a sticker'),
          (before, 'manage_pack_arrange_phone', 'Mockup: Arrange'),
          (out, 'manage_pack_arrange_phone', 'Built: Arrange'),
          (out, 'manage_gifs_phone', 'Built: GIFs'),
          (out, 'manage_packs_phone320', 'Built: 320'),
        ]);
    await overview(tester, 'overview_save_from_chat',
        'Save a GIF someone sent: approved mockup (left) and built', [
      (before, 'gif_flow_save_from_chat_desktop', 'Mockup'),
      (out, 'save_gif_from_message_desktop', 'Built'),
    ]);
    }
    final fixBefore = '${Directory.current.path}$sep.team${sep}before_fix';
    if (Directory(fixBefore).existsSync()) {
      await overview(tester, 'overview_fix_tabs_phone',
          'Settings tab row on a phone: before (left) and after', [
        (fixBefore, 'manage_packs_phone320', 'Before: 320'),
        (out, 'manage_packs_phone320', 'After: 320'),
        (fixBefore, 'manage_packs_phone412', 'Before: 412'),
        (out, 'manage_packs_phone412', 'After: 412'),
      ]);
    }
    await tester.pumpWidget(const SizedBox());
  });
}
