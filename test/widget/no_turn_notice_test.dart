/// tmp7 item 16: on a relay that offers no TURN server, a leg with someone who
/// is not a friend or one of our devices (HOL-SEC-237) cannot form unless both
/// sides allow it direct, so the voice room and meeting stage (desktop) and the
/// phone's room screen say so in one line. It shows only while such a person is
/// present (or, under Always relay, anyone): with friends alone, on a relay with
/// TURN, or while the relay's answer is unknown there is nothing to explain. A
/// DM call never shows it: it only reaches friends, keyed by master.
///
/// What a wrong build would silently get wrong: the line on every relay while
/// credentials are still on their way, the line for a room of friends or a
/// friend's DM call, the line hidden because only OUR side allows direct, a
/// line left stale after a friend or block lands, or the line squeezing the
/// phone header at 320 px.
library;

import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/ice_config_provider.dart';
import 'package:hollow/src/core/providers/relay_status_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/status_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/call/call_stage.dart';
import 'package:hollow/src/ui/call/call_stage_sources.dart';
import 'package:hollow/src/ui/call/no_turn_notice.dart';
import 'package:hollow/src/ui/dialogs/no_turn_dialog.dart';
import 'package:hollow/src/ui/mobile/mobile_voice_channel_route.dart';

import '../helpers/test_app.dart';

const _stranger = 'dev-stranger';
const _friendDevice = 'dev-friend';
const _miraMaster = 'mira-master';
const _miraPhone = 'mira-phone';
const _shotKey = Key('no-turn-shot');

/// The relay's status, credentials and Rust's trust read, as one fixture.
List<Override> _relay({
  bool? turn,
  bool credentials = false,
  bool Function(String)? trusted,
}) =>
    [
      relayStatusProvider.overrideWith(() => _Status(RelayStatus(turn: turn))),
      iceConfigProvider.overrideWith(() => _Ice(credentials)),
      peerLegTrustedProvider
          .overrideWithValue(trusted ?? const {_friendDevice}.contains),
      ringtonePathProvider.overrideWith(_NoRingtone.new),
      statusProvider.overrideWith(_QuietStatus.new),
    ];

VoiceChannelState _room(Set<String> present, {String server = 's1'}) =>
    VoiceChannelState(
      currentServerId: server,
      currentChannelId: 'v1',
      currentChannelName: 'Jam room',
      joinedAt: DateTime.now().subtract(const Duration(minutes: 42)),
      participants: {
        server: {'v1': present},
      },
    );

Future<ProviderContainer> _pump(
  WidgetTester tester,
  Widget child, {
  required Size size,
  required List<Override> overrides,
  double scale = 1.0,
  bool light = false,
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1.0;
  addTearDown(() {
    tester.view.resetPhysicalSize();
    tester.view.resetDevicePixelRatio();
  });
  final container =
      ProviderContainer(overrides: hollowTestOverrides(extra: overrides));
  addTearDown(container.dispose);
  await tester.pumpWidget(UncontrolledProviderScope(
    container: container,
    child: MaterialApp(
      debugShowCheckedModeBanner: false,
      theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
      builder: (ctx, w) => MediaQuery(
          data: MediaQuery.of(ctx)
              .copyWith(textScaler: TextScaler.linear(scale)),
          child: w!),
      home: RepaintBoundary(key: _shotKey, child: Scaffold(body: child)),
    ),
  ));
  await tester.pump(const Duration(milliseconds: 300));
  return container;
}

Widget _desktopStage({String server = 's1'}) => SizedBox.expand(
      child: CallStage(
          source: VcCallStageSource(serverId: server, channelId: 'v1')),
    );

const _phoneRoom = MobileVoiceChannelRoute(
    serverId: 's1', channelId: 'v1', channelName: 'Jam room');

Finder get _line => find.text(kNoTurnNoticeText);

void main() {
  group('when it shows', () {
    testWidgets('a stranger in the room on a relay with no TURN server',
        (tester) async {
      await _pump(tester, _desktopStage(),
          size: const Size(1280, 800),
          overrides: [
            ..._relay(turn: false),
            voiceChannelProvider
                .overrideWith(() => _Room(_room({_stranger, _friendDevice}))),
          ]);
      expect(_line.hitTestable(), findsOneWidget);
      expect(find.bySemanticsLabel(kNoTurnNoticeText), findsOneWidget,
          reason: 'one sentence for a screen reader, the icon left out');
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('a meeting uses the same stage and the same line',
        (tester) async {
      const conf = 'conf:abcd';
      await _pump(tester, _desktopStage(server: conf),
          size: const Size(1280, 800),
          overrides: [
            ..._relay(turn: false),
            voiceChannelProvider
                .overrideWith(() => _Room(_room({_stranger}, server: conf))),
          ]);
      expect(_line, findsOneWidget);
      await tester.pumpWidget(const SizedBox());
    });

    for (final (why, turn, credentials, present) in [
      ('only friends and our devices are here', false, false, {_friendDevice}),
      ('the relay offers TURN', true, false, {_stranger}),
      ("the relay's answer is unknown", null, false, {_stranger}),
      ('credentials came whatever the status said', false, true, {_stranger}),
      ('nobody else is here', false, false, <String>{}),
    ]) {
      testWidgets('nothing when $why', (tester) async {
        await _pump(tester, _desktopStage(),
            size: const Size(1280, 800),
            overrides: [
              ..._relay(turn: turn, credentials: credentials),
              voiceChannelProvider.overrideWith(() => _Room(_room(present))),
            ]);
        expect(_line, findsNothing);
        expect(find.byKey(const ValueKey('no-turn-notice')), findsNothing,
            reason: 'no space held for it either');
        await tester.pumpWidget(const SizedBox());
      });
    }

    testWidgets('it leaves once the stranger does', (tester) async {
      final room = _Room(_room({_stranger, _friendDevice}));
      await _pump(tester, _desktopStage(),
          size: const Size(1280, 800),
          overrides: [
            ..._relay(turn: false),
            voiceChannelProvider.overrideWith(() => room),
          ]);
      expect(_line, findsOneWidget);
      room.set(_room({_friendDevice}));
      await tester.pump();
      expect(_line, findsNothing);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets("the relay's answer reaches a room already on screen",
        (tester) async {
      // The status lands after the room opened, and nothing in the room
      // changes: the line must follow the read on its own.
      final c = await _pump(tester, _desktopStage(),
          size: const Size(1280, 800),
          overrides: [
            ..._relay(turn: null),
            voiceChannelProvider.overrideWith(() => _Room(_room({_stranger}))),
          ]);
      expect(_line, findsNothing);
      c.read(relayStatusProvider.notifier).set(const RelayStatus(turn: false));
      await tester.pump();
      expect(_line, findsOneWidget);
      c.read(relayStatusProvider.notifier).set(const RelayStatus(turn: true));
      await tester.pump();
      expect(_line, findsNothing);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('our toggle on: the line stays and says they decide too',
        (tester) async {
      // Reviewer R2. Our verdict then lets the stranger go direct on OUR side,
      // but their own toggle can keep the leg relayed, which nothing carries.
      final c = await _pump(tester, _desktopStage(),
          size: const Size(1280, 800),
          overrides: [
            ..._relay(turn: false),
            peerLegRelayOnlyProvider.overrideWithValue((_) => false),
            directWithNonFriendsProvider.overrideWith(_Direct.new),
            voiceChannelProvider.overrideWith(() => _Room(_room({_stranger}))),
          ]);
      expect(_line, findsOneWidget);
      (c.read(directWithNonFriendsProvider.notifier) as _Direct).flip();
      await tester.pump();
      expect(_line, findsNothing);
      expect(find.text(kNoTurnTheyAllowText), findsOneWidget);
      expect(find.bySemanticsLabel(kNoTurnTheyAllowText), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('Always relay on mid-call: the start dialog\'s words, friends too',
        (tester) async {
      final c = await _pump(tester, _desktopStage(),
          size: const Size(1280, 800),
          overrides: [
            ..._relay(turn: false),
            alwaysRelayCallsProvider.overrideWith(_Always.new),
            voiceChannelProvider
                .overrideWith(() => _Room(_room({_friendDevice}))),
          ]);
      expect(find.byKey(const ValueKey('no-turn-notice')), findsNothing,
          reason: 'a room of friends connects directly');
      (c.read(alwaysRelayCallsProvider.notifier) as _Always).flip();
      await tester.pump();
      expect(find.text(kNoTurnAlwaysRelayText), findsOneWidget,
          reason: 'every leg is relayed now, a friend\'s too');
      expect(_line, findsNothing);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('a friendship landing while the room is open takes it away',
        (tester) async {
      final trusted = <String>{_friendDevice};
      final c = await _pump(tester, _desktopStage(),
          size: const Size(1280, 800),
          overrides: [
            ..._relay(turn: false, trusted: trusted.contains),
            friendsProvider.overrideWith(_Friends.new),
            voiceChannelProvider
                .overrideWith(() => _Room(_room({_stranger, _friendDevice}))),
          ]);
      expect(_line, findsOneWidget);
      // Rust's store has the friend first; the list Dart loads from it after.
      trusted.add(_stranger);
      (c.read(friendsProvider.notifier) as _Friends).reload();
      await tester.pump();
      expect(_line, findsNothing);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('a block brings it back once the block has landed in Rust',
        (tester) async {
      final trusted = <String>{_friendDevice};
      final c = await _pump(tester, _desktopStage(),
          size: const Size(1280, 800),
          overrides: [
            ..._relay(turn: false, trusted: trusted.contains),
            voiceChannelProvider
                .overrideWith(() => _Room(_room({_friendDevice}))),
          ]);
      expect(_line, findsNothing);
      trusted.remove(_friendDevice);
      c.read(blockListLandedProvider.notifier).state++;
      await tester.pump();
      expect(_line, findsOneWidget);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('a device link landing re-reads trust', (tester) async {
      final trusted = <String>{};
      final c = await _pump(tester, _desktopStage(),
          size: const Size(1280, 800),
          overrides: [
            ..._relay(turn: false, trusted: trusted.contains),
            deviceLinkProvider.overrideWith(_Links.new),
            voiceChannelProvider
                .overrideWith(() => _Room(_room({_friendDevice}))),
          ]);
      expect(_line, findsOneWidget, reason: 'nobody places the device yet');
      trusted.add(_friendDevice);
      (c.read(deviceLinkProvider.notifier) as _Links)
          .link(_friendDevice, 'friend-master');
      await tester.pump();
      expect(_line, findsNothing);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('trust is read once per set of people, not per frame',
        (tester) async {
      final asked = <String>[];
      final room = _Room(_room({_stranger, _friendDevice}));
      await _pump(tester, _desktopStage(),
          size: const Size(1280, 800),
          overrides: [
            ..._relay(
                turn: false,
                trusted: (id) {
                  asked.add(id);
                  return id == _friendDevice;
                }),
            voiceChannelProvider.overrideWith(() => room),
          ]);
      expect(_line, findsOneWidget);
      final first = asked.length;
      expect(first, inInclusiveRange(1, 2));
      // The room rebuilds (a camera, a mute) with the same people in it.
      for (var i = 0; i < 5; i++) {
        room.set(_room({_stranger, _friendDevice})
            .copyWith(peerCameraOn: {_friendDevice: i.isEven}));
        await tester.pump();
      }
      expect(_line, findsOneWidget);
      expect(asked, hasLength(first), reason: 'no FFI per build');
      await tester.pumpWidget(const SizedBox());
    });
  });

  group('a DM call', () {
    // Reviewer R1. The DM stage keys the peer by MASTER, and Rust's trust read
    // counts a bare master id as nobody's device (G1); a friend's call would
    // read as a stranger's. DM calls only reach friends: no line, no read.
    testWidgets('a call with a friend never shows the line or asks Rust',
        (tester) async {
      final asked = <String>[];
      await _pump(
          tester,
          const SizedBox.expand(
              child: CallStage(source: DmCallStageSource(_miraMaster))),
          size: const Size(1280, 800),
          overrides: [
            ..._relay(
                turn: false,
                trusted: (id) {
                  asked.add(id);
                  return id == _miraPhone;
                }),
            peerLegRelayOnlyProvider.overrideWithValue((id) {
              asked.add(id);
              return id == _miraMaster;
            }),
            callProvider.overrideWith(_InCall.new),
            deviceLinkProvider.overrideWith(_Links.mira),
          ]);
      expect(find.byType(StageGrid), findsOneWidget,
          reason: 'the DM stage is up, so the test is not vacuous');
      expect(asked, isNot(contains(_miraMaster)));
      expect(asked, isEmpty, reason: 'the DM stage asks nothing');
      expect(find.byKey(const ValueKey('no-turn-notice')), findsNothing);
      await tester.pumpWidget(const SizedBox());
    });
  });

  group('the phone', () {
    for (final width in [320.0, 375.0]) {
      for (final scale in [1.0, 1.5, 2.0]) {
        testWidgets('the room screen at $width px, text x$scale',
            (tester) async {
          await _pump(tester, _phoneRoom,
              size: Size(width, 700),
              scale: scale,
              overrides: [
                ..._relay(turn: false),
                voiceChannelProvider.overrideWith(
                    () => _Room(_room({_stranger, _friendDevice}))),
              ]);
          expect(tester.takeException(), isNull);
          expect(_line.hitTestable(), findsOneWidget);
          final line = tester.getRect(_line);
          expect(line.left, greaterThanOrEqualTo(16));
          expect(line.right, lessThanOrEqualTo(width - 16));
          expect(find.textContaining(RegExp(r'^\d+:\d\d$')), findsOneWidget,
              reason: 'the timer in the header stays');
          await tester.pumpWidget(const SizedBox());
        });
      }
    }

    testWidgets("it stays above a share you're watching", (tester) async {
      final watching = _room({_stranger, _friendDevice}).copyWith(
        peerScreenSharing: const {_friendDevice: true},
        watchingScreenShares: const {_friendDevice},
      );
      await _pump(tester, _phoneRoom,
          size: const Size(375, 700),
          overrides: [
            ..._relay(turn: false),
            voiceChannelProvider.overrideWith(() => _Room(watching)),
          ]);
      expect(tester.takeException(), isNull);
      expect(find.text('In the room'), findsOneWidget,
          reason: 'the watching view is up');
      expect(_line.hitTestable(), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('a room of friends shows nothing on the phone',
        (tester) async {
      await _pump(tester, _phoneRoom,
          size: const Size(375, 700),
          overrides: [
            ..._relay(turn: false),
            voiceChannelProvider
                .overrideWith(() => _Room(_room({_friendDevice}))),
          ]);
      expect(_line, findsNothing);
      await tester.pumpWidget(const SizedBox());
    });
  });

  _renders();
}

/// PNGs for reading by eye, written only when HOLLOW_SHOT_DIR is set. "Before"
/// is the same room on a build without the line, which draws exactly what a
/// relay with TURN draws here: the line takes no space when it is hidden.
void _renders() {
  final outDir = Platform.environment['HOLLOW_SHOT_DIR'];
  if (outDir == null) return;
  group('renders', () {
    setUpAll(() async {
      final lucide = await rootBundle
          .load('packages/lucide_icons_flutter/assets/lucide.ttf');
      await (FontLoader('packages/lucide_icons_flutter/Lucide')
            ..addFont(Future.value(lucide)))
          .load();
      for (final face in Directory('assets/fonts').listSync()) {
        final name = face.uri.pathSegments.last;
        if (!name.endsWith('.ttf') ||
            !(name.startsWith('Onest') || name.startsWith('GeistMono'))) {
          continue;
        }
        final family = name.startsWith('Onest') ? 'Onest' : 'GeistMono';
        final bytes = File(face.path).readAsBytesSync();
        await (FontLoader(family)
              ..addFont(Future.value(ByteData.view(bytes.buffer))))
            .load();
      }
    });

    Future<void> shoot(WidgetTester tester, String name) async {
      final boundary =
          tester.renderObject<RenderRepaintBoundary>(find.byKey(_shotKey));
      await tester.runAsync(() async {
        final image = await boundary.toImage();
        final data = await image.toByteData(format: ui.ImageByteFormat.png);
        image.dispose();
        final file = File('$outDir${Platform.pathSeparator}$name.png');
        file.parent.createSync(recursive: true);
        file.writeAsBytesSync(data!.buffer.asUint8List());
      });
    }

    for (final light in [false, true]) {
      final theme = light ? 'light' : 'dark';
      for (final (state, turn) in [('before', true), ('after', false)]) {
        testWidgets('desktop $state $theme', (tester) async {
          await _pump(tester, _desktopStage(),
              size: const Size(1280, 720),
              light: light,
              overrides: [
                ..._relay(turn: turn),
                voiceChannelProvider.overrideWith(
                    () => _Room(_room({_stranger, _friendDevice}))),
              ]);
          await shoot(tester, 'desktop_${state}_$theme');
          await tester.pumpWidget(const SizedBox());
        });
        if (state == 'after') {
          for (final (variant, direct, always) in [
            ('theyallow', true, false),
            ('alwaysrelay', false, true),
          ]) {
            testWidgets('desktop $variant $theme', (tester) async {
              final c = await _pump(tester, _desktopStage(),
                  size: const Size(1280, 720),
                  light: light,
                  overrides: [
                    ..._relay(turn: false),
                    directWithNonFriendsProvider.overrideWith(_Direct.new),
                    alwaysRelayCallsProvider.overrideWith(_Always.new),
                    voiceChannelProvider.overrideWith(
                        () => _Room(_room({_stranger, _friendDevice}))),
                  ]);
              if (direct) {
                (c.read(directWithNonFriendsProvider.notifier) as _Direct)
                    .flip();
              }
              if (always) {
                (c.read(alwaysRelayCallsProvider.notifier) as _Always).flip();
              }
              await tester.pump();
              await shoot(tester, 'desktop_${variant}_$theme');
              await tester.pumpWidget(const SizedBox());
            });
            testWidgets('phone 320 $variant $theme', (tester) async {
              final c = await _pump(tester, _phoneRoom,
                  size: const Size(320, 700),
                  light: light,
                  overrides: [
                    ..._relay(turn: false),
                    directWithNonFriendsProvider.overrideWith(_Direct.new),
                    alwaysRelayCallsProvider.overrideWith(_Always.new),
                    voiceChannelProvider.overrideWith(
                        () => _Room(_room({_stranger, _friendDevice}))),
                  ]);
              if (direct) {
                (c.read(directWithNonFriendsProvider.notifier) as _Direct)
                    .flip();
              }
              if (always) {
                (c.read(alwaysRelayCallsProvider.notifier) as _Always).flip();
              }
              await tester.pump();
              await shoot(tester, 'phone320_${variant}_$theme');
              await tester.pumpWidget(const SizedBox());
            });
          }
        }
        for (final width in [375.0, 320.0]) {
          testWidgets('phone ${width.toInt()} $state $theme', (tester) async {
            await _pump(tester, _phoneRoom,
                size: Size(width, 700),
                light: light,
                overrides: [
                  ..._relay(turn: turn),
                  voiceChannelProvider.overrideWith(
                      () => _Room(_room({_stranger, _friendDevice}))),
                ]);
            await shoot(tester, 'phone${width.toInt()}_${state}_$theme');
            await tester.pumpWidget(const SizedBox());
          });
        }
      }
    }
  });
}

class _Status extends RelayStatusNotifier {
  _Status(this.initial);
  final RelayStatus initial;
  @override
  RelayStatus? build() => initial.turn == null ? null : initial;
}

/// The real notifier with credentials either held or not, never fetched.
class _Ice extends IceConfigNotifier {
  _Ice(this.credentials);
  final bool credentials;
  @override
  bool get hasTurnCredentials => credentials;

  // No Always relay listener: its log line goes through the FFI.
  @override
  Map<String, dynamic> build() => const {};
}

class _Direct extends DirectWithNonFriendsNotifier {
  void flip() => state = !state;
}

class _Always extends AlwaysRelayCallsNotifier {
  @override
  bool build() => false;
  void flip() => state = !state;
}

class _Friends extends FriendsNotifier {
  @override
  Map<String, FriendInfo> build() => {};
  void reload() => state = {};
}

class _Links extends DeviceLinkNotifier {
  _Links([this.initial = const {}]);
  _Links.mira() : initial = const {_miraPhone: _miraMaster};
  final Map<String, String> initial;
  @override
  DeviceLinkState build() => DeviceLinkState(links: initial);
  void link(String device, String master) =>
      state = DeviceLinkState(links: {...state.links, device: master});
}

class _InCall extends CallNotifier {
  @override
  CallState build() => CallState(
        status: CallStatus.active,
        peerId: _miraPhone,
        callId: 'c1',
        direction: CallDirection.outgoing,
        startedAt: DateTime.now(),
      );
}

class _Room extends VoiceChannelNotifier {
  _Room(this.initial);
  final VoiceChannelState initial;
  @override
  VoiceChannelState build() => initial;
  void set(VoiceChannelState next) => state = next;
}

class _QuietStatus extends StatusNotifier {
  @override
  StatusState build() => const StatusState();
}

class _NoRingtone extends RingtonePathNotifier {
  @override
  Future<String?> build() async => null;
}
