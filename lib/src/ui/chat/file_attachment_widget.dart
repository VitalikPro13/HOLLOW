import 'dart:async' show unawaited;
import 'dart:convert' show base64Decode;
import 'dart:io';
import 'dart:math' show min;
import 'dart:typed_data' show Uint8List;
import 'dart:ui' show ImageFilter;

import 'package:hollow/src/core/byte_size_format.dart';
import 'package:hollow/src/core/file_send_limit.dart' show kNodeOpenSettings;
import 'package:hollow/src/core/friendly_error.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/vault_status_provider.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/api/storage.dart'
    show VaultCardPress, VaultCardPress_Linked, VaultCardPress_NotVaulted, VaultCardPress_Pulling;
import 'package:hollow/src/ui/chat/own_placement_line.dart';
import 'package:hollow/src/ui/components/hollow_badge.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/hollow_focus_ring.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/chat/attachment_actions.dart';
import 'package:hollow/src/ui/chat/audio_message_bubble.dart';
import 'package:hollow/src/ui/chat/file_card_status.dart';
import 'package:hollow/src/ui/chat/sticker_pack_card.dart';
import 'package:hollow/src/ui/chat/unsent_file_line.dart';
import 'package:hollow/src/ui/chat/video_message_bubble.dart';
import 'package:hollow/src/ui/components/attachment_image.dart';
import 'package:hollow/src/ui/media/fullscreen_media_chrome.dart'
    show isMobileMediaPlatform;
import 'package:hollow/src/ui/media/media_item.dart';
import 'package:hollow/src/ui/media/media_viewer_route.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/components/hollow_tooltip.dart';
import 'package:hollow/src/ui/storage_node/node_link_status.dart'
    show openStorageNodeSettings;

/// File extensions that route to the video bubble.
const _videoExtensions = kMediaVideoExtensions;

/// File extensions that route to the audio bubble.
const _audioExtensions = {'mp3', 'ogg', 'wav', 'flac', 'm4a', 'aac', 'wma'};

/// Renders a file attachment inline in a message bubble: an image preview, a
/// media bubble, or a card with icon, name, size and progress.
class FileAttachmentWidget extends ConsumerWidget {
  final FileAttachment attachment;

  /// The owning message, so the viewer can act on it and walk the
  /// conversation's media. Absent wherever an attachment has no message.
  final String? messageId;
  final String? senderId;
  final int? timestampMs;
  final bool isMine;

  /// A fixed cell inside an album mosaic: media fill it cropped instead of
  /// sizing to their own aspect. Null everywhere else.
  final Size? tileSize;

  /// The message's own server, for a file its vault holds.
  final String? serverId;

  /// The tile's corners inside its album. Null everywhere else.
  final BorderRadius? tileCorners;

  const FileAttachmentWidget({
    super.key,
    required this.attachment,
    this.messageId,
    this.senderId,
    this.timestampMs,
    this.isMine = false,
    this.tileSize,
    this.serverId,
    this.tileCorners,
  });

  bool get _knownSize =>
      tileSize != null ||
      ((attachment.width ?? 0) > 0 && (attachment.height ?? 0) > 0);

  /// The picture's corners in every state. One of unknown size may be tiny, so
  /// it never takes more than Soft.
  BorderRadius _corners(HollowTheme hollow) {
    final box = _displayBoxSize();
    return tileCorners ??
        BorderRadius.circular(hollow.pictureRadius(hollow.radiusMd,
            shortest: _knownSize ? min(box.w, box.h) : 0));
  }

  MediaItem _mediaItem() => MediaItem(
        attachment: attachment,
        messageId: messageId,
        senderId: senderId,
        timestampMs: timestampMs,
        isMine: isMine,
      );

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    // Our own file that was not sent goes by its message id.
    final notSent = isMine && unsentFileOf(ref, attachment) != null;
    final body = _buildBody(context, ref, notSent: notSent);
    if (tileSize != null) {
      if (!isMine) return body;
      return Stack(children: [body, if (notSent) _NotSentMark(tile: tileSize!)]);
    }
    // Our own post says where its storage node copy stands; an album cell has
    // no room for a line of its own.
    if (!isMine || attachment.isExpired) return body;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      mainAxisSize: MainAxisSize.min,
      children: [
        body,
        notSent
            ? UnsentFilesLine(files: [attachment])
            : OwnPlacementLine(attachment: attachment),
      ],
    );
  }

  Widget _buildBody(BuildContext context, WidgetRef ref,
      {required bool notSent}) {
    final hollow = HollowTheme.of(context);

    final transfer = ref.watch(
      fileTransferProvider.select((s) => s[attachment.fileId]),
    );

    // The attachment's own state wins for a sender's optimistic message, unless
    // the file behind one that was not sent has gone.
    final gone = notSent &&
        !(attachment.diskPath != null &&
            File(attachment.diskPath!).existsSync());
    final isComplete =
        !gone && (attachment.isComplete || (transfer?.isComplete ?? false));
    final diskPath =
        gone ? null : attachment.diskPath ?? transfer?.diskPath;
    final isDownloading = !isComplete && (transfer?.isDownloading ?? false);
    final progress = (transfer != null && transfer.progress > 0)
        ? transfer.progress
        : attachment.progress;
    // From the progress ratio, so WSS and WebRTC chunk sizes both work.
    final totalBytes = (transfer != null && transfer.sizeBytes > 0)
        ? transfer.sizeBytes
        : attachment.sizeBytes;
    final bytesReceived = (progress * totalBytes).round();

    // ONE helper decides the caption and the control for every surface below.
    // Only the peer the state is about is watched, so a file bubble does not
    // rebuild when an unrelated profile changes.
    final statusPeer = transfer?.availability?.peerId ?? '';
    final statusProfile = statusPeer.isEmpty
        ? null
        : ref.watch(profileProvider.select((p) => p[statusPeer]));
    // Nobody has a file that was not sent, so there is nothing to ask for.
    final status = notSent
        ? const FileCardStatus(control: FileCardControl.none)
        : fileCardStatus(
            attachment: attachment,
            transfer: transfer,
            nameOf: (master) => displayNameForPeer(statusProfile, master),
          );

    if (attachment.isExpired) {
      return _buildExpiredCard(hollow, status);
    }

    // The same flow as the hover-bar Download button (issue #41).
    void onDownload() => startManualAttachmentDownload(context, ref, attachment);

    if (status.control == FileCardControl.retry) {
      return _buildUnavailableCard(hollow, status, onDownload,
          tapLabel: 'Retry download of ${attachment.fileName}');
    }
    if (status.control == FileCardControl.nodeSettings) {
      return _buildUnavailableCard(
          hollow, status, () => openStorageNodeSettings(context, ref),
          tapLabel: '$kNodeOpenSettings to download ${attachment.fileName}');
    }

    // The video bubble owns EVERY state, poster through download and progress
    // to play, so a video keeps one face instead of hopping between a
    // placeholder and the bubble.
    if (_isVideoAttachment()) {
      return VideoMessageBubble(
        attachment: attachment,
        onDownload: onDownload,
        status: status,
        messageId: messageId,
        senderId: senderId,
        timestampMs: timestampMs,
        isMine: isMine,
        tileSize: tileSize,
        serverId: serverId,
        tileCorners: tileCorners,
      );
    }

    // The audio bubble owns its undownloaded state too (issue #41).
    if (_isAudioAttachment()) {
      return AudioMessageBubble(
          attachment: attachment, onDownload: onDownload, status: status);
    }

    // A shared sticker pack is an ordinary file on the wire; only its face in
    // the feed differs (issue #36).
    if (isStickerPackFile(attachment.fileName)) {
      return StickerPackCard(
        // A half-written pack fails to parse and shows a bogus error rather
        // than "Downloading…".
        diskPath: isComplete ? diskPath : null,
        fileName: attachment.fileName,
        // Without these the card reads "Downloading…" under every pack that was
        // never fetched, including anything the auto-download gate held back.
        isDownloading: isDownloading,
        progress: progress,
        onDownload: onDownload,
        status: status,
      );
    }

    if (attachment.isImage) {
      return _buildImagePreview(context, hollow, isComplete, diskPath, isDownloading, progress, bytesReceived, status, onDownload, notSent ? null : transfer?.error);
    }
    final onSave = isComplete && diskPath != null
        ? () => unawaited(saveAttachment(context, ref, attachment,
            sourcePath: diskPath))
        : null;
    return _buildFileCard(hollow, isComplete, isDownloading, progress, bytesReceived, status, onDownload, onSave,
        saving: ref.watch(
            savingFileProvider.select((id) => id == attachment.fileId)));
  }

  /// True for a vault video, or for a direct P2P video by extension.
  bool _isVideoAttachment() {
    if (attachment.videoThumb != null) return true;
    // Never claim an image, whatever its extension says.
    if (attachment.isImage) return false;
    return _videoExtensions.contains(attachment.fileExt.toLowerCase());
  }

  /// True when the attachment renders as an audio bubble.
  bool _isAudioAttachment() {
    if (attachment.isImage) return false;
    return _audioExtensions.contains(attachment.fileExt.toLowerCase());
  }

  Widget _buildExpiredCard(HollowTheme hollow, FileCardStatus status) {
    return Container(
      constraints: const BoxConstraints(maxWidth: 280),
      clipBehavior: Clip.antiAlias,
      decoration: BoxDecoration(
        color: hollow.elevated,
        borderRadius:
            BorderRadius.circular(hollow.pictureRadius(hollow.radiusMd)),
      ),
      child: Padding(
        padding: const EdgeInsets.all(HollowSpacing.md),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            Icon(LucideIcons.clock, size: 24, color: hollow.textSecondary),
            const SizedBox(width: HollowSpacing.md),
            Flexible(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisSize: MainAxisSize.min,
                children: [
                  Text(
                    attachment.fileName,
                    style: HollowTypography.label.copyWith(color: hollow.textSecondary),
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                  const SizedBox(height: HollowSpacing.xxs),
                  Text(
                    status.caption ?? kFileCardExpiredCaption,
                    style: HollowTypography.caption.copyWith(
                      color: hollow.textSecondary,
                      fontStyle: FontStyle.italic,
                    ),
                  ),
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }

  Widget _buildUnavailableCard(
      HollowTheme hollow, FileCardStatus status, VoidCallback onTap,
      {required String tapLabel}) {
    return HollowPressable(
      onTap: onTap,
      semanticLabel: tapLabel,
      borderRadius: BorderRadius.circular(HollowSpacing.sm),
      child: Container(
        constraints: const BoxConstraints(maxWidth: 280),
        clipBehavior: Clip.antiAlias,
        decoration: BoxDecoration(
          color: hollow.elevated,
          borderRadius: BorderRadius.circular(HollowSpacing.sm),
        ),
        child: Padding(
          padding: const EdgeInsets.all(HollowSpacing.md),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(LucideIcons.cloudOff, size: 24, color: hollow.textSecondary),
              const SizedBox(width: HollowSpacing.md),
              Flexible(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Text(
                      attachment.fileName,
                      style: HollowTypography.label.copyWith(color: hollow.textSecondary),
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                    const SizedBox(height: HollowSpacing.xxs),
                    Text(
                      status.caption ?? kFileCardWaitingCaption,
                      style: HollowTypography.caption.copyWith(
                        color: hollow.textSecondary,
                        fontStyle: FontStyle.italic,
                      ),
                    ),
                  ],
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }

  /// Max preview box for image and video previews in the feed.
  static const _previewMaxWidth = 300.0;
  static const _previewMaxHeight = 250.0;

  /// Display box for the preview or placeholder, at the attachment's intrinsic
  /// aspect, or the full box when the dimensions are unknown.
  ({double w, double h}) _displayBoxSize() {
    final tile = tileSize;
    if (tile != null) return (w: tile.width, h: tile.height);
    double displayWidth = _previewMaxWidth;
    double displayHeight = _previewMaxHeight;
    if (attachment.width != null && attachment.height != null && attachment.height! > 0) {
      final aspect = attachment.width! / attachment.height!;
      if (aspect > _previewMaxWidth / _previewMaxHeight) {
        displayWidth = _previewMaxWidth;
        displayHeight = _previewMaxWidth / aspect;
      } else {
        displayHeight = _previewMaxHeight;
        displayWidth = _previewMaxHeight * aspect;
      }
    }
    return (w: displayWidth, h: displayHeight);
  }

  /// Decoded envelope-borne placeholder thumbnail (issue #41), a ~32 px WebP,
  /// so decoding it per build costs nothing worth caching.
  Uint8List? _thumbBytes() {
    final b64 = attachment.thumbB64;
    if (b64 == null || b64.isEmpty) return null;
    try {
      return base64Decode(b64);
    } catch (_) {
      return null;
    }
  }

  Widget _buildImagePreview(
      BuildContext context, HollowTheme hollow, bool isComplete, String? diskPath, bool isDownloading, double progress, int bytesReceived, FileCardStatus status, VoidCallback onDownload, String? sendError) {
    const maxWidth = _previewMaxWidth;
    const maxHeight = _previewMaxHeight;
    final box = _displayBoxSize();
    final displayWidth = box.w;
    final displayHeight = box.h;
    final corners = _corners(hollow);

    // A photo Rust would not send (AR-28: receivers could not show it) says so on
    // the sender's own row, instead of looking sent.
    if (sendError != null && sendError.isNotEmpty && sendError != 'auto_download_off') {
      return ClipRRect(
        borderRadius: corners,
        child: CantShowImage(
            width: displayWidth, height: displayHeight, caption: sendError),
      );
    }

    if (isComplete && diskPath != null && File(diskPath).existsSync()) {
      final isGif = attachment.fileExt.toLowerCase() == 'gif';
      // The stored row may not carry the disk path yet, so the item opens on
      // the path this bubble resolved.
      void open() => unawaited(openMediaViewer(
            context,
            _mediaItem().withDiskPath(diskPath),
          ));

      return HollowFocusRing(
        enabled: true,
        onActivate: open,
        borderRadius: corners,
        child: GestureDetector(
          onTap: open,
          child: MouseRegion(
            cursor: SystemMouseCursors.click,
            child: ConstrainedBox(
              constraints: tileSize != null
                  ? BoxConstraints.tight(tileSize!)
                  : const BoxConstraints(
                      maxWidth: maxWidth,
                      maxHeight: maxHeight,
                    ),
              child: ClipRRect(
                borderRadius: corners,
                child: AttachmentImage(
                  path: diskPath,
                  animated: isGif,
                  // The final size from the first frame when the dimensions
                  // are known, so a decode never grows the row under the
                  // reader.
                  width: _knownSize ? displayWidth : null,
                  height: _knownSize ? displayHeight : null,
                  fit: tileSize != null ? BoxFit.cover : BoxFit.contain,
                  // Decode at bubble size: a 12 MP camera image decoded on
                  // first paint is a visible beat on phones. ResizeImage never
                  // upscales, and the fullscreen view decodes full-res
                  // separately.
                  cacheWidth: isGif
                      ? null
                      : (maxWidth * MediaQuery.devicePixelRatioOf(context))
                          .ceil(),
                  errorWidget: CantShowImage(
                      width: displayWidth, height: displayHeight),
                ),
              ),
            ),
          ),
        ),
      );
    }

    return _buildPlaceholder(hollow, displayWidth, displayHeight, isDownloading, progress, bytesReceived, status, onDownload: onDownload);
  }

  Widget _buildPlaceholder(
      HollowTheme hollow, double width, double height, bool isDownloading, double progress, int bytesReceived, FileCardStatus status, {VoidCallback? onDownload}) {
    // A header thumbnail (issue #41) renders BLURRED under the content behind a
    // scrim, so the download button and progress labels keep their contrast.
    final thumbBytes = _thumbBytes();
    final corners = _corners(hollow);
    // An album cell can be smaller than the button and its caption.
    Widget fit(Widget child) => tileSize == null
        ? child
        : Center(child: FittedBox(fit: BoxFit.scaleDown, child: child));
    Widget shell(Widget content) {
      final child = fit(content);
      return Container(
          width: width,
          height: height,
          clipBehavior: Clip.antiAlias,
          decoration: BoxDecoration(
            color: hollow.elevated,
            borderRadius: corners,
          ),
          child: thumbBytes == null
              ? child
              : Stack(
                  fit: StackFit.expand,
                  children: [
                    ImageFiltered(
                      imageFilter: ImageFilter.blur(
                          sigmaX: 10, sigmaY: 10, tileMode: TileMode.clamp),
                      child: Image.memory(
                        thumbBytes,
                        fit: BoxFit.cover,
                        gaplessPlayback: true,
                        errorBuilder: (_, e, st) => const SizedBox.shrink(),
                      ),
                    ),
                    ColoredBox(color: hollow.surface.withValues(alpha: 0.45)),
                    child,
                  ],
                ),
      );
    }

    // Idle with a download hook gives the pressable placeholder (issue #41): an
    // image-sized box with a download button rather than a dead rectangle. When
    // the card knows why the bytes are missing, the circle stops taking taps
    // that would do nothing.
    if (!isDownloading && !(progress > 0 && progress < 1) && onDownload != null) {
      // One circle, three faces: the button, its spinner, or the reason there
      // is nothing to press.
      final Widget circleContent = switch (status.control) {
        FileCardControl.busy => const Center(child: HollowSpinner()),
        FileCardControl.none => Icon(LucideIcons.cloudOff,
            size: 20, color: hollow.textSecondary),
        _ => Icon(LucideIcons.download, size: 20, color: hollow.textPrimary),
      };
      final body = shell(
        Column(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            Container(
              width: 44,
              height: 44,
              decoration: BoxDecoration(
                color: hollow.elevated,
                shape: BoxShape.circle,
                border: Border.all(color: hollow.border),
              ),
              child: circleContent,
            ),
            const SizedBox(height: HollowSpacing.sm),
            if (status.caption != null)
              Padding(
                padding:
                    const EdgeInsets.symmetric(horizontal: HollowSpacing.sm),
                child: Text(
                  status.caption!,
                  textAlign: TextAlign.center,
                  style: HollowTypography.micro.copyWith(color: hollow.textSecondary),
                ),
              )
            else
              Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  // Image and video previews share this placeholder shape, so
                  // the glyph says which one this is.
                  Icon(
                    _isVideoAttachment() ? LucideIcons.video : LucideIcons.image,
                    size: 12,
                    color: hollow.textSecondary,
                  ),
                  const SizedBox(width: HollowSpacing.xs),
                  Text(
                    attachment.formattedSize,
                    style: HollowTypography.micro.copyWith(color: hollow.textSecondary),
                  ),
                ],
              ),
          ],
        ),
      );
      // A queued or dead ask has no tap target and no Download label for a
      // screen reader to offer.
      if (status.control == FileCardControl.busy ||
          status.control == FileCardControl.none) {
        return body;
      }
      return HollowPressable(
        onTap: onDownload,
        semanticLabel: 'Download ${attachment.fileName}',
        borderRadius: corners,
        child: body,
      );
    }
    return shell(
      Column(
        mainAxisAlignment: MainAxisAlignment.center,
        children: [
          if (isDownloading) ...[
            HollowSpinner.large(
              value: progress > 0 ? progress.clamp(0.0, 1.0) : null,
            ),
            const SizedBox(height: HollowSpacing.sm),
            Text(
              progress > 0
                  ? formatByteProgress(bytesReceived, attachment.sizeBytes)
                  : 'Downloading...',
              style: HollowTypography.micro.copyWith(color: hollow.textSecondary),
            ),
          ] else if (progress > 0 && progress < 1) ...[
            SizedBox(
              width: 80,
              child: LinearProgressIndicator(
                value: progress,
                backgroundColor: hollow.elevated,
                valueColor: AlwaysStoppedAnimation(hollow.accent),
              ),
            ),
            const SizedBox(height: HollowSpacing.xs),
            Text(
              '${(progress * 100).toInt()}%',
              style: HollowTypography.micro.copyWith(color: hollow.textSecondary),
            ),
          ] else ...[
            Icon(LucideIcons.image, size: 32, color: hollow.textSecondary),
            const SizedBox(height: HollowSpacing.sm),
            Text(
              attachment.formattedSize,
              style: HollowTypography.micro.copyWith(color: hollow.textSecondary),
            ),
          ],
        ],
      ),
    );
  }

  Widget _buildFileCard(HollowTheme hollow, bool isComplete, bool isDownloading, double progress, int bytesReceived, FileCardStatus status, VoidCallback onDownload, VoidCallback? onSave, {required bool saving}) {
    final idle = !isComplete && !isDownloading;
    final showDownload = idle && status.control == FileCardControl.download;
    // Same footprint, a spinner and no tap target, so a second press cannot
    // queue a second ask.
    final showBusy = idle && status.control == FileCardControl.busy;
    // The caption replaces the size line rather than crowding in beside it.
    final showCaption = idle && status.caption != null;
    final hasAction = showDownload || showBusy || onSave != null;
    // On a phone the button takes 44 px out of the card's own padding, so the
    // card and its glyph stay where they were.
    const glyph = 18.0;
    const painted = glyph + 2 * HollowSpacing.xs;
    final reach = isMobileMediaPlatform ? (44.0 - painted) / 2 : 0.0;
    Widget action(IconData icon, String label, VoidCallback onTap) =>
        HollowPressable(
          onTap: onTap,
          semanticLabel: label,
          borderRadius: BorderRadius.circular(hollow.radiusMd),
          padding: EdgeInsets.all(HollowSpacing.xs + reach),
          child: Icon(icon, size: glyph, color: hollow.textPrimary),
        );
    return Container(
      constraints: const BoxConstraints(maxWidth: 280),
      clipBehavior: Clip.antiAlias,
      decoration: BoxDecoration(
        color: hollow.elevated,
        borderRadius:
            BorderRadius.circular(hollow.pictureRadius(hollow.radiusLg)),
      ),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Padding(
            padding: EdgeInsets.only(
                left: HollowSpacing.md,
                right: HollowSpacing.md - (hasAction ? reach : 0)),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(
                  _fileIcon(),
                  size: 24,
                  color: hollow.textSecondary,
                ),
                const SizedBox(width: HollowSpacing.md),
                Flexible(
                  child: Padding(
                    padding:
                        const EdgeInsets.symmetric(vertical: HollowSpacing.md),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Text(
                          attachment.fileName,
                          style: HollowTypography.label.copyWith(
                            color: hollow.textPrimary,
                          ),
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                        ),
                        const SizedBox(height: HollowSpacing.xxs),
                        Text(
                          showCaption
                              ? status.caption!
                              : isDownloading && progress > 0
                                  ? formatByteProgress(bytesReceived, attachment.sizeBytes)
                                  : isDownloading
                                      ? 'Downloading... ${attachment.formattedSize}'
                                      // The name column ellipsizes, so a long
                                      // filename hides its extension.
                                      : attachment.fileExt.isEmpty
                                          ? attachment.formattedSize
                                          : '${attachment.formattedSize} · .${attachment.fileExt.toLowerCase()}',
                          style: HollowTypography.caption.copyWith(color: hollow.textSecondary),
                        ),
                      ],
                    ),
                  ),
                ),
                if (hasAction) SizedBox(width: HollowSpacing.md - reach),
                if (showDownload)
                  action(LucideIcons.download,
                      'Download ${attachment.fileName}', onDownload)
                else if (showBusy || saving)
                  Padding(
                    padding: EdgeInsets.all(HollowSpacing.xs + reach),
                    child: const HollowSpinner(),
                  )
                else if (onSave != null)
                  // A file that has landed sits encrypted in Hollow's own
                  // folder under another name, so without this the card that
                  // took the tap says nothing and the file looks lost (#206).
                  HollowTooltip(
                    message: 'Save file',
                    child: action(LucideIcons.fileDown,
                        'Save ${attachment.fileName}', onSave),
                  ),
              ],
            ),
          ),
          if (isDownloading || (!isComplete && progress > 0))
            SizedBox(
              height: 3,
              child: LinearProgressIndicator(
                value: progress > 0 ? progress.clamp(0.0, 1.0) : null,
                backgroundColor: hollow.border,
                valueColor: AlwaysStoppedAnimation(hollow.accent),
              ),
            ),
        ],
      ),
    );
  }

  IconData _fileIcon() {
    final ext = attachment.fileExt.toLowerCase();
    return switch (ext) {
      'pdf' => LucideIcons.fileText,
      'zip' || 'rar' || '7z' || 'tar' || 'gz' => LucideIcons.fileArchive,
      'mp3' || 'ogg' || 'wav' || 'flac' || 'm4a' || 'aac' || 'wma' => LucideIcons.fileAudio,
      'mp4' || 'webm' || 'avi' || 'mkv' => LucideIcons.fileVideo,
      'txt' || 'md' || 'log' => LucideIcons.fileText,
      _ => LucideIcons.file,
    };
  }
}

/// The badge on an album tile of ours that was not sent; a [tile] where the
/// word would run out or cover the play mark takes the sign alone.
class _NotSentMark extends StatelessWidget {
  final Size tile;

  const _NotSentMark({required this.tile});

  /// Half the play mark.
  static const double _playHalf = 14;

  bool _hasRoom(BuildContext context) =>
      HollowBadge.plainWidthOf(context, kNotSentMark) + 2 * HollowSpacing.xs <=
          tile.width &&
      HollowBadge.heightOf(context) + HollowSpacing.xs <=
          tile.height / 2 - _playHalf;

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Positioned(
      left: HollowSpacing.xs,
      top: HollowSpacing.xs,
      // The badge's own fill is too thin to read over a picture.
      child: DecoratedBox(
        decoration: BoxDecoration(
          color: hollow.overlay,
          borderRadius: BorderRadius.circular(hollow.radiusXs),
        ),
        child: _hasRoom(context)
            ? const HollowBadge(kNotSentMark, kind: HollowBadgeKind.error)
            : Padding(
                padding: const EdgeInsets.all(HollowSpacing.xxs),
                child: Icon(LucideIcons.circleAlert,
                    size: 14,
                    color: hollow.error,
                    semanticLabel: kNotSentMark),
              ),
      ),
    );
  }
}

/// The file action of a message's own menu: saves what can be saved, else
/// fetches the bytes for the card to offer.
///
/// A vaulted video saves whether or not its preview picture is here; a row that
/// only claims one (a DM has no vault) is asked for like any other file.
Future<void> saveOrDownloadAttachment(
    BuildContext context, WidgetRef ref, FileAttachment attachment,
    {bool fromVault = false}) async {
  final transfer = ref.read(fileTransferProvider)[attachment.fileId];
  final here = attachment.diskPath != null || attachment.videoThumb != null;
  if (here && transfer?.isDownloading != true) {
    if (await saveAttachment(context, ref, attachment)) return;
    if (!context.mounted) return;
  }
  return startManualAttachmentDownload(context, ref, attachment,
      fromVault: fromVault);
}

/// Starts a manual download, from the card or from a message's own actions.
///
/// A FileRequest to the file's holder (the DM peer, or a channel file's
/// sender), except for a file the server's vault holds: that one is rebuilt from
/// its shards and saved at once, and where too few members hold them the node
/// asks its sender for the rest. A vaulted picture has both: a holder fills the bubble, [fromVault] saves it.
Future<void> startManualAttachmentDownload(
    BuildContext context, WidgetRef ref, FileAttachment attachment,
    {bool fromVault = false}) async {
  final transfer = ref.read(fileTransferProvider)[attachment.fileId];
  if (transfer?.isDownloading == true) {
    HollowToast.show(context, 'File is already downloading...',
        type: HollowToastType.info);
    return;
  }
  ref.read(fileTransferProvider.notifier).clearDeclined(attachment.fileId);
  try {
    final info =
        await storage_api.getFileMetadata(fileId: attachment.fileId);
    final contextType = info?.contextType ?? '';
    final contextId = info?.contextId ?? '';
    final target = contextType == 'dm' ? contextId : info?.senderId;
    if (target == null || target.isEmpty) {
      throw Exception('no known holder for this file');
    }
    if (contextType == 'channel' && (fromVault || !attachment.isImage)) {
      if (!context.mounted) return;
      final serverId = contextId.split(':').first;
      final container = ProviderScope.containerOf(context, listen: false);
      final transfers = container.read(fileTransferProvider.notifier);
      bool asking() =>
          container.read(fileTransferProvider)[attachment.fileId]?.availability
              ?.state ==
          FileAvailabilityState.requesting;
      // The card shows the request from the press on: a card a member has yet
      // to hand its manifest waits here for the answer, then downloads by it.
      transfers.onFileAvailability(
          attachment.fileId, FileAvailabilityState.requesting, '');
      final since =
          container.read(vaultStatusProvider)[serverId]?.activeDownloads;
      final VaultCardPress press;
      try {
        press = await storage_api.pressVaultCard(fileId: attachment.fileId);
      } catch (_) {
        if (asking()) transfers.clearAvailability(attachment.fileId);
        rethrow;
      }
      // "Stop waiting" while the press waited.
      if (!asking()) return;
      final (contentId, pulling) = switch (press) {
        VaultCardPress_Linked(:final contentId) => (contentId, false),
        VaultCardPress_Pulling(:final contentId) => (contentId, true),
        VaultCardPress_NotVaulted() => (null, false),
      };
      if (contentId == null || !context.mounted) {
        transfers.clearAvailability(attachment.fileId);
      } else {
        final path = await fetchVaultFile(context, ref,
            serverId: serverId,
            contentId: contentId,
            author: info?.senderId,
            fileId: attachment.fileId,
            pulling: pulling,
            pullingSince: since?[contentId]);
        if (path == null || !context.mounted) return;
        await saveAttachment(context, ref, attachment, sourcePath: path);
        return;
      }
      if (!context.mounted) return;
    }
    await network_api.requestFileFromPeer(
        fileId: attachment.fileId, peerId: target, chunks: [], explicit: true);
  } catch (e) {
    if (context.mounted) {
      HollowToast.show(context, friendlyError(e, fallback: "Couldn't download the file. Try again."),
          type: HollowToastType.error);
    }
  }
}
