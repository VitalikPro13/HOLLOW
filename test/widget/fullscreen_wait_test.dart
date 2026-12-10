/// The wait for the window's resize (#170 review round): on macOS and Linux
/// window_manager answers before the window has its new size, so the
/// fullscreen notifier waits for the resize, up to 1 s. Whatever happens in
/// that gap (a lock, Escape, the call ending, the platform refusing) must
/// leave no stage above the lock cover and no window fullscreen with nothing
/// to undo it.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart' show LogicalKeyboardKey;
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/app_lock_provider.dart';
import 'package:hollow/src/core/providers/app_shortcuts_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/core/services/hotkeys/hotkey_binding.dart';
import 'package:hollow/src/core/services/window_fullscreen.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/call/call_stage.dart';
import 'package:hollow/src/ui/call/call_stage_bar.dart';
import 'package:hollow/src/ui/call/call_stage_sources.dart';
import 'package:hollow/src/ui/media/media_item.dart';
import 'package:hollow/src/ui/media/media_viewer_route.dart';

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

  void hangUp() => state = const CallState();
}

/// window_manager: the platform answers at once, the window resizes later
/// (the test resizes it by hand, or never). [answer] stands in for what the
/// platform says, or throws.
class _LateWindow extends FullscreenNotifier {
  _LateWindow({this.startsFullscreen = false, this.answer});

  final bool startsFullscreen;
  final FutureOr<bool> Function(bool on)? answer;
  int applies = 0;

  @override
  bool build() {
    super.build();
    return startsFullscreen;
  }

  @override
  bool get waitsForResize => true;

  @override
  Future<bool> applyWindow(bool on) async {
    applies++;
    final a = answer;
    return a == null ? on : await a(on);
  }
}

class _FixedShortcuts extends AppShortcutsNotifier {
  @override
  Future<Map<AppShortcut, HotkeyBinding>> build() async => kAppShortcutDefaults;
}

void main() {
  late ProviderContainer container;

  Future<void> pumpPane(WidgetTester tester, _LateWindow window) async {
    tester.view.physicalSize = _boxed;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    container = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      callProvider.overrideWith(_InCall.new),
      focusedDmSourceProvider.overrideWith(
          (_) => const DmFocusedSource(peerId: _mira, type: 'screen')),
      fullscreenProvider.overrideWith(() => window),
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

  Finder stages() => find.byType(CallFullscreenRoute, skipOffstage: false);

  Future<void> tapFullScreen(WidgetTester tester) async {
    await tester.tap(find.byWidgetPredicate(
        (w) => w is CallToggleButton && w.label == 'Full screen'));
    await tester.pump(const Duration(milliseconds: 50));
  }

  group('the notifier', () {
    testWidgets('waits at most 1 s for a resize that never comes',
        (tester) async {
      final late = _LateWindow();
      final c = ProviderContainer(
          overrides: [fullscreenProvider.overrideWith(() => late)]);
      addTearDown(c.dispose);
      var entered = false;
      unawaited(c.read(fullscreenProvider.notifier).enter().then((_) {
        entered = true;
      }));
      await tester.pump(const Duration(milliseconds: 900));
      expect(entered, isFalse, reason: 'still waiting for the resize');
      expect(c.read(fullscreenProvider), isFalse);
      await tester.pump(const Duration(milliseconds: 200));
      expect(entered, isTrue);
      expect(c.read(fullscreenProvider), isTrue,
          reason: 'no resize came: the answer decides');

      var exited = false;
      unawaited(c.read(fullscreenProvider.notifier).exit().then((_) {
        exited = true;
      }));
      await tester.pump(const Duration(milliseconds: 900));
      expect(exited, isFalse);
      await tester.pump(const Duration(milliseconds: 200));
      expect(exited, isTrue);
      expect(c.read(fullscreenProvider), isFalse);
    });

    testWidgets('never waits when the window is already where it was asked',
        (tester) async {
      final late = _LateWindow();
      final c = ProviderContainer(
          overrides: [fullscreenProvider.overrideWith(() => late)]);
      addTearDown(c.dispose);
      var exited = false;
      unawaited(c.read(fullscreenProvider.notifier).exit().then((_) {
        exited = true;
      }));
      await tester.pump(const Duration(milliseconds: 10));
      expect(exited, isTrue,
          reason: 'an exit of a boxed window (every app lock) holds the '
              'queue for no resize');
    });
  });

  testWidgets('a lock during the wait never puts the stage above the cover',
      (tester) async {
    await pumpPane(tester, _LateWindow());
    await tapFullScreen(tester);
    expect(stages(), findsNothing, reason: 'still waiting for the resize');

    // The lock flow: the cover route on the root navigator, then the flag.
    final nav = Navigator.of(tester.element(find.byType(CallStage)),
        rootNavigator: true);
    unawaited(nav.push(PageRouteBuilder<void>(
        opaque: true,
        pageBuilder: (_, _, _) =>
            const ColoredBox(color: Color(0xFF000000), child: Text('cover')))));
    container.read(appLockedProvider.notifier).setLocked(true);
    await tester.pump();

    tester.view.physicalSize = _monitor;
    await tester.pump();
    await tester.pump();
    expect(stages(), findsNothing, reason: 'nothing routes above the cover');

    // The lock hands the window back.
    tester.view.physicalSize = _boxed;
    await tester.pump(const Duration(seconds: 2));
    expect(stages(), findsNothing);
    expect(container.read(fullscreenProvider), isFalse);
  });

  testWidgets('asked while locked: no stage and the window stays boxed',
      (tester) async {
    final window = _LateWindow();
    await pumpPane(tester, window);
    container.read(appLockedProvider.notifier).setLocked(true);
    unawaited(openCallFullscreen(tester.element(find.byType(CallStage)),
        const DmCallStageSource(_mira)));
    await tester.pump(const Duration(seconds: 2));
    expect(stages(), findsNothing);
    expect(container.read(fullscreenProvider), isFalse);
    expect(window.applies, 0, reason: 'a locked app never asks the window');
  });

  testWidgets('a stage that finds itself locked leaves without drawing the '
      'call', (tester) async {
    await pumpPane(tester, _LateWindow(startsFullscreen: true));
    container.read(appLockedProvider.notifier).setLocked(true);
    final nav = Navigator.of(tester.element(find.byType(CallStage)),
        rootNavigator: true);
    unawaited(nav.push(PageRouteBuilder<void>(
      pageBuilder: (_, _, _) =>
          const CallFullscreenRoute(source: DmCallStageSource(_mira)),
    )));
    await tester.pump();
    expect(
        find.byWidgetPredicate((w) => w is CallStage && w.fullscreen,
            skipOffstage: false),
        findsNothing,
        reason: 'a locked stage draws no call, not even for one frame');
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 500));
    expect(stages(), findsNothing);
  });

  testWidgets('F11 already on: the stage covers at once and leaving keeps '
      'the window fullscreen', (tester) async {
    final window = _LateWindow(startsFullscreen: true);
    await pumpPane(tester, window);
    await tapFullScreen(tester);
    expect(stages(), findsOneWidget);
    expect(window.applies, 0, reason: 'nothing to ask the window');
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 50));
    expect(stages(), findsNothing);
    expect(container.read(fullscreenProvider), isTrue,
        reason: 'the stage never owned the fullscreen');
    expect(window.applies, 0);
  });

  testWidgets('the platform refusing after the resize takes the stage down',
      (tester) async {
    // The window grew, then the platform reported failure: the flag flips
    // true at the resize and false at the answer, before the stage built.
    final window = _LateWindow(answer: (on) {
      tester.view.physicalSize = on ? _monitor : _boxed;
      return false;
    });
    await pumpPane(tester, window);
    await tapFullScreen(tester);
    await tester.pump(const Duration(seconds: 2));
    expect(stages(), findsNothing);
    expect(container.read(fullscreenProvider), isFalse);
  });

  testWidgets('the platform throwing after the resize takes the stage down',
      (tester) async {
    final window = _LateWindow(answer: (on) {
      if (on) {
        tester.view.physicalSize = _monitor;
        throw StateError('window_manager failed');
      }
      tester.view.physicalSize = _boxed;
      return false;
    });
    await pumpPane(tester, window);
    await tapFullScreen(tester);
    await tester.pump(const Duration(seconds: 2));
    expect(stages(), findsNothing);
    expect(container.read(fullscreenProvider), isFalse);
  });

  testWidgets('the call ending during the wait leaves no stage and no '
      'fullscreen', (tester) async {
    await pumpPane(tester, _LateWindow());
    await tapFullScreen(tester);
    (container.read(callProvider.notifier) as _InCall).hangUp();
    await tester.pump();
    tester.view.physicalSize = _monitor;
    await tester.pump();
    await tester.pump();
    // The stage finds no call and hands the window back.
    await tester.pump(const Duration(milliseconds: 50));
    tester.view.physicalSize = _boxed;
    await tester.pump(const Duration(seconds: 2));
    expect(stages(), findsNothing);
    expect(container.read(fullscreenProvider), isFalse);
  });

  testWidgets('Escape during the wait closes the viewer and the window is '
      'handed back once it grows', (tester) async {
    tester.view.physicalSize = _boxed;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    final late = _LateWindow();
    final tmp = Directory.systemTemp.createTempSync('fs170_wait');
    addTearDown(() => tmp.deleteSync(recursive: true));
    final png = base64Decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==');
    AtRest.debugRead = (_) async => png;
    AtRest.debugReadImage = (_) async => png;
    addTearDown(() {
      AtRest.debugRead = null;
      AtRest.debugReadImage = null;
    });
    final path = '${tmp.path}/a.png';
    File(path).writeAsBytesSync(<int>[0x48, 0x46, 0x45, 0x31]);
    final item = MediaItem(
      attachment: FileAttachment(
        fileId: 'a',
        fileName: 'a.png',
        fileExt: 'png',
        mimeType: 'image/png',
        sizeBytes: 1024,
        isImage: true,
        width: 100,
        height: 100,
        totalChunks: 1,
        isComplete: true,
        diskPath: path,
      ),
      messageId: 'msg-a',
      senderId: 'peer-a',
      timestampMs: 1,
      isMine: true,
    );
    final container = ProviderContainer(
        overrides: [
      appShortcutsProvider.overrideWith(() => _FixedShortcuts()),
      fullscreenProvider.overrideWith(() => late),
    ]);
    addTearDown(container.dispose);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Builder(
          builder: (context) => Center(
            child: GestureDetector(
              onTap: () => Navigator.of(context)
                  .push(mediaViewerRoute(item: item, enterFullscreen: true)),
              child: const Text('open'),
            ),
          ),
        ),
      ),
    ));
    await tester.pump();
    await tester.tap(find.text('open'));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 200));
    expect(find.byType(MediaViewerView, skipOffstage: false), findsOneWidget);
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    for (var i = 0; i < 20; i++) {
      await tester.pump(const Duration(milliseconds: 20));
    }
    expect(find.byType(MediaViewerView, skipOffstage: false), findsNothing);
    tester.view.physicalSize = _monitor;
    await tester.pump(const Duration(milliseconds: 100));
    tester.view.physicalSize = _boxed;
    await tester.pump(const Duration(seconds: 2));
    expect(container.read(fullscreenProvider), isFalse,
        reason: 'the window must not stay fullscreen with no surface');
    expect(late.applies, 2, reason: 'the enter, then its undo');
  });
}
