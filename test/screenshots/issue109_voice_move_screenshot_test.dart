// Pictures of #109: "Move to", a drag, the notices, the silent room and the setting.
//   HOLLOW_SHOT_DIR=<dir> flutter test --no-pub test/screenshots/issue109_voice_move_screenshot_test.dart
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/afk_room_provider.dart';
import 'package:hollow/src/core/providers/seat_notice_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/system_idle.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/voice_channel_pane.dart';
import 'package:hollow/src/ui/mobile/mobile_voice_channel_route.dart';
import 'package:hollow/src/ui/server_settings/voice_chat_setting.dart';
import 'package:hollow/src/ui/settings/audio_section.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';

import '../helpers/test_data.dart';
import '../helpers/voice_move_scene.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('shot');
  final outDir = Platform.environment['HOLLOW_SHOT_DIR'] ??
      '${Directory.current.path}/build/ui_screenshots/issue109';

  setUpAll(() async {
    RustLib.initMock(api: MoveNode());
    SoundService.enabled = false;
    await (FontLoader('packages/lucide_icons_flutter/Lucide')
          ..addFont(rootBundle
              .load('packages/lucide_icons_flutter/assets/lucide.ttf')))
        .load();
    for (final family in ['Onest', 'GeistMono']) {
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

  /// Dark and light of [page], each after [act].
  Future<void> shoot(
    WidgetTester tester,
    String name,
    Widget page, {
    VoiceChannelState? room,
    SeatNotice? notice,
    Size size = const Size(1100, 700),
    double textScale = 1,
    IdleSupport? idle,
    Future<void> Function()? act,
    Future<void> Function()? end,
  }) async {
    for (final light in [false, true]) {
      tester.view.physicalSize = size;
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);
      await tester.pumpWidget(ProviderScope(
        key: UniqueKey(),
        overrides: [
          ...moveScene(room: room, notice: notice),
          if (idle != null) idleSupportProvider.overrideWithValue(idle),
        ],
        child: RepaintBoundary(
          key: shotKey,
          child: MaterialApp(
            debugShowCheckedModeBanner: false,
            theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
            builder: (context, child) => MediaQuery(
              data: MediaQuery.of(context)
                  .copyWith(textScaler: TextScaler.linear(textScale)),
              child: child!,
            ),
            home: Scaffold(body: page),
          ),
        ),
      ));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 400));
      await act?.call();
      final boundary =
          tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
      await tester.runAsync(() async {
        final image = await boundary.toImage(pixelRatio: 2);
        final data = await image.toByteData(format: ui.ImageByteFormat.png);
        image.dispose();
        final file = File('$outDir/${name}_${light ? 'light' : 'dark'}.png');
        file.parent.createSync(recursive: true);
        file.writeAsBytesSync(data!.buffer.asUint8List());
      });
      await end?.call();
      await tester.pumpWidget(const SizedBox());
    }
  }

  Future<void> settle(WidgetTester tester) async {
    for (var i = 0; i < 8; i++) {
      await tester.pump(const Duration(milliseconds: 60));
    }
  }

  Widget desktopPage(String channel) => Row(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          SizedBox(width: 260, child: moveSidebar()),
          Expanded(
            child: VoiceChannelPane(
                serverId: kServerId1,
                channelId: channel,
                channelName: moveChannels[channel]!.name),
          ),
        ],
      );

  final mac = TargetPlatformVariant.only(TargetPlatform.macOS);
  final phone = TargetPlatformVariant.only(TargetPlatform.iOS);
  const phoneSize = Size(375, 760);

  Widget phoneRoom(String channel) => MobileVoiceChannelRoute(
      serverId: kServerId1,
      channelId: channel,
      channelName: moveChannels[channel]!.name);

  const away = SeatNotice(
      kind: SeatNoticeKind.away,
      serverId: kServerId1,
      channelId: kAway,
      from: kLobby,
      minutes: 15,
      first: true);

  testWidgets('the menu', (tester) async {
    await shoot(tester, 'menu', desktopPage(kLobby), act: () async {
      await tester.tap(find.text('Mira').first, buttons: kSecondaryMouseButton);
      await settle(tester);
    });
    await shoot(tester, 'menu_rooms', desktopPage(kLobby), act: () async {
      await tester.tap(find.text('Mira').first, buttons: kSecondaryMouseButton);
      await settle(tester);
      await tester.tap(find.text('Move to'));
      await settle(tester);
    });
  }, variant: mac);

  testWidgets('a drag', (tester) async {
    late TestGesture g;
    await shoot(tester, 'drag', desktopPage(kLobby), act: () async {
      g = await tester.startGesture(tester.getCenter(find.text('Mira').first),
          kind: PointerDeviceKind.mouse);
      await g.moveBy(const Offset(0, 12));
      await g.moveBy(const Offset(0, 12));
      await settle(tester);
      await g.moveTo(tester.getCenter(find.text('Raid').first));
      await settle(tester);
    }, end: () async {
      await g.moveTo(const Offset(900, 600));
      await g.up();
      await settle(tester);
    });
  }, variant: mac);

  testWidgets('the notices', (tester) async {
    await shoot(tester, 'moved', desktopPage(kRaid),
        room: seated(room: kRaid), notice: movedNotice());
    await shoot(tester, 'away_first', desktopPage(kAway),
        room: seated(room: kAway, silent: true), notice: away);
    await shoot(tester, 'silent', desktopPage(kAway),
        room: seated(room: kAway, silent: true));
    await shoot(tester, 'falls_silent', desktopPage(kLobby),
        room: seated(falls: true));
    await shoot(tester, 'opened', desktopPage(kAway),
        room: seated(room: kAway, muted: true),
        notice: const SeatNotice(
            kind: SeatNoticeKind.opened,
            serverId: kServerId1,
            channelId: kAway));
  }, variant: mac);

  testWidgets('the settings', (tester) async {
    Widget page(double width) => Align(
          alignment: Alignment.topLeft,
          child: SizedBox(
            width: width,
            child: const SingleChildScrollView(
              padding: EdgeInsets.all(HollowSpacing.lg),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  VoiceRoomsChatSection(serverId: kServerId1),
                  SettingsSection(
                      title: 'Voice rooms',
                      children: [VoiceSwitchPromptRow(), AfkMoveRow()]),
                ],
              ),
            ),
          ),
        );
    await shoot(tester, 'settings', page(760), size: const Size(760, 560));
    await shoot(tester, 'settings_wayland', page(760),
        size: const Size(760, 560), idle: IdleSupport.wayland);
  }, variant: mac);

  // The phone's own Audio page, whole, as it opens there.
  testWidgets('the settings of a phone', (tester) async {
    for (final name in ['FlutterWebRTC.Method', 'FlutterWebRTC.Event']) {
      tester.binding.defaultBinaryMessenger
          .setMockMethodCallHandler(MethodChannel(name), (_) async => null);
    }
    await shoot(
        tester,
        'settings_phone',
        const SettingsDensity(
            touch: true,
            child: SettingsScrollView(
                padding: EdgeInsets.all(HollowSpacing.lg),
                page: AudioVideoSettingsView())),
        size: const Size(390, 1500),
        idle: IdleSupport.phone);
  }, variant: phone);

  testWidgets('a phone', (tester) async {
    await shoot(tester, 'phone_moved', phoneRoom(kRaid),
        size: phoneSize, room: seated(room: kRaid), notice: movedNotice());
    await shoot(tester, 'phone_silent', phoneRoom(kAway),
        size: phoneSize, room: seated(room: kAway, silent: true));
    await shoot(tester, 'phone_moved_x2', phoneRoom(kRaid),
        size: const Size(320, 640),
        textScale: 2,
        room: seated(room: kRaid),
        notice: movedNotice());
    await shoot(tester, 'phone_menu', phoneRoom(kLobby), size: phoneSize,
        act: () async {
      await tester.longPress(find.text('Mira').first);
      await settle(tester);
    });
  }, variant: phone);
}
