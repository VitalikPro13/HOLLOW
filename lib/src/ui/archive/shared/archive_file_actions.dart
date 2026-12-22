import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/ui/chat/attachment_actions.dart';
import 'package:hollow/src/ui/chat/chat_input_shortcuts.dart';
import 'package:hollow/src/ui/chat/message_action_bar.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';

/// The date picker behind "Jump to date", in the app's current theme.
Future<DateTime?> pickArchiveDate(
  BuildContext context, {
  required DateTime first,
  required DateTime last,
}) {
  final hollow = HollowTheme.of(context);
  final base = Theme.of(context);
  final scheme = base.colorScheme.copyWith(
    primary: hollow.accent,
    onPrimary: hollow.textOnAccent,
    surface: hollow.overlay,
    onSurface: hollow.textPrimary,
  );
  return showDatePicker(
    context: context,
    initialDate: last,
    firstDate: first,
    lastDate: last,
    builder: (context, child) => Theme(
      data: base.copyWith(
        colorScheme: scheme,
        dialogTheme: base.dialogTheme.copyWith(backgroundColor: hollow.overlay),
      ),
      child: child!,
    ),
  );
}

/// The read-only hover bar every desktop archive message gets: save the file,
/// copy the text or the image, and the signature details.
///
/// [serverId] names the server of an imported archive, whose files this
/// device has no row for.
Widget archiveHoverActions({
  required BuildContext context,
  required WidgetRef ref,
  required bool isMe,
  required String? messageId,
  required String text,
  required FileAttachment? attachment,
  String? serverId,
  required VoidCallback onInfo,
  required Widget child,
}) {
  final onDisk = attachment?.diskPath != null;
  return MessageHoverWrapper(
    isMe: isMe,
    messageId: messageId,
    currentText: text,
    onDownload: onDisk
        ? () => saveAttachment(context, ref, attachment!, serverId: serverId)
        : null,
    onCopy: text.isNotEmpty && !text.startsWith('[file:')
        ? () {
            Clipboard.setData(ClipboardData(text: text));
            HollowToast.show(context, 'Copied to clipboard',
                type: HollowToastType.success);
          }
        : null,
    onCopyImage: onDisk && attachment!.isImage
        ? () async {
            final ok = await copyImageToClipboard(attachment.diskPath!);
            if (context.mounted) {
              HollowToast.show(
                context,
                ok ? 'Image copied to clipboard' : "Couldn't copy the image",
                type: ok ? HollowToastType.success : HollowToastType.error,
              );
            }
          }
        : null,
    onInfo: onInfo,
    child: child,
  );
}
