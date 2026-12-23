import 'dart:io' show File;
import 'dart:math' show min;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/core/providers/storage_placement_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/chat/file_card_status.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/components/hollow_text_link.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';

/// The DM a file of ours was posted in (its other side's master), read once
/// from the store; null for anything but a DM.
final ownPostPeerProvider =
    FutureProvider.autoDispose.family<String?, String>((ref, fileId) async {
  try {
    final info = await storage_api.getFileMetadata(fileId: fileId);
    return info?.contextType == 'dm' ? info?.contextId : null;
  } catch (_) {
    return null;
  }
});

/// The one line under our large sends still being prepared ([messageIds]),
/// showing the one furthest from done; nothing once none is.
class PreparingSendLine extends ConsumerWidget {
  final List<String> messageIds;

  const PreparingSendLine({super.key, required this.messageIds});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final progress = ref.watch(fileTransferProvider.select((transfers) {
      final left = [
        for (final id in messageIds) ?transfers[id]?.preparing,
      ];
      return left.isEmpty ? null : left.reduce(min);
    }));
    if (progress == null) return const SizedBox.shrink();
    final waiting = ref.watch(fileTransferProvider.select((transfers) =>
        messageIds.every((id) =>
            transfers[id]?.preparing == null || transfers[id]!.waiting)));
    return _PlacementStatusLine(
        waiting
            ? const OwnPlacementStatus(caption: kOwnSendWaiting)
            : OwnPlacementStatus(
                caption: kOwnSendPreparing, progress: progress),
        progressLabel: 'Prepared');
  }
}

/// The line under our large send [attachment] that ended without a post: why,
/// or in an album ([inAlbum]) which file, and Try again while the file it reads
/// is still there. Nothing for any other card.
class UnsentFileLine extends ConsumerWidget {
  final FileAttachment attachment;
  final bool inAlbum;

  const UnsentFileLine(
      {super.key, required this.attachment, this.inAlbum = false});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final id = attachment.fileId;
    final error = ref.watch(fileTransferProvider
        .select((t) => t[id]?.notSent == true ? t[id]!.error : null));
    if (error == null) return const SizedBox.shrink();
    final path = attachment.diskPath;
    final canRetry = sendAgainCanWork(error) &&
        path != null &&
        File(path).existsSync();
    return _PlacementStatusLine(
      OwnPlacementStatus(
        caption: inAlbum
            ? ownSendFailedCaption(attachment.fileName)
            : storageNodeSendFailureToast(error, () => _friendName(ref, id)) ??
                kOwnSendFailed,
        action:
            canRetry ? OwnPlacementAction.tryAgain : OwnPlacementAction.none,
        failed: true,
      ),
      onTryAgain: () => _sendAgain(context, ref),
    );
  }

  String _friendName(WidgetRef ref, String messageId) {
    final peer =
        ref.read(fileTransferProvider.notifier).sendPeerOf(messageId);
    return peer == null
        ? 'Your friend'
        : displayNameFor(ref.watch(profileProvider), peer);
  }

  Future<void> _sendAgain(BuildContext context, WidgetRef ref) async {
    final overlay = Overlay.of(context);
    try {
      await ref.read(chatProvider.notifier).resendFile(attachment.fileId);
    } catch (e) {
      if (!overlay.mounted) return;
      HollowToast.show(
          overlay.context, friendlyError(e, fallback: kOwnSendFailed),
          type: HollowToastType.error, overlayState: overlay);
    }
  }
}

/// The line under OUR post that says where its copy on our storage node
/// stands (S7), and before the post exists that it is being prepared. Draws
/// nothing for a post this device has no row for.
class OwnPlacementLine extends ConsumerWidget {
  final FileAttachment attachment;

  const OwnPlacementLine({super.key, required this.attachment});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final fileId = attachment.fileId;
    // Only schedules a batched read; never mutates during this build.
    ref.read(ownPlacementsProvider.notifier).want(fileId);
    final row = ref.watch(ownPlacementsProvider.select((m) => m[fileId]));
    // A send being prepared goes by its message id, and has no row yet.
    if (row == null) {
      final failed = ref.watch(fileTransferProvider
          .select((t) => t[fileId]?.notSent ?? false));
      return failed
          ? UnsentFileLine(attachment: attachment)
          : PreparingSendLine(messageIds: [fileId]);
    }

    // Only the declined and unanswered wordings name the friend.
    String? friend;
    var offered = true;
    if (row.nodeOnly && (row.friendDeclined || row.friendUnanswered)) {
      final peer = ref.watch(ownPostPeerProvider(fileId)).valueOrNull;
      if (peer == null) return const SizedBox.shrink();
      friend = displayNameFor(ref.watch(profileProvider), peer);
      if (row.friendUnanswered) {
        offered = ref.watch(nodeOfferedToProvider(
            ref.watch(deviceLinkProvider).identityOf(peer)));
      }
    }

    final status = ownPlacementStatus(
      state: row.state,
      why: row.why,
      sent: row.sent,
      total: row.total,
      nodeOnly: row.nodeOnly,
      friendDeclined: row.friendDeclined,
      friendUnanswered: row.friendUnanswered,
      friendOffered: offered,
      friendName: () => friend ?? '',
    );
    if (status == null) return const SizedBox.shrink();
    return _PlacementStatusLine(status,
        onTryAgain: () => _retry(context, ref));
  }

  void _retry(BuildContext context, WidgetRef ref) {
    try {
      node_api.storageNodeRetryPlacement(fileId: attachment.fileId);
    } catch (e) {
      HollowToast.show(context,
          friendlyError(e, fallback: "Couldn't restart the copy. Try again later."),
          type: HollowToastType.error);
      return;
    }
    ref.read(ownPlacementsProvider.notifier).reread([attachment.fileId]);
  }
}

class _PlacementStatusLine extends StatelessWidget {
  final OwnPlacementStatus status;
  final VoidCallback? onTryAgain;

  /// What a screen reader hears before the percent.
  final String progressLabel;

  const _PlacementStatusLine(this.status,
      {this.onTryAgain, this.progressLabel = 'Storage node copy'});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final progress = status.progress;
    final caption = Text(
      status.caption,
      style: HollowTypography.caption.copyWith(
        color: status.failed
            ? hollow.error
            : status.settled
                ? hollow.textTertiary
                : hollow.textSecondary,
      ),
    );
    final hasActions = status.action == OwnPlacementAction.tryAgain;
    // Under the card, on the text's own edge: the card's width varies, so a
    // bar or a padded button here would never line up with it.
    return ConstrainedBox(
      constraints: const BoxConstraints(maxWidth: 280),
      child: Padding(
        padding: const EdgeInsets.only(top: HollowSpacing.xs),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: MainAxisSize.min,
          children: [
            if (progress == null)
              caption
            else
              Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Semantics(
                    label: '$progressLabel ${(progress * 100).round()}%',
                    child: HollowSpinner(value: progress),
                  ),
                  const SizedBox(width: HollowSpacing.xs),
                  Flexible(child: caption),
                ],
              ),
            if (onTryAgain case final again? when hasActions) ...[
              const SizedBox(height: HollowSpacing.xs),
              HollowTextLink('Try again', onTap: again),
            ],
          ],
        ),
      ),
    );
  }
}
