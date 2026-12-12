import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../core/friendly_error.dart';
import '../../core/message_tokens.dart';
import '../../core/providers/own_gif_provider.dart';
import '../../core/providers/sticker_provider.dart';
import '../../rust/api/own_gifs.dart' as own_gifs_api;
import '../../rust/api/stickers.dart' as stickers_api;
import '../components/hollow_toast.dart';

/// The GIF or sticker a message shows, when it carries exactly one (a message
/// holds at most one block asset). Null for anything else.
({String kind, String hash})? savableAssetIn(String text) {
  final matches = assetTokenRegex.allMatches(text).toList();
  if (matches.length != 1) return null;
  final token = parseAssetToken(matches.single.group(0)!);
  if (token == null) return null;
  return (kind: token.kind, hash: token.hash);
}

/// "Save to my GIFs" or "Save to my stickers", for the message menu.
String saveAssetLabel(({String kind, String hash}) asset) =>
    asset.kind == 'g' ? 'Save to my GIFs' : 'Save to my stickers';

/// Keeps the message's GIF or sticker in your own. No bytes move: Rust takes
/// it only when the blob is already on this device as that kind, and reads its
/// size from the stored file. A sticker lands in Ungrouped, unless you already
/// keep it: then nothing is written and the toast says where it is.
Future<void> saveAssetFromMessage(BuildContext context, WidgetRef ref,
    ({String kind, String hash}) asset) async {
  final gif = asset.kind == 'g';
  final container = ProviderScope.containerOf(context, listen: false);
  try {
    String? keptIn;
    if (gif) {
      await own_gifs_api.saveGifFromMessage(hash: asset.hash);
      container.invalidate(personalGifsProvider);
    } else {
      keptIn = await stickers_api.saveStickerFromMessage(
          hash: asset.hash, pack: '');
      container.invalidate(personalStickersProvider);
    }
    if (!context.mounted) return;
    if (keptIn != null) {
      HollowToast.show(context,
          'Already in “${keptIn.isEmpty ? 'Ungrouped' : keptIn}”');
      return;
    }
    HollowToast.show(
        context, gif ? 'Saved to your GIFs' : 'Saved to your stickers',
        type: HollowToastType.success);
  } catch (e) {
    if (context.mounted) {
      HollowToast.show(
          context,
          friendlyError(e,
              fallback: gif
                  ? "Couldn't save that GIF. Try again."
                  : "Couldn't save that sticker. Try again."),
          type: HollowToastType.error);
    }
  }
}
