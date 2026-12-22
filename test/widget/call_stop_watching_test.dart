/// Stop watching on the call bar (#216): one press ends the only share we
/// watch, several open a menu that names them. Never for our own share or an
/// offer, on every stage host, in the pane and in full screen.
library;

import 'dart:async';
import 'dart:io';
import 'dart:ui' show PointerDeviceKind;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_delay_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/conference_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/media_route_provider.dart';
import 'package:hollow/src/core/providers/recording_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/window_fullscreen.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/call/call_stage.dart';
import 'package:hollow/src/ui/call/call_stage_bar.dart';
import 'package:hollow/src/ui/call/call_stage_data.dart';
import 'package:hollow/src/ui/call/call_stage_sources.dart';
import 'package:hollow/src/ui/components/share_volume_control.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _me = kLocalPeerId;
const _server = kServerId1;
const _channel = kVoiceChannelId;

CallShare _share(String owner,
        {bool watched = true, bool mine = false, String? name}) =>
    CallShare(
      owner: owner,
      master: owner,
      isMine: mine,
      name: mine ? 'You' : name ?? owner,
      watched: watched,
    );

CallStageData _data(List<CallShare> shares,
        {CallSourceId? focus, bool gridOn = false}) =>
    CallStageData(
      people: const [],
      shares: shares,
      focus: focus,
      gridOn: gridOn,
      onFocus: (_) {},
      onGrid: (_) {},
      onWatch: (_) {},
      onStopWatching: (_) {},
      onStopSharing: () {},
    );

/// The shares a menu follows, for a bar with no call behind it.
final _live = StateProvider<List<CallShare>>((_) => const []);

CallBarModel _bar(
  List<CallShare> watched,
  FutureOr<void> Function(String owner) stop, {
  bool busy = false,
}) =>
    CallBarModel(
      startedAt: DateTime.now().subtract(const Duration(hours: 2)),
      muted: false,
      deafened: false,
      onMute: () {},
      onDeafen: () {},
      cameraOn: false,
      onCamera: () {},
      sharing: busy,
      onShare: () {},
      onChangeSource: busy ? () {} : null,
      layout: busy ? CallLayoutAction.showEveryone : null,
      onLayout: () {},
      fullscreen: false,
      onFullscreen: () {},
      watched: watched,
      followWatched: (_, ref) => ref.watch(_live),
      onStopWatching: stop,
      leaveLabel: 'Leave the room',
      onLeave: () {},
    );

class _Recording extends RecordingNotifier {
  @override
  RecordingState build() =>
      RecordingState(isMyRecording: true, myStartedAt: DateTime.now());
}

/// Counts the stops and runs the real one. With no node under the test its
/// signal to the sharer throws, so every stop here also FAILS at its end.
class _Room extends VoiceChannelNotifier {
  final VoiceChannelState initial;
  _Room(this.initial);
  final stops = <String>[];
  int mutes = 0;

  @override
  VoiceChannelState build() => initial;

  @override
  void toggleMute() => mutes++;

  @override
  Future<void> stopWatchingScreenShare(String peerId) {
    stops.add(peerId);
    return super.stopWatchingScreenShare(peerId);
  }

  /// The sharer stopped sharing.
  void ended(String owner) => state = state.copyWith(
        peerScreenSharing: {...state.peerScreenSharing}..remove(owner),
        watchingScreenShares: {...state.watchingScreenShares}..remove(owner),
      );

  void endedAll() => state = state
      .copyWith(peerScreenSharing: const {}, watchingScreenShares: const {});

  void left() => state = const VoiceChannelState();
}

class _Dm extends CallNotifier {
  final CallState initial;
  _Dm(this.initial);
  int stops = 0;

  @override
  CallState build() => initial;

  @override
  Future<void> stopWatchingRemoteScreenShare() async {
    stops++;
    state = state.copyWith(watchingRemoteShare: false);
  }
}

class _Window extends FullscreenNotifier {
  @override
  Future<bool> applyWindow(bool on) async => on;

  @override
  bool get waitsForResize => false;
}

Finder _button(String label) => find.byWidgetPredicate(
    (w) => w is CallToggleButton && w.label == label);
final _stop = _button('Stop watching');

Future<ProviderContainer> _pump(
  WidgetTester tester,
  Widget child, {
  Size size = const Size(1280, 800),
  double scale = 1,
  List<Override> extra = const [],
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  final container = ProviderContainer(
      overrides: hollowTestOverrides(extra: [
    localDevicePeerIdProvider.overrideWith((_) async => null),
    fullscreenProvider.overrideWith(_Window.new),
    ...extra,
  ]));
  addTearDown(container.dispose);
  await tester.pumpWidget(UncontrolledProviderScope(
    container: container,
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      builder: (ctx, w) => MediaQuery(
          data: MediaQuery.of(ctx)
              .copyWith(textScaler: TextScaler.linear(scale)),
          child: w!),
      home: Scaffold(body: child),
    ),
  ));
  await tester.pump(const Duration(milliseconds: 300));
  return container;
}

/// A bar at the foot of the window, its menu following [shares].
Future<ProviderContainer> _pumpBar(
  WidgetTester tester,
  List<CallShare> shares,
  FutureOr<void> Function(String owner) stop,
) async {
  final c = await _pump(
    tester,
    Align(
      alignment: Alignment.bottomCenter,
      child: CallStageBar(model: _bar(shares, stop)),
    ),
  );
  c.read(_live.notifier).state = shares;
  return c;
}

Future<void> _settle(WidgetTester tester) async {
  await tester.pump();
  await tester.pump(const Duration(milliseconds: 300));
  await tester.pump(const Duration(milliseconds: 300));
}

Future<void> _tap(WidgetTester tester, Finder what) async {
  await tester.tap(what);
  await _settle(tester);
}

Future<void> _moveMouse(WidgetTester tester) async {
  final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
  await mouse.addPointer(location: const Offset(300, 300));
  await mouse.moveTo(const Offset(320, 320));
  await tester.pump(const Duration(milliseconds: 300));
}

VoiceChannelState _watchingRoom(
  Set<String> watching, {
  String serverId = _server,
  String? focus,
  bool sharing = false,
  Set<String> offers = const {},
}) =>
    VoiceChannelState(
      currentServerId: serverId,
      currentChannelId: _channel,
      joinedAt: DateTime.now(),
      participants: {
        serverId: {
          _channel: {_me, ...watching, ...offers}
        }
      },
      isScreenSharing: sharing,
      peerScreenSharing: {
        for (final p in [...watching, ...offers]) p: true
      },
      watchingScreenShares: watching,
      focusedScreenSharePeerId: focus,
      focusedSourceType: 'screen',
    );

/// Real faces, so widths are what a person sees.
Future<void> _fonts() async {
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
}

void main() {
  setUpAll(_fonts);

  group('which shares count', () {
    test('never ours, never an offer', () {
      final data = _data([
        _share(_me, mine: true),
        _share('ana', watched: false),
        _share('mira'),
      ]);
      expect([for (final s in data.watchedShares) s.owner], ['mira']);
    });

    test('the focused one first, the rest in their order', () {
      final shares = [_share('ana'), _share('juno'), _share('mira')];
      List<String> order(CallStageData d) =>
          [for (final s in d.watchedShares) s.owner];
      const focus = CallSourceId.screen('mira');
      expect(order(_data(shares, focus: focus)), ['mira', 'ana', 'juno']);
      expect(order(_data(shares)), ['ana', 'juno', 'mira']);
      expect(order(_data(shares, focus: focus, gridOn: true)),
          ['ana', 'juno', 'mira'],
          reason: 'nothing is centred while everyone shows');
      expect(order(_data(shares, focus: const CallSourceId.camera('mira'))),
          ['ana', 'juno', 'mira'],
          reason: "Mira's camera is centred, not her screen");
    });
  });

  group('the bar', () {
    testWidgets('no button while we watch nothing', (tester) async {
      await _pumpBar(tester, const [], (_) {});
      expect(_stop, findsNothing);
    });

    testWidgets('one share: a press stops it, with no menu', (tester) async {
      final stopped = <String>[];
      await _pumpBar(tester, [_share('mira')], stopped.add);
      expect(tester.widget<CallToggleButton>(_stop).on, isTrue);
      expect(find.bySemanticsLabel('Stop watching'), findsOneWidget);
      await _tap(tester, _stop);
      expect(stopped, ['mira']);
      expect(find.text("mira's screen"), findsNothing);
    });

    testWidgets('it follows the share buttons, before the layout group',
        (tester) async {
      await _pump(
          tester,
          Center(
              child: CallStageBar(
                  model: _bar([_share('mira')], (_) {}, busy: true))));
      final xs = [
        for (final label in [
          'Stop sharing',
          'Change what you share',
          'Stop watching',
          'Show everyone',
        ])
          tester.getCenter(_button(label)).dx
      ];
      expect(xs, [...xs]..sort());
    });

    testWidgets('several: a press asks which, and stops nothing itself',
        (tester) async {
      final stopped = <String>[];
      await _pumpBar(tester, [_share('mira'), _share('juno')], stopped.add);
      await _tap(tester, _stop);
      expect(stopped, isEmpty);
      final mira = tester.getRect(find.text("mira's screen"));
      final juno = tester.getRect(find.text("juno's screen"));
      final all = tester.getRect(find.text('Stop watching all'));
      expect(mira.bottom, lessThanOrEqualTo(juno.top));
      expect(juno.bottom, lessThan(all.top));
      expect(all.bottom, lessThan(tester.getRect(_stop).top),
          reason: 'the menu opens above the button');
      await _tap(tester, find.text("juno's screen"));
      expect(stopped, ['juno']);
      expect(find.text('Stop watching all'), findsNothing);
    });

    testWidgets('Escape and a click outside stop nothing', (tester) async {
      final stopped = <String>[];
      await _pumpBar(tester, [_share('mira'), _share('juno')], stopped.add);
      await _tap(tester, _stop);
      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      await _settle(tester);
      expect(find.text('Stop watching all'), findsNothing);
      await _tap(tester, _stop);
      await tester.tapAt(const Offset(20, 20));
      await _settle(tester);
      expect(find.text('Stop watching all'), findsNothing);
      expect(stopped, isEmpty);
    });

    testWidgets('all: one that fails or never finishes keeps none of the rest',
        (tester) async {
      final stopped = <String>[];
      await _pumpBar(tester, [
        for (final o in ['throws', 'fails', 'hangs', 'last']) _share(o)
      ], (owner) {
        stopped.add(owner);
        return switch (owner) {
          'throws' => throw StateError('at once'),
          'fails' => Future<void>.error(StateError('later')),
          'hangs' => Completer<void>().future,
          _ => null,
        };
      });
      await _tap(tester, _stop);
      await _tap(tester, find.text('Stop watching all'));
      expect(stopped, ['throws', 'fails', 'hangs', 'last']);
      expect(tester.takeException(), isNull);
    });

    testWidgets('the open menu follows shares that end, and leaves with the '
        'last', (tester) async {
      final stopped = <String>[];
      final c = await _pumpBar(
          tester, [_share('mira'), _share('juno')], stopped.add);
      await _tap(tester, _stop);
      c.read(_live.notifier).state = [_share('juno')];
      await _settle(tester);
      expect(find.text("mira's screen"), findsNothing);
      expect(find.text("juno's screen"), findsOneWidget);
      expect(find.text('Stop watching all'), findsNothing,
          reason: 'one row left says it all');
      c.read(_live.notifier).state = const [];
      await _settle(tester);
      expect(find.text("juno's screen"), findsNothing);
      expect(find.byType(ModalBarrier).hitTestable(), findsNothing,
          reason: 'no empty menu is left over the call');
      expect(stopped, isEmpty);
    });

    testWidgets('the menu stays above a bar with room under it, however short',
        (tester) async {
      final shares = [_share('mira'), _share('juno')];
      final c = await _pump(
          tester, Center(child: CallStageBar(model: _bar(shares, (_) {}))));
      c.read(_live.notifier).state = shares;
      final button = tester.getRect(_stop);
      await _tap(tester, _stop);
      expect(tester.getRect(find.text('Stop watching all')).bottom,
          lessThan(button.top));
      c.read(_live.notifier).state = [_share('juno')];
      await _settle(tester);
      expect(tester.getRect(find.text("juno's screen")).bottom,
          lessThan(button.top));
      await tester.tapAt(const Offset(5, 5));
      await _settle(tester);
      await _tap(tester, _button('More'));
      expect(tester.getRect(find.text('Audio and video settings')).bottom,
          lessThan(button.top));
    });

    testWidgets('all stops the shares listed at the press, not at the opening',
        (tester) async {
      final stopped = <String>[];
      final shares = [_share('mira'), _share('juno'), _share('ana')];
      final c = await _pumpBar(tester, shares, stopped.add);
      await _tap(tester, _stop);
      c.read(_live.notifier).state = shares.sublist(1);
      await _settle(tester);
      await _tap(tester, find.text('Stop watching all'));
      expect(stopped, ['juno', 'ana']);
    });

    testWidgets('the keyboard opens the menu and picks a row', (tester) async {
      final stopped = <String>[];
      await _pumpBar(tester, [_share('mira'), _share('juno')], stopped.add);
      Focus.of(tester.element(find.descendant(
              of: _stop, matching: find.byType(Icon))))
          .requestFocus();
      await tester.pump();
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      await _settle(tester);
      expect(find.text('Stop watching all'), findsOneWidget);
      await tester.sendKeyEvent(LogicalKeyboardKey.tab);
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      await _settle(tester);
      expect(stopped, ['mira']);
    });

    testWidgets('a row says what it does to a screen reader', (tester) async {
      final semantics = tester.ensureSemantics();
      await _pumpBar(tester, [_share('mira'), _share('juno')], (_) {});
      await _tap(tester, _stop);
      expect(find.bySemanticsLabel("Stop watching mira's screen"),
          findsOneWidget);
      expect(find.bySemanticsLabel("Stop watching juno's screen"),
          findsOneWidget);
      expect(find.bySemanticsLabel('Stop watching all'), findsOneWidget);
      expect(find.text("mira's screen"), findsOneWidget,
          reason: 'the drawn text stays short');
      semantics.dispose();
    });

    testWidgets('a long name ends in an ellipsis inside the menu',
        (tester) async {
      await _pumpBar(
          tester, [_share('mira', name: 'M' * 80), _share('juno')], (_) {});
      await _tap(tester, _stop);
      expect(tester.takeException(), isNull);
      final row = tester.getRect(find.textContaining('MMM'));
      expect(row.width, lessThan(320));
    });

    testWidgets('More offers the share audio only while we watch',
        (tester) async {
      await _pumpBar(tester, const [], (_) {});
      await _tap(tester, _button('More'));
      expect(find.byType(ShareVolumePanel), findsNothing);
      await tester.pumpWidget(const SizedBox());
      await _pumpBar(tester, [_share('mira')], (_) {});
      await _tap(tester, _button('More'));
      expect(find.byType(ShareVolumePanel), findsOneWidget);
    });
  });

  group('DM call', () {
    CallState dm({bool watching = true, bool sharing = false}) => CallState(
          status: CallStatus.active,
          peerId: kFriendPeerId1,
          callId: 'c1',
          direction: CallDirection.outgoing,
          startedAt: DateTime.now(),
          isScreenSharing: sharing,
          remoteScreenSharing: true,
          watchingRemoteShare: watching,
        );

    for (final fullscreen in [false, true]) {
      testWidgets('stops their share, full screen: $fullscreen',
          (tester) async {
        final call = _Dm(dm());
        await _pump(
            tester,
            CallStage(
                source: const DmCallStageSource(kFriendPeerId1),
                fullscreen: fullscreen),
            extra: [callProvider.overrideWith(() => call)]);
        await _tap(tester, _stop);
        expect(call.stops, 1);
        expect(_stop, findsNothing);
        await tester.pump(const Duration(seconds: 3));
      });
    }

    testWidgets('an offer, or only our own share, has no button',
        (tester) async {
      await _pump(tester,
          const CallStage(source: DmCallStageSource(kFriendPeerId1)),
          extra: [
            callProvider.overrideWith(
                () => _Dm(dm(watching: false, sharing: true)))
          ]);
      expect(_button('Stop sharing'), findsOneWidget);
      expect(_stop, findsNothing);
    });
  });

  for (final (name, serverId) in [
    ('voice room', _server),
    ('meeting', conferenceServerId('m1')),
  ]) {
    group(name, () {
      Future<_Room> pump(WidgetTester tester, VoiceChannelState vc,
          {bool fullscreen = false}) async {
        final room = _Room(vc);
        await _pump(
            tester,
            CallStage(
                source:
                    VcCallStageSource(serverId: serverId, channelId: _channel),
                fullscreen: fullscreen),
            extra: [voiceChannelProvider.overrideWith(() => room)]);
        return room;
      }

      testWidgets('an offer, or only our own share, has no button',
          (tester) async {
        await pump(
            tester,
            _watchingRoom(const {},
                serverId: serverId, sharing: true, offers: {'ana'}));
        expect(_button('Stop sharing'), findsOneWidget);
        expect(_stop, findsNothing);
      });

      for (final fullscreen in [false, true]) {
        testWidgets(
            'the focused one from the menu, then the last with one press, '
            'full screen: $fullscreen', (tester) async {
          final room = await pump(
              tester,
              _watchingRoom({'ana', 'mira'},
                  serverId: serverId, focus: 'mira'),
              fullscreen: fullscreen);
          await _tap(tester, _stop);
          final rows = [
            for (final e in find.textContaining("'s screen").evaluate())
              if (ModalRoute.of(e)?.isCurrent ?? false) e
          ];
          expect(rows, hasLength(2));
          await tester.tap(find.byElementPredicate((e) => e == rows.first));
          await _settle(tester);
          expect(room.stops, ['mira'], reason: 'the focused one is first');
          expect(room.state.focusedScreenSharePeerId, 'ana');
          await _tap(tester, _stop);
          expect(room.stops, ['mira', 'ana']);
          expect(room.state.watchingScreenShares, isEmpty);
          expect(room.state.focusedScreenSharePeerId, isNull);
          expect(_stop, findsNothing);
          await tester.pump(const Duration(seconds: 3));
        });

        for (final sharing in [false, true]) {
          testWidgets(
              'all, though each fails at its end: the focus goes where the '
              'last single stop puts it, full screen: $fullscreen, '
              'sharing: $sharing', (tester) async {
            final room = await pump(
                tester,
                _watchingRoom({'ana', 'juno', 'mira'},
                    serverId: serverId, focus: 'mira', sharing: sharing),
                fullscreen: fullscreen);
            await _tap(tester, _stop);
            await _tap(tester, find.text('Stop watching all'));
            expect(room.stops.toSet(), {'ana', 'juno', 'mira'});
            expect(room.state.watchingScreenShares, isEmpty);
            expect(room.state.focusedScreenSharePeerId, sharing ? _me : null);
            await tester.pump(const Duration(seconds: 3));
          });
        }
      }

      testWidgets('the open menu follows the room, and closes with it',
          (tester) async {
        final room = await pump(tester,
            _watchingRoom({'ana', 'juno', 'mira'}, serverId: serverId));
        await _tap(tester, _stop);
        expect(find.text('Stop watching all'), findsOneWidget);
        room.ended('mira');
        room.ended('juno');
        await _settle(tester);
        expect(find.text('Stop watching all'), findsNothing);
        expect(find.text('Stop watching'), findsWidgets);
        room.left();
        await _settle(tester);
        expect(find.byType(ModalBarrier).hitTestable(), findsNothing);
        expect(room.stops, isEmpty);
      });

      // The button leaves on the first press, a second one leaves with it, and
      // the centred bar slides another control under the pointer.
      for (final (fullscreen, sharing) in [
        (false, false),
        (false, true),
        (true, false),
        (true, true),
      ]) {
        testWidgets(
            'a double press meets no other control, full screen: $fullscreen, '
            'sharing: $sharing', (tester) async {
          final room = await pump(tester,
              _watchingRoom({'ana'},
                  serverId: serverId, focus: 'ana', sharing: sharing));
          if (fullscreen) await _tap(tester, _button('Full screen'));
          final at = tester.getCenter(_stop.hitTestable());
          await tester.tapAt(at);
          await tester.pump(const Duration(milliseconds: 60));
          await tester.pump();
          await tester.pump();
          expect(room.stops, ['ana']);
          expect(_button('More').hitTestable(), findsOneWidget);
          expect(_stop, findsNothing);
          for (final b in find.byType(CallToggleButton).hitTestable().evaluate()) {
            final label = (b.widget as CallToggleButton).label;
            if (label == 'Mute') continue;
            (b.widget as CallToggleButton).onPressed?.call();
          }
          await tester.tapAt(at);
          await tester.pump(const Duration(milliseconds: 60));
          expect(find.byType(ModalBarrier).hitTestable(), findsNothing,
              reason: 'no picker and no menu');
          expect(room.state.isDeafened, isFalse);
          expect(room.state.isMuted, isFalse);
          await tester.tap(_button('Mute').hitTestable());
          expect(room.mutes, 1, reason: 'Mute never waits');
          await tester.pump(const Duration(milliseconds: 300));
          await _tap(tester, _button('More').hitTestable());
          expect(find.text('Audio and video settings'), findsOneWidget,
              reason: 'the bar answers again');
          await tester.pump(const Duration(seconds: 3));
        });
      }

      testWidgets('a last share ending by itself holds the bar too',
          (tester) async {
        final room = await pump(tester,
            _watchingRoom({'ana'}, serverId: serverId, focus: 'ana'));
        room.endedAll();
        await tester.pump(const Duration(milliseconds: 60));
        await tester.tap(_button('More'));
        await tester.pump(const Duration(milliseconds: 60));
        expect(find.text('Audio and video settings'), findsNothing);
        await tester.pump(const Duration(milliseconds: 300));
      });

      for (final sharing in [false, true]) {
        for (final how in ['shares end', 'call ends', 'stop all', 'twice all']) {
          testWidgets('the real full screen with the menu open, $how, '
              'sharing: $sharing', (tester) async {
            final room = await pump(tester,
                _watchingRoom({'ana', 'mira'},
                    serverId: serverId, focus: 'ana', sharing: sharing));
            await _tap(tester, _button('Full screen'));
            expect(find.byType(CallFullscreenRoute), findsOneWidget);
            await _tap(tester, _stop.hitTestable());
            final all = find.text('Stop watching all');
            expect(all, findsOneWidget);
            switch (how) {
              case 'shares end':
                room.endedAll();
              case 'call ends':
                room.left();
              case 'stop all':
                await tester.tap(all);
              case 'twice all':
                final at = tester.getCenter(all);
                await tester.tapAt(at);
                await tester.pump(const Duration(milliseconds: 30));
                await tester.tapAt(at);
            }
            await _settle(tester);
            await _settle(tester);
            expect(tester.takeException(), isNull);
            expect(all, findsNothing);
            expect(find.byType(CallFullscreenRoute),
                how == 'call ends' || sharing ? findsNothing : findsOneWidget);
            if (how.endsWith(' all')) expect(room.stops, ['ana', 'mira']);
            if (how != 'call ends') {
              await _moveMouse(tester);
              expect(_button('More').hitTestable(), findsOneWidget,
                  reason: 'nothing dead is left over the bar');
            }
            await tester.pump(const Duration(seconds: 3));
          });
        }
      }

      for (final (opener, row) in [
        ('Stop watching', 'Stop watching all'),
        ('More', 'Audio and video settings'),
      ]) {
        testWidgets('the full screen bar stays while $opener is open',
            (tester) async {
          await pump(tester,
              _watchingRoom({'ana', 'mira'}, serverId: serverId, focus: 'ana'));
          await _tap(tester, _button('Full screen'));
          double shown() => tester
              .widget<AnimatedOpacity>(find
                  .ancestor(
                      of: find.descendant(
                          of: find.byType(CallFullscreenRoute),
                          matching: find.byType(CallStageBar)),
                      matching: find.byType(AnimatedOpacity))
                  .first)
              .opacity;
          await _tap(tester, _button(opener).hitTestable());
          expect(find.text(row), findsOneWidget);
          await tester.pump(const Duration(seconds: 5));
          expect(shown(), 1);
          await tester.tapAt(const Offset(20, 400));
          await _settle(tester);
          expect(find.text(row), findsNothing);
          expect(shown(), 1);
          await tester.pump(const Duration(seconds: 3));
          expect(shown(), 0, reason: 'it fades as usual once the menu closed');
        });
      }
    });
  }

  group('fit', () {
    for (final width in [360.0, 480.0, 800.0]) {
      for (final scale in [1.0, 1.5, 2.0]) {
        testWidgets(
            'sharing, watching, recording and both badges at $width px, '
            'text x$scale', (tester) async {
          final c = await _pump(
            tester,
            Align(
              alignment: Alignment.centerLeft,
              child: SizedBox(
                width: width,
                child: const CallStage(
                    source: VcCallStageSource(
                        serverId: _server, channelId: _channel)),
              ),
            ),
            scale: scale,
            extra: [
              recordingProvider.overrideWith(_Recording.new),
              voiceChannelProvider.overrideWith(() => _Room(_watchingRoom(
                  {'dev-mira', 'dev-sam'},
                  focus: 'dev-mira', sharing: true))),
            ],
          );
          c.read(vcMediaRouteProvider.notifier)
            ..setFor('dev-mira', MediaRoute.direct)
            ..setFor('dev-sam', MediaRoute.relayed);
          c.read(vcNetworkDelayProvider.notifier).setFor(
              'dev-sam', const NetworkDelay(rttMs: 600, jitterMs: 90));
          await tester.pump();
          expect(tester.takeException(), isNull);
          final bar = tester.getRect(find.byType(CallStageBar));
          expect(bar.width, lessThanOrEqualTo(width + 0.01));
          for (final label in ['Stop watching', 'Stop recording', 'More']) {
            expect(_button(label).hitTestable(), findsOneWidget);
          }
        });
      }
    }
  });
}
