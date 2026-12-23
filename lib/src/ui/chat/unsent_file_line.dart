import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/unsent_files_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/chat/file_card_status.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/media/fullscreen_media_chrome.dart'
    show isMobileMediaPlatform;
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// The line under our own files that were not sent: why, and Try again while a
/// second try can end otherwise and the file is still there. Draws nothing when
/// every one of [files] was sent or is on its way.
///
/// [named] says which file it is about, for an album, whose tiles have no room
/// for a line each.
class UnsentFilesLine extends ConsumerWidget {
  final List<FileAttachment> files;
  final bool named;

  const UnsentFilesLine({super.key, required this.files, this.named = false});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final files = [for (final card in this.files) ?_notSent(ref, card)];
    if (files.isEmpty) return const SizedBox.shrink();
    final hollow = HollowTheme.of(context);
    final again = [
      for (final f in files)
        if (canSendAgain(f.error) && File(f.path).existsSync()) f.messageId,
    ];
    return ConstrainedBox(
      constraints: const BoxConstraints(maxWidth: 280),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        mainAxisSize: MainAxisSize.min,
        children: [
          const SizedBox(height: HollowSpacing.xs),
          Text(
            notSentCaption(files,
                named: named, friendName: () => _friendName(ref, files.first)),
            style: HollowTypography.caption.copyWith(color: hollow.error),
          ),
          if (again.isNotEmpty) ...[
            const SizedBox(height: HollowSpacing.xs),
            HollowButton.outline(
              compact: true,
              touch: isMobileMediaPlatform,
              icon: const Icon(LucideIcons.refreshCw),
              onPressed: () => unawaited(_sendAgain(context, ref, again)),
              child: const Text('Try again'),
            ),
          ],
        ],
      ),
    );
  }

  /// [card] as a file that was not sent, from whichever store knows it; null for
  /// any other.
  static UnsentFile? _notSent(WidgetRef ref, FileAttachment card) {
    final id = card.fileId;
    final kept = ref.watch(unsentFilesProvider.select((f) => f[id]));
    if (kept != null) return kept;
    final error = ref.watch(fileTransferProvider
        .select((t) => t[id]?.notSent == true ? t[id]!.error : null));
    if (error == null) return null;
    return UnsentFile(
      messageId: id,
      peerId: ref.read(fileTransferProvider.notifier).sendPeerOf(id),
      path: card.diskPath ?? '',
      name: card.fileName,
      sizeBytes: card.sizeBytes,
      isImage: card.isImage,
      atMs: 0,
      error: error,
    );
  }

  static String _friendName(WidgetRef ref, UnsentFile file) =>
      file.peerId == null
          ? 'Your friend'
          : displayNameFor(ref.watch(profileProvider), file.peerId!);

  /// One after another, as the composer sends an album.
  Future<void> _sendAgain(
      BuildContext context, WidgetRef ref, List<String> ids) async {
    // The card goes as its next try begins, so nothing below uses its context.
    final overlay = Overlay.of(context);
    final unsent = ref.read(unsentFilesProvider.notifier);
    for (final id in ids) {
      try {
        await unsent.sendAgain(id);
      } catch (e) {
        if (!overlay.mounted) return;
        HollowToast.show(overlay.context,
            friendlyError(e, fallback: "The file wasn't sent. Try again."),
            type: HollowToastType.error, overlayState: overlay);
      }
    }
  }
}
