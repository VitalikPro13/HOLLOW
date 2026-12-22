/// The call delay meter on screen (call audio chain v2, section 7): a badge
/// beside the route badge with the breakdown on hover (desktop), and the same
/// breakdown in the call details sheet a tap on the call title opens (phone).
library;

import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_delay_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/media_route_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/status_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/call/call_route.dart';
import 'package:hollow/src/ui/call/call_stage_bar.dart';
import 'package:hollow/src/ui/call/dm_call_row.dart';
import 'package:hollow/src/ui/call/call_delay_readout.dart';
import 'package:hollow/src/ui/components/drop_when_tight.dart';
import 'package:hollow/src/ui/components/hollow_badge.dart';
import 'package:hollow/src/ui/components/hollow_tooltip.dart';
import 'package:hollow/src/ui/mobile/mobile_call_video_view.dart';
import 'package:hollow/src/ui/mobile/mobile_voice_channel_route.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

Future<ProviderContainer> _pump(
  WidgetTester tester,
  Widget child, {
  Size size = const Size(1280, 800),
  double scale = 1.0,
  TargetPlatform platform = TargetPlatform.windows,
  List<Override> extra = const [],
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1.0;
  addTearDown(() {
    tester.view.resetPhysicalSize();
    tester.view.resetDevicePixelRatio();
  });
  final container = ProviderContainer(overrides: [
    ...hollowTestOverrides(extra: extra),
    ringtonePathProvider.overrideWith(_NoRingtone.new),
    statusProvider.overrideWith(_QuietStatus.new),
    delayPlatformProvider.overrideWithValue(platform),
  ]);
  addTearDown(container.dispose);
  await tester.pumpWidget(UncontrolledProviderScope(
    container: container,
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      builder: (ctx, w) => RepaintBoundary(
          key: _shot,
          child: MediaQuery(
              data: MediaQuery.of(ctx)
                  .copyWith(textScaler: TextScaler.linear(scale)),
              child: w!)),
      home: Scaffold(body: child),
    ),
  ));
  await tester.pump(const Duration(milliseconds: 300));
  return container;
}

CallBarModel _bar(CallRouteSubject route) => CallBarModel(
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
      onFullscreen: null,
      watching: false,
      leaveLabel: 'Leave the call',
      onLeave: () {},
      route: route,
    );

const _mira = (id: 'dev-mira', master: 'mira', name: 'Mira');
const _sam = (id: 'dev-sam', master: 'sam', name: 'Sam');

HollowBadge? _delayBadge(WidgetTester tester) {
  final found = find.byWidgetPredicate(
      (w) => w is HollowBadge && w.label.endsWith(' ms'));
  if (found.evaluate().isEmpty) return null;
  return tester.widget<HollowBadge>(found.first);
}

CallState _activeCall({Duration ago = Duration.zero}) => CallState(
      status: CallStatus.active,
      peerId: kFriendPeerId1,
      callId: 'c1',
      direction: CallDirection.outgoing,
      startedAt: DateTime.now().subtract(ago),
    );

VoiceChannelState _room({Duration ago = Duration.zero}) => VoiceChannelState(
      currentServerId: 's1',
      currentChannelId: 'v1',
      currentChannelName: 'Jam room',
      joinedAt: DateTime.now().subtract(ago),
      participants: const {
        's1': {
          'v1': {'dev-mira', 'dev-sam'}
        }
      },
    );

const _shot = Key('shot');

/// Real faces, so widths are what a person sees (the test font draws every
/// glyph as a square).
Future<void> _fonts() async {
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
}

/// Writes the screen to `DELAY_SHOTS/<name>.png` when that is set.
Future<void> _capture(WidgetTester t, String name) async {
  final dir = Platform.environment['DELAY_SHOTS'];
  if (dir == null) return;
  final b = t.renderObject<RenderRepaintBoundary>(find.byKey(_shot));
  await t.runAsync(() async {
    final image = await b.toImage();
    final data = await image.toByteData(format: ui.ImageByteFormat.png);
    final out = File('$dir/$name.png');
    out.parent.createSync(recursive: true);
    out.writeAsBytesSync(data!.buffer.asUint8List());
  });
}

/// Whether [f] is painted: no [DropWhenTight] above it dropped its branch.
bool _shown(WidgetTester t, Finder f) {
  RenderObject on = t.renderObject(f);
  var node = on.parent;
  while (node != null) {
    if (node is RenderDropWhenTight) {
      final lead = identical(on, node.firstChild);
      if (lead ? !node.showsLead : !node.showsExtra) return false;
    }
    on = node;
    node = node.parent;
  }
  return true;
}

Finder _badge(String label) =>
    find.byWidgetPredicate((w) => w is HollowBadge && w.label == label);

Finder _inRows(Finder f) => find.descendant(of: find.byType(DelayRows), matching: f);

Future<TestGesture> _hoverOn(WidgetTester tester, Finder target) async {
  final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
  await mouse.addPointer(location: Offset.zero);
  addTearDown(mouse.removePointer);
  await mouse.moveTo(tester.getCenter(target));
  await tester.pump(const Duration(milliseconds: 500));
  await tester.pump(const Duration(milliseconds: 200));
  return mouse;
}

const _prose = ['between', 'conversation', 'estimate', 'round trip', '('];

void _expectNoProse(WidgetTester tester) {
  for (final w in _prose) {
    expect(find.textContaining(w), findsNothing, reason: 'no prose: $w');
  }
}

class _Holder extends StatefulWidget {
  final bool live;
  const _Holder({required this.live, super.key});
  @override
  State<_Holder> createState() => _HolderState();
}

class _HolderState extends State<_Holder> {
  String msg = 'first';
  void set(String m) => setState(() => msg = m);
  @override
  Widget build(BuildContext context) => Center(
        child: HollowTooltip(
          message: msg,
          live: widget.live,
          child: const SizedBox(width: 60, height: 20),
        ),
      );
}

void main() {
  setUpAll(_fonts);
  tearDown(() => CaptureChainDelay.ms.value = null);

  group('HollowTooltip', () {
    testWidgets('by default a new message closes the open tooltip', (t) async {
      final key = GlobalKey<_HolderState>();
      await _pump(t, _Holder(live: false, key: key));
      await _hoverOn(t, find.byType(SizedBox).last);
      expect(find.text('first'), findsOneWidget);
      key.currentState!.set('second');
      await t.pump();
      await t.pump();
      expect(find.text('second'), findsNothing);
    });

    testWidgets('live updates the open tooltip in place', (t) async {
      final key = GlobalKey<_HolderState>();
      await _pump(t, _Holder(live: true, key: key));
      await _hoverOn(t, find.byType(SizedBox).last);
      key.currentState!.set('second');
      await t.pump();
      await t.pump();
      expect(find.text('second'), findsOneWidget);
    });
  });

  group('desktop', () {
    for (final light in [false, true]) {
      testWidgets('the four bands side by side, ${light ? 'light' : 'dark'}',
          (tester) async {
        final rows = [
          for (final rtt in [40.0, 300.0, 500.0, 900.0])
            estimateDelay(NetworkDelay(rttMs: rtt, jitterMs: 30),
                chainMs: 20, platform: TargetPlatform.windows)!,
        ];
        tester.view.physicalSize = const Size(640, 80);
        tester.view.devicePixelRatio = 2.0;
        addTearDown(tester.view.reset);
        await tester.pumpWidget(MaterialApp(
          theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
          builder: (ctx, w) => RepaintBoundary(key: _shot, child: w!),
          home: Scaffold(
            body: Center(
              child: Wrap(spacing: 8, children: [
                for (final e in rows)
                  HollowBadge(delayBadgeLabel(e), kind: delayBadgeKind(e.level)),
              ]),
            ),
          ),
        ));
        await _capture(tester, 'bands_${light ? 'light' : 'dark'}');
        expect([for (final e in rows) delayBadgeKind(e.level)], [
          HollowBadgeKind.success,
          HollowBadgeKind.successSoft,
          HollowBadgeKind.warning,
          HollowBadgeKind.error,
        ]);
      });
    }

    testWidgets('a DM call: nothing until the round trip, then the total '
        'in its band colour', (tester) async {
      final c = await _pump(tester,
          Center(child: CallStageBar(model: _bar(const DmCallRoute('Mira')))));
      c.read(callMediaRouteProvider.notifier).set(MediaRoute.direct);
      await tester.pump();
      expect(_delayBadge(tester), isNull, reason: 'no round trip measured');

      CaptureChainDelay.ms.value = 20;
      final net = c.read(callNetworkDelayProvider.notifier)
        ..set(const NetworkDelay(rttMs: 40, jitterMs: 30));
      await tester.pump();
      // 20 + 30 + 20 + 26.5 + 20 on a desktop.
      expect(_delayBadge(tester)!.label, '117 ms');
      expect(_delayBadge(tester)!.kind, HollowBadgeKind.success);
      expect(find.widgetWithText(HollowBadge, 'Direct'), findsOneWidget);

      for (final (rtt, jitter, label, kind) in [
        (300.0, 60.0, '277 ms', HollowBadgeKind.successSoft),
        (500.0, 80.0, '397 ms', HollowBadgeKind.warning),
        (900.0, 80.0, '597 ms', HollowBadgeKind.error),
      ]) {
        net.set(NetworkDelay(rttMs: rtt, jitterMs: jitter));
        await tester.pump();
        expect(_delayBadge(tester)!.label, label);
        expect(_delayBadge(tester)!.kind, kind, reason: label);
      }
    });

    testWidgets('without the chain figure the badge is a floor, coloured by '
        'the number it shows', (tester) async {
      final c = await _pump(tester,
          Center(child: CallStageBar(model: _bar(const DmCallRoute('Mira')))));
      c
          .read(callNetworkDelayProvider.notifier)
          .set(const NetworkDelay(rttMs: 40, jitterMs: 30));
      await tester.pump();
      final badge = _delayBadge(tester)!;
      expect(badge.label, '97+ ms');
      expect(badge.kind, HollowBadgeKind.success);
      expect(find.bySemanticsLabel(RegExp(r'Voice processing unknown')),
          findsOneWidget);
    });

    testWidgets('hover shows the rows and nothing else, compact', (tester) async {
      CaptureChainDelay.ms.value = 20;
      final c = await _pump(tester,
          Center(child: CallStageBar(model: _bar(const DmCallRoute('Mira')))));
      c
          .read(callNetworkDelayProvider.notifier)
          .set(const NetworkDelay(rttMs: 40, jitterMs: 30));
      await tester.pump();

      final mouse = await _hoverOn(tester, find.text('117 ms'));
      await _capture(tester, 'tooltip_dm');
      expect(find.byType(DelayRows), findsOneWidget);
      for (final (label, value) in [
        ('Network', '20 ms'),
        ('Jitter buffer', '30 ms'),
        ('Voice processing', '20 ms'),
        ('Opus packets', '26.5 ms'),
        ('Sound devices', '20 ms'),
        ('Total', '117 ms'),
      ]) {
        expect(_inRows(find.text(label)), findsOneWidget, reason: label);
        expect(_inRows(find.text(value)), findsWidgets, reason: value);
      }
      _expectNoProse(tester);
      expect(tester.getSize(find.byType(DelayRows)).width, lessThan(260));
      // Values line up on the right edge, in tabular figures.
      final right = tester.getTopRight(_inRows(find.text('26.5 ms'))).dx;
      expect(tester.getTopRight(_inRows(find.text('117 ms'))).dx,
          closeTo(right, 0.5));
      final style = tester.widget<Text>(_inRows(find.text('26.5 ms'))).style!;
      expect(style.fontFeatures, contains(const FontFeature.tabularFigures()));
      await mouse.moveTo(Offset.zero);
      await tester.pump();
    });

    testWidgets('an unknown term is a mark in the rows', (tester) async {
      final c = await _pump(tester,
          Center(child: CallStageBar(model: _bar(const DmCallRoute('Mira')))));
      c
          .read(callNetworkDelayProvider.notifier)
          .set(const NetworkDelay(rttMs: 0.4));
      await tester.pump();
      await _hoverOn(tester, find.text('47+ ms'));
      expect(_inRows(find.text(kDelayUnknown)), findsNWidgets(2));
      expect(_inRows(find.text('<1 ms')), findsOneWidget);
      expect(_inRows(find.text('47+ ms')), findsOneWidget);
    });

    testWidgets('the tooltip stays open while the figure moves under it',
        (tester) async {
      // The watchdog samples every 2 s and the jitter figure moves with
      // nearly every sample: a tooltip that closed on a new message never
      // lasted long enough to read on a real call.
      CaptureChainDelay.ms.value = 20;
      final c = await _pump(tester,
          Center(child: CallStageBar(model: _bar(const DmCallRoute('Mira')))));
      final net = c.read(callNetworkDelayProvider.notifier)
        ..set(const NetworkDelay(rttMs: 40, jitterMs: 30));
      await tester.pump();

      final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
      await mouse.addPointer(location: Offset.zero);
      addTearDown(mouse.removePointer);
      await mouse.moveTo(tester.getCenter(find.text('117 ms')));
      await tester.pump(const Duration(milliseconds: 100));

      // A sample lands before the hover delay is up: the tooltip still opens.
      net.set(const NetworkDelay(rttMs: 40, jitterMs: 40));
      await tester.pump(const Duration(milliseconds: 500));
      await tester.pump(const Duration(milliseconds: 200));
      expect(_inRows(find.text('127 ms')), findsOneWidget);

      // And one lands while it is open: it stays, with the new figure.
      net.set(const NetworkDelay(rttMs: 40, jitterMs: 50));
      await tester.pump();
      await tester.pump();
      expect(_inRows(find.text('137 ms')), findsOneWidget);
      expect(_inRows(find.text('50 ms')), findsOneWidget);

      await mouse.moveTo(Offset.zero);
      await tester.pump();
      expect(find.byType(DelayRows), findsNothing);
    });

    testWidgets('the tooltip opens clear of the bar, not over its edge',
        (tester) async {
      CaptureChainDelay.ms.value = 20;
      final c = await _pump(tester,
          Center(child: CallStageBar(model: _bar(const DmCallRoute('Mira')))));
      c
          .read(callNetworkDelayProvider.notifier)
          .set(const NetworkDelay(rttMs: 40, jitterMs: 30));
      await tester.pump();
      await _hoverOn(tester, find.text('117 ms'));
      final bar = tester.getRect(find.byType(HollowTooltipAnchor));
      final tip = tester.getRect(find.byType(DelayRows));
      expect(tip.overlaps(bar), isFalse, reason: 'tip $tip, bar $bar');
    });

    testWidgets('a room titles the rows with its slowest person', (tester) async {
      CaptureChainDelay.ms.value = 20;
      final c = await _pump(
          tester,
          Center(
              child: CallStageBar(
                  model: _bar(const RoomCallRoute([_mira, _sam])))));
      c.read(vcNetworkDelayProvider.notifier)
        ..setFor('dev-mira', const NetworkDelay(rttMs: 40, jitterMs: 30))
        ..setFor('dev-sam', const NetworkDelay(rttMs: 200, jitterMs: 40));
      await tester.pump();
      expect(_delayBadge(tester)!.label, '207 ms');
      expect(_delayBadge(tester)!.kind, HollowBadgeKind.successSoft);
      expect(find.bySemanticsLabel(RegExp(r'^Delay 207 milliseconds, slowest Sam\.')),
          findsOneWidget);
      await _hoverOn(tester, find.text('207 ms'));
      await _capture(tester, 'tooltip_room');
      expect(_inRows(find.text('Sam')), findsOneWidget);
      _expectNoProse(tester);

      // Sam leaves: Mira's leg is the figure again.
      c.read(vcNetworkDelayProvider.notifier).setFor('dev-sam', null);
      await tester.pump();
      expect(_delayBadge(tester)!.label, '117 ms');
    });

    testWidgets('the DM call row carries it too', (tester) async {
      final c = await _pump(tester, const DmCallRow(peerMaster: kFriendPeerId1),
          extra: [callProvider.overrideWith(() => _InCall(_activeCall()))]);
      CaptureChainDelay.ms.value = 20;
      c
          .read(callNetworkDelayProvider.notifier)
          .set(const NetworkDelay(rttMs: 40, jitterMs: 30));
      await tester.pump();
      expect(_delayBadge(tester)!.label, '117 ms');
    });

    for (final scale in [1.0, 1.5, 2.0]) {
      testWidgets('the stage bar at 800 px with both badges, text x$scale',
          (tester) async {
        final c = await _pump(
          tester,
          Center(
              child: CallStageBar(
                  model: _bar(const RoomCallRoute([_mira, _sam])))),
          size: const Size(800, 600),
          scale: scale,
        );
        c.read(vcMediaRouteProvider.notifier)
          ..setFor('dev-mira', MediaRoute.direct)
          ..setFor('dev-sam', MediaRoute.relayed);
        c
            .read(vcNetworkDelayProvider.notifier)
            .setFor('dev-sam', const NetworkDelay(rttMs: 600, jitterMs: 90));
        await tester.pump();
        expect(tester.takeException(), isNull);
      });
    }

    for (final width in [440.0, 520.0]) {
      testWidgets('the DM call row at $width px sheds the delay before the '
          'route', (tester) async {
        final c = await _pump(
          tester,
          const DmCallRow(peerMaster: kFriendPeerId1),
          size: Size(width, 300),
          extra: [
            callProvider
                .overrideWith(() => _InCall(_activeCall(ago: const Duration(hours: 2))))
          ],
        );
        c.read(callMediaRouteProvider.notifier).set(MediaRoute.relayed);
        c
            .read(callNetworkDelayProvider.notifier)
            .set(const NetworkDelay(rttMs: 600, jitterMs: 90));
        await tester.pump();
        expect(tester.takeException(), isNull);
        expect(_shown(tester, find.text('Voice call')), isTrue);
        final delay = find.byType(CallDelayReadout);
        if (_shown(tester, delay)) {
          expect(_shown(tester, _badge('Relayed')), isTrue,
              reason: 'the delay never outlives the route');
        }
      });
    }
  });

  group('phone', () {
    testWidgets('a tap on the call title opens the bare rows', (tester) async {
      CaptureChainDelay.ms.value = 20;
      final c = await _pump(
        tester,
        const MobileCallScreen(peerId: kFriendPeerId1),
        size: const Size(390, 844),
        platform: TargetPlatform.android,
        extra: [callProvider.overrideWith(() => _InCall(_activeCall()))],
      );
      c.read(callMediaRouteProvider.notifier).set(MediaRoute.relayed);
      c
          .read(callNetworkDelayProvider.notifier)
          .set(const NetworkDelay(rttMs: 40, jitterMs: 30));
      await tester.pump();
      // Android's sound devices take 40: 20 + 30 + 20 + 26.5 + 40.
      expect(_delayBadge(tester)!.label, '137 ms');

      await tester.tap(find.bySemanticsLabel(RegExp('^Call details')));
      await tester.pumpAndSettle();
      await _capture(tester, 'sheet_dm');
      expect(find.text('Call details'), findsOneWidget);
      expect(find.text('Connection'), findsOneWidget);
      expect(find.text('Delay'), findsOneWidget);
      for (final row in [
        'Network',
        'Jitter buffer',
        'Voice processing',
        'Opus packets',
        'Sound devices',
        'Total',
      ]) {
        expect(_inRows(find.text(row)), findsOneWidget, reason: row);
      }
      expect(_inRows(find.text('26.5 ms')), findsOneWidget);
      expect(_inRows(find.text('40 ms')), findsOneWidget);
      // The figure shows once on the sheet: the Total row's badge.
      expect(_inRows(_badge('137 ms')), findsOneWidget);
      expect(find.descendant(
              of: find.byType(CallDetailsSheet), matching: _badge('137 ms')),
          findsOneWidget);
      // The sheet's own copy is rows only (the route sentence is the
      // Connection section's).
      for (final w in ['between', 'conversation', 'estimate', 'At least', 'About']) {
        expect(
            find.descendant(
                of: find.byType(DelayRows), matching: find.textContaining(w)),
            findsNothing,
            reason: w);
      }

      // The sheet follows the live figure.
      c
          .read(callNetworkDelayProvider.notifier)
          .set(const NetworkDelay(rttMs: 40, jitterMs: 50));
      await tester.pump();
      expect(_inRows(find.text('50 ms')), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('no tap target before the call connects', (tester) async {
      await _pump(
        tester,
        const MobileCallScreen(peerId: kFriendPeerId1),
        size: const Size(390, 844),
        extra: [
          callProvider.overrideWith(() => _InCall(const CallState(
                status: CallStatus.connecting,
                peerId: kFriendPeerId1,
                callId: 'c1',
                direction: CallDirection.outgoing,
              )))
        ],
      );
      expect(find.bySemanticsLabel(RegExp('^Call details')), findsNothing);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('a voice room opens the same rows under its slowest person',
        (tester) async {
      CaptureChainDelay.ms.value = 20;
      final c = await _pump(
        tester,
        const MobileVoiceChannelRoute(
            serverId: 's1', channelId: 'v1', channelName: 'Jam room'),
        size: const Size(390, 844),
        platform: TargetPlatform.iOS,
        extra: [voiceChannelProvider.overrideWith(() => _Room(_room()))],
      );
      c.read(vcNetworkDelayProvider.notifier)
        ..setFor('dev-mira', const NetworkDelay(rttMs: 40, jitterMs: 30))
        ..setFor('dev-sam', const NetworkDelay(rttMs: 200, jitterMs: 40));
      await tester.pump();
      await tester.tap(find.bySemanticsLabel(RegExp('^Call details')));
      await tester.pumpAndSettle();
      await _capture(tester, 'sheet_room');
      // No profile in this fixture, so the room names the device.
      expect(_inRows(find.text('dev-sam')), findsOneWidget);
      expect(_inRows(find.text('100 ms')), findsOneWidget, reason: 'half of 200');
      expect(_inRows(_badge('207 ms')), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
    });

    for (final width in [320.0, 375.0]) {
      for (final scale in [1.0, 1.5, 2.0]) {
        testWidgets('the sheet at $width px, text x$scale, unknown terms: '
            'labels keep their width', (tester) async {
          final c = await _pump(
            tester,
            const CallDetailsSheet(DmCallRoute('Mira')),
            size: Size(width, 667),
            scale: scale,
            platform: TargetPlatform.android,
          );
          c
              .read(callNetworkDelayProvider.notifier)
              .set(const NetworkDelay(rttMs: 40));
          await tester.pump();
          await _capture(tester, 'sheet_${width.round()}_x$scale');
          expect(tester.takeException(), isNull);
          for (final label in ['Jitter buffer', 'Voice processing', 'Sound devices']) {
            final text = _inRows(find.text(label));
            final box = tester.getSize(text);
            // A 26 px column of single letters was the bug (320 px, x2.0):
            // the label is never narrower than its longest word.
            final style = tester.widget<Text>(text).style!;
            final word = label.split(' ').reduce((a, b) => a.length >= b.length ? a : b);
            final p = TextPainter(
              text: TextSpan(text: word, style: style),
              textScaler: TextScaler.linear(scale),
              textDirection: TextDirection.ltr,
            )..layout();
            expect(box.width, greaterThanOrEqualTo(p.width - 0.5),
                reason: '$label $box, "$word" needs ${p.width}');
            // And it stays on one line: short of room the value moves under
            // it instead.
            expect(box.height, lessThan(p.height * 1.5), reason: '$label $box');
            p.dispose();
          }
          expect(_inRows(find.text(kDelayUnknown)), findsNWidgets(2));
          final unknown = tester
              .getRect(_inRows(find.text(kDelayUnknown)).first);
          expect(unknown.right, lessThanOrEqualTo(width));
        });
      }
    }

    for (final width in [320.0, 375.0]) {
      for (final scale in [1.0, 1.5, 2.0]) {
        testWidgets('the top bar at $width px, text x$scale: the delay goes '
            'first, the route stays', (tester) async {
          CaptureChainDelay.ms.value = 20;
          final c = await _pump(
            tester,
            const MobileCallScreen(peerId: kFriendPeerId1),
            size: Size(width, 667),
            scale: scale,
            platform: TargetPlatform.android,
            extra: [
              callProvider.overrideWith(
                  () => _InCall(_activeCall(ago: const Duration(hours: 2))))
            ],
          );
          c.read(callMediaRouteProvider.notifier).set(MediaRoute.relayed);
          c
              .read(callNetworkDelayProvider.notifier)
              .set(const NetworkDelay(rttMs: 40, jitterMs: 30));
          await tester.pump();
          await _capture(tester, 'topbar_${width.round()}_x$scale');
          expect(tester.takeException(), isNull);
          expect(_shown(tester, find.textContaining(RegExp(r'^\d+:\d\d:\d\d$'))),
              isTrue,
              reason: 'the timer stays');
          expect(_shown(tester, _badge('Relayed')), isTrue,
              reason: 'the route stays');
          if (scale == 1.0) {
            expect(_shown(tester, _badge('137 ms')), isTrue,
                reason: 'room for all three');
          }

          await tester.tap(find.bySemanticsLabel(RegExp('^Call details')));
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);
          expect(_inRows(find.text('Opus packets')), findsOneWidget);
          await tester.pumpWidget(const SizedBox());
        });
      }
    }
  });
}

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

class _QuietStatus extends StatusNotifier {
  @override
  StatusState build() => const StatusState();
}

class _NoRingtone extends RingtonePathNotifier {
  @override
  Future<String?> build() async => null;
}
