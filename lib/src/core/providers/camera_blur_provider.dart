import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/camera_blur.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;

const String kCameraBlurKey = 'camera_blur';

/// Whether our camera's background is blurred (#31). Local to this device, off
/// until somebody turns it on. A stored choice that cannot be read is an error
/// here and counts as on: the room shows only when a person said so.
final cameraBlurProvider =
    AsyncNotifierProvider<CameraBlurNotifier, bool>(CameraBlurNotifier.new);

class CameraBlurNotifier extends AsyncNotifier<bool> {
  Future<void> _saved = Future.value();

  /// The last press since the app started. No later read goes against it.
  bool? get pressed => _pressed;
  bool? _pressed;

  @override
  Future<bool> build() async {
    if (_pressed case final on?) return on;
    final saved =
        switch (await storage_api.loadSetting(key: kCameraBlurKey)) {
      null || 'false' => false,
      _ => true,
    };
    return _pressed ?? saved;
  }

  /// In force on a running camera before it is saved. Rethrows on a
  /// persistence failure; call sites show it.
  Future<void> choose(bool on) {
    _pressed = on;
    state = AsyncData(on);
    ref.read(cameraBlurPressProvider.notifier).press(on);
    return _saved = _saved.catchError((_) {}).then((_) =>
        storage_api.saveSetting(key: kCameraBlurKey, value: '$on'));
  }
}

/// A press on a blur switch, each a new object: a press for what is already
/// saved counts too, where a call goes on without blur.
class CameraBlurPress {
  const CameraBlurPress(this.on);
  final bool on;
}

final cameraBlurPressProvider =
    NotifierProvider<CameraBlurPressNotifier, CameraBlurPress?>(
        CameraBlurPressNotifier.new);

class CameraBlurPressNotifier extends Notifier<CameraBlurPress?> {
  @override
  CameraBlurPress? build() => null;

  void press(bool on) => state = CameraBlurPress(on);
}

/// The saved choice, for a capture about to start. Reads again after a failure
/// (a read made before the message store opened), and never throws.
Future<bool> loadCameraBlur(Ref ref) async {
  for (var tries = 0; tries < 2; tries++) {
    if (ref.read(cameraBlurProvider).hasError) {
      ref.invalidate(cameraBlurProvider);
    }
    try {
      return await ref.read(cameraBlurProvider.future);
    } catch (_) {}
  }
  return true;
}

/// Whether this app's native side knows how to blur a camera. A build without
/// the call says so; one that has it refuses a track that is no camera.
final cameraBlurSupportedProvider = FutureProvider<bool>((ref) async {
  try {
    await Helper.cameraBlurStats('');
  } on PlatformException catch (e) {
    return '${e.code} ${e.message}'.contains(kBlurUnavailable);
  } catch (_) {}
  return false;
});

/// What the running camera does, of whichever call, room or preview has one.
final cameraBlurLiveProvider =
    NotifierProvider<CameraBlurLiveNotifier, CameraBlurLive?>(
        CameraBlurLiveNotifier.new);

class CameraBlurLiveNotifier extends Notifier<CameraBlurLive?> {
  Object? _owner;

  @override
  CameraBlurLive? build() => null;

  /// [owner]'s camera. Its end changes nothing once another one took over.
  void show(Object owner, CameraBlurLive? live) {
    if (live == null && !identical(owner, _owner)) return;
    _owner = live == null ? null : owner;
    state = live;
  }
}

/// Whether the person lets the call or room they are in see them without blur;
/// the saved choice stays on.
final cameraBlurWaivedProvider =
    NotifierProvider<CameraBlurWaivedNotifier, bool>(
        CameraBlurWaivedNotifier.new);

class CameraBlurWaivedNotifier extends Notifier<bool> {
  Object? _owner;

  @override
  bool build() => false;

  /// [owner]'s call or room.
  void show(Object owner, bool waived) {
    if (!waived && !identical(owner, _owner)) return;
    _owner = waived ? owner : null;
    state = waived;
  }
}

/// A problem for the shell to tell the person, each a new object.
class CameraBlurNews {
  const CameraBlurNews(this.problem);
  final CameraBlurProblem problem;
}

final cameraBlurNewsProvider =
    NotifierProvider<CameraBlurNewsNotifier, CameraBlurNews?>(
        CameraBlurNewsNotifier.new);

class CameraBlurNewsNotifier extends Notifier<CameraBlurNews?> {
  final _keeping = <List<CameraBlurProblem>>[];

  @override
  CameraBlurNews? build() => null;

  void tell(CameraBlurProblem problem) {
    if (_keeping.isEmpty || problem != CameraBlurProblem.notStarted) {
      state = CameraBlurNews(problem);
      return;
    }
    for (final kept in _keeping) {
      kept.add(problem);
    }
  }

  /// Runs [body] and answers whether blur kept a camera from starting in it.
  /// The caller tells the person that itself.
  Future<bool> refusedDuring(Future<void> Function() body) async {
    final kept = <CameraBlurProblem>[];
    _keeping.add(kept);
    try {
      await body();
    } finally {
      _keeping.removeWhere((k) => identical(k, kept));
    }
    return kept.isNotEmpty;
  }
}

/// What a blur switch shows.
@immutable
class CameraBlurView {
  const CameraBlurView({
    required this.offered,
    required this.chosen,
    required this.on,
    required this.working,
    this.trouble = CameraBlurTrouble.none,
  });

  /// False hides the switch.
  final bool offered;

  /// What the camera is told to do, or will be; the next press is the other
  /// way.
  final bool chosen;

  /// With a camera running, what native answered; else what the next one gets.
  final bool on;

  /// [chosen] was pressed and is not in force yet.
  final bool working;
  final CameraBlurTrouble trouble;

  @override
  bool operator ==(Object other) =>
      other is CameraBlurView &&
      other.offered == offered &&
      other.chosen == chosen &&
      other.on == on &&
      other.working == working &&
      other.trouble == trouble;

  @override
  int get hashCode => Object.hash(offered, chosen, on, working, trouble);
}

final cameraBlurViewProvider = Provider<CameraBlurView>((ref) {
  final saved = ref.watch(cameraBlurProvider);
  final kept = saved.hasError || (saved.valueOrNull ?? false);
  final live = ref.watch(cameraBlurLiveProvider);
  final chosen =
      live?.wanted ?? (kept && !ref.watch(cameraBlurWaivedProvider));
  return CameraBlurView(
    // Somebody whose blur is on must be able to turn it off.
    offered: saved.hasValue || saved.hasError
        ? kept || chosen || (ref.watch(cameraBlurSupportedProvider).valueOrNull ?? false)
        : false,
    chosen: chosen,
    on: live?.on ?? chosen,
    working: live?.working ?? false,
    trouble: live?.trouble ?? CameraBlurTrouble.none,
  );
});

/// Alive while the setting itself is on screen: it says why everything is
/// blurred, so a toast with the same sentence stays away.
final cameraBlurRowShownProvider = Provider.autoDispose<void>((_) {});

/// What the owner of a camera (a call, a room, the preview) asks and tells.
typedef CameraBlurLines = ({
  Future<bool> Function() saved,
  void Function(CameraBlurLive? live) live,
  void Function(CameraBlurProblem problem) problem,
  void Function(bool waived) waived,
});

CameraBlurLines cameraBlurLines(Ref ref) {
  final owner = Object();
  final live = ref.read(cameraBlurLiveProvider.notifier);
  final news = ref.read(cameraBlurNewsProvider.notifier);
  final waiver = ref.read(cameraBlurWaivedProvider.notifier);
  // A camera may still be freed after its container is gone.
  void quietly(void Function() tell) {
    try {
      tell();
    } on StateError catch (_) {}
  }

  return (
    saved: () => loadCameraBlur(ref),
    live: (now) => quietly(() => live.show(owner, now)),
    problem: (problem) => quietly(() => news.tell(problem)),
    waived: (waived) => quietly(() => waiver.show(owner, waived)),
  );
}

/// Hands every press to a running service, and a saved "on" that could only be
/// read once its camera ran; a saved "off" waits for the next camera.
void listenToCameraBlur(Ref ref,
    Future<void>? Function(bool on, {required bool pressed}) apply) {
  void hand(bool on, {required bool pressed}) => unawaited(
      apply(on, pressed: pressed)?.catchError((_) {}) ?? Future.value());
  ref.listen(cameraBlurPressProvider, (_, press) {
    if (press != null) hand(press.on, pressed: true);
  });
  ref.listen(cameraBlurProvider, (_, next) {
    if (next.isLoading || next.valueOrNull != true) return;
    if (ref.read(cameraBlurProvider.notifier).pressed != null) return;
    hand(true, pressed: false);
  });
}
