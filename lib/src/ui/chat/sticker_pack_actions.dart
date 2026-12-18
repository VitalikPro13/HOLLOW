import 'dart:async';
import 'dart:io' show Platform;

import 'package:file_picker/file_picker.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../core/friendly_error.dart';
import '../../core/providers/sticker_provider.dart';
import '../../rust/api/stickers.dart' as stickers_api;
import '../components/hollow_toast.dart';
import 'sticker_pack_card.dart' show kStickerPackExtension;
import 'package:hollow/src/core/services/picked_copies.dart';
import 'package:hollow/src/core/services/attachment_export.dart';

/// The collection-level sticker pack actions, shared by the picker (share to
/// this chat) and Settings > Stickers, GIFs & emotes (everything else).

/// Plain-language result of a `.hollow-pack` import. Partial imports are normal
/// (the vault caps), so this reports what landed rather than claiming success.
String stickerImportSummary(stickers_api.StickerPackImportResult r) {
  final where = r.pack.isEmpty ? 'your stickers' : '“${r.pack}”';
  if (r.added == 0 && r.skipped > 0 && r.rejected == 0) {
    return 'Already in $where';
  }
  if (r.added == 0) return 'Nothing could be added from that pack';
  final parts = <String>['Added ${r.added} to $where'];
  if (r.skipped > 0) parts.add('${r.skipped} already there');
  if (r.rejected > 0) parts.add('${r.rejected} skipped');
  return parts.join(' · ');
}

/// A pack name is free-form, so it is scrubbed before becoming a filename.
String stickerPackFileName(String pack) {
  final safe = pack.replaceAll(RegExp(r'[^A-Za-z0-9 _-]'), '_').trim();
  return '${safe.isEmpty ? 'stickers' : safe}.$kStickerPackExtension';
}

/// Writes [pack] to a `.hollow-pack` in a Save stage and hands it to [share],
/// which drops it into the open conversation and returns once the node has
/// read it; the stage goes then, and one a kill left goes at the next launch.
Future<void> shareStickerPackToChat(
  BuildContext context,
  String pack,
  Future<void> Function(String path, String fileName) share,
) async {
  try {
    final fileName = stickerPackFileName(pack);
    await withStagedFile(
      fileName,
      (path) =>
          stickers_api.exportPersonalStickerPack(pack: pack, outputPath: path),
      (path) => share(path, fileName),
    );
  } catch (e) {
    if (!context.mounted) return;
    HollowToast.show(
        context, friendlyError(e, fallback: "Couldn't share the pack. Try again."),
        type: HollowToastType.error);
  }
}

/// Writes [pack] out as a `.hollow-pack` file. There is deliberately no pack
/// LINK: Hollow hosts no bytes, and a live vault link would tell the author who
/// added them (see `api/stickers.rs`).
///
/// A phone has no writable path to offer, so Rust writes into a Save stage the
/// system sheet then copies.
Future<void> saveStickerPackToFile(BuildContext context, String pack) async {
  final fileName = stickerPackFileName(pack);
  final isMobile = Platform.isAndroid || Platform.isIOS;
  final container = ProviderScope.containerOf(context, listen: false);
  try {
    if (isMobile) {
      final saved = await saveExportFromPhone(container, fileName,
          (path) => stickers_api.exportPersonalStickerPack(
              pack: pack, outputPath: path));
      if (saved == null) return;
    } else {
      final picked = await pickSavePathFor(container, fileName,
          dialogTitle: 'Save sticker pack',
          allowedExtensions: [kStickerPackExtension]);
      if (picked == null) return;
      await stickers_api.exportPersonalStickerPack(
          pack: pack, outputPath: picked);
    }

    if (!context.mounted) return;
    HollowToast.show(context, 'Pack saved. Send it like any other file',
        type: HollowToastType.success);
  } catch (e) {
    if (!context.mounted) return;
    HollowToast.show(
        context, friendlyError(e, fallback: "Couldn't save the pack. Try again."),
        type: HollowToastType.error);
  }
}

/// Adds a `.hollow-pack` picked from disk. Rust re-hashes and re-checks every
/// blob, so nothing the file claims is taken on trust. Returns the pack it
/// landed in, or null.
Future<String?> addStickerPackFromFile(
    BuildContext context, WidgetRef ref) async {
  try {
    final result = await PickedCopies.pickFiles(
      type: FileType.custom,
      // A pack IS a ZIP and often comes back renamed from a mail client, so
      // both extensions open.
      allowedExtensions: const [kStickerPackExtension, 'zip'],
      dialogTitle: 'Add a sticker pack',
    );
    final path = result?.files.single.path;
    if (path == null) return null;
    final imported = await stickers_api
        .importStickerPack(path: path, intoPack: '')
        .whenComplete(() => unawaited(PickedCopies.forget([path])));
    ref.invalidate(personalStickersProvider);
    if (context.mounted) {
      HollowToast.show(context, stickerImportSummary(imported),
          type: imported.added > 0
              ? HollowToastType.success
              : HollowToastType.info);
    }
    return imported.pack;
  } catch (e) {
    if (context.mounted) {
      HollowToast.show(context,
          friendlyError(e, fallback: "Couldn't add that pack. Try again."),
          type: HollowToastType.error);
    }
    return null;
  }
}

/// Renames a pack. Onto an existing name it MERGES (Rust's answer to a unique
/// constraint), and the declared list and the order follow, or an emptied pack
/// would come back under its old name. Throws on failure.
Future<void> renameStickerPack(WidgetRef ref, String from, String to) async {
  final clean = to.trim();
  if (clean.isEmpty || clean == from) return;
  await stickers_api.renamePersonalStickerPack(from: from, to: clean);
  ref.read(stickerPacksProvider.notifier).rename(from, clean);
  ref.read(stickerPackOrderProvider.notifier).rename(from, clean);
  ref.invalidate(personalStickersProvider);
}

/// Deletes a pack's rows; stickers also in another pack stay there. The
/// declared name goes FIRST: a pack with no rows has nothing for Rust to
/// delete, and the name alone would bring it back. Throws on failure.
Future<void> deleteStickerPack(WidgetRef ref, String pack) async {
  ref.read(stickerPacksProvider.notifier).forget(pack);
  ref.read(stickerPackOrderProvider.notifier).forget(pack);
  await stickers_api.removePersonalStickerPack(pack: pack);
  ref.invalidate(personalStickersProvider);
}

/// Declares a new, empty pack at the end of the order. False when the name is
/// empty or a pack (with stickers or not) already has it, in any case.
bool createStickerPack(WidgetRef ref, String name,
    {required Iterable<String> existing}) {
  final clean = name.trim();
  if (clean.isEmpty) return false;
  if (existing.any((p) => p.toLowerCase() == clean.toLowerCase())) {
    return false;
  }
  if (!ref.read(stickerPacksProvider.notifier).declare(clean)) return false;
  ref
      .read(stickerPackOrderProvider.notifier)
      .setOrder([...existing.where((p) => p.isNotEmpty), clean]);
  return true;
}
