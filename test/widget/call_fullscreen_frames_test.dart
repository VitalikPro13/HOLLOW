/// Entering and leaving a watched share's full screen draws no in-between
/// frame (#170): every frame is either the pane at the window's own size or
/// the stage, fully opaque, at the monitor's size. A fade (the stage's route
/// used to fade 150 ms each way), or a stage that goes up before the window
/// grew or leaves after it shrank, shows up here as a frame that breaks it.
library;

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart' show LogicalKeyboardKey;
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/services/window_fullscreen.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/call/call_stage.dart';
import 'package:hollow/src/ui/call/call_stage_bar.dart';
import 'package:hollow/src/ui/call/call_stage_sources.dart';
import 'package:hollow/src/ui/call/share_tile.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _mira = kFriendPeerId1;
const _boxed = Size(1280, 800);
const _monitor = Size(1920, 1080);

class _InCall extends CallNotifier {
  @override
  CallState build() => CallState(
        status: CallStatus.active,
        peerId: _mira,
        callId: 'c1',
        direction: CallDirection.outgoing,
        startedAt: DateTime.now(),
        remoteScreenSharing: true,
        watchingRemoteShare: true,
      );
}

/// The real notifier with a stand-in window: the platform call takes a few
/// frames, then the window takes its new size, then the call answers, the
/// order the Windows runner follows.
class _Window extends FullscreenNotifier {
  _Window(this.resize);

  final void Function(Size size) resize;

  @override
  bool get waitsForResize => false;

  @override
  Future<bool> applyWindow(bool on) async {
    await Future<void>.delayed(const Duration(milliseconds: 40));
    resize(on ? _monitor : _boxed);
    await Future<void>.delayed(const Duration(milliseconds: 40));
    return on;
  }
}

void main() {
  late ProviderContainer container;

  Future<void> pumpPane(WidgetTester tester) async {
    tester.view.physicalSize = _boxed;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(() {
      tester.view.resetPhysicalSize();
      tester.view.resetDevicePixelRatio();
    });
    container = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      callProvider.overrideWith(_InCall.new),
      focusedDmSourceProvider.overrideWith(
          (_) => const DmFocusedSource(peerId: _mira, type: 'screen')),
      fullscreenProvider
          .overrideWith(() => _Window((s) => tester.view.physicalSize = s)),
    ]));
    addTearDown(container.dispose);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: const Scaffold(body: CallStage(source: DmCallStageSource(_mira))),
      ),
    ));
    await tester.pump(const Duration(milliseconds: 300));
  }

  /// What one frame shows, or why it is an in-between frame.
  String? inBetween(WidgetTester tester) {
    final big = tester.view.physicalSize == _monitor;
    final stage = find.byType(CallFullscreenRoute);
    final stageUp = stage.evaluate().isNotEmpty;
    final pane = find.byWidgetPredicate((w) => w is CallStage && !w.fullscreen);
    final paneShown = pane.evaluate().isNotEmpty;
    final fade = stageUp
        ? ModalRoute.of(tester.element(stage))!.animation!.value
        : null;
    final where = big ? 'at the monitor size' : 'at the window size';
    if (fade != null && fade != 1.0) return 'the stage at $fade opacity $where';
    if (big && !stageUp) return 'the pane $where';
    if (!big && stageUp) return 'the stage $where';
    if (stageUp && paneShown) return 'the pane under the stage $where';
    return null;
  }

  /// Pumps frame by frame through a transition, failing on the first frame
  /// that is neither the pane nor the stage.
  Future<void> expectNoInBetweenFrame(
      WidgetTester tester, String what, {required bool endsBig}) async {
    for (var i = 0; i < 40; i++) {
      await tester.pump(const Duration(milliseconds: 8));
      final bad = inBetween(tester);
      expect(bad, isNull, reason: '$what, frame $i draws $bad');
    }
    expect(tester.view.physicalSize, endsBig ? _monitor : _boxed);
    expect(container.read(fullscreenProvider), endsBig);
  }

  Future<void> enterByBar(WidgetTester tester) async {
    await tester.tap(find.byWidgetPredicate(
        (w) => w is CallToggleButton && w.label == 'Full screen'));
    await expectNoInBetweenFrame(tester, 'entering', endsBig: true);
    expect(find.byType(CallFullscreenRoute), findsOneWidget);
  }

  testWidgets('entering by the bar and leaving by double click',
      (tester) async {
    await pumpPane(tester);
    await enterByBar(tester);
    final center = tester.getCenter(find.byType(CallFullscreenRoute));
    await tester.tapAt(center);
    await tester.pump(const Duration(milliseconds: 50));
    await tester.tapAt(center);
    await expectNoInBetweenFrame(tester, 'leaving', endsBig: false);
    expect(find.byType(CallFullscreenRoute), findsNothing);
  });

  testWidgets('entering by a click on the share and leaving by Escape',
      (tester) async {
    await pumpPane(tester);
    await tester.tap(find.byType(ShareTile).first);
    await expectNoInBetweenFrame(tester, 'entering', endsBig: true);
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await expectNoInBetweenFrame(tester, 'leaving', endsBig: false);
    expect(find.byType(CallFullscreenRoute), findsNothing);
  });

  testWidgets('leaving by the bar button', (tester) async {
    await pumpPane(tester);
    await enterByBar(tester);
    await tester.tap(find.byWidgetPredicate(
        (w) => w is CallToggleButton && w.label == 'Exit full screen'));
    await expectNoInBetweenFrame(tester, 'leaving', endsBig: false);
  });

  testWidgets('a second click while the window grows opens one stage',
      (tester) async {
    await pumpPane(tester);
    final button = find.byWidgetPredicate(
        (w) => w is CallToggleButton && w.label == 'Full screen');
    await tester.tap(button);
    await tester.pump(const Duration(milliseconds: 10));
    await tester.tap(button, warnIfMissed: false);
    await expectNoInBetweenFrame(tester, 'entering', endsBig: true);
    // A second stage would sit offstage under the first.
    expect(find.byType(CallFullscreenRoute, skipOffstage: false),
        findsOneWidget);
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await expectNoInBetweenFrame(tester, 'leaving', endsBig: false);
  });

  testWidgets('the pane keeps its share tile through the round trip',
      (tester) async {
    await pumpPane(tester);
    final before = tester.state(find.byType(CallStage));
    await enterByBar(tester);
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await expectNoInBetweenFrame(tester, 'leaving', endsBig: false);
    expect(tester.state(find.byType(CallStage)), same(before),
        reason: 'the pane, and its video view, stay mounted under the stage');
  });

  group('the provider flips at the resize', () {
    testWidgets('in the frame drawn at the new size, before the call answers',
        (tester) async {
      tester.view.physicalSize = _boxed;
      addTearDown(tester.view.resetPhysicalSize);
      final seen = <String>[];
      final c = ProviderContainer(overrides: [
        fullscreenProvider.overrideWith(() => _Window((s) {
              seen.add('resized');
              tester.view.physicalSize = s;
            })),
      ]);
      addTearDown(c.dispose);
      c.listen<bool>(fullscreenProvider, (_, next) => seen.add('flag $next'));
      final entering = c.read(fullscreenProvider.notifier).enter();
      await tester.pump(const Duration(milliseconds: 45));
      expect(seen, ['resized', 'flag true'],
          reason: 'flipped by the resize, not by the answer 40 ms later');
      await tester.pump(const Duration(milliseconds: 45));
      expect(await entering, isTrue);
      final leaving = c.read(fullscreenProvider.notifier).exit();
      await tester.pump(const Duration(milliseconds: 45));
      expect(seen, ['resized', 'flag true', 'resized', 'flag false']);
      await tester.pump(const Duration(milliseconds: 45));
      await leaving;
    });

    testWidgets('a platform that answers first waits for the resize',
        (tester) async {
      tester.view.physicalSize = _boxed;
      addTearDown(tester.view.resetPhysicalSize);
      final c = ProviderContainer(
          overrides: [fullscreenProvider.overrideWith(_LateWindow.new)]);
      addTearDown(c.dispose);
      var done = false;
      unawaited(c.read(fullscreenProvider.notifier).enter().then((_) {
        done = true;
      }));
      await tester.pump(const Duration(milliseconds: 100));
      expect(c.read(fullscreenProvider), isFalse,
          reason: 'answered, but the window has not grown yet');
      expect(done, isFalse);
      tester.view.physicalSize = _monitor;
      await tester.pump();
      expect(c.read(fullscreenProvider), isTrue);
      await tester.pump();
      expect(done, isTrue);
    });
  });
}

/// window_manager on macOS and Linux: answers at once, resizes later.
class _LateWindow extends FullscreenNotifier {
  @override
  bool get waitsForResize => true;

  @override
  Future<bool> applyWindow(bool on) async => on;
}
