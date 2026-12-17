import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/download_manager_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/services/attachment_export.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/ui/components/hollow_toast.dart';

bool _saving = false;

/// Saves a copy of a file Hollow holds to a place the person picks.
///
/// [sourcePath] stands in for the attachment's own path when the bytes were
/// rebuilt from the vault. One dialog at a time, whichever card asked.
Future<void> saveAttachment(
  BuildContext context,
  WidgetRef ref,
  FileAttachment attachment, {
  String? sourcePath,
}) async {
  final path = sourcePath ?? attachment.diskPath;
  if (path == null || _saving) return;
  _saving = true;
  // The row can scroll away while the dialog is up, so nothing below may go
  // through its context or ref.
  final overlay = Overlay.of(context);
  final downloads = ref.read(downloadManagerStateProvider.notifier);
  final file = attachment.copyWith(diskPath: path);
  try {
    if (Platform.isAndroid || Platform.isIOS) {
      final copy = await phoneSaveCopy(file);
      final saved = await saveBytesFromPhone(copy.name, copy.bytes);
      if (saved != null) _toast(overlay, 'File saved', HollowToastType.success);
      return;
    }
    final savePath = await pickSavePathFor(
      saveAsDefaultName(file),
      allowedExtensions: file.isImage
          ? ['png', 'jpg', 'jpeg', 'webp', 'gif']
          : [file.fileExt],
    );
    if (savePath == null) return;

    final targetExt = savePath.contains('.')
        ? savePath.split('.').last.toLowerCase()
        : file.fileExt;
    if (file.isImage && targetExt != 'webp' && file.fileExt == 'webp') {
      final converted = await network_api.convertImageFormat(
        sourcePath: path,
        targetFormat: targetExt,
      );
      await File(savePath).writeAsBytes(converted);
    } else {
      await exportAttachmentTo(path, savePath);
    }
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
}

void _toast(OverlayState overlay, String message, HollowToastType type) {
  if (!overlay.mounted) return;
  HollowToast.show(overlay.context, message, type: type, overlayState: overlay);
}

/// Rebuilds the vaulted file [contentId] into the local cache and returns its
/// path. Null when too few holders answered in a minute, which is toasted here.
///
/// With [fileId] its card shows the request, and "Stop waiting" ends this
/// without a word.
Future<String?> fetchVaultFile(
  BuildContext context,
  WidgetRef ref, {
  required String serverId,
  required String contentId,
  String? fileId,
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
  try {
    final cached = await crdt_api.vaultDownloadFile(
      serverId: serverId,
      contentId: contentId,
    );
    if (cached.isNotEmpty) return cached;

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
    }
    _toast(
      overlay,
      'Download timed out: not enough peers online',
      HollowToastType.error,
    );
    return null;
  } finally {
    if (overlay.mounted && asking()) transfers.clearAvailability(fileId!);
  }
}
