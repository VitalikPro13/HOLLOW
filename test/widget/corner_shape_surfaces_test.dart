/// Every surface the shape settings (#186) move: Soft draws exactly what was
/// there before the setting, and each other choice moves exactly the corners
/// listed here. Rewrite the Soft fixture only for a deliberate redesign, with
/// `HOLLOW_CORNER_PIN=write flutter test test/widget/corner_shape_surfaces_test.dart`.
library;

import 'dart:convert';
import 'dart:io';

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/theme/corner_shape.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_focus_ring.dart';
import 'package:hollow/src/ui/components/server_icon_image.dart';

import '../helpers/app_fonts.dart';
import '../helpers/corner_scene.dart';

const _fixture = 'test/fixtures/corner_pins.json';

ThemeData _theme(AvatarShape avatars, PictureShape pictures) {
  final base = HollowThemeData.dark();
  return base.copyWith(extensions: [
    base.extension<HollowTheme>()!
        .copyWith(avatarShape: avatars, pictureShape: pictures),
  ]);
}

/// What a surface draws on Square, Rounder and Circle where it differs from
/// Soft, in tree order: `r` a corner (top left, top right, bottom left, bottom
/// right where they differ), `dot in` how far a status dot sits from its
/// avatar's corner. Pictures have no Circle: their third list is what Circle
/// for avatars does to them, nothing. `HOLLOW_CORNER_PIN=print` writes the
/// current lists to build/corner_moved.txt.
const _moved = <String, (List<String>, List<String>, List<String>)>{
  'avatar, picture, 20 px': (
    ['clip 20 r0'],
    [],
    ['clip 20 r10'],
  ),
  'avatar, picture, 36 px': (
    ['clip 36 r0'],
    ['clip 36 r12.2'],
    ['clip 36 r18'],
  ),
  'avatar, initials, 72 px': (
    ['box 72 r0'],
    ['box 72 r24.5'],
    ['box 72 r36'],
  ),
  'avatar, built-in frame, 40 px': (
    ['frame 40 r0', 'clip 40 r0'],
    ['frame 40 r13.6', 'clip 40 r13.6'],
    ['frame 40 r20', 'clip 40 r20'],
  ),
  'server avatar, 32 px': (
    ['box 32 r0', 'clip 32 r0'],
    ['box 32 r10.9', 'clip 32 r10.9'],
    ['box 32 r16', 'clip 32 r16'],
  ),
  'server icon, 44 px': (
    ['clip 44 r0'],
    ['clip 44 r15.0'],
    ['clip 44 r22'],
  ),
  'saved messages, 32 px': (
    ['box 32 r0'],
    ['box 32 r10.9'],
    [],
  ),
  'loading avatar, 36 px': (
    ['box 36 r0'],
    ['box 36 r12.2'],
    ['box 36 r18'],
  ),
  'presence avatar, 20 px': (
    ['clip 20 r0'],
    [],
    ['clip 20 r10', 'dot 7 in 1,1'],
  ),
  'presence avatar, 32 px': (
    ['clip 32 r0'],
    ['clip 32 r10.9', 'dot 7 in 1,1'],
    ['clip 32 r16', 'dot 7 in 2,2'],
  ),
  'presence avatar, 48 px': (
    ['clip 48 r0'],
    ['clip 48 r16.3', 'dot 10 in 2,2'],
    ['clip 48 r24', 'dot 10 in 5,5'],
  ),
  'presence avatar, 72 px': (
    ['clip 72 r0'],
    ['clip 72 r24.5', 'dot 10 in 5,5'],
    ['clip 72 r36', 'dot 10 in 8,8'],
  ),
  'presence avatar, 96 px': (
    ['clip 96 r0'],
    ['clip 96 r32.6', 'dot 10 in 7,7'],
    ['clip 96 r48', 'dot 10 in 12,12'],
  ),
  'call avatar, speaking': (
    ['clip 32 r0', 'box 40 r0'],
    ['clip 32 r10.9', 'box 40 r14.9'],
    ['clip 32 r16', 'box 40 r20'],
  ),
  'phone call avatar, speaking': (
    ['clip 96 r0', 'box 104 r0'],
    ['clip 96 r32.6', 'box 104 r36.6'],
    ['clip 96 r48', 'box 104 r52'],
  ),
  'phone call avatar, wide ring': (
    ['clip 96 r0', 'box 108 r0'],
    ['clip 96 r32.6', 'box 108 r38.6'],
    ['clip 96 r48', 'box 108 r54'],
  ),
  'profile card': (
    ['box 70 r0', 'clip 64 r0'],
    ['box 70 r24.8', 'clip 64 r21.8'],
    ['box 70 r35', 'clip 64 r32'],
  ),
  'DM panel': (
    ['box 80.8 r0', 'clip 72.8 r0'],
    ['box 80.8 r28.8', 'clip 72.8 r24.8', 'dot 12 in 7,7'],
    ['box 80.8 r40.4', 'clip 72.8 r36.4', 'dot 12 in 10,10'],
  ),
  'dock': (
    [
      'box 28 r0', 'focus 40 r0', 'box 40 r0', 'box 40 r0', 'focus 40 r0',
      'box 40 r0', 'box 40 r0', 'box 40 r0', 'box 40 r0', 'focus 40 r0',
      'box 40 r0', 'box 40 r0', 'box 40 r0', 'box 40 r0', 'clip 40 r0',
      'focus 40 r0', 'box 40 r0', 'box 40 r0', 'clip 16 r0', 'clip 16 r0',
      'clip 16 r0', 'clip 16 r0', 'focus 40 r0', 'box 40 r0', 'box 40 r0',
    ],
    [
      'box 28 r9.5', 'focus 40 r13.6', 'box 40 r13.6', 'box 40 r13.6',
      'focus 40 r13.6', 'box 40 r13.6', 'box 40 r13.6', 'box 40 r13.6',
      'box 40 r13.6', 'focus 40 r13.6', 'box 40 r13.6', 'box 40 r13.6',
      'box 40 r13.6', 'box 40 r13.6', 'clip 40 r13.6', 'focus 40 r13.6',
      'box 40 r13.6', 'box 40 r13.6', 'clip 14.7 r5.0', 'clip 14.7 r5.0',
      'clip 14.7 r5.0', 'clip 14.7 r5.0', 'focus 40 r13.6', 'box 40 r13.6',
      'box 40 r13.6',
    ],
    [
      'box 28 r14', 'dot 7 in 2,2', 'focus 40 r20', 'box 40 r20', 'box 40 r20',
      'focus 40 r20', 'box 40 r20', 'box 40 r20', 'box 40 r20', 'box 40 r20',
      'focus 40 r20', 'box 40 r20', 'box 40 r20', 'box 40 r20', 'box 40 r20',
      'clip 40 r20', 'focus 40 r20', 'box 40 r20', 'box 40 r20',
      'clip 13.4 r6.7', 'clip 13.4 r6.7', 'clip 13.4 r6.7', 'clip 13.4 r6.7',
      'focus 40 r20', 'box 40 r20', 'box 40 r20',
    ],
  ),
  'server strip': (
    [
      'focus 48 r0', 'box 48 r0', 'focus 48 r0', 'box 48 r0', 'focus 48 r0',
      'box 48 r0', 'focus 48 r0', 'box 48 r0', 'focus 48 r0', 'box 48 r0',
      'clip 44 r0', 'focus 48 r0', 'box 48 r0', 'clip 20 r0', 'clip 20 r0',
      'clip 20 r0', 'clip 20 r0', 'focus 48 r0', 'box 48 r0', 'focus 48 r0',
      'box 48 r0',
    ],
    [
      'focus 48 r16.3', 'box 48 r16.3', 'focus 48 r16.3', 'box 48 r16.3',
      'focus 48 r16.3', 'box 48 r16.3', 'focus 48 r16.3', 'box 48 r16.3',
      'focus 48 r16.3', 'box 48 r16.3', 'clip 44 r15.0', 'focus 48 r16.3',
      'box 48 r16.3', 'clip 18.4 r6.3', 'clip 18.4 r6.3', 'clip 18.4 r6.3',
      'clip 18.4 r6.3', 'focus 48 r16.3', 'box 48 r16.3', 'focus 48 r16.3',
      'box 48 r16.3',
    ],
    [
      'focus 48 r24', 'box 48 r24', 'focus 48 r24', 'box 48 r24',
      'focus 48 r24', 'box 48 r24', 'focus 48 r24', 'box 48 r24',
      'focus 48 r24', 'box 48 r24', 'clip 44 r22', 'focus 48 r24',
      'box 48 r24', 'clip 16.8 r8.4', 'clip 16.8 r8.4', 'clip 16.8 r8.4',
      'clip 16.8 r8.4', 'focus 48 r24', 'box 48 r24', 'focus 48 r24',
      'box 48 r24',
    ],
  ),
  'friends bar': (
    ['clip 24 r0', 'box 24 r0'],
    ['clip 24 r8.2', 'box 24 r8.2'],
    ['clip 24 r12', 'dot 7 in 1,1', 'box 24 r12', 'dot 7 in 1,1'],
  ),
  'peer card': (
    ['clip 36 r0'],
    ['clip 36 r12.2', 'dot 8 in 3,3'],
    ['clip 36 r18', 'dot 8 in 5,5'],
  ),
  'shop artist': (
    ['clip 40 r0'],
    ['clip 40 r13.6'],
    ['clip 40 r20'],
  ),
  'picture': (
    ['focus r0', 'clip r0'],
    ['focus r16', 'clip r16'],
    [],
  ),
  'picture, wide and low': (
    ['focus r0', 'clip r0'],
    ['focus r10', 'clip r10'],
    [],
  ),
  'picture, size unknown': (
    ['focus 96 r0', 'clip 96 r0'],
    [],
    [],
  ),
  'picture, not here': (
    ['focus r0', 'box r0', 'box r0'],
    ['focus r16', 'box r16', 'box r16'],
    [],
  ),
  'picture, expired': (
    ['box r0'],
    ['box r16'],
    [],
  ),
  'file': (
    ['box r0'],
    ['box r16'],
    [],
  ),
  'video': (
    ['clip r0', 'focus r0'],
    ['clip r16', 'focus r16'],
    [],
  ),
  'voice': (
    ['box r0'],
    ['box r16'],
    [],
  ),
  'sticker pack': (
    ['box r0'],
    ['box r16'],
    [],
  ),
  'album of 2': (
    ['focus 159 r0', 'clip 159 r0', 'focus 159 r0', 'clip 159 r0'],
    [
      'focus 159 r16/8/16/8', 'clip 159 r16/8/16/8', 'focus 159 r8/16/8/16',
      'clip 159 r8/16/8/16',
    ],
    [],
  ),
  'album of 3': (
    ['focus r0', 'clip r0', 'focus r0', 'clip r0', 'focus r0', 'clip r0'],
    [
      'focus r16/8/16/8', 'clip r16/8/16/8', 'focus r8/16/8/8',
      'clip r8/16/8/8', 'focus r8/8/8/16', 'clip r8/8/8/16',
    ],
    [],
  ),
  'album of 4': (
    [
      'focus r0', 'clip r0', 'focus r0', 'clip r0', 'focus r0', 'clip r0',
      'focus r0', 'clip r0',
    ],
    [
      'focus r16/8/8/8', 'clip r16/8/8/8', 'focus r8/16/8/8', 'clip r8/16/8/8',
      'focus r8/8/16/8', 'clip r8/8/16/8', 'focus r8/8/8/16', 'clip r8/8/8/16',
    ],
    [],
  ),
  'album of 5': (
    [
      'focus r0', 'clip r0', 'focus r0', 'clip r0', 'focus 105.3 r0',
      'clip 105.3 r0', 'focus 105.3 r0', 'clip 105.3 r0', 'focus 105.3 r0',
      'clip 105.3 r0',
    ],
    [
      'focus r16/8/8/8', 'clip r16/8/8/8', 'focus r8/16/8/8', 'clip r8/16/8/8',
      'focus 105.3 r8/8/16/8', 'clip 105.3 r8/8/16/8', 'focus 105.3 r8/8/8/16',
      'clip 105.3 r8/8/8/16',
    ],
    [],
  ),
  'album of 6': (
    [
      'focus 105.3 r0', 'clip 105.3 r0', 'focus 105.3 r0', 'clip 105.3 r0',
      'focus 105.3 r0', 'clip 105.3 r0', 'focus 105.3 r0', 'clip 105.3 r0',
      'focus 105.3 r0', 'clip 105.3 r0', 'focus 105.3 r0', 'clip 105.3 r0',
    ],
    [
      'focus 105.3 r16/8/8/8', 'clip 105.3 r16/8/8/8', 'focus 105.3 r8/16/8/8',
      'clip 105.3 r8/16/8/8', 'focus 105.3 r8/8/16/8', 'clip 105.3 r8/8/16/8',
      'focus 105.3 r8/8/8/16', 'clip 105.3 r8/8/8/16',
    ],
    [],
  ),
  'album of 9': (
    [
      'focus 105.3 r0', 'clip 105.3 r0', 'focus 105.3 r0', 'clip 105.3 r0',
      'focus 105.3 r0', 'clip 105.3 r0', 'focus 105.3 r0', 'clip 105.3 r0',
      'focus 105.3 r0', 'clip 105.3 r0', 'focus 105.3 r0', 'clip 105.3 r0',
      'clip 105.3 r0',
    ],
    [
      'focus 105.3 r16/8/8/8', 'clip 105.3 r16/8/8/8', 'focus 105.3 r8/16/8/8',
      'clip 105.3 r8/16/8/8', 'focus 105.3 r8/8/16/8', 'clip 105.3 r8/8/16/8',
      'focus 105.3 r8/8/8/16', 'clip 105.3 r8/8/8/16', 'clip 105.3 r8/8/8/16',
    ],
    [],
  ),
  'album with a video': (
    ['clip 159 r0', 'focus 159 r0', 'focus 159 r0', 'clip 159 r0'],
    [
      'clip 159 r16/8/16/8', 'focus 159 r16/8/16/8', 'focus 159 r8/16/8/16',
      'clip 159 r8/16/8/16',
    ],
    [],
  ),
  'link card': (
    ['focus r0', 'box r0', 'clip r0', 'clip 80 r0'],
    ['focus r16', 'box r16', 'clip r16'],
    [],
  ),
  'link card, post': (
    ['focus r0', 'box r0', 'clip r0', 'clip r0'],
    ['focus r16', 'box r16', 'clip r16'],
    [],
  ),
  'Hollow link card': (
    ['focus r0', 'box r0', 'clip r0'],
    ['focus r16', 'box r16', 'clip r16'],
    [],
  ),
  'staged link card': (
    ['box 48 r0'],
    ['box 48 r12'],
    [],
  ),
  'staged files, 1': (
    ['clip 48 r0'],
    ['clip 48 r12'],
    [],
  ),
  'staged files, 2': (
    ['clip 64 r0', 'box 64 r0'],
    ['clip 64 r16', 'box 64 r16'],
    [],
  ),
  'GIF': (
    ['clip r0'],
    ['clip r16'],
    [],
  ),
};

void main() {
  late CornerScene scene;
  setUpAll(() async {
    await loadAppFonts();
    scene = await CornerScene.create();
  });
  tearDownAll(() => scene.dispose());

  final printMode = Platform.environment['HOLLOW_CORNER_PIN'];

  testWidgets('Soft draws what was there before the setting', (tester) async {
    final now = <String, List<String>>{};
    for (final name in scene.surfaces.keys) {
      await scene.pump(
          tester, name, _theme(AvatarShape.soft, PictureShape.soft));
      now[name] = scene.corners(tester);
      expect(now[name], isNotEmpty, reason: '$name drew nothing');
    }
    if (printMode == 'write') {
      File(_fixture).writeAsStringSync(
          '${const JsonEncoder.withIndent('  ').convert(now)}\n');
      return;
    }
    final before =
        jsonDecode(File(_fixture).readAsStringSync()) as Map<String, dynamic>;
    expect(now.keys, before.keys);
    for (final name in now.keys) {
      expect(now[name], before[name], reason: name);
    }
  });

  testWidgets('every other choice moves its own corners and no others',
      (tester) async {
    final soft = jsonDecode(File(_fixture).readAsStringSync()) as Map;
    final seen = StringBuffer();
    for (final name in scene.surfaces.keys) {
      Future<List<String>> moved(AvatarShape a, PictureShape p) async {
        await scene.pump(tester, name, _theme(a, p));
        final now = scene.corners(tester);
        final before = (soft[name] as List).cast<String>();
        expect(now.length, before.length, reason: name);
        return [
          for (var i = 0; i < now.length; i++)
            if (now[i] != before[i]) now[i],
        ];
      }

      final square = await moved(AvatarShape.square, PictureShape.square);
      final rounder = await moved(AvatarShape.rounder, PictureShape.rounder);
      final circle = await moved(AvatarShape.circle, PictureShape.soft);
      if (printMode == 'print') {
        String list(List<String> l) => '[${l.map((s) => "'$s'").join(', ')}]';
        seen.writeln("  '$name': (\n    ${list(square)},\n"
            '    ${list(rounder)},\n    ${list(circle)},\n  ),');
        continue;
      }
      final want = _moved[name] ?? (const [], const [], const []);
      expect(square, want.$1, reason: '$name on Square');
      expect(rounder, want.$2, reason: '$name on Rounder');
      expect(circle, want.$3, reason: '$name on Circle');
    }
    if (printMode == 'print') {
      File('build/corner_moved.txt')
        ..createSync(recursive: true)
        ..writeAsStringSync('$seen');
    }
  });

  testWidgets('a server tile changes shape under the pointer on Soft alone',
      (tester) async {
    for (final (shape, rest, over) in [
      (AvatarShape.soft, 12.0, 16.0),
      (AvatarShape.square, 0.0, 0.0),
      (AvatarShape.rounder, 16.32, 16.32),
      (AvatarShape.circle, 24.0, 24.0),
    ]) {
      await scene.pump(
          tester, 'server strip', _theme(shape, PictureShape.soft));
      final icon = find
          .byWidgetPredicate((w) => w is ServerIconImage && w.serverId == 's1')
          .first;
      double radius() => tester
          .widget<HollowFocusRing>(find
              .ancestor(of: icon, matching: find.byType(HollowFocusRing))
              .first)
          .borderRadius
          .topLeft
          .x;
      expect(radius(), closeTo(rest, 0.001), reason: '$shape at rest');
      final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
      await mouse.addPointer(location: Offset.zero);
      await mouse.moveTo(tester.getCenter(icon));
      await tester.pump(const Duration(milliseconds: 300));
      expect(radius(), closeTo(over, 0.001), reason: '$shape hovered');
      await mouse.removePointer();
      await tester.pump(const Duration(milliseconds: 300));
    }
  });
}
