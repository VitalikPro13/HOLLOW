/// The phone call bar's second line at real phone widths, with the app's own
/// fonts (the test font's square glyphs are twice as wide): the name
/// ellipsizes first, a link in trouble always shows and is never scaled (it
/// sheds its icon, then the timer, then ends in an ellipsis), the route never
/// shows (Vitalik, Nov 25), nothing overflows at any
/// text scale the app allows, the bar keeps its height and the title never
/// moves when the second line changes.
library;

import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/link_health_provider.dart';
import 'package:hollow/src/core/providers/media_route_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/status_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/link_resilience.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/call/call_stage_bar.dart';
import 'package:hollow/src/ui/components/drop_when_tight.dart';
import 'package:hollow/src/ui/components/first_that_fits.dart';
import 'package:hollow/src/ui/components/call_duration_text.dart';
import 'package:hollow/src/ui/components/hollow_badge.dart';
import 'package:hollow/src/ui/components/peer_id_text.dart';
import 'package:hollow/src/ui/components/server_avatar.dart';
import 'package:hollow/src/ui/mobile/mobile_call_chrome.dart';
import 'package:hollow/src/ui/mobile/mobile_minimised_call.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _roomName = 'A voice room with a rather long name for a phone';

/// The bar caps its text scale here (fixed-height chrome, like the dock).
const _cap = 1.3;

void main() {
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

  Finder inBar(Finder f) =>
      find.descendant(of: find.byType(MobileMinimisedCall), matching: f);

  Future<ProviderContainer> pump(
    WidgetTester tester, {
    required double width,
    required double scale,
    List<Override> extra = const [],
  }) async {
    tester.view.physicalSize = Size(width, 700);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(() {
      tester.view.resetPhysicalSize();
      tester.view.resetDevicePixelRatio();
    });
    final container = ProviderContainer(overrides: [
      ...hollowTestOverrides(extra: extra),
      ringtonePathProvider.overrideWith(_NoRingtone.new),
      statusProvider.overrideWith(_QuietStatus.new),
      profileProvider.overrideWith(_LongName.new),
      keptServersProvider.overrideWith((_) => const {
            's1': ServerInfo(
                serverId: 's1',
                name: 'Night owls',
                memberCount: 3,
                channelCount: 2),
          }),
    ]);
    addTearDown(container.dispose);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        builder: (context, child) => MediaQuery(
          data: MediaQuery.of(context)
              .copyWith(textScaler: TextScaler.linear(scale)),
          child: child!,
        ),
        home: const Scaffold(
          body: Align(
              alignment: Alignment.bottomCenter, child: MobileMinimisedCall()),
        ),
      ),
    ));
    await tester.pump(const Duration(milliseconds: 300));
    return container;
  }

  /// The badge the second line shows, or null.
  Finder? shownBadge(WidgetTester tester) {
    final lines = inBar(find.byType(DropWhenTight));
    if (lines.evaluate().isEmpty) return null;
    final line = tester.renderObject<RenderDropWhenTight>(lines);
    if (!line.showsExtra) return null;
    final shed = inBar(find.byType(FirstThatFits));
    if (shed.evaluate().isEmpty) return inBar(find.byType(HollowBadge));
    final chosen = tester.renderObject<RenderFirstThatFits>(shed).chosenIndex;
    return find
        .descendant(of: shed, matching: find.byType(HollowBadge))
        .at(chosen);
  }

  /// The checks every state shares; returns the badge shown, if any.
  Finder? checkFit(WidgetTester tester, Finder title, double scale) {
    expect(tester.takeException(), isNull);
    expect(tester.getRect(find.byType(MobileMinimisedCall)).height,
        MobileCallMetrics.bar + 2 * HollowSpacing.xs,
        reason: 'the bar keeps its height');
    final mute = tester.getRect(find.byType(CallMuteButton)).left;
    expect(tester.getRect(title).right, lessThanOrEqualTo(mute),
        reason: 'the name ellipsizes before Mute');
    final badge = shownBadge(tester);
    if (badge == null) return null;
    expect(tester.getRect(badge).right, lessThanOrEqualTo(mute),
        reason: 'the badge stays clear of Mute');
    expect(find.ancestor(of: badge, matching: find.byType(FittedBox)),
        findsNothing,
        reason: 'a badge is never scaled');
    final text = tester.widget<RichText>(
        find.descendant(of: badge, matching: find.byType(RichText)).first);
    final drawn = text.textScaler.scale(text.text.style!.fontSize!);
    final shown = scale < _cap ? scale : _cap;
    expect(drawn, greaterThanOrEqualTo(10 * shown - 0.01),
        reason: 'badge text at the 10 px floor times the text scale');
    for (final icon
        in find.descendant(of: badge, matching: find.byType(Icon)).evaluate()) {
      expect((icon.widget as Icon).size, 14);
      expect((icon.renderObject! as RenderBox).size, const Size(14, 14));
    }
    return badge;
  }

  bool timerShows(WidgetTester tester) => tester
      .renderObject<RenderDropWhenTight>(inBar(find.byType(DropWhenTight)))
      .showsLead;

  for (final width in [280.0, 300.0, 320.0, 375.0]) {
    for (final scale in [1.0, 1.3, 1.5, 2.0]) {
      final at = '${width.toInt()} px, text scale $scale';
      final roomy = width == 375 && scale == 1.0;

      testWidgets('a healthy DM call at $at', (tester) async {
        final c = await pump(tester,
            width: width,
            scale: scale,
            extra: [callProvider.overrideWith(() => _InCall(_live()))]);
        c.read(callMediaRouteProvider.notifier)
            .set(MediaRoute.memberForwarder);
        await tester.pump();
        expect(checkFit(tester, inBar(find.byType(PeerNameText)), scale),
            isNull,
            reason: 'never the route');
        expect(inBar(find.byType(CallDurationText)), findsOneWidget);
      });

      for (final health in LinkHealth.values.skip(1)) {
        testWidgets('a DM link ${health.name} at $at', (tester) async {
          final c = await pump(tester,
              width: width,
              scale: scale,
              extra: [callProvider.overrideWith(() => _InCall(_live()))]);
          c.read(callMediaRouteProvider.notifier).set(MediaRoute.direct);
          c.read(callLinkHealthProvider.notifier)
              .set(LinkHealthSnapshot(health: health));
          await tester.pump();
          final badge =
              checkFit(tester, inBar(find.byType(PeerNameText)), scale);
          expect(badge, isNotNull, reason: 'trouble always shows');
          expect(
              find.descendant(
                  of: badge!,
                  matching:
                      find.text(LinkHealthSnapshot(health: health).label!)),
              findsOneWidget);
          if (roomy) {
            expect(timerShows(tester), isTrue);
            expect(
                find.descendant(of: badge, matching: find.byType(Icon)),
                findsOneWidget);
          }
        });
      }

      testWidgets('every kind of trouble keeps or drops the timer alike at $at',
          (tester) async {
        final seen = <LinkHealth, bool>{};
        for (final health in LinkHealth.values.skip(1)) {
          final c = await pump(tester,
              width: width,
              scale: scale,
              extra: [callProvider.overrideWith(() => _InCall(_live()))]);
          c.read(callLinkHealthProvider.notifier)
              .set(LinkHealthSnapshot(health: health));
          await tester.pump();
          seen[health] = timerShows(tester);
          await tester.pumpWidget(const SizedBox());
        }
        expect(seen.values.toSet(), hasLength(1), reason: '$seen');
      });

      testWidgets('a healthy room at $at', (tester) async {
        final c = await pump(tester, width: width, scale: scale, extra: [
          voiceChannelProvider.overrideWith(() => _Room(_room)),
        ]);
        expect(inBar(find.byType(ServerAvatar)), findsOneWidget);
        c.read(vcMediaRouteProvider.notifier)
          ..setFor('dev-a', MediaRoute.direct)
          ..setFor('dev-b', MediaRoute.relayed);
        await tester.pump();
        expect(checkFit(tester, inBar(find.text(_roomName)), scale), isNull,
            reason: 'never the route');
      });

      testWidgets('a room, every leg reconnecting, at $at', (tester) async {
        final c = await pump(tester, width: width, scale: scale, extra: [
          voiceChannelProvider.overrideWith(() => _Room(_room)),
        ]);
        for (final d in ['dev-a', 'dev-b']) {
          c.read(vcLinkHealthProvider.notifier).setFor(
              d, const LinkHealthSnapshot(health: LinkHealth.reconnecting));
        }
        await tester.pump();
        expect(
            checkFit(tester, inBar(find.text(_roomName)), scale), isNotNull);
      });
    }
  }

  for (final width in [320.0, 375.0]) {
    for (final scale in [1.0, 1.3]) {
      testWidgets(
          'the title never moves with the second line '
          '(${width.toInt()} px, text scale $scale)', (tester) async {
        final tops = <String, double>{};
        Future<void> measure(String state, CallState call,
            {MediaRoute? route, LinkHealth? health}) async {
          final c = await pump(tester,
              width: width,
              scale: scale,
              extra: [callProvider.overrideWith(() => _InCall(call))]);
          if (route != null) {
            c.read(callMediaRouteProvider.notifier).set(route);
          }
          if (health != null) {
            c.read(callLinkHealthProvider.notifier)
                .set(LinkHealthSnapshot(health: health));
          }
          await tester.pump();
          expect(tester.takeException(), isNull);
          tops[state] = tester.getRect(inBar(find.byType(PeerNameText))).top;
          await tester.pumpWidget(const SizedBox());
        }

        await measure('calling', _ringingOut());
        await measure('connecting', _connecting());
        await measure('live', _live());
        await measure('live, relayed', _live(), route: MediaRoute.relayed);
        for (final h in LinkHealth.values.skip(1)) {
          await measure('live, ${h.name}', _live(),
              route: MediaRoute.relayed, health: h);
        }
        expect(tops.values.toSet(), hasLength(1), reason: '$tops');
      });
    }
  }
}

CallState _live() => CallState(
      status: CallStatus.active,
      peerId: kFriendPeerId1,
      callId: 'c1',
      direction: CallDirection.outgoing,
      startedAt: DateTime.now().subtract(const Duration(minutes: 12)),
    );

CallState _ringingOut() => const CallState(
      status: CallStatus.ringing,
      peerId: kFriendPeerId1,
      callId: 'c1',
      direction: CallDirection.outgoing,
    );

CallState _connecting() => const CallState(
      status: CallStatus.connecting,
      peerId: kFriendPeerId1,
      callId: 'c1',
      direction: CallDirection.outgoing,
    );

final _room = VoiceChannelState(
  currentServerId: 's1',
  currentChannelId: 'v1',
  currentChannelName: _roomName,
  joinedAt: DateTime.now().subtract(const Duration(minutes: 3)),
  participants: const {
    's1': {
      'v1': {kLocalPeerId, 'dev-a', 'dev-b'},
    },
  },
);

class _InCall extends CallNotifier {
  final CallState initial;
  _InCall(this.initial);

  @override
  CallState build() => initial;
}

class _Room extends VoiceChannelNotifier {
  final VoiceChannelState initial;
  _Room(this.initial);

  @override
  VoiceChannelState build() => initial;
}

class _LongName extends ProfileNotifier {
  @override
  Map<String, storage_api.UserProfile> build() => {
        kFriendPeerId1: const storage_api.UserProfile(
          peerId: kFriendPeerId1,
          displayName: 'Maximiliana Konstantinopoulou-Wetherby',
          status: '',
          aboutMe: '',
          updatedAt: 0,
          twitchUsername: '',
          showcaseBoard: '',
          avatarFrame: '',
          avatarAnim: '',
          bannerAnim: '',
          supportCreds: '',
          nameColor: '',
          background: '',
        ),
      };
}

class _QuietStatus extends StatusNotifier {
  @override
  StatusState build() => const StatusState();
}

class _NoRingtone extends RingtonePathNotifier {
  @override
  Future<String?> build() async => null;
}
