import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/download_manager_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/vault_status_provider.dart';
import 'package:hollow/src/core/services/attachment_export.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/media/fullscreen_media_chrome.dart'
    show isMobileMediaPlatform;

const kGettingVideo = 'Getting the video from other members...';
const kStillDownloading =
    'This file is still downloading. Save it once the download is done.';
const kVaultFetchFailed =
    "Couldn't get the file from other members. Try again later.";

bool _saving = false;

/// The file whose Save has been at work for a while: its card shows it.
final savingFileProvider = StateProvider<String?>((_) => null);

/// What that Save said it is doing.
String? _busyWith;

/// The toast is no place for minutes of work, since it sits over the composer:
/// a file's own card goes on showing it. A picture has no such card, and is
/// converted within its minute.
void _sayBusy(OverlayState overlay, String message) =>
    _toast(overlay, message, HollowToastType.info,
        duration: message == kPreparingPicture
            ? const Duration(minutes: 1)
            : const Duration(seconds: 6));

/// Saves a copy of a file Hollow holds to a place the person picks. False when
/// none of it is here to save.
///
/// Nothing opens over the app lock's cover: a Save the lock overtakes ends
/// without a word, and what it fetched stays cached for the next press.
///
/// [sourcePath] stands in for the attachment's own path when the bytes were
/// rebuilt from the vault. One dialog at a time, whichever card asked.
///
/// A vaulted video's row holds only its preview picture, so the video itself is
/// fetched first, from [serverId] or the server the stored row names.
Future<bool> saveAttachment(
  BuildContext context,
  WidgetRef ref,
  FileAttachment attachment, {
  String? sourcePath,
  String? serverId,
}) async {
  // The row can scroll away while the dialog is up, so nothing below may go
  // through its context or ref.
  final overlay = Overlay.of(context);
  final container = ProviderScope.containerOf(context, listen: false);
  final downloads = ref.read(downloadManagerStateProvider.notifier);
  var file = attachment.copyWith(diskPath: sourcePath);
  if (sourcePath == null && attachment.videoThumb != null) {
    FileAttachment? video;
    await oneSavePerFile(attachment.fileId, () async {
      video = await _videoBehind(context, ref, attachment, serverId);
    });
    if (video == null) return true;
    file = video!;
  }
  if (file.diskPath == null) {
    // A viewer opened on a storage node's stream holds a row from before the
    // download finished.
    final landed = ref.read(fileTransferProvider)[file.fileId];
    if (landed?.isComplete == true) {
      file = file.copyWith(diskPath: landed!.diskPath);
    }
  }
  final path = file.diskPath;
  if (path == null) return false;
  if (_saving) {
    if (_busyWith case final doing?) _sayBusy(overlay, doing);
    return true;
  }
  _saving = true;
  final shown = container.read(savingFileProvider.notifier);
  void onBusy(String? doing) {
    _busyWith = doing;
    if (shown.mounted) shown.state = doing == null ? null : file.fileId;
    doing == null ? HollowToast.dismissCurrent() : _sayBusy(overlay, doing);
  }

  try {
    if (isMobileMediaPlatform) {
      final saved = await saveFromPhone(container, file, onBusy: onBusy);
      final message = phoneSaveMessage(saved);
      final refused = saved.notPhotos != null || saved.busy;
      if (message != null) {
        _toast(overlay, message,
            refused ? HollowToastType.info : HollowToastType.success,
            duration: refused ? const Duration(seconds: 6) : null);
      }
      return true;
    }
    final savePath = await pickSavePathFor(
      container,
      saveAsDefaultName(file),
      dialogTitle: file.videoThumb != null ? 'Save video' : 'Save file',
      allowedExtensions: saveAsExtensions(file),
    );
    if (savePath == null) return true;

    final targetExt = savePath.contains('.')
        ? savePath.split('.').last.toLowerCase()
        : file.fileExt;
    await sayingWhenSlow(kSavingFile, onBusy, () async {
      if (file.isImage && targetExt != 'webp' && file.fileExt == 'webp') {
        final converted = await network_api.convertImageFormat(
          sourcePath: path,
          targetFormat: targetExt,
        );
        await File(savePath).writeAsBytes(converted);
      } else {
        await exportAttachmentTo(path, savePath);
      }
    });
    downloads.recordSavedFile(
      savedPath: savePath,
      isImage: file.isImage,
      isVideo: file.videoThumb != null,
    );
    _toast(overlay, exportedCopyMessage(savePath), HollowToastType.success);
  } catch (e) {
    _toast(
      overlay,
      friendlyError(e, fallback: "Couldn't save the file. Try again."),
      HollowToastType.error,
    );
  } finally {
    _saving = false;
  }
  return true;
}

/// Save from the media viewer, which can show a video a storage node is still
/// filling: then there is nothing to save yet, and the press says so.
Future<void> saveFromViewer(
    BuildContext context, WidgetRef ref, FileAttachment attachment) async {
  final overlay = Overlay.of(context);
  if (await saveAttachment(context, ref, attachment)) return;
  _toast(overlay, kStillDownloading, HollowToastType.info);
}

void _toast(OverlayState overlay, String message, HollowToastType type,
    {Duration? duration}) {
  if (!overlay.mounted) return;
  HollowToast.show(overlay.context, message,
      type: type,
      overlayState: overlay,
      duration: duration ?? const Duration(seconds: 3));
}

/// The video a [poster] row stands for, rebuilt on disk under its own name; null
/// when it cannot be had, which is toasted. The poster itself where no server
/// vault can hold a video.
Future<FileAttachment?> _videoBehind(
  BuildContext context,
  WidgetRef ref,
  FileAttachment poster,
  String? serverId,
) async {
  final overlay = Overlay.of(context);
  try {
    if (serverId == null) {
      final info = await storage_api.getFileMetadata(fileId: poster.fileId);
      if (info?.contextType != 'channel') return poster;
      serverId = info!.contextId.split(':').first;
    }
    if (!context.mounted) return null;
    final video = poster.videoThumb!;
    final path = await fetchVaultFile(context, ref,
        serverId: serverId, contentId: video.cid);
    if (path == null) return null;
    return FileAttachment(
      fileId: poster.fileId,
      fileName: video.name,
      fileExt: video.ext,
      mimeType: '',
      sizeBytes: video.size.toInt(),
      isImage: false,
      totalChunks: 0,
      isComplete: true,
      diskPath: path,
      videoThumb: video,
    );
  } catch (e) {
    _toast(overlay, friendlyError(e, fallback: kVaultFetchFailed),
        HollowToastType.error);
    return null;
  }
}

/// Rebuilds the vaulted file [contentId] into the local cache and returns its
/// path. Null when its holders cannot be had or say nothing for a minute, which
/// is toasted here.
///
/// With [fileId] its card shows the request, and "Stop waiting" ends this
/// without a word. Without one a toast says what is going on.
///
/// With [pulling] the node already pulls [contentId] (a Download press on a card
/// a member handed its manifest): this only waits for it, and a failure counts
/// only when it differs from [pullingSince], the download's state before the press.
Future<String?> fetchVaultFile(
  BuildContext context,
  WidgetRef ref, {
  required String serverId,
  required String contentId,
  String? fileId,
  bool pulling = false,
  VaultFileStatus? pullingSince,
}) async {
  final overlay = Overlay.of(context);
  final container = ProviderScope.containerOf(context, listen: false);
  final transfers = container.read(fileTransferProvider.notifier);
  bool asking() =>
      fileId != null &&
      container.read(fileTransferProvider)[fileId]?.availability?.state ==
          FileAvailabilityState.requesting;

  if (fileId != null) {
    transfers.onFileAvailability(fileId, FileAvailabilityState.requesting, '');
  }
  final shown = asking();
  VaultFileStatus? status() =>
      container.read(vaultStatusProvider)[serverId]?.activeDownloads[contentId];
  // An earlier try's failure stays in the map, so only a new one counts.
  final before = pulling ? pullingSince : status();
  try {
    if (!pulling) {
      final cached = await crdt_api.vaultDownloadFile(
        serverId: serverId,
        contentId: contentId,
      );
      if (cached.isNotEmpty) return cached;
    }
    transfers.forgetGoneRebuild(contentId);
    if (fileId == null) _toast(overlay, kGettingVideo, HollowToastType.info);

    for (var i = 0; i < 120; i++) {
      await Future<void>.delayed(const Duration(milliseconds: 500));
      if (!overlay.mounted) return null;
      for (final t in container.read(fileTransferProvider).values) {
        final path = t.diskPath;
        if (t.contentId == contentId && path != null && path.isNotEmpty) {
          return path;
        }
      }
      if (shown && !asking()) return null;
      final now = status();
      if (now?.phase == 'failed' && !identical(now, before)) break;
    }
    _toast(overlay, kVaultFetchFailed, HollowToastType.error);
    return null;
  } finally {
    if (overlay.mounted && asking()) transfers.clearAvailability(fileId!);
  }
}
