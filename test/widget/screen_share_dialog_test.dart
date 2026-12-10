import 'dart:async';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/desktop_capture_support.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_chip.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/dialogs/screen_share_dialog.dart';

class _Source extends DesktopCapturerSource {
  _Source(this.id, this.name, this.type, {this.pid = 0});

  @override
  final String id;
  @override
  final String name;
  @override
  final SourceType type;
  @override
  final int pid;
  @override
  Uint8List? get thumbnail => null;
  @override
  ThumbnailSize get thumbnailSize => ThumbnailSize(320, 180);
}

class _Capturer extends DesktopCapturer {
  _Capturer(this.sources, {this.fail = false});

  final List<DesktopCapturerSource> sources;
  final bool fail;
  final added = StreamController<DesktopCapturerSource>.broadcast();
  final removed = StreamController<DesktopCapturerSource>.broadcast();
  final thumbs = StreamController<DesktopCapturerSource>.broadcast();

  @override
  StreamController<DesktopCapturerSource> get onAdded => added;
  @override
  StreamController<DesktopCapturerSource> get onRemoved => removed;
  @override
  StreamController<DesktopCapturerSource> get onThumbnailChanged => thumbs;

  @override
  Future<List<DesktopCapturerSource>> getSources(
      {required List<SourceType> types, ThumbnailSize? thumbnailSize}) async {
    if (fail) throw Exception('enumeration failed');
    return sources;
  }

  /// Set to hold every refresh until the test completes it.
  Completer<bool>? updateGate;
  int updates = 0;

  @override
  Future<bool> updateSources({required List<SourceType> types}) async {
    updates++;
    return updateGate?.future ?? true;
  }
}

class _Sources extends ScreenShareSources {
  _Sources(this.capturer, {this.permitted = true});

  @override
  final DesktopCapturer capturer;
  final bool permitted;

  @override
  Future<bool> requestPermission() async => permitted;
}

Future<void> _open(WidgetTester tester, ScreenShareSources sources,
    {double textScale = 1, bool changeSource = false}) async {
  tester.view.physicalSize = const Size(1440, 900);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  late BuildContext host;
  await tester.pumpWidget(MaterialApp(
    theme: HollowThemeData.dark(),
    builder: (context, child) => MediaQuery(
      data: MediaQuery.of(context)
          .copyWith(textScaler: TextScaler.linear(textScale)),
      child: child!,
    ),
    home: Scaffold(body: Builder(builder: (context) {
      host = context;
      return const SizedBox.expand();
    })),
  ));
  showHollowDialog(
      context: host,
      builder: (_) =>
          ScreenShareDialog(sources: sources, changeSource: changeSource));
  await tester.pump();
  await tester.pump(const Duration(milliseconds: 300));
}

Future<void> _close(WidgetTester tester) async {
  await tester.tap(find.text('Cancel'));
  await tester.pumpAndSettle();
}

HollowButton _share(WidgetTester tester) =>
    tester.widget<HollowButton>(find.widgetWithText(HollowButton, 'Share'));

void main() {
  final screen = _Source('0', 'Screen 1', SourceType.Screen);
  final window = _Source('1234', 'Notes', SourceType.Window);

  testWidgets('Hollow\'s own windows are never offered', (tester) async {
    // #185 review: sharing Hollow's window with audio would carry the call.
    DesktopCaptureSupport.debugOwnPid = 4242;
    DesktopCaptureSupport.debugWindowPidOf =
        (hwnd) => hwnd == 777 || hwnd == 778 ? 4242 : 9000 + hwnd;
    addTearDown(() {
      DesktopCaptureSupport.debugOwnPid = null;
      DesktopCaptureSupport.debugWindowPidOf = null;
    });
    final capturer = _Capturer([
      screen,
      window,
      _Source('777', 'Hollow', SourceType.Window),
      _Source('555', 'Hollow pop-out', SourceType.Window, pid: 4242),
    ]);
    await _open(tester, _Sources(capturer));
    await tester.tap(find.text('Windows'));
    await tester.pump();
    expect(find.text('Notes'), findsOneWidget);
    expect(find.text('Hollow'), findsNothing);
    expect(find.text('Hollow pop-out'), findsNothing);

    capturer.added.add(_Source('778', 'Hollow call', SourceType.Window));
    capturer.added.add(_Source('901', 'Browser', SourceType.Window));
    await tester.pump();
    expect(find.text('Hollow call'), findsNothing);
    expect(find.text('Browser'), findsOneWidget);
    await _close(tester);
  });

  testWidgets('Hollow\'s own windows are never offered on Linux',
      (tester) async {
    // #185 Linux follow-up: a window source's id is its X11 window id, and
    // the native list names no pid there; the owner is read from the window.
    DesktopCaptureSupport.debugOwnPid = 4242;
    final asked = <int>[];
    DesktopCaptureSupport.debugX11WindowPid = (xid) {
      asked.add(xid);
      return xid == 0x3a00007 || xid == 0x3a00010 ? 4242 : 7000;
    };
    addTearDown(() {
      DesktopCaptureSupport.debugOwnPid = null;
      DesktopCaptureSupport.debugX11WindowPid = null;
    });
    final capturer = _Capturer([
      screen,
      _Source('${0x3a00007}', 'Hollow', SourceType.Window),
      _Source('${0x4c00003}', 'Text editor', SourceType.Window),
    ]);
    await _open(tester, _Sources(capturer));
    await tester.tap(find.text('Windows'));
    await tester.pump();
    expect(find.text('Text editor'), findsOneWidget);
    expect(find.text('Hollow'), findsNothing);

    capturer.added.add(_Source('${0x3a00010}', 'Hollow call', SourceType.Window));
    capturer.added.add(_Source('${0x5200004}', 'Browser', SourceType.Window));
    await tester.pump();
    expect(find.text('Hollow call'), findsNothing);
    expect(find.text('Browser'), findsOneWidget);
    expect(asked, isNot(contains(0)), reason: 'a screen is never looked up');
    await _close(tester);
  }, variant: TargetPlatformVariant.only(TargetPlatform.linux));

  testWidgets('the Linux window lookup is never used on Windows',
      (tester) async {
    DesktopCaptureSupport.debugOwnPid = 4242;
    DesktopCaptureSupport.debugX11WindowPid = (_) => 4242;
    addTearDown(() {
      DesktopCaptureSupport.debugOwnPid = null;
      DesktopCaptureSupport.debugX11WindowPid = null;
    });
    final capturer = _Capturer([screen, window]);
    await _open(tester, _Sources(capturer));
    await tester.tap(find.text('Windows'));
    await tester.pump();
    expect(find.text('Notes'), findsOneWidget);
    await _close(tester);
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets('a macOS permission denial says how to allow it', (tester) async {
    await _open(tester, _Sources(_Capturer(const []), permitted: false));
    expect(find.text('No screens found'), findsNothing);
    expect(find.text("Hollow isn't allowed to see your screen"), findsOneWidget);
    expect(find.textContaining('Screen Recording'), findsOneWidget);
    expect(find.text('Open System Settings'), findsOneWidget);
    await _close(tester);
  }, variant: TargetPlatformVariant.only(TargetPlatform.macOS));

  testWidgets('a slow refresh is never stacked with the next one',
      (tester) async {
    final capturer = _Capturer([screen, window])..updateGate = Completer();
    await _open(tester, _Sources(capturer));
    await tester.pump(const Duration(seconds: 3));
    expect(capturer.updates, 1);
    await tester.pump(const Duration(seconds: 12));
    expect(capturer.updates, 1,
        reason: 'refreshes queued behind a slow one freeze the platform thread');

    capturer.updateGate!.complete(true);
    capturer.updateGate = null;
    await tester.pump();
    await tester.pump(const Duration(seconds: 3));
    expect(capturer.updates, 2, reason: 'the refresh stopped for good');
    await _close(tester);
  });

  testWidgets('a failed listing is not "No screens found" and can retry',
      (tester) async {
    await _open(tester, _Sources(_Capturer(const [], fail: true)));
    expect(find.text('No screens found'), findsNothing);
    expect(find.text("Hollow couldn't list your screens and windows"),
        findsOneWidget);
    expect(find.widgetWithText(HollowButton, 'Try again'), findsOneWidget);
    await _close(tester);
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets('the first screen starts picked, so Share works in one click',
      (tester) async {
    await _open(tester, _Sources(_Capturer([screen, window])));
    expect(_share(tester).onPressed, isNotNull);
    expect(find.text('Pick a screen to share.'), findsNothing);
    await _close(tester);
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets('Share with nothing picked is disabled and says why',
      (tester) async {
    await _open(tester, _Sources(_Capturer([window])));
    expect(_share(tester).onPressed, isNull);
    expect(find.text('Pick a screen to share.'), findsOneWidget);
    await tester.tap(find.text('Windows'));
    await tester.pump();
    await tester.tap(find.text('Notes'));
    await tester.pump();
    expect(_share(tester).onPressed, isNotNull);
    await _close(tester);
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets('a screen picked on Screens does not share from the Windows tab',
      (tester) async {
    await _open(tester, _Sources(_Capturer([screen, window])));
    expect(_share(tester).onPressed, isNotNull);
    await tester.tap(find.text('Windows'));
    await tester.pump();
    expect(_share(tester).onPressed, isNull);
    expect(find.text('Pick a window to share.'), findsOneWidget);
    await tester.tap(find.text('Screens'));
    await tester.pump();
    expect(_share(tester).onPressed, isNotNull);
    await _close(tester);
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets('the tabs are chips and keep their weight when picked',
      (tester) async {
    await _open(tester, _Sources(_Capturer([screen, window])));
    final tab = find.widgetWithText(HollowChip, 'Windows');
    expect(tab, findsOneWidget);
    final before = tester.getSize(tab);
    await tester.tap(tab);
    await tester.pump();
    expect(tester.getSize(tab), before);
    await _close(tester);
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets('option rows wrap at a large text size instead of overflowing',
      (tester) async {
    await _open(tester, _Sources(_Capturer([screen])), textScale: 1.5);
    expect(tester.takeException(), isNull);
    await _close(tester);
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets('closing drops the live source listeners', (tester) async {
    final capturer = _Capturer([screen]);
    await _open(tester, _Sources(capturer));
    expect(capturer.added.hasListener, isTrue);
    await _close(tester);
    expect(capturer.added.hasListener, isFalse);
    expect(capturer.removed.hasListener, isFalse);
    expect(capturer.thumbs.hasListener, isFalse);
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  // #172: picking a new source for a live share asks only for the source.
  testWidgets('change mode asks for the source alone and says Switch',
      (tester) async {
    ScreenShareSelection? picked;
    tester.view.physicalSize = const Size(1440, 900);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    late BuildContext host;
    await tester.pumpWidget(MaterialApp(
      theme: HollowThemeData.dark(),
      home: Scaffold(body: Builder(builder: (context) {
        host = context;
        return const SizedBox.expand();
      })),
    ));
    showHollowDialog<ScreenShareSelection>(
      context: host,
      builder: (_) => ScreenShareDialog(
          sources: _Sources(_Capturer([screen, window])), changeSource: true),
    ).then((v) => picked = v);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 300));

    expect(find.text('Change what you share'), findsOneWidget);
    expect(find.text('Share your screen'), findsNothing);
    expect(find.text('Share audio'), findsNothing,
        reason: 'the live share keeps its own audio and quality');
    expect(find.widgetWithText(HollowButton, 'Share'), findsNothing);

    await tester.tap(find.text('Windows'));
    await tester.pump();
    await tester.tap(find.text('Notes'));
    await tester.pump();
    await tester.tap(find.widgetWithText(HollowButton, 'Switch'));
    await tester.pumpAndSettle();
    expect(picked?.sourceId, '1234');
    expect(picked?.windowHwnd, 1234);
  });
}
