import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart'
    show serverListProvider;
import 'package:hollow/src/rust/api/network.dart' as network_api;

/// The background value [peerId]'s stored profile names, `''` for none.
final savedBackgroundProvider = Provider.autoDispose.family<String, String>(
  (ref, peerId) => ref.watch(
    profileProvider.select((p) => p[peerId]?.background ?? ''),
  ),
);

/// Asks for what this device lacks of [peerId]'s stored background. Whoever is asked
/// learns that this device is opening that card. Rust picks whom to ask, checks
/// [serverIds] itself, and treats a repeated call as one.
typedef RequestBackground =
    Future<void> Function({
      required String peerId,
      required List<String> serverIds,
    });

final requestBackgroundProvider = Provider<RequestBackground>(
  (_) => network_api.requestProfileBackground,
);

/// Whose background, the value naming it, and the server the surface was opened in.
typedef BackgroundKey = ({String peerId, String value, String? serverId});

/// What an open surface has of a background so far.
@immutable
class ProfileBackground {
  /// Null while this device holds no still; its animation is null until held.
  final network_api.BackgroundArt? art;

  const ProfileBackground([this.art]);
}

/// The pictures of a background, for the surfaces that DRAW it: watching this asks other
/// people for what this device lacks. A list or a chat must never watch it.
final profileBackgroundProvider = NotifierProvider.autoDispose
    .family<ProfileBackgroundNotifier, ProfileBackground, BackgroundKey>(
      ProfileBackgroundNotifier.new,
    );

class ProfileBackgroundNotifier
    extends AutoDisposeFamilyNotifier<ProfileBackground, BackgroundKey> {
  int _reads = 0;

  @override
  ProfileBackground build(BackgroundKey arg) {
    final open = ref.read(openBackgroundsProvider);
    open._surfaces.add(this);
    ref.onDispose(() {
      _reads++;
      open._surfaces.remove(this);
    });
    _read();
    return const ProfileBackground();
  }

  Future<void> _read() async {
    final read = ++_reads;
    final network_api.BackgroundArt? art;
    try {
      art = await network_api.getProfileBackground(value: arg.value);
    } catch (e) {
      debugPrint('[HOLLOW] Failed to load a profile background: $e');
      return;
    }
    // Closed, or a later read has the say.
    if (read != _reads) return;
    if (art != null) {
      // The value names its content, so what is held stays the SAME bytes: a new
      // copy would make the picture on screen decode again.
      final held = state.art;
      state = ProfileBackground(
        network_api.BackgroundArt(
          still: held?.still ?? art.still,
          animation: held?.animation ?? art.animation,
        ),
      );
    }
    final parts = arg.value.split(':').length - 1;
    if (art == null || (art.animation == null && parts > 1)) _ask();
  }

  void _ask() {
    final opened = arg.serverId;
    // try/catch AND catchError: a node not yet running throws synchronously.
    try {
      ref.read(requestBackgroundProvider)(
        peerId: arg.peerId,
        serverIds: {?opened, ...ref.read(serverListProvider).keys}.toList(),
      ).catchError((_) {});
    } catch (_) {}
  }
}

/// The surfaces showing a background now, for the arrivals that complete one.
class OpenBackgrounds {
  final _surfaces = <ProfileBackgroundNotifier>{};

  void onAssetsReceived(Iterable<String> hashes) {
    for (final surface in _surfaces.toList()) {
      if (hashes.any(surface.arg.value.contains)) surface._read();
    }
  }
}

final openBackgroundsProvider = Provider((_) => OpenBackgrounds());
