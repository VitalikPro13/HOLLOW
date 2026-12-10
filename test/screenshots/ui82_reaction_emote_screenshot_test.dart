import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/emote_provider.dart';
import 'package:hollow/src/core/providers/layout_provider.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/message_row.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// #82: a message with an inline custom emote and reactions (custom emote,
/// emoji), cozy and compact, desktop and phone width, dark and light.
/// Output: HOLLOW_SHOT_DIR, else build/ui_screenshots/ui82.
class _Display extends MessageDisplayNotifier {
  final MessageDisplay value;
  _Display(this.value);
  @override
  MessageDisplay build() => value;
}

const _pog = 'abababababababababababababababababababababababababababababababab';
const _wave = 'cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final sep = Platform.pathSeparator;
  final outDir = Platform.environment['HOLLOW_SHOT_DIR'] ??
      '${Directory.current.path}${sep}build${sep}ui_screenshots${sep}ui82';
  final logo = File('assets/hollow_logo_rounded.png').readAsBytesSync();
  final kofi = File('assets/kofi_symbol.webp').readAsBytesSync();

  setUpAll(() async {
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
      await (FontLoader(family)..addFont(Future.value(ByteData.view(bytes.buffer)))).load();
    }
    // The test runner draws no bitmap Noto; the Mac's own emoji face stands in.
    final apple = File('/System/Library/Fonts/Apple Color Emoji.ttc');
    if (apple.existsSync()) {
      final bytes = apple.readAsBytesSync();
      await (FontLoader('AppleColorEmoji')..addFont(Future.value(ByteData.view(bytes.buffer)))).load();
    }
  });

  Future<void> shoot(WidgetTester tester, String name,
      {required double width, bool light = false, MessageDisplay display = MessageDisplay.cozy}) async {
    // A phone grows each reaction's tap area; the desktop does not.
    debugDefaultTargetPlatformOverride = width < 600 ? TargetPlatform.android : TargetPlatform.windows;
    tester.view.physicalSize = Size(width, 200);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        messageDisplayProvider.overrideWith(() => _Display(display)),
        emoteBytesProvider.overrideWith((ref, hash) async => hash == _pog ? logo : kofi),
      ]),
      child: RepaintBoundary(
        key: shotKey,
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
          home: Builder(
            builder: (context) => Scaffold(
              backgroundColor: HollowTheme.of(context).background,
              body: DefaultTextStyle.merge(
                style: const TextStyle(fontFamilyFallback: ['AppleColorEmoji']),
                child: Padding(
                  padding: const EdgeInsets.only(top: 8),
                  child: MessageRow(
                    messageId: 'm1',
                    senderId: kFriendPeerId1,
                    isMe: false,
                    text: 'that clutch [e:pog:$_pog] at the end, no way',
                    timestamp: DateTime(2026, 11, 26, 21, 14),
                    editedAt: null,
                    replyToMid: null,
                    reactions: const {
                      '[e:pog:$_pog]': ['a', 'b', kLocalPeerId],
                      '👀': ['g'],
                      '🎉': ['h'],
                      '😂': ['c', 'd'],
                      '[e:wave:$_wave]': ['e'],
                      '🔥': ['f'],
                    },
                    fileAttachment: null,
                    linkPreview: null,
                    showHeader: true,
                    onToggleReaction: (_) {},
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    ));
    for (var i = 0; i < 4; i++) {
      await tester.pump(const Duration(milliseconds: 100));
    }
    // Let the emote bytes decode before the capture.
    await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 300)));
    await tester.pump();
    final boundary = tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    debugDefaultTargetPlatformOverride = null;
    await tester.runAsync(() async {
      final image = await boundary.toImage();
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      if (data == null) return;
      final file = File('$outDir$sep$name.png');
      file.parent.createSync(recursive: true);
      file.writeAsBytesSync(data.buffer.asUint8List());
      debugPrint('[screenshot] wrote ${file.path}');
    });
  }

  testWidgets('desktop, dark, cozy', (t) => shoot(t, 'desktop_dark_cozy', width: 900));
  testWidgets('desktop, light, compact',
      (t) => shoot(t, 'desktop_light_compact', width: 900, light: true, display: MessageDisplay.compact));
  testWidgets('phone 375, dark, cozy', (t) => shoot(t, 'phone375_dark_cozy', width: 375));
  testWidgets('phone 320, light, cozy', (t) => shoot(t, 'phone320_light_cozy', width: 320, light: true));
  tearDown(() => debugDefaultTargetPlatformOverride = null);
}
