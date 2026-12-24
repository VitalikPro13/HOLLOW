/// Where a chosen shape meets a click, and a picture narrower than it is tall.
library;

import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/theme/corner_shape.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/pinned_messages.dart';
import 'package:hollow/src/ui/components/hollow_focus_ring.dart';
import 'package:hollow/src/ui/components/server_icon_image.dart';

import '../helpers/corner_scene.dart';
import '../helpers/test_app.dart';

ThemeData theme(AvatarShape a, PictureShape p) {
  final base = HollowThemeData.dark();
  return base.copyWith(extensions: [
    base.extension<HollowTheme>()!.copyWith(avatarShape: a, pictureShape: p),
  ]);
}

void main() {
  late CornerScene scene;
  setUpAll(() async => scene = await CornerScene.create());
  tearDownAll(() => scene.dispose());

  for (final shape in AvatarShape.values) {
    testWidgets('strip tile, ${shape.name}: where the pointer says click, a '
        'click lands', (tester) async {
      await scene.pump(tester, 'server strip', theme(shape, PictureShape.soft));
      final icon = find
          .byWidgetPredicate((w) => w is ServerIconImage && w.serverId == 's1')
          .first;
      final ring = find
          .ancestor(of: icon, matching: find.byType(HollowFocusRing))
          .first;
      final tap = tester.renderObject(find
          .descendant(of: ring, matching: find.byType(RawGestureDetector))
          .first);
      final box = tester.getRect(ring);
      var hovers = 0, dead = 0;
      for (var x = 0.5; x < box.width; x++) {
        for (var y = 0.5; y < box.height; y++) {
          final path = tester
              .hitTestOnBinding(box.topLeft + Offset(x, y))
              .path
              .map((e) => e.target);
          if (!path.any((t) =>
              t is RenderMouseRegion && t.cursor == SystemMouseCursors.click)) {
            continue;
          }
          hovers++;
          if (!path.contains(tap)) dead++;
        }
      }
      expect(dead / hovers, 0);
    });
  }

  testWidgets('a pinned phone screenshot on Rounder keeps to a quarter of its '
      'shorter side', (tester) async {
    final rec = ui.PictureRecorder();
    Canvas(rec).drawRect(const Rect.fromLTWH(0, 0, 90, 195),
        Paint()..color = const Color(0xFF00FF00));
    final png = await tester.runAsync(() async {
      final img = await rec.endRecording().toImage(90, 195);
      return (await img.toByteData(format: ui.ImageByteFormat.png))!
          .buffer
          .asUint8List();
    });
    AtRest.debugReadImage = (_) async => png!;
    File(scene.path('tall.png')).writeAsBytesSync(png!);
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(),
      child: MaterialApp(
        theme: theme(AvatarShape.soft, PictureShape.rounder),
        home: Scaffold(
          body: SizedBox(
            width: 320,
            child: PinnedMessageRow(
              serverId: 's',
              preview: 'Photo',
              onTap: () {},
              message: ChannelChatMessage(
                messageId: 'm',
                senderId: 'p',
                text: '',
                isMe: false,
                timestamp: DateTime(2026),
                fileAttachment: FileAttachment(
                  fileId: 'tall',
                  fileName: 'tall.png',
                  fileExt: 'png',
                  mimeType: 'image/png',
                  sizeBytes: 1,
                  isImage: true,
                  width: 90,
                  height: 195,
                  totalChunks: 1,
                  chunksReceived: 1,
                  isComplete: true,
                  diskPath: scene.path('tall.png'),
                ),
              ),
            ),
          ),
        ),
      ),
    ));
    await tester.pump();
    await tester
        .runAsync(() => Future<void>.delayed(const Duration(milliseconds: 80)));
    await tester.pump(const Duration(milliseconds: 100));
    final clip = find.descendant(
        of: find.byType(PinnedMessageRow), matching: find.byType(ClipRRect));
    final size = tester.getSize(clip.first);
    final r = (tester.widget<ClipRRect>(clip.first).borderRadius as BorderRadius)
        .topLeft
        .x;
    expect(size.width, greaterThan(10), reason: 'the picture did not decode');
    expect(r, closeTo(size.shortestSide / 4, 0.1));
  });
}
