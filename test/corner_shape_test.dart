/// The shape settings (#186): what each choice draws, how it is kept, and that
/// nothing but this device's own theme ever carries it.
library;

import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/accent_color_provider.dart';
import 'package:hollow/src/core/providers/corner_shape_provider.dart';
import 'package:hollow/src/core/providers/custom_themes_provider.dart';
import 'package:hollow/src/core/providers/theme_provider.dart';
import 'package:hollow/src/core/theme_code.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/corner_shape.dart';
import 'package:hollow/src/theme/custom_theme.dart';
import 'package:hollow/src/theme/hollow_theme.dart';

import 'helpers/custom_themes.dart';

class _Api implements RustLibApi {
  final settings = <String, String>{};
  bool failing = false;

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      failing ? throw 'locked' : settings[key];

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    if (failing) throw 'disk full';
    settings[key] = value;
  }

  /// Anything else would be the choice leaving through another door.
  @override
  dynamic noSuchMethod(Invocation invocation) =>
      throw StateError('unexpected call ${invocation.memberName}');
}

void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api.settings.clear();
    api.failing = false;
  });

  HollowTheme wearing(AvatarShape avatars,
          [PictureShape pictures = PictureShape.soft]) =>
      HollowTheme.dark().copyWith(avatarShape: avatars, pictureShape: pictures);

  group('avatars', () {
    test('Square has no corner, whatever the surface draws on Soft', () {
      final t = wearing(AvatarShape.square);
      expect(t.avatarRadius(20), 0);
      expect(t.avatarRadius(72, soft: 16), 0);
      expect(t.avatarRadius(72, ring: 4), 0);
    });

    test('Soft is what each surface drew before', () {
      final t = wearing(AvatarShape.soft);
      expect(t.avatarRadius(20), 8);
      expect(t.avatarRadius(96), 8);
      expect(t.avatarRadius(48, soft: 12), 12);
      expect(t.avatarRadius(72, ring: 4), 12);
      expect(t.avatarRadius(44, soft: 12, ring: 2), 12);
    });

    test('Rounder is a third of the size and never less than Soft', () {
      final t = wearing(AvatarShape.rounder);
      expect(t.avatarRadius(20), 8);
      expect(t.avatarRadius(50), closeTo(17, 0.001));
      expect(t.avatarRadius(50, ring: 4), closeTo(21, 0.001));
      expect(t.avatarRadius(30, soft: 16), 16);
    });

    test('Circle is half the size, and its ring runs around it', () {
      final t = wearing(AvatarShape.circle);
      expect(t.avatarRadius(20), 10);
      expect(t.avatarRadius(72, soft: 12), 36);
      expect(t.avatarRadius(72, ring: 4), 40);
    });

    test('a dot on the corner stays where it is on Square and Soft', () {
      for (final shape in [AvatarShape.square, AvatarShape.soft]) {
        for (final size in [18.0, 32.0, 96.0]) {
          expect(wearing(shape).avatarDotInset(size), 0);
        }
      }
    });

    test('a dot touches the avatar at every shape and size', () {
      for (final shape in AvatarShape.values) {
        final t = wearing(shape);
        for (var size = 18.0; size <= 128; size++) {
          // As PresenceAvatar draws it: a dot with a 2 px ring, 2 px out.
          final dot = size >= 44 ? 10.0 : (size >= 36 ? 8.0 : 7.0);
          final centre = (dot + 4) / 2 - 2 + t.avatarDotInset(size);
          final r = t.avatarRadius(size);
          // Along the diagonal, how far the edge is from the box's corner.
          final edge = r * (1 - 0.70710678);
          expect(edge - centre, lessThan(dot / 2 * 0.7072),
              reason: '$shape at $size: the dot hangs in the air');
          expect(centre + dot / 2 + 2, lessThan(size / 2 + 4),
              reason: '$shape at $size: the dot covers the face');
        }
      }
    });

    test('a stand-in disc is a disc on Soft and Circle, a shape otherwise', () {
      BoxDecoration disc(AvatarShape s) =>
          wearing(s).avatarDisc(40, Colors.red);
      expect(disc(AvatarShape.soft).shape, BoxShape.circle);
      expect(disc(AvatarShape.circle).shape, BoxShape.circle);
      expect(disc(AvatarShape.square).borderRadius, BorderRadius.circular(0));
      expect(disc(AvatarShape.rounder).shape, BoxShape.rectangle);
      expect(
          (disc(AvatarShape.rounder).borderRadius! as BorderRadius).topLeft.x,
          closeTo(13.6, 0.001));
    });
  });

  group('pictures and cards', () {
    HollowTheme t(PictureShape p) => wearing(AvatarShape.soft, p);

    test('Square, Soft and Rounder', () {
      expect(t(PictureShape.square).pictureRadius(12), 0);
      expect(t(PictureShape.soft).pictureRadius(8), 8);
      expect(t(PictureShape.soft).pictureRadius(12, shortest: 10), 12);
      expect(t(PictureShape.rounder).pictureRadius(8), 16);
      expect(t(PictureShape.rounder).pictureRadius(12, shortest: 200), 16);
    });

    test('a small thumbnail takes a quarter of its side, never under Soft', () {
      final r = t(PictureShape.rounder);
      expect(r.pictureRadius(8, shortest: 48), 12);
      expect(r.pictureRadius(8, shortest: 24), 8);
      expect(r.pictureRadius(8, shortest: 0), 8);
    });

    test('a corner inside another keeps the smaller stop', () {
      expect(t(PictureShape.square).pictureInnerRadius(8), 0);
      expect(t(PictureShape.soft).pictureInnerRadius(8), 8);
      expect(t(PictureShape.rounder).pictureInnerRadius(8), 8);
    });
  });

  test('the two choices never touch each other', () {
    final t = wearing(AvatarShape.circle, PictureShape.square);
    expect(t.avatarRadius(40), 20);
    expect(t.pictureRadius(8), 0);
    expect(wearing(AvatarShape.square).pictureRadius(8), 8);
  });

  test('a theme change on its way already wears the new shape', () {
    final from = wearing(AvatarShape.soft);
    final to = wearing(AvatarShape.circle, PictureShape.rounder);
    expect(from.lerp(to, 0).avatarShape, AvatarShape.soft);
    expect(from.lerp(to, 0.01).avatarShape, AvatarShape.circle);
    expect(from.lerp(to, 0.01).pictureShape, PictureShape.rounder);
  });

  group('the setting', () {
    ProviderContainer launch() {
      final c = ProviderContainer(overrides: [
        customThemesProvider.overrideWith(FakeCustomThemes.new),
        themeModeProvider.overrideWith(FakeThemeMode.new),
        accentHueProvider.overrideWith(FakeAccentHue.new),
      ]);
      addTearDown(c.dispose);
      return c;
    }

    Future<void> load(ProviderContainer c) async {
      await c.read(avatarShapeProvider.notifier).load();
      await c.read(pictureShapeProvider.notifier).load();
    }

    test('starts Soft and comes back as it was left', () async {
      final c = launch();
      await load(c);
      expect(c.read(avatarShapeProvider), AvatarShape.soft);
      expect(c.read(pictureShapeProvider), PictureShape.soft);

      await c.read(avatarShapeProvider.notifier).set(AvatarShape.circle);
      await c.read(pictureShapeProvider.notifier).set(PictureShape.square);
      expect(api.settings,
          {'avatar_shape': 'circle', 'picture_shape': 'square'});

      final next = launch();
      await load(next);
      expect(next.read(avatarShapeProvider), AvatarShape.circle);
      expect(next.read(pictureShapeProvider), PictureShape.square);
    });

    test('every choice survives a restart', () async {
      for (final shape in AvatarShape.values) {
        api.settings['avatar_shape'] = shape.name;
        final c = launch();
        await load(c);
        expect(c.read(avatarShapeProvider), shape);
      }
      for (final shape in PictureShape.values) {
        api.settings['picture_shape'] = shape.name;
        final c = launch();
        await load(c);
        expect(c.read(pictureShapeProvider), shape);
      }
    });

    test('an unknown value reads as Soft', () async {
      api.settings
        ..['avatar_shape'] = 'hexagon'
        // A choice avatars have and pictures do not.
        ..['picture_shape'] = 'circle';
      final c = launch();
      await load(c);
      expect(c.read(avatarShapeProvider), AvatarShape.soft);
      expect(c.read(pictureShapeProvider), PictureShape.soft);
    });

    test('a store that fails neither throws nor loses the choice', () async {
      api.failing = true;
      final c = launch();
      await load(c);
      await c.read(avatarShapeProvider.notifier).set(AvatarShape.square);
      expect(c.read(avatarShapeProvider), AvatarShape.square);
    });

    test('the app draws the theme that wears it', () {
      final app = File('lib/src/ui/app.dart').readAsStringSync();
      expect(app, contains('ref.watch(appThemeProvider)'));
    });

    test('Soft hands the app the very theme it had', () {
      final c = launch();
      expect(c.read(appThemeProvider),
          same(c.read(themeInUseProvider).data));
    });

    test('only the app theme wears the choice', () async {
      final c = launch();
      final before = c.read(themeInUseProvider);
      final media = c.read(mediaThemeProvider);
      final line = themeShareLine('Mine', ThemePicks.drawnBy(before.hollow));
      await c.read(avatarShapeProvider.notifier).set(AvatarShape.circle);
      await c.read(pictureShapeProvider.notifier).set(PictureShape.rounder);

      final app = c.read(appThemeProvider).extension<HollowTheme>()!;
      expect(app.avatarShape, AvatarShape.circle);
      expect(app.pictureShape, PictureShape.rounder);
      expect(app.background, before.hollow.background);
      expect(app.accentText, before.hollow.accentText);

      expect(c.read(themeInUseProvider), same(before));
      // The stream overlay publishes whenever this one changes.
      expect(c.read(mediaThemeProvider), same(media));
      expect(themeShareLine('Mine', ThemePicks.drawnBy(app)), line);
      expect(api.settings.keys, {'avatar_shape', 'picture_shape'});
    });

    test('a wallpaper keeps the shapes', () {
      final t = wearing(AvatarShape.circle, PictureShape.square)
          .overWallpaper(0.8);
      expect(t.avatarShape, AvatarShape.circle);
      expect(t.pictureShape, PictureShape.square);
    });
  });
}
