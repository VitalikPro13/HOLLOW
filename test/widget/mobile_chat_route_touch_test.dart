// The phone chat page's touch behaviour: a tap on the conversation puts the
// keyboard away, the expression picker is a tall sheet, a DM can be searched,
// and the composer's bar runs down to the screen's bottom edge.
import 'dart:async';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/background_provider.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/custom_theme.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/expression_picker.dart';
import 'package:hollow/src/ui/components/hollow_sheet.dart';
import 'package:hollow/src/ui/components/wallpaper_backdrop.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Every FFI call stays pending, so the page sits in its loading states and
/// nothing fails or retries on a timer.
class _PendingApi implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

Future<void> _openDm(
  WidgetTester tester, {
  ThemeData? theme,
  List<Override> extra = const [],
}) async {
  tester.view.physicalSize = const Size(400, 800);
  tester.view.devicePixelRatio = 1.0;
  tester.view.padding = const FakeViewPadding(top: 40, bottom: 34);
  addTearDown(tester.view.reset);
  final nav = GlobalKey<NavigatorState>();
  await tester.pumpWidget(ProviderScope(
    overrides: hollowTestOverrides(extra: extra),
    child: MaterialApp(
      navigatorKey: nav,
      theme: theme ?? HollowThemeData.dark(),
      home: const Scaffold(body: Text('home')),
    ),
  ));
  unawaited(nav.currentState!.push(hollowMobileRoute<void>(
    settings: const RouteSettings(name: MobileChatRoute.routeName),
    builder: (_) => const MobileChatRoute(peerId: kFriendPeerId1),
  )));
  await _settle(tester);
  expect(find.byType(MobileChatRoute), findsOneWidget);
}

Future<void> _settle(WidgetTester tester) async {
  await tester.pump();
  await tester.pump(const Duration(milliseconds: 400));
  await tester.pump(const Duration(milliseconds: 400));
}

/// Runs out the page's open-time timers (the missing-files request).
Future<void> _drain(WidgetTester tester) =>
    tester.pump(const Duration(seconds: 2));

EditableText _composer(WidgetTester tester) =>
    tester.widget<EditableText>(find.descendant(
      of: find.byType(MobileChatRoute),
      matching: find.byType(EditableText),
    ).last);

void main() {
  setUpAll(() {
    RustLib.initMock(api: _PendingApi());
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });

  testWidgets('a tap on the conversation puts the keyboard away',
      (tester) async {
    await _openDm(tester);
    await tester.tap(find.byType(EditableText).last);
    await tester.pump();
    expect(_composer(tester).focusNode.hasFocus, isTrue);

    // The middle of the message area, away from the header and composer.
    await tester.tapAt(const Offset(200, 300));
    await tester.pump();
    expect(_composer(tester).focusNode.hasFocus, isFalse);
    await _drain(tester);
  });

  testWidgets('the expression picker opens as a tall sheet', (tester) async {
    await _openDm(tester);
    await tester.tap(find.bySemanticsLabel('Emoji, GIFs and stickers'));
    await _settle(tester);
    final panel = find.byType(ExpressionPanel);
    expect(panel, findsOneWidget);
    // Well past the keyboard-sized panel it replaced.
    expect(tester.getSize(panel).height, greaterThan(800 * 0.6));
    expect(tester.getTopLeft(panel).dy,
        greaterThanOrEqualTo(800 * (1 - kSheetTallHeightFactor)));
    await _drain(tester);
  });

  testWidgets('a DM has message search', (tester) async {
    await _openDm(tester);
    await tester.tap(find.bySemanticsLabel('Search messages'));
    await _settle(tester);
    expect(find.textContaining('Search in'), findsOneWidget);
    await _drain(tester);
  });

  testWidgets('the composer bar runs to the bottom edge', (tester) async {
    await _openDm(tester);
    final hollow = HollowTheme.of(tester.element(find.byType(MobileChatRoute)));
    // Something in the composer's colour fills the home indicator strip.
    final strip = find.byWidgetPredicate((w) =>
        w is ColoredBox && w.color == hollow.surface);
    final covers = strip.evaluate().any((e) {
      final box = e.renderObject as RenderBox;
      final top = box.localToGlobal(Offset.zero).dy;
      return top <= 800 - 34 && top + box.size.height >= 800;
    });
    expect(covers, isTrue);
    await _drain(tester);
  });

  group('the strip under the status bar', () {
    final sand = kBuiltInThemes.firstWhere((t) => t.key == 'sand').picks;

    /// The screen's colours at the strip, the header and the bottom edge.
    Future<(Color, Color, Color)> look(WidgetTester tester) async {
      final view = tester.renderObject(find.byType(MaterialApp)) as RenderBox;
      RenderObject boundary = view;
      while (boundary.parent != null) {
        boundary = boundary.parent!;
      }
      final image = (await tester.runAsync(() =>
          (boundary.debugLayer! as OffsetLayer).toImage(Offset.zero & view.size)))!;
      final bytes = (await tester.runAsync(() => image.toByteData()))!;
      Color at(int x, int y) {
        final o = (y * image.width + x) * 4;
        return Color.fromARGB(bytes.getUint8(o + 3), bytes.getUint8(o),
            bytes.getUint8(o + 1), bytes.getUint8(o + 2));
      }

      final colours = (at(200, 12), at(200, 44), at(3, 797));
      image.dispose();
      return colours;
    }

    Future<void> openPreview(WidgetTester tester, ThemeData theme,
        List<Override> extra) async {
      tester.view.physicalSize = const Size(400, 800);
      tester.view.devicePixelRatio = 1.0;
      tester.view.padding = const FakeViewPadding(top: 40, bottom: 34);
      addTearDown(tester.view.reset);
      await tester.pumpWidget(ProviderScope(
        overrides: hollowTestOverrides(extra: extra),
        child: MaterialApp(
          theme: theme,
          home: const MobileChannelPagePreview(
              serverId: 's1', channelId: 'c1', channelName: 'general'),
        ),
      ));
      await _settle(tester);
    }

    for (final (page, open) in [
      (
        'the page',
        (WidgetTester t, ThemeData theme, List<Override> extra) =>
            _openDm(t, theme: theme, extra: extra)
      ),
      ('its preview behind a swipe', openPreview),
    ]) {
      for (final (name, theme) in [
        ('Dark', HollowThemeData.dark()),
        ('Light', HollowThemeData.light()),
        (
          'Sand',
          HollowThemeData.of(deriveTheme(sand).theme, Brightness.light)
        ),
      ]) {
        testWidgets('wears the header\'s colour, $page in $name',
            (tester) async {
          await open(tester, theme, const []);
          final hollow = theme.extension<HollowTheme>()!;
          final (strip, header, bottom) = await look(tester);
          expect(header, hollow.surface);
          expect(strip, hollow.surface);
          expect(bottom, hollow.surface, reason: 'the composer, as before');
          await _drain(tester);
        });
      }

      testWidgets('shows the wallpaper under its dim, $page', (tester) async {
        final picture =
            (await tester.runAsync(() => _solid(const Color(0xFF40C080))))!;
        final theme =
            HollowThemeData.of(deriveTheme(sand).theme, Brightness.light);
        await open(tester, theme,
            [backgroundProvider.overrideWith(() => _Wallpaper(picture))]);
        await tester.runAsync(() => precacheImage(MemoryImage(picture),
            tester.element(find.byKey(WallpaperBackdrop.dimKey).last)));
        await _settle(tester);
        final dim = tester
            .widget<ColoredBox>(find.byKey(WallpaperBackdrop.dimKey).last)
            .color;
        final (strip, header, _) = await look(tester);
        final canvas = Color.alphaBlend(dim, const Color(0xFF40C080));
        for (final (a, b) in [
          (strip.r, canvas.r),
          (strip.g, canvas.g),
          (strip.b, canvas.b),
        ]) {
          expect(a, closeTo(b, 2 / 255));
        }
        expect(header, isNot(strip));
        await _drain(tester);
      });
    }
  });
}

/// A one-colour picture as PNG bytes.
Future<Uint8List> _solid(Color colour) async {
  final recorder = ui.PictureRecorder();
  Canvas(recorder)
      .drawRect(const Rect.fromLTWH(0, 0, 8, 8), Paint()..color = colour);
  final image = await recorder.endRecording().toImage(8, 8);
  final bytes = await image.toByteData(format: ui.ImageByteFormat.png);
  image.dispose();
  return bytes!.buffer.asUint8List();
}

class _Wallpaper extends BackgroundNotifier {
  _Wallpaper(this.picture);
  final Uint8List picture;

  @override
  BackgroundState build() =>
      BackgroundState(imageBytes: picture, panelOpacity: 0.7);
}
