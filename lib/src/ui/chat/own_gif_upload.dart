import 'dart:async';
import 'package:file_picker/file_picker.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../core/friendly_error.dart';
import '../../core/providers/own_gif_provider.dart';
import '../../rust/api/own_gifs.dart' as own_gifs_api;
import '../components/hollow_toast.dart';
import 'package:hollow/src/core/services/picked_copies.dart';

/// What an own GIF may be made from: GIF, animated WebP and APNG.
const kOwnGifExtensions = ['gif', 'webp', 'png'];

/// Picks GIF files and turns each into an own GIF, a "Converting" cell showing
/// while Rust works. The file is handed over by PATH, so Rust refuses an
/// oversized one before reading it; nothing reads its bytes into Dart.
/// Returns how many landed.
///
/// The upload outlives the surface that started it (the picker closes, the
/// tab changes): the provider container is taken once, up front, and only the
/// toasts wait for a mounted context.
Future<int> uploadOwnGifs(BuildContext context, {bool several = false}) async {
  final container = ProviderScope.containerOf(context, listen: false);
  List<PlatformFile> files;
  try {
    final result = await PickedCopies.pickFiles(
      type: FileType.custom,
      allowedExtensions: kOwnGifExtensions,
      allowMultiple: several,
      dialogTitle: several ? 'Upload GIFs' : 'Upload a GIF',
    );
    files = result?.files ?? const [];
  } catch (_) {
    if (context.mounted) {
      HollowToast.show(context, 'Could not open the file picker',
          type: HollowToastType.error);
    }
    return 0;
  }
  var added = 0;
  String? lastError;
  for (final file in files) {
    final path = file.path;
    if (path == null) continue;
    final uploads = container.read(ownGifUploadsProvider.notifier)..started();
    try {
      await own_gifs_api
          .processAndStoreOwnGif(path: path, name: '')
          .whenComplete(() => unawaited(PickedCopies.forget([path])));
      added++;
    } catch (e) {
      lastError = friendlyError(e,
          fallback: "Couldn't use that file as a GIF. Try another one.");
    } finally {
      uploads.finished();
      container.invalidate(personalGifsProvider);
    }
  }
  if (!context.mounted) return added;
  if (lastError != null) {
    HollowToast.show(context, lastError, type: HollowToastType.error);
  } else if (added > 0) {
    HollowToast.show(
        context, added == 1 ? 'Added to your GIFs' : 'Added $added GIFs',
        type: HollowToastType.success);
  }
  return added;
}
