import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../rust/api/own_gifs.dart' as own_gifs_api;

/// Your own GIFs (uploads and GIFs kept from a chat), in your order. Local to
/// this device; the bytes are asset-rail blobs of kind `gif`. A failed read is
/// an error, never an empty list.
final personalGifsProvider = FutureProvider<List<own_gifs_api.PersonalGif>>(
    (ref) => own_gifs_api.listPersonalGifs());

/// Uploads converting right now, so every surface showing your GIFs draws a
/// "Converting" cell for each.
class OwnGifUploads extends Notifier<int> {
  @override
  int build() => 0;

  void started() => state = state + 1;
  void finished() => state = state > 0 ? state - 1 : 0;
}

final ownGifUploadsProvider =
    NotifierProvider<OwnGifUploads, int>(OwnGifUploads.new);

/// Read from Rust rather than mirrored: `[most GIFs, source MB, frames, name
/// characters]`.
final ownGifLimitsProvider = Provider<OwnGifLimits>((ref) {
  try {
    final l = own_gifs_api.ownGifLimits();
    return OwnGifLimits(
        maxGifs: l[0], sourceMb: l[1], maxFrames: l[2], nameChars: l[3]);
  } catch (_) {
    // Before the bridge is up (widget tests): shapes copy only; Rust enforces
    // the real limits.
    return const OwnGifLimits(
        maxGifs: 100, sourceMb: 25, maxFrames: 300, nameChars: 32);
  }
});

@immutable
class OwnGifLimits {
  final int maxGifs;
  final int sourceMb;
  final int maxFrames;
  final int nameChars;

  const OwnGifLimits({
    required this.maxGifs,
    required this.sourceMb,
    required this.maxFrames,
    required this.nameChars,
  });
}
