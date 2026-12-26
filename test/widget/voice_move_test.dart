// #109: moving a member by menu or drag, the notice of a move, the AFK room's setting and
// its silent stage. What the node allows is the node's answer; nothing here decides it.
import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/providers/afk_room_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/seat_notice_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/system_idle.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/call/call_stage_bar.dart';
import 'package:hollow/src/ui/call/seat_banner.dart';
import 'package:hollow/src/ui/chat/voice_channel_pane.dart';
import 'package:hollow/src/ui/mobile/mobile_call_chrome.dart';
import 'package:hollow/src/ui/mobile/mobile_voice_channel_route.dart';
import 'package:hollow/src/ui/server_settings/afk_room_setting.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/settings/audio_section.dart';
import 'package:hollow/src/ui/settings/settings_place.dart';
import 'package:hollow/src/ui/shell/voice_move.dart';

import '../helpers/nsfw_world.dart' show FixedGate;
import '../helpers/test_data.dart';
import '../helpers/voice_move_scene.dart';

void main() {
  final node = MoveNode();
  setUpAll(() {
    RustLib.initMock(api: node);
    SoundService.enabled = false;
    VoiceMover.wait = const Duration(milliseconds: 100);
  });
  setUp(node.reset);

  final desktop = TargetPlatformVariant.only(TargetPlatform.macOS);

  Future<ProviderContainer> pump(WidgetTester tester, Widget page,
      {VoiceChannelState? room,
      SeatNotice? notice,
      bool mayMove = true,
      Map<String, ChannelInfo>? channels,
      bool namesMarked = true,
      IdleSupport? idle}) async {
    tester.view.physicalSize = const Size(1000, 700);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(ProviderScope(
      overrides: [
        ...moveScene(room: room, notice: notice, mayMove: mayMove),
        if (channels != null)
          serverChannelsProvider.overrideWith((_, _) async => channels),
        if (idle != null) idleSupportProvider.overrideWithValue(idle),
        if (!namesMarked)
          ageGateProvider.overrideWith(
              () => FixedGate(const AgeGateState(allowedHere: false))),
      ],
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
            body: Align(alignment: Alignment.topLeft, child: page)),
      ),
    ));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    return ProviderScope.containerOf(tester.element(find.byType(Scaffold)));
  }

  Future<void> settle(WidgetTester tester) async {
    for (var i = 0; i < 8; i++) {
      await tester.pump(const Duration(milliseconds: 60));
    }
  }

  Future<void> menuOf(WidgetTester tester, String name) async {
    await tester.tap(find.text(name), buttons: kSecondaryMouseButton);
    await settle(tester);
  }

  group('the menu', () {
    testWidgets('offers the rooms the node takes, and asks the device there',
        (tester) async {
      await pump(tester, moveSidebar());
      await menuOf(tester, 'Mira');
      await tester.tap(find.text('Move to'));
      await settle(tester);
      expect(find.text('AFK'), findsNWidgets(2),
          reason: 'on the room itself and in the menu');
      expect(find.text('Staff'), findsOneWidget,
          reason: 'only the sidebar names a room the node refuses');
      await tester.tap(find.text('Raid').last);
      await settle(tester);
      expect(node.moves, ['$kMiraDevice $kLobby -> $kRaid']);
      await tester.pump(const Duration(seconds: 4));
    }, variant: desktop);

    testWidgets('has no "Move to" when the node names no room', (tester) async {
      node.rooms = {};
      await pump(tester, moveSidebar());
      await menuOf(tester, 'Mira');
      expect(find.text('Profile'), findsOneWidget, reason: 'the menu is open');
      expect(find.text('Move to'), findsNothing);
    }, variant: desktop);
  });

  group('a drag', () {
    Future<TestGesture> lift(WidgetTester tester) async {
      final g = await tester.startGesture(tester.getCenter(find.text('Mira')),
          kind: PointerDeviceKind.mouse);
      await g.moveBy(const Offset(0, 12));
      await g.moveBy(const Offset(0, 12));
      await settle(tester);
      return g;
    }

    // The room's own box comes first in it.
    bool takes(WidgetTester tester, String room) {
      final box = tester.firstWidget<DecoratedBox>(find.descendant(
          of: find.byWidgetPredicate(
              (w) => w is VoiceSeatTarget && w.channelId == room),
          matching: find.byType(DecoratedBox)));
      return (box.decoration as BoxDecoration).border != null;
    }

    testWidgets('lights up only the rooms that take the person', (tester) async {
      await pump(tester, moveSidebar());
      expect(takes(tester, kRaid), isFalse);
      final g = await lift(tester);
      expect([for (final r in [kLobby, kRaid, kStaff, kAway]) takes(tester, r)],
          [false, true, false, true]);
      await g.moveTo(tester.getCenter(find.text('Raid')));
      await settle(tester);
      await g.up();
      await settle(tester);
      expect(node.moves, ['$kMiraDevice $kLobby -> $kRaid']);
      expect(takes(tester, kRaid), isFalse, reason: 'the drag is over');
      await tester.pump(const Duration(seconds: 4));
    }, variant: desktop);

    testWidgets('onto a room that does not take them does nothing',
        (tester) async {
      await pump(tester, moveSidebar());
      final g = await lift(tester);
      await g.moveTo(tester.getCenter(find.text('Staff')));
      await settle(tester);
      await g.up();
      await settle(tester);
      expect(node.moves, isEmpty);
    }, variant: desktop);

    testWidgets('of someone who leaves meanwhile lets the rooms go dark',
        (tester) async {
      final c = await pump(tester, moveSidebar());
      final g = await lift(tester);
      expect(takes(tester, kRaid), isTrue, reason: 'precondition');
      (c.read(voiceChannelProvider.notifier) as SceneRoom)
          .put(seated().copyWith(participants: const {}));
      await settle(tester);
      expect(takes(tester, kRaid), isFalse);
      await g.up();
      await settle(tester);
    }, variant: desktop);

    testWidgets('does not start for someone who may move nobody',
        (tester) async {
      await pump(tester, moveSidebar(), mayMove: false);
      expect(find.byType(VoiceSeatDraggable), findsNothing);
    }, variant: desktop);
  });

  group('the notice', () {
    const banner = SeatBanner(serverId: kServerId1, channelId: kRaid);

    testWidgets('says who, and Go back refuses them and returns',
        (tester) async {
      final c = await pump(tester, banner,
          room: seated(room: kRaid), notice: movedNotice());
      expect(find.text('Juno moved you to Raid'), findsOneWidget);
      await tester.tap(find.text('Go back'));
      await settle(tester);
      expect(node.refused, [kFriendPeerId2]);
      final room = c.read(voiceChannelProvider.notifier) as SceneRoom;
      expect(room.joins, [kLobby]);
      expect(find.text('Juno moved you to Raid'), findsNothing);
    });

    testWidgets('stays until it is closed', (tester) async {
      await pump(tester, banner,
          room: seated(room: kRaid), notice: movedNotice());
      await tester.pump(const Duration(minutes: 10));
      expect(find.text('Juno moved you to Raid'), findsOneWidget);
      await tester.tap(find.bySemanticsLabel('Close'));
      await settle(tester);
      expect(find.text('Juno moved you to Raid'), findsNothing);
      expect(node.refused, isEmpty);
    });

    testWidgets('names the time away, and where to turn it off the first time',
        (tester) async {
      await pump(
          tester, const SeatBanner(serverId: kServerId1, channelId: kAway),
          room: seated(room: kAway, silent: true),
          notice: const SeatNotice(
              kind: SeatNoticeKind.away,
              serverId: kServerId1,
              channelId: kAway,
              from: kLobby,
              minutes: 15,
              first: true));
      expect(find.text('You were moved to Away after 15 minutes away'),
          findsOneWidget);
      expect(find.text(kAfkFirstLine), findsOneWidget);
      expect(find.text(kAfkRoomLine), findsOneWidget);
    });

    testWidgets('is nothing in an ordinary room, or beside another one',
        (tester) async {
      await pump(tester, banner, room: seated(room: kRaid));
      expect(tester.getSize(find.byType(SeatBanner)), Size.zero);
      await pump(tester, banner, notice: movedNotice());
      expect(tester.getSize(find.byType(SeatBanner)), Size.zero);
    });
  });

  testWidgets('the AFK room shows us muted with nothing to press but Leave',
      (tester) async {
    await pump(
        tester,
        const SizedBox(
          width: 1000,
          height: 700,
          child: VoiceChannelPane(
              serverId: kServerId1, channelId: kAway, channelName: 'Away'),
        ),
        room: seated(room: kAway, silent: true));
    final bar = tester.widget<CallStageBar>(find.byType(CallStageBar)).model;
    expect((bar.muted, bar.deafened), (true, true));
    expect([bar.onMute, bar.onDeafen, bar.onCamera, bar.onShare],
        everyElement(isNull));
    expect(bar.canRecord, isFalse);
    expect(find.text(kAfkRoomLine), findsOneWidget);
  }, variant: desktop);

  testWidgets('the phone screen of a room follows a move, and closes on a leave',
      (tester) async {
    final c = await pump(
        tester,
        Builder(
          builder: (context) => TextButton(
            onPressed: () => openMobileVoiceRoom(Navigator.of(context),
                serverId: kServerId1, channelId: kLobby, channelName: 'Lobby'),
            child: const Text('open'),
          ),
        ));
    Set<String> open() => {
          for (final r in tester.widgetList<MobileVoiceChannelRoute>(
              find.byType(MobileVoiceChannelRoute)))
            r.channelId,
        };
    await tester.tap(find.text('open'));
    await settle(tester);
    expect(open(), {kLobby});
    final room = c.read(voiceChannelProvider.notifier) as SceneRoom;
    room
      ..movingTo = kRaid
      ..put(const VoiceChannelState());
    await settle(tester);
    expect(open(), {kLobby}, reason: 'it waits for the new room');
    room.put(seated(room: kRaid));
    await settle(tester);
    expect(open(), {kRaid});
    room
      ..movingTo = null
      ..put(const VoiceChannelState());
    await settle(tester);
    expect(open(), isEmpty);
  }, variant: TargetPlatformVariant.only(TargetPlatform.iOS));

  // A locked phone draws no frame: the screen the first move opens is built only once the
  // phone wakes, when a second move has already gone by.
  testWidgets('a phone moved twice while it sleeps wakes in the room it sits in',
      (tester) async {
    final c = await pump(
        tester,
        Builder(
          builder: (context) => TextButton(
            onPressed: () => openMobileVoiceRoom(Navigator.of(context),
                serverId: kServerId1, channelId: kLobby, channelName: 'Lobby'),
            child: const Text('open'),
          ),
        ));
    await tester.tap(find.text('open'));
    await settle(tester);
    final room = c.read(voiceChannelProvider.notifier) as SceneRoom;
    for (final to in [kRaid, kAway]) {
      room
        ..movingTo = to
        ..put(const VoiceChannelState())
        ..put(seated(room: to));
      await tester.idle();
    }
    room.movingTo = null;
    await settle(tester);
    expect([
      for (final r in tester.widgetList<MobileVoiceChannelRoute>(
          find.byType(MobileVoiceChannelRoute)))
        r.channelId,
    ], [kAway]);
    await tester.pump(const Duration(seconds: 25));
    await settle(tester);
    expect(find.text("Couldn't join the room"), findsNothing);
    expect(find.byType(MobileVoiceChannelRoute), findsOneWidget);
  }, variant: TargetPlatformVariant.only(TargetPlatform.iOS));

  group('the setting', () {
    Widget rows() => const SizedBox(
        width: 700, child: AfkRoomRows(serverId: kServerId1));

    testWidgets('names a room, a time, or none', (tester) async {
      node.afk = null;
      await pump(tester, rows());
      expect(find.text('Time away'), findsNothing);
      await tester.tap(find.text('None'));
      await settle(tester);
      await tester.tap(find.text('Away'));
      await settle(tester);
      expect(node.afkSet, [(kAway, 15)]);
      await tester.tap(find.text('30 min'));
      await settle(tester);
      expect(node.afkSet.last, (kAway, 30));
      await tester.tap(find.text('Away'));
      await settle(tester);
      await tester.tap(find.text('None'));
      await settle(tester);
      expect(node.afkSet.last, ('', 0));
      expect(find.text('Time away'), findsNothing);
    });

    testWidgets('a room that is gone reads as none', (tester) async {
      node.afk = null;
      await pump(tester, rows());
      expect(find.text('None'), findsOneWidget);
    });

    testWidgets('names no NSFW room on a phone that may not',
        (tester) async {
      node.afk = null;
      await pump(tester, rows(), channels: {
        ...moveChannels,
        kAway: moveChannels[kAway]!.copyWith(nsfw: true),
      }, namesMarked: false);
      await tester.tap(find.text('None'));
      await settle(tester);
      expect(find.text('Raid'), findsOneWidget);
      expect(find.text('Away'), findsNothing);
    });

    testWidgets('a failed save goes back and says so', (tester) async {
      await pump(tester, rows());
      node.error = StateError('no');
      await tester.tap(find.text('5 min'));
      await settle(tester);
      expect(find.text("Couldn't save that. Try again."), findsOneWidget);
      await tester.pump(const Duration(seconds: 4));
    });

    const own = "Move me to the AFK room when I'm away";

    testWidgets('the personal switch works where the system can tell',
        (tester) async {
      await pump(tester, const SizedBox(width: 700, child: AfkMoveRow()));
      expect(find.text(own), findsOneWidget);
      final toggle = tester.widget<HollowToggle>(find.byType(HollowToggle));
      expect((toggle.value, toggle.onChanged != null), (true, true));
    });

    for (final (support, reason) in [
      (IdleSupport.wayland, 'on Wayland'),
      (IdleSupport.missing, 'Not available here'),
    ]) {
      testWidgets('it is off, with the reason, on ${support.name}',
          (tester) async {
        await pump(tester, const SizedBox(width: 700, child: AfkMoveRow()),
            idle: support);
        final toggle = tester.widget<HollowToggle>(find.byType(HollowToggle));
        expect((toggle.value, toggle.onChanged), (false, null));
        expect(find.textContaining(reason), findsOneWidget);
      });
    }

    testWidgets('a phone has no such row, on the page or in the search',
        (tester) async {
      await pump(tester, const SizedBox(width: 700, child: AfkMoveRow()),
          idle: IdleSupport.phone);
      expect(find.text(own), findsNothing);
      bool found({required bool computer}) =>
          settingsSearchHits('afk', AgeGateMode.desktop, computer: computer)
              .any((e) => e.label == own);
      expect(found(computer: true), isTrue);
      expect(found(computer: false), isFalse);
    });

    testWidgets('the search on the page asks what this device is',
        (tester) async {
      for (final (idle, hits) in [
        (IdleSupport.phone, findsNothing),
        (IdleSupport.wayland, findsOneWidget),
      ]) {
        await pump(tester, const SizedBox(width: 900, height: 600, child: SettingsPlace()),
            idle: idle);
        await tester.enterText(find.byType(EditableText).first, 'idle');
        await settle(tester);
        expect(find.text(own), hits, reason: idle.name);
        await tester.pumpWidget(const SizedBox());
      }
    }, variant: desktop);
  });
}
