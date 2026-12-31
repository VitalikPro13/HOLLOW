import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/build_variant.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/emote_provider.dart';
import 'package:hollow/src/core/providers/gif_library_provider.dart';
import 'package:hollow/src/core/providers/gif_provider.dart';
import 'package:hollow/src/core/providers/home_setup_provider.dart';
import 'package:hollow/src/core/providers/notices_choice_provider.dart';
import 'package:hollow/src/core/providers/own_gif_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/sticker_provider.dart';
import 'package:hollow/src/core/providers/twitch_provider.dart';
import 'package:hollow/src/core/services/unified_push_service.dart';
import 'package:hollow/src/rust/api/gifs.dart' as gifs_api;
import 'package:hollow/src/rust/api/own_gifs.dart' as own_gifs_api;
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/emoji_picker.dart';
import 'package:hollow/src/ui/chat/gif_picker.dart';
import 'package:hollow/src/ui/chat/sticker_picker.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/dialogs/showcase_editor_phone.dart';
import 'package:hollow/src/ui/dialogs/twitch_join_dialog.dart';
import 'package:hollow/src/ui/mobile/tabs/mobile_chats_tab.dart';
import 'package:hollow/src/ui/mobile/tabs/mobile_settings_tab.dart';
import 'package:hollow/src/ui/settings/pages/expressions_page.dart';
import 'package:hollow/src/ui/server_settings/pages/access_page.dart';
import 'package:hollow/src/ui/settings/pages/network_page.dart';
import 'package:hollow/src/ui/settings/pages/notifications_page.dart';
import 'package:hollow/src/ui/settings/pages/profile_page.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';
import 'expression_fixture_art.dart';

/// A pick registered without a tap.
const _waiting = UnifiedPushStatus(UnifiedPushPhase.active,
    distributor: 'io.heckel.ntfy', waitsForTap: true);

/// One that says nothing, past its grace.
const _silent = UnifiedPushStatus(UnifiedPushPhase.failed,
    distributor: 'io.heckel.ntfy', unanswered: true);

/// Every surface the F-Droid build changes (#56): the ordinary build on the
/// left, F-Droid's on the right, at phone width, plain and with text at twice
/// the size, dark and light.
///
/// Output: $HOLLOW_SHOT_DIR/fdroid, else build/ui_screenshots/fdroid.
class _Setup extends HomeSetupNotifier {
  @override
  HomeSetupState build() => const HomeSetupState(loaded: true, phraseSaved: true);
}

class _Choice extends NoticesChoiceNotifier {
  _Choice(this.fdroid, this.answer);
  final bool fdroid;
  final NoticesChoice answer;
  @override
  NoticesChoice build() => fdroid ? answer : NoticesChoice.on;
}

/// What an ordinary build may have left: a saved connection, or nothing.
class _Twitch extends TwitchFfi {
  const _Twitch(this.connected);
  final bool connected;
  @override
  Future<bool> isConnected() async => connected;
  @override
  Future<String?> username() async => connected ? 'somestreamer' : null;
  @override
  Future<String?> userId() async => connected ? '1234567' : null;
}

class _Servers extends ServerListNotifier {
  @override
  Map<String, ServerInfo> build() => testServers;
}

/// The dialog a gated server's refusal opens, over an empty screen.
class _JoinHost extends ConsumerWidget {
  const _JoinHost();
  @override
  Widget build(BuildContext context, WidgetRef ref) => Center(
        child: HollowButton.ghost(
          onPressed: () => ref.read(twitchAvailableProvider)
              ? showTwitchJoinDialog(context,
                  serverId: 's',
                  channelId: '1234567',
                  channelName: 'somestreamer',
                  serverName: 'Midnight Stream Team',
                  minFollowDays: 30,
                  requireSub: false)
              : showTwitchElsewhereDialog(context,
                  serverId: 's', serverName: 'Midnight Stream Team'),
          child: const Text('open'),
        ),
      );
}

class _Apps extends UnifiedPushConnector {
  const _Apps(this.installed);
  final List<String> installed;
  @override
  Future<List<String>> getDistributors() async => installed;
}

const _gate = {
  'twitch_verification_enabled': 'true',
  'twitch_channel_name': 'somestreamer',
  'twitch_channel_id': '1234567',
  'twitch_min_follow_days': '30',
  'twitch_owner_verify': 'true',
};

List<Override> _access(Map<String, String> values) => [
      myRoleProvider.overrideWith((ref, _) async => 'owner'),
      myPermissionsProvider.overrideWith((ref, _) async => Permission.all),
      serverSettingProvider
          .overrideWith((ref, arg) async => values[arg.key] ?? ''),
      serverCapacityProvider.overrideWith((ref, _) => null),
      serverMembersProvider.overrideWith((ref, _) async => const []),
    ];

class _Catalog extends GifCatalog {
  @override
  Future<gifs_api.GifPage> page(String query, int page, String rating) async =>
      gifs_api.GifPage(
          items: [for (var i = 0; i < 8; i++) _klipy(i)],
          page: 1,
          hasNext: false,
          backoffUntil: 0);
}

gifs_api.GifItem _klipy(int i) => gifs_api.GifItem(
      id: 'g$i',
      w: 200,
      h: i.isEven ? 150 : 200,
      title: 'Wave $i',
      stillUrl: '${kDefaultGifProxyUrl}m/g$i.still.webp',
      smUrl: '${kDefaultGifProxyUrl}m/g$i.sm.webp',
      fullUrl: '${kDefaultGifProxyUrl}f/g$i',
    );

typedef _Scene = ({
  String name,
  Widget Function() child,
  void Function(ProviderContainer c, bool fdroid)? seed,
  Future<void> Function(WidgetTester t, Finder side)? act,
  NoticesChoice answer,
  double height,
  List<Override> extra,
});

_Scene _scene(
  String name,
  Widget Function() child, {
  void Function(ProviderContainer c, bool fdroid)? seed,
  Future<void> Function(WidgetTester t, Finder side)? act,
  NoticesChoice answer = NoticesChoice.unanswered,
  double height = 760,
  List<Override> extra = const [],
}) =>
    (
      name: name,
      child: child,
      seed: seed,
      act: act,
      answer: answer,
      height: height,
      extra: extra,
    );

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final outDir =
      '${Platform.environment['HOLLOW_SHOT_DIR'] ?? '${Directory.current.path}/build/ui_screenshots'}/fdroid';
  final art = <Uint8List>[];

  setUpAll(() async {
    final lucide = await rootBundle
        .load('packages/lucide_icons_flutter/assets/lucide.ttf');
    await (FontLoader('packages/lucide_icons_flutter/Lucide')
          ..addFont(Future.value(lucide)))
        .load();
    for (final family in ['Onest', 'GeistMono', 'SimpleIcons']) {
      final loader = FontLoader(family);
      for (final face in Directory('assets/fonts').listSync()) {
        final name = face.uri.pathSegments.last;
        if (!name.startsWith(family) || !name.endsWith('.ttf')) continue;
        loader.addFont(Future.value(
            ByteData.view(File(face.path).readAsBytesSync().buffer)));
      }
      await loader.load();
    }
  });

  Widget settings(Widget page) => SettingsDensity(
      touch: true,
      child: SingleChildScrollView(
          padding: const EdgeInsets.all(16), child: page));

  Future<void> tapIn(WidgetTester t, Finder side, String text) async {
    final target = find.descendant(of: side, matching: find.text(text));
    if (target.evaluate().isEmpty) return;
    await t.ensureVisible(target.first);
    await t.pump();
    await t.tap(target.first);
    await t.pump(const Duration(milliseconds: 400));
  }

  final scenes = [
    _scene('home', () => const MobileChatsTab(), height: 900,
        act: (t, side) => tapIn(t, side, 'Show all steps')),
    _scene('home_collapsed', () => const MobileChatsTab()),
    _scene('gif_picker', () => GifPickerBody(onSelect: (_) {}), height: 480),
    // The same saved rows on both sides, KLIPY's and your own.
    _scene('gif_recent', () => GifPickerBody(onSelect: (_) {}),
        height: 480,
        seed: (c, _) {
          final library = c.read(gifLibraryProvider.notifier);
          for (var i = 0; i < 4; i++) {
            library.toggleFavorite(_klipy(i));
            library.noteUsed(_klipy(i));
            if (i < 3) library.noteUsedOwn('$i', 4, 4);
          }
        },
        act: (t, side) => tapIn(t, side, 'Recent')),
    // Both sides F-Droid: what it says hangs on the installed apps alone.
    for (final (name, apps) in [
      ('wake_row_no_app', const <String>[]),
      ('wake_row_ntfy_found', const ['io.heckel.ntfy']),
    ])
      _scene(name, () => settings(const NotificationsSettingsPage()),
          height: 900,
          seed: (c, _) {
            UnifiedPushController.googlePushForTest = false;
            UnifiedPushController.instance.connector = _Apps(apps);
          }),
    // Both sides alike again, one scene for each kind of build.
    for (final google in [true, false])
      _scene('wake_row_connect${google ? '' : '_fdroid'}',
          () => settings(const NotificationsSettingsPage()),
          height: 900,
          seed: (c, _) {
            UnifiedPushController.googlePushForTest = google;
            UnifiedPushController.instance
              ..connector = const _Apps(['io.heckel.ntfy'])
              ..firebaseFallback.value = true
              ..status.value = _waiting;
          }),
    _scene('wake_row_silent', () => settings(const NotificationsSettingsPage()),
        height: 900,
        seed: (c, _) {
          UnifiedPushController.googlePushForTest = true;
          UnifiedPushController.instance
            ..connector = const _Apps(['io.heckel.ntfy'])
            ..firebaseFallback.value = true
            ..status.value = _silent;
        }),
    _scene('home_wake_connect_google', () => const MobileChatsTab(),
        extra: [serverListProvider.overrideWith(_Servers.new)],
        seed: (c, _) {
          UnifiedPushController.googlePushForTest = true;
          UnifiedPushController.instance
            ..firebaseFallback.value = true
            ..status.value = _waiting;
        }),
    // Left an ordinary build's item, right F-Droid's one step.
    _scene('home_wake_silent', () => const MobileChatsTab(),
        height: 900,
        seed: (c, _) => UnifiedPushController.instance
          ..needsAttention.value = true
          ..status.value = _silent),
    _scene('home_wake_connect', () => const MobileChatsTab(),
        extra: [serverListProvider.overrideWith(_Servers.new)],
        seed: (c, _) =>
            UnifiedPushController.instance.status.value = _waiting),
    _scene('home_wake_connect_step', () => const MobileChatsTab(),
        height: 900,
        seed: (c, _) =>
            UnifiedPushController.instance.status.value = _waiting),
    _scene('emoji_mine', () => EmojiPickerBody(serverId: null, onSelect: (_) {}),
        height: 480, act: (t, side) => tapIn(t, side, 'Mine')),
    _scene('stickers', () => StickerPickerBody(onSelect: (_) {}), height: 480),
    _scene('network', () => settings(const NetworkSettingsPage()),
        height: 1700, act: (t, side) => tapIn(t, side, 'Advanced')),
    _scene('expressions_gifs', () => settings(const ExpressionsSettingsPage()),
        height: 640,
        seed: (c, _) => c.read(expressionsTabProvider.notifier).state =
            ExpressionsTab.gifs),
    _scene('expressions_emotes', () => settings(const ExpressionsSettingsPage()),
        height: 420,
        seed: (c, _) => c.read(expressionsTabProvider.notifier).state =
            ExpressionsTab.emotes),
    _scene('settings_tab', () => const MobileSettingsTab(), height: 1300),
    _scene('home_wake_offer', () => const MobileChatsTab(), extra: [
      wakeServiceOfferProvider
          .overrideWith((ref) => !ref.watch(twitchAvailableProvider)),
      serverListProvider.overrideWith(_Servers.new),
    ]),
    _scene('twitch_join', () => const _JoinHost(), height: 640,
        act: (t, side) => tapIn(t, side, 'open')),
    _scene('twitch_profile', () => settings(const ProfileSettingsPage()),
        height: 1500,
        extra: [twitchFfiProvider.overrideWithValue(const _Twitch(false))]),
    _scene('twitch_profile_left', () => settings(const ProfileSettingsPage()),
        height: 1500,
        extra: [twitchFfiProvider.overrideWithValue(const _Twitch(true))]),
    _scene('twitch_access', () => settings(const AccessPage(serverId: kServerId1)),
        height: 1500, extra: _access(_gate)),
    _scene('twitch_access_off',
        () => settings(const AccessPage(serverId: kServerId1)),
        height: 1100, extra: _access(const {})),
    // Tall: at twice the text the ordinary build's sheet outgrows a phone.
    _scene('showcase_add', () => const ShowcaseEditorPhonePage(),
        height: 1400,
        act: (t, side) => tapIn(t, side, 'Add block')),
  ];

  for (final (mode, scale, light) in [
    ('dark', 1.0, false),
    ('dark_x2', 2.0, false),
    ('light', 1.0, true),
  ]) {
    for (final s in scenes) {
      testWidgets('${s.name} $mode', (tester) async {
        if (art.isEmpty) {
          await tester.runAsync(() async {
            for (var i = 0; i < 4; i++) {
              final image = await stickerArt(i);
              final png =
                  await image.toByteData(format: ui.ImageByteFormat.png);
              art.add(png!.buffer.asUint8List());
            }
          });
        }
        const width = 375.0;
        final height = s.height * (scale > 1 ? 1.5 : 1);
        tester.view.physicalSize = Size(width * 2 + 24, height);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);
        UnifiedPushController.supportedForTest = true;
        addTearDown(() {
          UnifiedPushController.supportedForTest = null;
          UnifiedPushController.googlePushForTest = null;
          UnifiedPushController.instance.connector =
              const UnifiedPushConnector();
          UnifiedPushController.instance
            ..status.value = UnifiedPushStatus.off
            ..needsAttention.value = false
            ..firebaseFallback.value = null;
        });

        final sides = <Widget>[];
        for (final fdroid in [false, true]) {
          final c = ProviderContainer(
            overrides: hollowTestOverrides(extra: [
              onlineCatalogsProvider.overrideWithValue(!fdroid),
              twitchAvailableProvider.overrideWithValue(!fdroid),
              noticesAskFirstProvider.overrideWithValue(fdroid),
              noticesChoiceProvider
                  .overrideWith(() => _Choice(fdroid, s.answer)),
              wakeServiceStepProvider.overrideWithValue(fdroid ? false : null),
              homeSetupProvider.overrideWith(_Setup.new),
              if (!fdroid) gifCatalogProvider.overrideWithValue(_Catalog()),
              personalGifsProvider.overrideWith((ref) async => [
                    for (var i = 0; i < 4; i++)
                      own_gifs_api.PersonalGif(
                          hash: '$i', name: 'Own $i', w: 4, h: 4, source: ''),
                  ]),
              personalEmotesProvider.overrideWith((ref) async => const []),
              personalStickersProvider.overrideWith((ref) async => const []),
              emoteBytesProvider.overrideWith((ref, hash) async =>
                  art[(int.tryParse(hash) ?? 0) % art.length]),
              ...s.extra,
            ]),
          );
          addTearDown(c.dispose);
          s.seed?.call(c, fdroid);
          sides.add(SizedBox(
            key: ValueKey('side-$fdroid'),
            width: width,
            height: height,
            child: UncontrolledProviderScope(
              container: c,
              child: MaterialApp(
                debugShowCheckedModeBanner: false,
                theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
                builder: (context, child) => MediaQuery(
                  data: MediaQuery.of(context).copyWith(
                    size: Size(width, height),
                    textScaler: TextScaler.linear(scale),
                  ),
                  child: child!,
                ),
                home: Scaffold(body: s.child()),
              ),
            ),
          ));
        }
        await tester.pumpWidget(RepaintBoundary(
          key: shotKey,
          child: ColoredBox(
            color: const Color(0xFFFF00FF),
            child: Row(
              textDirection: TextDirection.ltr,
              mainAxisAlignment: MainAxisAlignment.spaceBetween,
              children: sides,
            ),
          ),
        ));
        for (var i = 0; i < 4; i++) {
          await tester.pump(const Duration(milliseconds: 200));
        }
        for (final fdroid in [false, true]) {
          await s.act?.call(tester, find.byKey(ValueKey('side-$fdroid')));
        }
        await tester.runAsync(
            () => Future<void>.delayed(const Duration(milliseconds: 100)));
        for (var i = 0; i < 4; i++) {
          await tester.pump(const Duration(milliseconds: 200));
        }

        final boundary =
            tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
        await tester.runAsync(() async {
          final image = await boundary.toImage();
          final data = await image.toByteData(format: ui.ImageByteFormat.png);
          image.dispose();
          File('$outDir/${s.name}_$mode.png')
            ..parent.createSync(recursive: true)
            ..writeAsBytesSync(data!.buffer.asUint8List());
        });
        await tester.pumpWidget(const SizedBox());
        await tester.pump(const Duration(seconds: 30));
      }, variant: TargetPlatformVariant.only(TargetPlatform.android));
    }
  }
}
