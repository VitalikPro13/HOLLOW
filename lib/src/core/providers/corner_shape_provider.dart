import 'package:flutter/foundation.dart' show debugPrint;
import 'package:flutter/material.dart' show ThemeData;
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/custom_themes_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/theme/corner_shape.dart';
import 'package:hollow/src/theme/hollow_theme.dart';

/// Shared body of the two shape settings (#186). They stay on this device: no
/// theme, theme code, profile or other device ever carries them.
abstract class _ShapeNotifier<T extends Enum> extends Notifier<T> {
  String get settingKey;
  T parse(String? raw);

  @override
  T build() => parse(null);

  /// From [loadCornerShapes].
  Future<void> load() async {
    try {
      state = parse(await storage_api.loadSetting(key: settingKey));
    } catch (e) {
      debugPrint('[HOLLOW] $settingKey.load() failed: $e');
    }
  }

  Future<void> set(T shape) async {
    if (state == shape) return;
    state = shape;
    try {
      await storage_api.saveSetting(key: settingKey, value: shape.name);
    } catch (e) {
      debugPrint('[HOLLOW] $settingKey save failed: $e');
    }
  }
}

final avatarShapeProvider =
    NotifierProvider<AvatarShapeNotifier, AvatarShape>(AvatarShapeNotifier.new);

class AvatarShapeNotifier extends _ShapeNotifier<AvatarShape> {
  @override
  String get settingKey => 'avatar_shape';
  @override
  AvatarShape parse(String? raw) => AvatarShape.fromKey(raw);
}

final pictureShapeProvider =
    NotifierProvider<PictureShapeNotifier, PictureShape>(
        PictureShapeNotifier.new);

class PictureShapeNotifier extends _ShapeNotifier<PictureShape> {
  @override
  String get settingKey => 'picture_shape';
  @override
  PictureShape parse(String? raw) => PictureShape.fromKey(raw);
}

/// Read before the shell opens, or its first avatars show in the shape the
/// person left. `loadLayoutPrefs` runs after that.
Future<void> loadCornerShapes(WidgetRef ref) => Future.wait([
      ref.read(avatarShapeProvider.notifier).load(),
      ref.read(pictureShapeProvider.notifier).load(),
    ]);

/// The theme in use wearing this device's shapes: what the whole app draws.
/// `themeInUseProvider` stays without them, so a theme code, the stream overlay
/// and the theme samples never see the choice.
final appThemeProvider = Provider<ThemeData>((ref) {
  final data = ref.watch(themeInUseProvider.select((theme) => theme.data));
  final avatars = ref.watch(avatarShapeProvider);
  final pictures = ref.watch(pictureShapeProvider);
  if (avatars == AvatarShape.soft && pictures == PictureShape.soft) return data;
  final hollow = data.extension<HollowTheme>()!;
  return data.copyWith(extensions: [
    hollow.copyWith(avatarShape: avatars, pictureShape: pictures),
  ]);
});
