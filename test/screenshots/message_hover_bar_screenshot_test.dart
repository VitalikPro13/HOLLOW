import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/chat/emoji_picker.dart';
import 'package:hollow/src/ui/chat/message_action_bar.dart';
import 'package:hollow/src/ui/chat/message_row.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Screenshot sheet for #167: the message hover bar inside the hovered row's
/// top-right corner, on a wide chat (recent reactions, Add reaction, Reply,
/// Edit on our own message, More) and on the side chat beside a call (Add
/// reaction, More). Each pane shows someone else's hovered group start with a
/// wrapping message and our own hovered one-line follow-up, on real message
/// rows.
///
/// Output dir: $HOLLOW_SHOT_DIR, falling back to build/ui_screenshots.
void main() {
  final sep = Platform.pathSeparator;
  final outDir = Platform.environment['HOLLOW_SHOT_DIR'] ??
      '${Directory.current.path}${sep}build${sep}ui_screenshots';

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
      await (FontLoader(family)
            ..addFont(Future.value(ByteData.view(bytes.buffer))))
          .load();
    }
    final lucide = await rootBundle
        .load('packages/lucide_icons_flutter/assets/lucide.ttf');
    await (FontLoader('packages/lucide_icons_flutter/Lucide')
          ..addFont(Future.value(lucide)))
        .load();
    // The test runner draws no bitmap Noto; the Mac's own emoji face stands in.
    final apple = File('/System/Library/Fonts/Apple Color Emoji.ttc');
    if (apple.existsSync()) {
      final bytes = apple.readAsBytesSync();
      await (FontLoader('AppleColorEmoji')
            ..addFont(Future.value(ByteData.view(bytes.buffer))))
          .load();
    }
  });

  final t0 = DateTime(2026, 11, 29, 21, 4);
  final rows = <(String, bool, String)>[
    (kFriendPeerId1, true, 'did the stems export finish?'),
    (kFriendPeerId1, false, 'the pad on track 4 needs a slower attack'),
    (kLocalPeerId, true, 'almost, uploading them to the server now'),
    (kLocalPeerId, false, 'two minutes'),
    (
      kFriendPeerId3,
      true,
      'I listened to the bounce on the train home and the chorus is so much '
          'better now. The kick still fights the bass around the second drop, '
          'could you pull it back a little before we send it out?'
    ),
    (kFriendPeerId3, false, 'sounds good'),
  ];

  Widget chat(String key, double width) => Builder(builder: (context) {
        final hollow = HollowTheme.of(context);
        return Container(
          width: width,
          color: hollow.background,
          child: MessageActionBarScope(
            child: ListView(
              padding: const EdgeInsets.symmetric(vertical: HollowSpacing.sm),
              children: [
                for (final (i, (who, header, text)) in rows.indexed)
                  MessageHoverWrapper(
                    key: ValueKey('$key$i'),
                    isMe: who == kLocalPeerId,
                    messageId: '$key$i',
                    currentText: text,
                    onReply: () {},
                    onEditStart: who == kLocalPeerId ? () {} : null,
                    onReaction: (_) {},
                    child: MessageRow(
                      key: ValueKey('$key-row-$i'),
                      messageId: '$key$i',
                      senderId: who,
                      isMe: who == kLocalPeerId,
                      text: text,
                      timestamp: t0.add(Duration(minutes: i)),
                      editedAt: null,
                      replyToMid: null,
                      reactions: const {},
                      fileAttachment: null,
                      linkPreview: null,
                      showHeader: header,
                    ),
                  ),
              ],
            ),
          ),
        );
      });

  Widget pane(String title, double width, double chatHeight) => Builder(builder: (context) {
        final hollow = HollowTheme.of(context);
        Widget caption(String text) => Padding(
              padding: const EdgeInsets.fromLTRB(HollowSpacing.lg,
                  HollowSpacing.md, HollowSpacing.lg, HollowSpacing.xs),
              child: Text(text,
                  style: HollowTypography.caption
                      .copyWith(color: hollow.textTertiary)),
            );
        return Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            caption('$title, hovering someone else\'s message that starts a '
                'group'),
            SizedBox(height: chatHeight, child: chat('$title-a', width)),
            caption('$title, hovering your own one-line follow-up'),
            SizedBox(height: chatHeight, child: chat('$title-b', width)),
          ],
        );
      });

  for (final (name, title, width, chatHeight) in [
    ('167_wide_after', 'Wide chat', 860.0, 270.0),
    ('167_sidepanel_after', 'Chat beside a call', 320.0, 410.0),
  ]) {
    testWidgets('the hover bar, $title', (tester) async {
      tester.view.physicalSize = Size(width * 2, (chatHeight + 50) * 4);
      tester.view.devicePixelRatio = 2.0;
      addTearDown(tester.view.reset);
      debugSetRecentReactions(['\u{1F525}', '\u{1F44D}', '\u{1F602}']);
      addTearDown(() => debugSetRecentReactions(null));
      const shotKey = Key('shot');

      await tester.pumpWidget(ProviderScope(
        overrides: hollowTestOverrides(extra: [
          profileProvider.overrideWith(_Profiles.new),
        ]),
        child: RepaintBoundary(
          key: shotKey,
          child: MaterialApp(
            debugShowCheckedModeBanner: false,
            theme: HollowThemeData.dark(),
            // As the desktop app hosts the Navigator (DesktopWindowFrame),
            // with the emoji face the bar in the Overlay draws from.
            builder: (context, child) => Material(
              type: MaterialType.transparency,
              child: DefaultTextStyle.merge(
                style:
                    const TextStyle(fontFamilyFallback: ['AppleColorEmoji']),
                child: child!,
              ),
            ),
            home: Builder(
              builder: (context) => Scaffold(
                backgroundColor: HollowTheme.of(context).surface,
                body: Align(
                    alignment: Alignment.topLeft,
                    child: pane(title, width, chatHeight)),
              ),
            ),
          ),
        ),
      ));
      await tester.pumpAndSettle();
      // One pointer per chat: the long group start above, a follow-up below.
      final pointers = <TestPointer>[];
      for (final (device, key, index) in [
        (11, '$title-a', 4),
        (12, '$title-b', 3),
      ]) {
        final pointer = TestPointer(device, PointerDeviceKind.mouse, device);
        pointers.add(pointer);
        final row = tester.getRect(find.byKey(ValueKey('$key-row-$index')));
        final at = Offset(row.left + row.width * 0.4, row.bottom - 6);
        await tester.sendEventToBinding(pointer.addPointer(location: at));
        await tester.sendEventToBinding(pointer.hover(at));
        await tester.pump();
      }
      await tester.pump(const Duration(milliseconds: 300));

      final boundary =
          tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
      final image = await tester.runAsync(() async {
        final img = await boundary.toImage(pixelRatio: 2.0);
        return img.toByteData(format: ui.ImageByteFormat.png);
      });
      Directory(outDir).createSync(recursive: true);
      File('$outDir$sep$name.png')
          .writeAsBytesSync(image!.buffer.asUint8List());
      for (final p in pointers) {
        await tester.sendEventToBinding(p.removePointer());
      }
      await tester.pumpAndSettle(const Duration(seconds: 2));
    });
  }
}

storage_api.UserProfile _profile(String id, String name) =>
    storage_api.UserProfile(
      peerId: id,
      displayName: name,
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
    );

class _Profiles extends ProfileNotifier {
  @override
  Map<String, storage_api.UserProfile> build() => {
        kFriendPeerId1: _profile(kFriendPeerId1, 'Mira'),
        kLocalPeerId: _profile(kLocalPeerId, 'Juno'),
        kFriendPeerId3: _profile(kFriendPeerId3, 'Sam'),
      };
}
