import 'dart:io';
import 'dart:math' show max;

import 'package:file_picker/file_picker.dart';
import 'package:hollow/src/core/services/picked_copies.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart' show MethodChannel;
import 'package:lucide_icons_flutter/lucide_icons.dart';

import 'package:hollow/src/core/album_grouping.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/moderation_format.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/chat/chat_pane_shared.dart' show gifAwareImage;
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/media/media_item.dart';

const _imageExtensions = {'png', 'jpg', 'jpeg', 'gif', 'bmp', 'webp'};

/// The phone composer's picker filter, or null for Android's "Photo or
/// video" row, which takes the system photo picker ([pickPhotosAndVideos]).
/// [photosAndVideos] = that row, the other one being File.
///
/// iOS's media picker is the photo library itself, untouched (no transcode, a
/// file copied by path; a narrow desktop window gets its own media filter);
/// the plugin takes no list there, so a media-only channel's own formats are
/// kept by `admitStagedAttachments`. The plugin has
/// no photo picker on Android: its media type offers every file, and a list
/// opens the documents browser.
({FileType type, List<String>? extensions})? phonePickFilter(
  TargetPlatform platform, {
  required bool photosAndVideos,
  required bool mediaOnly,
}) {
  if (photosAndVideos) {
    return platform == TargetPlatform.android
        ? null
        : (type: FileType.media, extensions: null);
  }
  if (mediaOnly) {
    return (type: FileType.custom, extensions: kMediaOnlyExtensions.toList());
  }
  return (type: FileType.any, extensions: null);
}

const _mediaPick = MethodChannel('hollow/media_pick');

/// Android's system photo picker, pictures and videos (`MediaPick.kt`), at
/// most [maxItems]; null when cancelled. Each pick arrives as a copy in the
/// picker folder `PickedCopies` sweeps; one over the send limit is not kept and
/// comes with no path, for `admitStagedAttachments` to refuse by its size, and
/// one that could not be copied comes back by name in `failed`.
Future<({List<StagedAttachment> picks, List<String> failed})?>
    pickPhotosAndVideos({int maxItems = kMaxAlbumItems}) async {
  final picked = await _mediaPick.invokeListMethod<Map<Object?, Object?>>(
      'pick', {'maxBytes': kMaxFileSendBytes, 'maxItems': maxItems});
  if (picked == null) return null;
  PickedCopies.notePicked([
    for (final m in picked)
      if (m['path'] case final String path) path,
  ]);
  return (
    picks: [
      for (final m in picked)
        if (m['path'] is String)
          StagedAttachment(
            path: m['path']! as String,
            name: m['name'] as String? ?? 'picked',
            sizeBytes: (m['size'] as num?)?.toInt() ?? 0,
            picked: true,
          )
        else if (m['failed'] != true)
          StagedAttachment(
            path: '',
            name: m['name'] as String? ?? 'picked',
            sizeBytes: max((m['size'] as num?)?.toInt() ?? 0,
                kMaxFileSendBytes + 1),
          ),
    ],
    failed: [
      for (final m in picked)
        if (m['failed'] == true) m['name'] as String? ?? 'picked',
    ],
  );
}

/// What the composer says when [count] picks could not be copied.
String pickFailedNotice(int count) => count == 1
    ? "Couldn't add 1 photo or video. Try picking it again."
    : "Couldn't add $count photos or videos. Try picking them again.";

/// A file picked, dropped or pasted into a composer and not sent yet.
@immutable
class StagedAttachment {
  final String path;
  final String name;
  final int sizeBytes;

  /// The file picker's own copy of what was picked, deleted once its use is
  /// over ([forgetPickedCopies]); never the person's original.
  final bool picked;

  const StagedAttachment({
    required this.path,
    required this.name,
    required this.sizeBytes,
    this.picked = false,
  });

  /// Reads the size from disk; 0 when the file cannot be stat'ed.
  factory StagedAttachment.fromPath(String path, {String? name}) {
    var size = 0;
    try {
      size = File(path).lengthSync();
    } catch (_) {}
    return StagedAttachment(
      path: path,
      name: name ?? path.replaceAll('\\', '/').split('/').last,
      sizeBytes: size,
    );
  }

  String get ext =>
      name.contains('.') ? name.split('.').last.toLowerCase() : '';
  bool get isImage => _imageExtensions.contains(ext);
  bool get isVideo => kMediaVideoExtensions.contains(ext);
}

/// The part of [incoming] that may join [current]: the media-only filter, the
/// send size limit and the album cap. Toasts what it leaves out. Append with
/// [appendStaged], which re-applies the cap against whatever the list became
/// meanwhile.
Future<List<StagedAttachment>> admitStagedAttachments(
  BuildContext context, {
  required List<StagedAttachment> current,
  required List<StagedAttachment> incoming,
  bool mediaOnly = false,
}) async {
  var accepted = incoming;
  if (mediaOnly) {
    accepted = [
      for (final a in incoming)
        if (kMediaOnlyExtensions.contains(a.ext)) a,
    ];
    if (accepted.length < incoming.length) {
      HollowToast.show(
        context,
        'This is a media-only channel. Only images, GIFs, and videos can be posted',
        type: HollowToastType.info,
      );
    }
  }

  final tooLarge = [
    for (final a in accepted)
      if (fileTooLargeToSend(a.sizeBytes)) a,
  ];
  if (tooLarge.isNotEmpty) {
    accepted = [
      for (final a in accepted)
        if (!fileTooLargeToSend(a.sizeBytes)) a,
    ];
    if (context.mounted) {
      HollowToast.show(
        context,
        tooLarge.length == 1
            ? fileTooLargeNotice(tooLarge.single.name)
            : filesTooLargeNotice(tooLarge.length),
        type: HollowToastType.info,
      );
    }
  }

  final room = kMaxAlbumItems - current.length;
  if (accepted.length > room) {
    HollowToast.show(
      context,
      'You can attach up to $kMaxAlbumItems files at a time',
      type: HollowToastType.info,
    );
    accepted = accepted.take(room < 0 ? 0 : room).toList();
  }
  return accepted;
}

/// Deletes the picker copies behind [gone] that no item of [kept] still
/// stages: a pick sent and read, unstaged, refused, or left behind.
Future<void> forgetPickedCopies(Iterable<StagedAttachment> gone,
    {Iterable<StagedAttachment> kept = const []}) {
  final still = {for (final k in kept) k.path};
  return PickedCopies.forget({
    for (final g in gone)
      if (g.picked && !still.contains(g.path)) g.path,
  });
}

/// [current] plus [accepted], never past the album cap.
List<StagedAttachment> appendStaged(
        List<StagedAttachment> current, List<StagedAttachment> accepted) =>
    [...current, ...accepted].take(kMaxAlbumItems).toList();

/// [list] with the item at [oldIndex] moved to [newIndex], in
/// `onReorderItem` terms (the index after the removal).
List<StagedAttachment> reorderStaged(
    List<StagedAttachment> list, int oldIndex, int newIndex) {
  final out = List<StagedAttachment>.from(list);
  out.insert(newIndex, out.removeAt(oldIndex));
  return out;
}

/// Sends [items] as one album (two or more) or a plain file message.
///
/// Every optimistic row lands first, so the bubble groups at once. The sends
/// then run ONE AT A TIME: the send stamp and relay arrival follow the strip's
/// order only if each file waits for the one before it. The caption rides the
/// first item. Returns how many items failed, with the first failure's cause;
/// the rest still went out. An item over the send limit (a pack shared
/// straight to the chat skips the admit step) fails before its row lands.
Future<({int failed, Object? firstError})> sendStagedAttachments({
  required List<StagedAttachment> items,
  required String caption,
  required void Function(
          StagedAttachment item, String messageId, String text, String? albumId)
      addOptimistic,
  required Future<void> Function(
          StagedAttachment item, String messageId, String text, String? albumId)
      send,
  required String Function() mintId,
}) async {
  final tooLarge = [
    for (final i in items)
      if (fileTooLargeToSend(i.sizeBytes)) i,
  ];
  if (tooLarge.isNotEmpty) {
    final rest = [
      for (final i in items)
        if (!fileTooLargeToSend(i.sizeBytes)) i,
    ];
    final sent = await sendStagedAttachments(
        items: rest,
        caption: caption,
        addOptimistic: addOptimistic,
        send: send,
        mintId: mintId);
    return (
      failed: sent.failed + tooLarge.length,
      firstError: FriendlyException(tooLarge.length == 1
          ? fileTooLargeNotice(tooLarge.single.name)
          : filesTooLargeNotice(tooLarge.length)),
    );
  }
  if (items.isEmpty) return (failed: 0, firstError: null);
  final albumId = items.length >= 2 ? generateAlbumId() : null;
  final ids = [for (final _ in items) mintId()];
  for (var i = 0; i < items.length; i++) {
    addOptimistic(items[i], ids[i], i == 0 ? caption : '', albumId);
  }
  var failed = 0;
  Object? firstError;
  for (var i = 0; i < items.length; i++) {
    try {
      await send(items[i], ids[i], i == 0 ? caption : '', albumId);
    } catch (e) {
      failed++;
      firstError ??= e;
      debugPrint('[HOLLOW] Album item ${i + 1}/${items.length} failed: $e');
    }
  }
  return (failed: failed, firstError: firstError);
}

/// The toast for [failed] files that did not send, naming the cause when
/// [error] has one worth reading.
String stagedSendFailureMessage(int failed, Object? error) {
  final fallback = failed == 1
      ? "A file didn't send. Try again."
      : "$failed files didn't send. Try again.";
  return error == null ? fallback : friendlyError(error, fallback: fallback);
}

/// The staged files above a composer: one row for a single file, a
/// reorderable strip of thumbnails for an album.
class StagedAttachmentStrip extends StatelessWidget {
  final List<StagedAttachment> items;
  final ValueChanged<int> onRemove;
  final void Function(int oldIndex, int newIndex) onReorder;

  const StagedAttachmentStrip({
    super.key,
    required this.items,
    required this.onRemove,
    required this.onReorder,
  });

  static bool get _touch => Platform.isAndroid || Platform.isIOS;

  /// The platforms' minimum touch target.
  static const double _kTouchTarget = 44;

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Container(
      padding: const EdgeInsets.fromLTRB(
          HollowSpacing.md, HollowSpacing.sm, HollowSpacing.md, 0),
      decoration: BoxDecoration(
        color: hollow.surface,
        border: Border(top: BorderSide(color: hollow.border)),
      ),
      child: items.length == 1 ? _single(hollow) : _strip(hollow),
    );
  }

  Widget _single(HollowTheme hollow) {
    final item = items.first;
    return Row(
      children: [
        _thumb(hollow, item, 48),
        const SizedBox(width: HollowSpacing.sm),
        Expanded(
          child: Text(
            item.name,
            style: HollowTypography.caption.copyWith(color: hollow.textPrimary),
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
          ),
        ),
        HollowPressable(
          semanticLabel: 'Remove attachment',
          onTap: () => onRemove(0),
          padding: _touch ? null : const EdgeInsets.all(HollowSpacing.xs),
          child: _touch
              ? SizedBox.square(
                  dimension: _kTouchTarget,
                  child: Icon(LucideIcons.x,
                      size: 16, color: hollow.textSecondary),
                )
              : Icon(LucideIcons.x, size: 16, color: hollow.textSecondary),
        ),
      ],
    );
  }

  Widget _strip(HollowTheme hollow) {
    const cell = 64.0;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      mainAxisSize: MainAxisSize.min,
      children: [
        Text(
          '${items.length} of $kMaxAlbumItems',
          style: HollowTypography.caption.copyWith(color: hollow.textTertiary),
        ),
        const SizedBox(height: HollowSpacing.xs),
        SizedBox(
          height: cell,
          child: ReorderableListView.builder(
            scrollDirection: Axis.horizontal,
            buildDefaultDragHandles: false,
            proxyDecorator: (child, _, _) => child,
            itemCount: items.length,
            onReorderItem: onReorder,
            itemBuilder: (context, i) {
              final item = items[i];
              final tile = Padding(
                padding: const EdgeInsets.only(right: HollowSpacing.xs),
                child: Semantics(
                  label: '${item.name}, ${i + 1} of ${items.length}',
                  child: Stack(
                    children: [
                      _thumb(hollow, item, cell),
                      _touch
                          ? Positioned(
                              top: 0,
                              right: 0,
                              // The whole corner takes the tap; a long press
                              // there still loses to the tap and reorders.
                              child: HollowPressable(
                                semanticLabel: 'Remove ${item.name}',
                                onTap: () => onRemove(i),
                                child: SizedBox.square(
                                  dimension: _kTouchTarget,
                                  child: Align(
                                    alignment: Alignment.topRight,
                                    child: Padding(
                                      padding: const EdgeInsets.all(
                                          HollowSpacing.xxs),
                                      child: _removeMark(hollow),
                                    ),
                                  ),
                                ),
                              ),
                            )
                          : Positioned(
                              top: HollowSpacing.xxs,
                              right: HollowSpacing.xxs,
                              child: HollowPressable(
                                semanticLabel: 'Remove ${item.name}',
                                onTap: () => onRemove(i),
                                backgroundColor:
                                    hollow.overlay.withValues(alpha: 0.8),
                                borderRadius:
                                    BorderRadius.circular(hollow.radiusMd),
                                padding:
                                    const EdgeInsets.all(HollowSpacing.xxs),
                                child: Icon(LucideIcons.x,
                                    size: 14, color: hollow.textPrimary),
                              ),
                            ),
                    ],
                  ),
                ),
              );
              final key = ObjectKey(item);
              return _touch
                  ? ReorderableDelayedDragStartListener(
                      key: key, index: i, child: tile)
                  : ReorderableDragStartListener(
                      key: key, index: i, child: tile);
            },
          ),
        ),
      ],
    );
  }

  /// The touch strip's remove glyph, drawn at the desktop control's size inside
  /// a larger hit area.
  Widget _removeMark(HollowTheme hollow) => Container(
        padding: const EdgeInsets.all(HollowSpacing.xxs),
        decoration: BoxDecoration(
          color: hollow.overlay.withValues(alpha: 0.8),
          borderRadius: BorderRadius.circular(hollow.radiusMd),
        ),
        child: Icon(LucideIcons.x, size: 14, color: hollow.textPrimary),
      );

  Widget _thumb(HollowTheme hollow, StagedAttachment item, double size) {
    final corners = BorderRadius.circular(
        hollow.pictureRadius(hollow.radiusMd, shortest: size));
    if (item.isImage) {
      return ClipRRect(
        borderRadius: corners,
        child: gifAwareImage(item.path, width: size, height: size),
      );
    }
    return Container(
      width: size,
      height: size,
      decoration: BoxDecoration(
        color: hollow.elevated,
        borderRadius: corners,
      ),
      child: Icon(item.isVideo ? LucideIcons.video : LucideIcons.file,
          color: hollow.textSecondary, size: 20),
    );
  }
}
