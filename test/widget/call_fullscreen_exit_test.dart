/// Leaving a full screen stream (#170): the window comes back to its box while
/// the black stage still covers it, and only then does the stage fade out, the
/// way entering grows the window under the stage. Popping first showed the
/// whole shell laid out at the monitor's size, then snapped it smaller.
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

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _mira = kFriendPeerId1;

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

/// The window fullscreen with an exit the test releases by hand, so the order
/// of "window back" and "stage leaves" can be read in between.
class _GatedFullscreen extends FullscreenNotifier {
  Completer<void>? exitGate;
  int exits = 0;

  @override
  bool build() => false;

  @override
  Future<bool> enter() async {
    await Future<void>.delayed(Duration.zero);
    state = true;
    return true;
  }

  @override
  Future<void> exit() async {
    exits++;
    final gate = exitGate;
    if (gate != null) await gate.future;
    state = false;
  }
}

void main() {
  late _GatedFullscreen fullscreen;

  Future<void> pumpStage(WidgetTester tester) async {
    tester.view.physicalSize = const Size(1280, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(() {
      tester.view.resetPhysicalSize();
      tester.view.resetDevicePixelRatio();
    });
    fullscreen = _GatedFullscreen();
    final container = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      callProvider.overrideWith(_InCall.new),
      focusedDmSourceProvider.overrideWith(
          (_) => const DmFocusedSource(peerId: _mira, type: 'screen')),
      fullscreenProvider.overrideWith(() => fullscreen),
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
    await tester.tap(find.byWidgetPredicate(
        (w) => w is CallToggleButton && w.label == 'Full screen'));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 300));
    expect(find.byType(CallFullscreenRoute), findsOneWidget);
    expect(container.read(fullscreenProvider), isTrue);
  }

  AnimationStatus routeStatus(WidgetTester tester) =>
      ModalRoute.of(tester.element(find.byType(CallFullscreenRoute)))!
          .animation!
          .status;

  Future<void> expectWindowFirstThenStage(
      WidgetTester tester, Future<void> Function() leave) async {
    fullscreen.exitGate = Completer<void>();
    await leave();
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 50));
    expect(fullscreen.exits, 1, reason: 'leaving asks for the window back');
    expect(routeStatus(tester), AnimationStatus.completed,
        reason: 'the stage stays up, covering the window, until it is boxed');

    fullscreen.exitGate!.complete();
    await tester.pump();
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 300));
    expect(find.byType(CallFullscreenRoute), findsNothing);
    expect(fullscreen.exits, 1, reason: 'the stage closing asks no second time');
  }

  testWidgets('escape hands the window back before the stage fades',
      (tester) async {
    await pumpStage(tester);
    await expectWindowFirstThenStage(
        tester, () => tester.sendKeyEvent(LogicalKeyboardKey.escape));
  });

  testWidgets('a double click does the same', (tester) async {
    await pumpStage(tester);
    await expectWindowFirstThenStage(tester, () async {
      final center = tester.getCenter(find.byType(CallFullscreenRoute));
      await tester.tapAt(center);
      await tester.pump(const Duration(milliseconds: 50));
      await tester.tapAt(center);
    });
  });

  testWidgets('the bar button does the same', (tester) async {
    await pumpStage(tester);
    await expectWindowFirstThenStage(tester, () async {
      // The chrome shows on hover; the button is in the fullscreen bar.
      await tester.tap(find.byWidgetPredicate(
          (w) => w is CallToggleButton && w.label == 'Exit full screen'));
    });
  });
}
