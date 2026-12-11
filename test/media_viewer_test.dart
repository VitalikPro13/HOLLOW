/// The media viewer route: what it shows, what it lets you do, and what it
/// refuses to offer when the host gave it nothing to act on.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/gestures.dart' show PointerDeviceKind;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:video_player/video_player.dart';

import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/ui/chat/emoji_picker.dart';
import 'package:hollow/src/core/providers/app_shortcuts_provider.dart';
import 'package:hollow/src/core/providers/window_chrome_provider.dart';
import 'package:hollow/src/core/reduce_motion.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/core/services/hotkeys/hotkey_binding.dart';
import 'package:hollow/src/core/services/window_fullscreen.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_divider.dart';
import 'package:hollow/src/ui/components/hollow_sheet.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/overlay_hosts.dart';
import 'package:hollow/src/ui/media/fullscreen_media_chrome.dart';
import 'package:hollow/src/ui/media/media_info_panel.dart';
import 'package:hollow/src/ui/media/media_item.dart';
import 'package:hollow/src/ui/media/media_playback_session.dart';
import 'package:hollow/src/ui/media/media_strip.dart';
import 'package:hollow/src/ui/media/media_viewer_controls.dart';
import 'package:hollow/src/ui/media/media_viewer_route.dart';
import 'package:hollow/src/ui/media/media_viewer_scope.dart';

/// 1x1 transparent PNG; what the mocked at-rest read hands the decoder.
final Uint8List _png = base64Decode(
    'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==');

void main() {
  late Directory tmp;

  setUp(() {
    tmp = Directory.systemTemp.createTempSync('hollow_media_viewer');
    AtRest.debugRead = (_) async => _png;
    AtRest.debugReadImage = (_) async => _png;
    mediaViewerCrispPixels = true;
    ReduceMotionController.instance.setMode(ReduceMotionMode.off);
  });

  tearDown(() {
    debugMobileMediaPlatform = null;
    AtRest.debugRead = null;
    AtRest.debugReadImage = null;
    MediaLibrary.debugLoader = null;
    MediaPlaybackSession.debugOpen = null;
    ReduceMotionController.instance.setMode(ReduceMotionMode.auto);
    try {
      tmp.deleteSync(recursive: true);
    } catch (_) {}
  });

  /// A file whose CONTENT is irrelevant: on disk it is ciphertext, and the
  /// mocked read is what hands the widget pixels.
  MediaItem itemNamed(String name, int ts) {
    final path = '${tmp.path}${Platform.pathSeparator}$name.png';
    File(path).writeAsBytesSync(<int>[0x48, 0x46, 0x45, 0x31]);
    return MediaItem(
      attachment: FileAttachment(
        fileId: name,
        fileName: '$name.png',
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
      messageId: 'msg-$name',
      senderId: 'peer-a',
      timestampMs: ts,
      isMine: true,
    );
  }

  /// A video page whose controller the test owns. An uninitialized controller
  /// never reaches the platform, and play and pause still move `isPlaying`.
  (MediaItem, VideoPlayerController) videoItem(String name, int ts) {
    final path = '${tmp.path}${Platform.pathSeparator}$name.mp4';
    File(path).writeAsBytesSync(<int>[0x48, 0x46, 0x45, 0x31]);
    final controller =
        VideoPlayerController.networkUrl(Uri.parse('https://example.invalid'));
    addTearDown(controller.dispose);
    final session = MediaPlaybackSession.debugWrap(controller, path)
      ..attachViewer();
    return (
      MediaItem(
        attachment: FileAttachment(
          fileId: name,
          fileName: '$name.mp4',
          fileExt: 'mp4',
          mimeType: 'video/mp4',
          sizeBytes: 2048,
          isImage: false,
          totalChunks: 1,
          isComplete: true,
          diskPath: path,
        ),
        messageId: 'msg-$name',
        senderId: 'peer-a',
        timestampMs: ts,
        isMine: true,
        session: session,
      ),
      controller,
    );
  }

  /// Pages the viewer's walk: older rows before the opened item, newer after,
  /// both newest first, the way the storage query answers.
  void serveLibrary({
    List<MediaItem> older = const [],
    List<MediaItem> newer = const [],
  }) {
    MediaLibrary.debugLoader = ({
      required String contextType,
      required String contextId,
      int? beforeMs,
      int? afterMs,
      required int limit,
    }) async =>
        beforeMs != null ? older : newer;
  }

  late _FakeFullscreen fullscreen;

  Future<void> open(
    WidgetTester tester,
    MediaItem item, {
    MediaContext? mediaContext,
    MediaViewerActions actions = MediaViewerActions.none,
    double? windowControlsWidth,
  }) async {
    fullscreen = _FakeFullscreen();
    await tester.pumpWidget(
      ProviderScope(
        overrides: [
          appShortcutsProvider.overrideWith(() => _FixedShortcuts()),
          fullscreenProvider.overrideWith(() => fullscreen),
          if (windowControlsWidth != null) ...[
            dockOwnsWindowChromeProvider.overrideWith((_) => true),
            windowControlsWidthProvider
                .overrideWith((_) => windowControlsWidth),
          ],
        ],
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: HollowThemeData.dark(),
          home: Builder(
            builder: (context) => Center(
              child: GestureDetector(
                onTap: () => Navigator.of(context).push(mediaViewerRoute(
                  item: item,
                  mediaContext: mediaContext,
                  actions: actions,
                )),
                child: const Text('open'),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();
  }

  /// Lets the control-fade timer fire, so no timer outlives the test.
  Future<void> drainChrome(WidgetTester tester) async {
    await tester.pump(const Duration(seconds: 3));
    await tester.pumpAndSettle();
  }

  Finder byLabel(String label) => find.byWidgetPredicate(
      (w) => w is HollowPressable && w.semanticLabel == label);

  bool windowIsFullscreen(WidgetTester tester) =>
      ProviderScope.containerOf(tester.element(find.byType(MaterialApp)))
          .read(fullscreenProvider);

  testWidgets('the counter says where you are and the arrows move it',
      (tester) async {
    final opened = itemNamed('a', 1000);
    serveLibrary(
      older: [opened],
      newer: [itemNamed('c', 3000), itemNamed('b', 2000)],
    );

    await open(tester, opened,
        mediaContext:
            const MediaContext(contextType: 'dm', contextId: 'peer-a'));

    expect(find.text('1 of 3'), findsOneWidget);

    await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
    await tester.pumpAndSettle();
    expect(find.text('2 of 3'), findsOneWidget);

    await tester.sendKeyEvent(LogicalKeyboardKey.arrowLeft);
    await tester.pumpAndSettle();
    expect(find.text('1 of 3'), findsOneWidget);
    await drainChrome(tester);
  });

  testWidgets('under the floating window controls the top bar moves down, '
      'margins even', (tester) async {
    await open(tester, itemNamed('a', 1000), windowControlsWidth: 176);
    final screen = tester.getSize(find.byType(MediaViewerView));
    final bars = find
        .byType(MediaControlBar)
        .evaluate()
        .map((e) => tester.getRect(find.byWidget(e.widget)))
        .toList();
    final top = bars.where((r) => r.top < screen.height / 2).toList();
    final left = top.map((r) => r.left).reduce((a, b) => a < b ? a : b);
    final right = top.map((r) => r.right).reduce((a, b) => a > b ? a : b);
    // Below the 44 px band, and the same gap on both sides.
    for (final r in top) {
      expect(r.top, greaterThanOrEqualTo(kDockHeaderHeight));
    }
    expect(left, closeTo(screen.width - right, 0.5));
    await drainChrome(tester);
  });

  testWidgets('escape closes the viewer', (tester) async {
    final opened = itemNamed('a', 1000);
    await open(tester, opened);
    expect(find.byType(MediaViewerView), findsOneWidget);

    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(find.byType(MediaViewerView), findsNothing);
  });

  // #159 review: a kept sticker preview in the viewer's reaction picker
  // closes on Escape; the viewer's own handler must not close the viewer too.
  testWidgets('escape stays with a host that holds the keyboard',
      (tester) async {
    await open(tester, itemNamed('a', 1000));
    final token = Object();
    OverlayHosts.register(token, () {}, holdsKeys: true);
    addTearDown(() => OverlayHosts.unregister(token));
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(find.byType(MediaViewerView), findsOneWidget);

    OverlayHosts.unregister(token);
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(find.byType(MediaViewerView), findsNothing);
  });

  testWidgets('with no host there is nothing to reply to, react to or save',
      (tester) async {
    await open(tester, itemNamed('a', 1000));

    expect(byLabel('Reply'), findsNothing);
    expect(byLabel('React'), findsNothing);
    expect(byLabel('Save as'), findsNothing);
    expect(byLabel('Delete'), findsNothing);
    expect(byLabel('Close'), findsOneWidget);
    await drainChrome(tester);
  });

  testWidgets('delete asks first, then moves to what is left', (tester) async {
    final opened = itemNamed('a', 1000);
    final deleted = <String>[];
    serveLibrary(
      older: [opened],
      newer: [itemNamed('c', 3000), itemNamed('b', 2000)],
    );

    await open(
      tester,
      opened,
      mediaContext: const MediaContext(contextType: 'dm', contextId: 'peer-a'),
      actions: MediaViewerActions(
        onDelete: (messageId) async => deleted.add(messageId),
      ),
    );
    expect(find.text('1 of 3'), findsOneWidget);

    await tester.tap(byLabel('Delete'));
    await tester.pumpAndSettle();
    expect(find.text('Delete this message?'), findsOneWidget);

    await tester.tap(find.descendant(
        of: find.byType(HollowDialog), matching: find.text('Delete')));
    await tester.pumpAndSettle();

    expect(deleted, ['msg-a']);
    expect(find.text('1 of 2'), findsOneWidget);
    await drainChrome(tester);
  });

  testWidgets('reduce motion keeps the controls up', (tester) async {
    ReduceMotionController.instance.setMode(ReduceMotionMode.on);
    await open(tester, itemNamed('a', 1000));

    await tester.pump(const Duration(seconds: 3));
    final fade = tester.widget<AnimatedOpacity>(
        find.byType(AnimatedOpacity).first);
    expect(fade.opacity, 1.0);
  });

  /// The top bar's fade: 1 while the controls are up, 0 once they hid.
  double chromeFade(WidgetTester tester) => tester
      .widget<AnimatedOpacity>(find
          .ancestor(of: byLabel('Close'), matching: find.byType(AnimatedOpacity))
          .first)
      .opacity;

  testWidgets('the controls stay up while the pointer rests on them (#193)',
      (tester) async {
    await open(tester, itemNamed('a', 1000));
    final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
    addTearDown(mouse.removePointer);
    final rotate = tester.getCenter(byLabel('Rotate'));
    await mouse.addPointer(location: rotate);
    await tester.pump();
    // Clicked where it rests: no hover event follows a click.
    await mouse.down(rotate);
    await mouse.up();
    await tester.pump(kMediaChromeHideDelay * 3);
    expect(chromeFade(tester), 1.0);

    // Moved off the controls and left idle: they still go.
    await mouse.moveTo(tester.getCenter(find.byType(MediaViewerView)));
    await tester.pump(kMediaChromeHideDelay + const Duration(milliseconds: 100));
    expect(chromeFade(tester), 0.0);
    await drainChrome(tester);
  });

  testWidgets('a control that goes away under the pointer holds nothing up',
      (tester) async {
    final opened = itemNamed('a', 1000);
    serveLibrary(older: [opened], newer: [itemNamed('b', 2000)]);
    await open(tester, opened,
        mediaContext:
            const MediaContext(contextType: 'dm', contextId: 'peer-a'));
    final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
    addTearDown(mouse.removePointer);
    final next = tester.getCenter(byLabel('Next item'));
    await mouse.addPointer(location: next);
    await tester.pump();
    // The last item has no next: the chevron leaves from under the pointer.
    await mouse.down(next);
    await mouse.up();
    await tester.pumpAndSettle();
    expect(find.text('2 of 2'), findsOneWidget);
    expect(byLabel('Next item'), findsNothing);

    await tester.pump(kMediaChromeHideDelay + const Duration(milliseconds: 100));
    expect(chromeFade(tester), 0.0);
    await drainChrome(tester);
  });

  testWidgets('a control press or a shortcut restarts the hide delay (#193)',
      (tester) async {
    final opened = itemNamed('a', 1000);
    serveLibrary(older: [opened], newer: [itemNamed('b', 2000)]);
    await open(tester, opened,
        mediaContext:
            const MediaContext(contextType: 'dm', contextId: 'peer-a'));
    final most = kMediaChromeHideDelay * 0.75;

    await tester.pump(most);
    // A touch tap: no hover at all, so only the press can count as use.
    await tester.tap(byLabel('Rotate'));
    await tester.pump(most);
    expect(chromeFade(tester), 1.0, reason: 'the press counted as use');

    await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
    await tester.pump();
    await tester.pump(most);
    expect(find.text('2 of 2'), findsOneWidget);
    expect(chromeFade(tester), 1.0, reason: 'the shortcut counted as use');

    await tester.pump(kMediaChromeHideDelay);
    expect(chromeFade(tester), 0.0, reason: 'idle after use still hides');
    await drainChrome(tester);
  });

  const dmContext = MediaContext(contextType: 'dm', contextId: 'peer-a');

  /// Opened on the first of [count] images, so the strip shows.
  Future<void> openWalk(WidgetTester tester, {int count = 3}) async {
    final opened = itemNamed('a', 1000);
    serveLibrary(older: [
      opened
    ], newer: [
      for (var i = count; i >= 2; i--) itemNamed('n$i', i * 1000),
    ]);
    await open(tester, opened, mediaContext: dmContext);
  }

  Future<void> waitOutDelay(WidgetTester tester) => tester
      .pump(kMediaChromeHideDelay + const Duration(milliseconds: 100));

  testWidgets('a finger dragging the strip keeps the controls up',
      (tester) async {
    await openWalk(tester, count: 9);
    final finger = await tester.startGesture(
        tester.getCenter(find.byType(MediaStrip)),
        kind: PointerDeviceKind.touch);
    for (var i = 0; i < 8; i++) {
      await finger.moveBy(const Offset(-4, 0));
      await tester.pump(const Duration(milliseconds: 500));
    }
    expect(chromeFade(tester), 1.0, reason: 'faded under a finger');

    // Lifted: the delay starts over from the lift.
    await finger.up();
    await tester.pump(kMediaChromeHideDelay * 0.75);
    expect(chromeFade(tester), 1.0);
    await waitOutDelay(tester);
    expect(chromeFade(tester), 0.0);
    await drainChrome(tester);
  });

  testWidgets('a mouse drag that strays off a control keeps the controls up',
      (tester) async {
    await openWalk(tester, count: 9);
    final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
    addTearDown(mouse.removePointer);
    final at = tester.getCenter(find.byType(MediaStrip));
    await mouse.addPointer(location: at);
    await tester.pump();
    await mouse.down(at);
    await tester.pump();
    // Still pressed, drifted up off the strip as a hand does mid-drag.
    await mouse.moveTo(at - const Offset(0, 120));
    for (var i = 0; i < 6; i++) {
      await mouse.moveBy(const Offset(-3, 0));
      await tester.pump(const Duration(milliseconds: 500));
    }
    expect(chromeFade(tester), 1.0, reason: 'faded during a held drag');
    await mouse.up();
    await waitOutDelay(tester);
    expect(chromeFade(tester), 0.0, reason: 'released off the controls');
    await drainChrome(tester);
  });

  testWidgets('Tab onto hidden controls brings them back', (tester) async {
    await open(tester, itemNamed('a', 1000));
    await waitOutDelay(tester);
    await tester.pumpAndSettle();
    expect(chromeFade(tester), 0.0);

    await tester.sendKeyEvent(LogicalKeyboardKey.tab);
    await tester.pump();
    expect(chromeFade(tester), 1.0,
        reason: 'focus moved onto controls nobody can see');
    // Focus is use, not a hold.
    await waitOutDelay(tester);
    expect(chromeFade(tester), 0.0);
    await drainChrome(tester);
  });

  testWidgets('on a phone a resting pointer is use, never a hold',
      (tester) async {
    // Android drops hover exits (a lifted S Pen), which would pin a hold.
    debugMobileMediaPlatform = true;
    await open(tester, itemNamed('a', 1000));
    final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
    addTearDown(mouse.removePointer);
    await mouse.addPointer(location: tester.getCenter(byLabel('Close')));
    await tester.pump();
    await tester.pump(kMediaChromeHideDelay * 3);
    expect(chromeFade(tester), 0.0);
    await drainChrome(tester);
  });

  testWidgets('walking to another item shows the controls', (tester) async {
    await openWalk(tester);
    await waitOutDelay(tester);
    await tester.pumpAndSettle();
    expect(chromeFade(tester), 0.0);

    await tester.drag(find.byType(PageView), const Offset(-500, 0));
    await tester.pumpAndSettle();
    expect(find.text('2 of 3'), findsOneWidget);
    expect(chromeFade(tester), 1.0);
    await drainChrome(tester);
  });

  testWidgets('on a phone a tap on a video shows or hides its controls',
      (tester) async {
    debugMobileMediaPlatform = true;
    final (video, controller) = videoItem('v', 1000);
    await open(tester, video);
    final centre = tester.getCenter(find.byType(MediaViewerView));

    await tester.tapAt(centre);
    await tester.pump();
    expect(chromeFade(tester), 0.0, reason: 'the tap hides the controls');
    expect(controller.value.isPlaying, isFalse,
        reason: 'play is the transport button on a phone');

    await tester.tapAt(centre);
    await tester.pump();
    expect(chromeFade(tester), 1.0, reason: 'and brings them back');
    expect(controller.value.isPlaying, isFalse);
    await drainChrome(tester);
  });

  testWidgets('on a desktop a click on a video plays it and shows controls',
      (tester) async {
    final (video, controller) = videoItem('v', 1000);
    await open(tester, video);
    await waitOutDelay(tester);
    await tester.pumpAndSettle();
    expect(chromeFade(tester), 0.0);

    await tester.tapAt(tester.getCenter(find.byType(MediaViewerView)));
    await tester.pump();
    expect(controller.value.isPlaying, isTrue);
    expect(chromeFade(tester), 1.0);
    await drainChrome(tester);
  });

  testWidgets('crisp pixels turn interpolation off past twice actual size',
      (tester) async {
    await open(
      tester,
      itemNamed('a', 1000),
      actions: MediaViewerActions(onSaveAs: (_) async {}),
    );

    // 100 image pixels shown 100 logical pixels wide at dpr 1: fit IS actual
    // size, so four zoom steps of 1.25 clear the 2x mark.
    for (var i = 0; i < 4; i++) {
      await tester.sendKeyEvent(LogicalKeyboardKey.equal);
      await tester.pumpAndSettle();
    }
    expect(tester.widget<Image>(find.byType(Image)).filterQuality,
        FilterQuality.none);

    await tester.tap(byLabel('Crisp pixels'));
    await tester.pumpAndSettle();
    expect(tester.widget<Image>(find.byType(Image)).filterQuality,
        FilterQuality.high);
    await drainChrome(tester);
  });
  testWidgets('the video transport sits above the strip and takes taps',
      (tester) async {
    final (video, controller) = videoItem('v', 1000);
    await controller.play();
    expect(controller.value.isPlaying, isTrue);
    serveLibrary(older: [video], newer: [itemNamed('b', 2000)]);

    await open(tester, video,
        mediaContext:
            const MediaContext(contextType: 'dm', contextId: 'peer-a'));

    expect(find.byType(MediaVideoControls), findsOneWidget);
    expect(find.byType(MediaStrip), findsOneWidget);
    // Bottom chrome, in order: the transport, then the strip under it.
    expect(
      tester.getRect(find.byType(MediaVideoControls)).bottom,
      lessThanOrEqualTo(tester.getRect(find.byType(MediaStrip)).top),
    );

    await tester.tap(byLabel('Pause video'));
    await tester.pump();
    expect(controller.value.isPlaying, isFalse);
    await drainChrome(tester);
  });
  testWidgets('a fullscreen entered while walking is left by Escape, the '
      'viewer by the next one', (tester) async {
    final image = itemNamed('a', 1000);
    final (video, _) = videoItem('v', 2000);
    serveLibrary(older: [image], newer: [video]);

    await open(tester, image,
        mediaContext:
            const MediaContext(contextType: 'dm', contextId: 'peer-a'));
    expect(find.text('1 of 2'), findsOneWidget);

    // Walk to the video; its transport carries the fullscreen control.
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
    await tester.pumpAndSettle();
    expect(find.text('2 of 2'), findsOneWidget);

    await tester.tap(byLabel('Enter fullscreen'));
    await tester.pumpAndSettle();
    expect(windowIsFullscreen(tester), isTrue);

    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(windowIsFullscreen(tester), isFalse);
    expect(find.byType(MediaViewerView), findsOneWidget);

    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(find.byType(MediaViewerView), findsNothing);
  });

  testWidgets('a viewer opened from a video bubble leaves both at once',
      (tester) async {
    final (video, _) = videoItem('v', 1000);
    await tester.pumpWidget(
      ProviderScope(
        overrides: [
          appShortcutsProvider.overrideWith(() => _FixedShortcuts()),
          fullscreenProvider.overrideWith(() => fullscreen = _FakeFullscreen()),
        ],
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: HollowThemeData.dark(),
          home: Builder(
            builder: (context) => Center(
              child: GestureDetector(
                onTap: () => Navigator.of(context).push(mediaViewerRoute(
                  item: video,
                  enterFullscreen: true,
                )),
                child: const Text('open'),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();
    expect(windowIsFullscreen(tester), isTrue);

    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(find.byType(MediaViewerView), findsNothing);
    expect(windowIsFullscreen(tester), isFalse);
  });

  // #170: the window is boxed again while the viewer still covers it, so the
  // page under it is never revealed at the monitor's size.
  testWidgets('a viewer that entered fullscreen hands the window back first',
      (tester) async {
    final (video, _) = videoItem('v', 1000);
    final gated = _GatedExitFullscreen();
    await tester.pumpWidget(
      ProviderScope(
        overrides: [
          appShortcutsProvider.overrideWith(() => _FixedShortcuts()),
          fullscreenProvider.overrideWith(() => fullscreen = gated),
        ],
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: HollowThemeData.dark(),
          home: Builder(
            builder: (context) => Center(
              child: GestureDetector(
                onTap: () => Navigator.of(context).push(mediaViewerRoute(
                  item: video,
                  enterFullscreen: true,
                )),
                child: const Text('open'),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();
    expect(windowIsFullscreen(tester), isTrue);

    gated.gate = Completer<void>();
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 50));
    expect(gated.exits, 1);
    final viewer = find.byType(MediaViewerView);
    expect(viewer, findsOneWidget);
    expect(ModalRoute.of(tester.element(viewer))!.animation!.status,
        AnimationStatus.completed,
        reason: 'the viewer stays up until the window is boxed');

    gated.gate!.complete();
    await tester.pumpAndSettle();
    expect(find.byType(MediaViewerView), findsNothing);
    expect(windowIsFullscreen(tester), isFalse);
  });

  // --- a notched phone (Vitalik's iPhone 13 mini, Dec 11) -----------------

  /// A phone of [size] points whose notch and home indicator inset the safe
  /// area by [inset], the way iOS reports it with the status bar hidden.
  void phoneView(WidgetTester tester, Size size, EdgeInsets inset) {
    debugMobileMediaPlatform = true;
    const dpr = 3.0;
    tester.view.devicePixelRatio = dpr;
    tester.view.physicalSize = size * dpr;
    final pad = FakeViewPadding(
      left: inset.left * dpr,
      top: inset.top * dpr,
      right: inset.right * dpr,
      bottom: inset.bottom * dpr,
    );
    tester.view.padding = pad;
    tester.view.viewPadding = pad;
    addTearDown(tester.view.reset);
  }

  const landscape = (Size(812, 375), EdgeInsets.fromLTRB(47, 0, 47, 21));
  const portrait = (Size(375, 812), EdgeInsets.fromLTRB(0, 47, 0, 34));

  Rect safeRect(WidgetTester tester) {
    final mq = MediaQuery.of(tester.element(find.byType(MediaViewerView)));
    return mq.padding.deflateRect(Offset.zero & mq.size);
  }

  void expectInside(Rect safe, Rect r, String what) {
    const slack = 0.5;
    expect(
      r.left >= safe.left - slack &&
          r.top >= safe.top - slack &&
          r.right <= safe.right + slack &&
          r.bottom <= safe.bottom + slack,
      isTrue,
      reason: '$what at $r leaves the safe area $safe',
    );
  }

  MediaViewerActions everyAction() => MediaViewerActions(
        onSaveAs: (_) async {},
        onReply: (_) {},
        onReact: (_, _) async {},
        onDelete: (_) async {},
        onJumpTo: (_) {},
      );

  for (final (name, phone) in [
    ('landscape', landscape),
    ('portrait', portrait),
    // Android reports a cutout on one long edge only.
    ('landscape with the cutout on one side',
        (const Size(812, 375), const EdgeInsets.fromLTRB(40, 0, 0, 0))),
  ]) {
    testWidgets('on a notched phone in $name every control stays inside the '
        'safe area', (tester) async {
      phoneView(tester, phone.$1, phone.$2);
      final (video, _) = videoItem('v', 1000);
      serveLibrary(older: [video], newer: [itemNamed('b', 2000)]);
      await open(tester, video,
          mediaContext:
              const MediaContext(contextType: 'dm', contextId: 'peer-a'),
          actions: everyAction());

      final safe = safeRect(tester);
      expect(find.byType(MediaVideoControls), findsOneWidget);
      expectInside(safe, tester.getRect(find.byType(MediaVideoControls)),
          'the video transport');
      expectInside(
          safe, tester.getRect(find.byType(MediaStrip)), 'the strip');
      for (final e in find.byType(HollowPressable).evaluate()) {
        final p = e.widget as HollowPressable;
        expectInside(safe, tester.getRect(find.byWidget(p)),
            p.semanticLabel ?? 'a control');
      }
      // Facing margins stay even whichever edge the notch is on.
      final width = tester.getSize(find.byType(MediaViewerView)).width;
      expect(tester.getRect(byLabel('Close')).left,
          closeTo(
              width - tester.getRect(byLabel('Rotate to landscape')).right, 3),
          reason: 'the close pill and the toolbar keep facing margins');
      await drainChrome(tester);
    });
  }

  for (final (name, size) in [
    ('375', const Size(375, 812)),
    ('320', const Size(320, 568)),
  ]) {
    testWidgets('a $name wide phone shows Details once, in one top toolbar '
        'with the item actions', (tester) async {
      phoneView(tester, size, EdgeInsets.zero);
      await open(tester, itemNamed('a', 1000), actions: everyAction());

      // The test font is wider than Onest, so a narrow phone may spill even
      // Details into More: it shows once, in the bar or behind More.
      final inline = byLabel('Details').evaluate().length;
      expect(inline, lessThanOrEqualTo(1));
      // Nothing floats over the middle of the picture: every action sits in
      // the top bar's row.
      final closeRow = tester.getRect(byLabel('Close'));
      for (final label in [if (inline == 1) 'Details', 'More actions']) {
        expect(tester.getRect(byLabel(label)).center.dy,
            closeTo(closeRow.center.dy, 1), reason: label);
      }
      // What did not fit is one tap away.
      await tester.tap(byLabel('More actions'));
      await tester.pumpAndSettle();
      expect(find.text('Details'), inline == 1 ? findsNothing : findsOneWidget);
      expect(find.text('Delete'), findsOneWidget);
      expect(find.text('Rotate'), findsOneWidget);
      await tester.tapAt(const Offset(4, 4));
      await tester.pumpAndSettle();
      await drainChrome(tester);
    });
  }

  // Found on the iPhone 13 mini simulator, Dec 11: walking from a video to a
  // photo and on to a video built the transport, for one frame, on the
  // controller the first video's page had already disposed.
  testWidgets('the transport never keeps a video page it walked away from',
      (tester) async {
    final (a, controllerA) = videoItem('va', 1000);
    final (bWithSession, _) = videoItem('vb', 3000);
    // A walked video opens its own session, so the route has no controller
    // for it until the page reports one.
    final b = MediaItem(
      attachment: bWithSession.attachment,
      messageId: bWithSession.messageId,
      senderId: bWithSession.senderId,
      timestampMs: bWithSession.timestampMs,
      isMine: true,
    );
    serveLibrary(older: [a], newer: [b, itemNamed('c', 2000)]);
    await open(tester, a,
        mediaContext:
            const MediaContext(contextType: 'dm', contextId: 'peer-a'));
    expect(find.byType(MediaVideoControls), findsOneWidget);

    await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
    await tester.pumpAndSettle();
    expect(find.text('2 of 3'), findsOneWidget);

    // Frame by frame: once the counter names the next video, no transport
    // may drive the first one's player, which an owned session has disposed
    // by then.
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
    for (var frame = 0; frame < 60; frame++) {
      await tester.pump(const Duration(milliseconds: 16));
      if (find.text('3 of 3').evaluate().isEmpty) continue;
      for (final e in find.byType(MediaVideoControls).evaluate()) {
        expect((e.widget as MediaVideoControls).controller,
            isNot(same(controllerA)),
            reason: 'frame $frame drives the video left behind');
      }
    }
    await tester.pumpAndSettle();
    expect(find.text('3 of 3'), findsOneWidget);
    await drainChrome(tester);
  });

  testWidgets('a desktop viewer keeps every action in its top bar',
      (tester) async {
    await open(tester, itemNamed('a', 1000), actions: everyAction());
    for (final label in ['Details', 'Save as', 'Reply', 'React', 'Delete']) {
      expect(byLabel(label), findsOneWidget, reason: label);
    }
    expect(byLabel('More actions'), findsNothing);
    await drainChrome(tester);
  });

  for (final width in [812.0, 667.0]) {
  testWidgets('the details sheet on a $width wide landscape phone keeps the '
      'sheet width, centred inside the safe area', (tester) async {
    phoneView(tester, Size(width, 375), landscape.$2);
    await open(tester, itemNamed('a', 1000), actions: everyAction());
    await tester.tap(byLabel('Details'));
    await tester.pumpAndSettle();

    final safe = safeRect(tester);
    final sheet = tester.getRect(find.byType(MediaInfoPanel));
    expect(sheet.width, lessThanOrEqualTo(kMediaSheetMaxWidth));
    expect(sheet.left, closeTo(width - sheet.right, 0.5), reason: 'centred');
    // Attached to the bottom edge, so only its sides and top are judged;
    // what it holds stays clear of the home indicator.
    expectInside(safe, Rect.fromLTRB(sheet.left, sheet.top, sheet.right,
        safe.bottom), 'the sheet');
    // Scrolled to its end, the last control clears the home indicator.
    await tester.drag(find.descendant(
            of: find.byType(MediaInfoPanel),
            matching: find.byType(SingleChildScrollView)),
        const Offset(0, -400));
    await tester.pumpAndSettle();
    expectInside(
        safe,
        tester.getRect(find.ancestor(
            of: find.text('Jump to message'),
            matching: find.byType(HollowButton))),
        'the sheet action');
    await drainChrome(tester);
  });
  }


  // a17-viewer review probes (Dec 11)

  Rect toolbarRect(WidgetTester tester) {
    final labels = ['Details', 'More actions', 'Rotate to landscape', 'Back to portrait'];
    Rect? r;
    for (final l in labels) {
      final f = byLabel(l);
      if (f.evaluate().isEmpty) continue;
      final x = tester.getRect(f);
      r = r == null ? x : r.expandToInclude(x);
    }
    return r!;
  }

  testWidgets('every phone toolbar control is a 44 pt touch target',
      (tester) async {
    phoneView(tester, const Size(375, 812), const EdgeInsets.fromLTRB(0, 47, 0, 34));
    await open(tester, itemNamed('a', 1000), actions: everyAction());
    final small = <String>[];
    for (final e in find.byType(HollowPressable).evaluate()) {
      final p = e.widget as HollowPressable;
      final s = tester.getSize(find.byWidget(p));
      if (s.width < 44 || s.height < 44) small.add('${p.semanticLabel} $s');
    }
    expect(small, isEmpty, reason: 'under 44 pt: $small');
    await drainChrome(tester);
  });

  testWidgets('React from More on a 320 pt phone opens a sheet clear of the top bar',
      (tester) async {
    phoneView(tester, const Size(320, 568), EdgeInsets.zero);
    final (video, _) = videoItem('v', 1000);
    serveLibrary(older: [video], newer: [itemNamed('b', 2000)]);
    await open(tester, video,
        mediaContext: const MediaContext(contextType: 'dm', contextId: 'peer-a'),
        actions: everyAction());
    expect(byLabel('React'), findsNothing, reason: 'React spilled into More');
    await tester.tap(byLabel('More actions'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('React'));
    await tester.pumpAndSettle();
    final picker = tester.getRect(find.byType(EmojiPickerBody));
    final close = tester.getRect(byLabel('Close'));
    expect(picker.overlaps(close), isFalse,
        reason: 'the picker at $picker covers the Close pill $close');
    await tester.tapAt(const Offset(316, 560));
    await tester.pumpAndSettle();
    await drainChrome(tester);
  });

  // 320 tall: Details outgrows the tall-sheet cap, so only the floor under
  // the top bar keeps the sheet off it.
  for (final height in [375.0, 320.0]) {
    testWidgets('the details sheet keeps a gap below the landscape toolbar '
        '($height tall)', (tester) async {
      phoneView(tester, Size(812, height), landscape.$2);
      await open(tester, itemNamed('a', 1000), actions: everyAction());
      await tester.tap(byLabel('Details'));
      await tester.pumpAndSettle();
      final bar = toolbarRect(tester);
      // The handle's box starts at the sheet's top edge.
      final sheetTop = tester.getRect(find.byType(HollowSheetHandle)).top;
      expect(sheetTop - bar.bottom, greaterThanOrEqualTo(8),
          reason: 'sheet top $sheetTop vs toolbar bottom ${bar.bottom}');
      await drainChrome(tester);
    });
  }

  testWidgets('with a cutout on one side the details sheet is centred like the bars',
      (tester) async {
    phoneView(tester, const Size(812, 375), const EdgeInsets.fromLTRB(40, 0, 0, 0));
    await open(tester, itemNamed('a', 1000), actions: everyAction());
    await tester.tap(byLabel('Details'));
    await tester.pumpAndSettle();
    final sheet = tester.getRect(find.byType(MediaInfoPanel));
    expect(sheet.left, closeTo(812 - sheet.right, 1),
        reason: 'facing gutters ${sheet.left} vs ${812 - sheet.right}');
    await drainChrome(tester);
  });

  testWidgets('deleting a video never leaves its player in the transport',
      (tester) async {
    final (a, controllerA) = videoItem('va', 1000);
    final (b, _) = videoItem('vb', 3000);
    serveLibrary(older: [a], newer: [b]);
    await open(tester, a,
        mediaContext: const MediaContext(contextType: 'dm', contextId: 'peer-a'),
        actions: MediaViewerActions(onDelete: (_) async {}));
    expect(find.text('1 of 2'), findsOneWidget);
    expect((tester.widget(find.byType(MediaVideoControls)) as MediaVideoControls).controller,
        same(controllerA));
    await tester.tap(byLabel('Delete'));
    await tester.pumpAndSettle();
    await tester.tap(find.descendant(
        of: find.byType(HollowDialog), matching: find.text('Delete')));
    final stale = <int>[];
    for (var frame = 0; frame < 30; frame++) {
      await tester.pump(const Duration(milliseconds: 16));
      if (find.text('1 of 1').evaluate().isEmpty) continue;
      for (final e in find.byType(MediaVideoControls).evaluate()) {
        if (identical((e.widget as MediaVideoControls).controller, controllerA)) {
          stale.add(frame);
        }
      }
    }
    await tester.pumpAndSettle();
    expect(stale, isEmpty, reason: 'frames driving the deleted video: $stale');
    await drainChrome(tester);
  });

  testWidgets('the landscape React picker stays inside the safe area',
      (tester) async {
    phoneView(tester, landscape.$1, landscape.$2);
    await open(tester, itemNamed('a', 1000), actions: everyAction());
    await tester.tap(byLabel('React'));
    await tester.pumpAndSettle();
    final picker = tester.getRect(find.byType(EmojiPickerBody));
    final bar = toolbarRect(tester);
    expectInside(safeRect(tester), picker, 'the emoji picker');
    expect(picker.top, greaterThan(bar.bottom),
        reason: 'the picker at $picker covers the toolbar $bar');
    await tester.tapAt(const Offset(60, 200));
    await tester.pumpAndSettle();
    await drainChrome(tester);
  });

  for (final scale in [1.5, 2.0]) {
    testWidgets('a 320 pt phone at text scale $scale lays out its top bar', (tester) async {
      phoneView(tester, const Size(320, 568), EdgeInsets.zero);
      tester.platformDispatcher.textScaleFactorTestValue = scale;
      addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
      final many = [for (var i = 0; i < 120; i++) itemNamed('n$i', 2000 + i)];
      serveLibrary(older: [itemNamed('a', 1000)], newer: many);
      await open(tester, itemNamed('a', 1000),
          mediaContext: const MediaContext(contextType: 'dm', contextId: 'peer-a'),
          actions: everyAction());
      expect(tester.takeException(), isNull);
      // The counter gives way before the toolbar's floor does.
      expect(byLabel('More actions'), findsOneWidget);
      expect(byLabel('Rotate to landscape'), findsOneWidget);
      await drainChrome(tester);
    });
  }

  testWidgets('a video that finishes opening after it was swiped past stays '
      'silent', (tester) async {
    final (a, _) = videoItem('va', 1000);
    final (bWithSession, _) = videoItem('vb', 2000);
    final b = MediaItem(
      attachment: bWithSession.attachment,
      messageId: bWithSession.messageId,
      senderId: bWithSession.senderId,
      timestampMs: bWithSession.timestampMs,
      isMine: true,
    );
    final controllerB =
        VideoPlayerController.networkUrl(Uri.parse('https://example.invalid'));
    final opened = Completer<MediaPlaybackSession>();
    MediaPlaybackSession.debugOpen = (path) => opened.future;
    serveLibrary(older: [a], newer: [b]);
    await open(tester, a,
        mediaContext:
            const MediaContext(contextType: 'dm', contextId: 'peer-a'));

    // On to b, whose player is still opening, and back before it is ready.
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
    await tester.pumpAndSettle();
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowLeft);
    await tester.pumpAndSettle();
    expect(find.text('1 of 2'), findsOneWidget);

    final session = MediaPlaybackSession.debugWrap(controllerB, 'vb');
    addTearDown(() async {
      if (!session.isReleased) await controllerB.dispose();
    });
    opened.complete(session);
    await tester.pumpAndSettle();
    expect(controllerB.value.isPlaying, isFalse,
        reason: 'the page off screen started playing');
    await drainChrome(tester);
  });

  testWidgets('a delete that fails says so in its dialog, which stays open',
      (tester) async {
    await open(tester, itemNamed('a', 1000),
        actions: MediaViewerActions(
            onDelete: (_) async => throw Exception('relay said no')));
    await tester.tap(byLabel('Delete'));
    await tester.pumpAndSettle();
    await tester.tap(find.descendant(
        of: find.byType(HollowDialog), matching: find.text('Delete')));
    await tester.pumpAndSettle();
    expect(find.byType(HollowDialog), findsOneWidget);
    expect(find.byType(MediaViewerView), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    await drainChrome(tester);
  });

  testWidgets('More on a phone keeps Delete apart, last, after a divider',
      (tester) async {
    phoneView(tester, portrait.$1, portrait.$2);
    await open(tester, itemNamed('a', 1000), actions: everyAction());
    await tester.tap(byLabel('More actions'));
    await tester.pumpAndSettle();
    final divider = tester.getRect(find.byType(HollowDivider));
    expect(tester.getRect(find.text('Rotate')).bottom,
        lessThanOrEqualTo(divider.top));
    expect(tester.getRect(find.text('Delete')).top,
        greaterThanOrEqualTo(divider.bottom));
    await tester.tapAt(const Offset(4, 4));
    await tester.pumpAndSettle();
    await drainChrome(tester);
  });

  testWidgets('a phone walk gives both chevrons a 44 pt target',
      (tester) async {
    phoneView(tester, portrait.$1, portrait.$2);
    final opened = itemNamed('b', 2000);
    serveLibrary(
        older: [opened, itemNamed('a', 1000)], newer: [itemNamed('c', 3000)]);
    await open(tester, opened,
        mediaContext:
            const MediaContext(contextType: 'dm', contextId: 'peer-a'));
    for (final label in ['Previous item', 'Next item']) {
      final size = tester.getSize(byLabel(label));
      expect(size.width >= 44 && size.height >= 44, isTrue,
          reason: '$label is $size');
    }
    await drainChrome(tester);
  });

  testWidgets('a delete running behind More shows on More', (tester) async {
    phoneView(tester, portrait.$1, portrait.$2);
    final pending = Completer<void>();
    await open(tester, itemNamed('a', 1000),
        actions: MediaViewerActions(onDelete: (_) => pending.future));
    await tester.tap(byLabel('More actions'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Delete'));
    await tester.pumpAndSettle();
    await tester.tap(find.descendant(
        of: find.byType(HollowDialog), matching: find.text('Delete')));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 100));
    expect(
        find.descendant(
            of: byLabel('More actions'), matching: find.byType(HollowSpinner)),
        findsOneWidget);
    pending.complete();
    await tester.pumpAndSettle();
    await drainChrome(tester);
  });

  // The iPhone 13 mini simulator again, Dec 11: back on the SAME walked video,
  // whose page closed its player on the way out and is opening a new one.
  testWidgets('back on a walked video the transport waits for its new player',
      (tester) async {
    final (vWithSession, _) = videoItem('v', 1000);
    final v = MediaItem(
      attachment: vWithSession.attachment,
      messageId: vWithSession.messageId,
      senderId: vWithSession.senderId,
      timestampMs: vWithSession.timestampMs,
      isMine: true,
    );
    final first =
        VideoPlayerController.networkUrl(Uri.parse('https://example.invalid'));
    final reopening = Completer<MediaPlaybackSession>();
    var opens = 0;
    MediaPlaybackSession.debugOpen = (path) {
      opens++;
      return opens == 1
          ? Future.value(MediaPlaybackSession.debugWrap(first, path))
          : reopening.future;
    };
    serveLibrary(older: [v], newer: [itemNamed('p', 2000)]);
    await open(tester, v,
        mediaContext:
            const MediaContext(contextType: 'dm', contextId: 'peer-a'));
    expect(
        tester
            .widget<MediaVideoControls>(find.byType(MediaVideoControls))
            .controller,
        same(first));

    await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
    await tester.pumpAndSettle();
    expect(find.text('2 of 2'), findsOneWidget);
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowLeft);
    for (var frame = 0; frame < 60; frame++) {
      await tester.pump(const Duration(milliseconds: 16));
      for (final e in find.byType(MediaVideoControls).evaluate()) {
        expect((e.widget as MediaVideoControls).controller, isNot(same(first)),
            reason: 'frame $frame drives the player the page closed');
      }
    }
    expect(find.text('1 of 2'), findsOneWidget);
    expect(opens, 2);
    final second =
        VideoPlayerController.networkUrl(Uri.parse('https://example.invalid'));
    addTearDown(second.dispose);
    reopening.complete(MediaPlaybackSession.debugWrap(second, 'v'));
    await tester.pumpAndSettle();
    expect(
        tester
            .widget<MediaVideoControls>(find.byType(MediaVideoControls))
            .controller,
        same(second));
    await drainChrome(tester);
  });
}

/// The window fullscreen without the runner channel a widget test has no host
/// for.
///
/// Both moves hop a microtask like the real notifier's queue does, because
/// they are called from `initState` and `dispose`, where Riverpod refuses a
/// synchronous write.
class _FakeFullscreen extends FullscreenNotifier {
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
    await Future<void>.delayed(Duration.zero);
    state = false;
  }

  @override
  Future<void> toggle() async {
    if (state) {
      await exit();
    } else {
      await enter();
    }
  }
}

/// [_FakeFullscreen] whose exit waits for [gate].
class _GatedExitFullscreen extends _FakeFullscreen {
  Completer<void>? gate;
  int exits = 0;

  @override
  Future<void> exit() async {
    exits++;
    final g = gate;
    if (g != null) await g.future;
    await super.exit();
  }
}

/// The shortcut map without the storage round trip the real notifier makes.
class _FixedShortcuts extends AppShortcutsNotifier {
  @override
  Future<Map<AppShortcut, HotkeyBinding>> build() async => kAppShortcutDefaults;
}
