import 'package:flutter/material.dart';
import 'package:flutter/services.dart' show Clipboard, ClipboardData;
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/hollow_tooltip.dart';
import 'package:hollow/src/ui/media/media_item.dart';

/// The widest a phone sheet gets: the cap every `showHollowSheet` takes from
/// Material 3, so a landscape phone shows a sheet, not a band.
const double kMediaSheetMaxWidth = 640;

/// Everything the app knows about one item, including the content hash that
/// makes it citable.
class MediaInfoPanel extends ConsumerWidget {
  final MediaItem item;
  final VoidCallback? onJumpToMessage;
  final VoidCallback onClose;

  /// Desktop hangs this off the side at a fixed width; a phone shows it inside
  /// a `showHollowSheet`, which paints the surface.
  final bool isSidePanel;

  /// Room the sheet's content leaves under itself for the home indicator.
  final double bottomInset;

  const MediaInfoPanel({
    super.key,
    required this.item,
    required this.onClose,
    this.onJumpToMessage,
    this.isSidePanel = true,
    this.bottomInset = 0,
  });

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final attachment = item.attachment;
    final sender = item.senderId;
    final master =
        sender == null ? null : ref.watch(deviceLinkProvider).identityOf(sender);
    final senderName = master == null
        ? null
        : displayNameFor(ref.watch(profileProvider), master);
    final size = item.pixelSize;
    final ts = item.timestampMs;

    return Container(
      width: isSidePanel ? 300 : double.infinity,
      decoration: isSidePanel
          ? BoxDecoration(
              color: hollow.surface,
              border: Border(left: BorderSide(color: hollow.border)),
            )
          : null,
      child: SingleChildScrollView(
        // Under a sheet's handle, which brings its own gap.
        padding: EdgeInsets.fromLTRB(HollowSpacing.lg,
            isSidePanel ? HollowSpacing.lg : 0, HollowSpacing.lg,
            HollowSpacing.lg + bottomInset),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: MainAxisSize.min,
          children: [
            Row(
              children: [
                Expanded(
                  child: Text(
                    'Details',
                    style: HollowTypography.body.copyWith(
                        color: hollow.textPrimary, fontWeight: FontWeight.w600),
                  ),
                ),
                HollowPressable(
                  onTap: onClose,
                  semanticLabel: 'Close details',
                  borderRadius: BorderRadius.circular(hollow.radiusMd),
                  padding: const EdgeInsets.all(HollowSpacing.xxs),
                  child: Icon(LucideIcons.x,
                      size: 16, color: hollow.textSecondary),
                ),
              ],
            ),
            const SizedBox(height: HollowSpacing.md),
            _Row(label: 'Name', value: attachment.fileName),
            if (size != null)
              _Row(
                label: 'Dimensions',
                value: '${size.width.round()} x ${size.height.round()}',
              ),
            _Row(label: 'Size', value: attachment.formattedSize),
            if (senderName != null) _Row(label: 'Sent by', value: senderName),
            if (ts != null) _Row(label: 'Time', value: _formatTime(ts)),
            if (item.contentId != null)
              _HashRow(hash: item.contentId!, hollow: hollow),
            if (attachment.diskPath != null &&
                AtRest.isManaged(attachment.diskPath!)) ...[
              const SizedBox(height: HollowSpacing.sm),
              Text(
                'Encrypted on this device',
                style: HollowTypography.caption
                    .copyWith(color: hollow.textTertiary),
              ),
            ],
            if (onJumpToMessage != null) ...[
              const SizedBox(height: HollowSpacing.lg),
              HollowButton.outline(
                onPressed: onJumpToMessage,
                expand: true,
                child: const Text('Jump to message'),
              ),
            ],
          ],
        ),
      ),
    );
  }

  static String _formatTime(int ms) {
    final t = DateTime.fromMillisecondsSinceEpoch(ms);
    String two(int v) => v.toString().padLeft(2, '0');
    return '${t.year}-${two(t.month)}-${two(t.day)} '
        '${two(t.hour)}:${two(t.minute)}';
  }
}

class _Row extends StatelessWidget {
  final String label;
  final String value;

  const _Row({required this.label, required this.value});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Padding(
      padding: const EdgeInsets.only(bottom: HollowSpacing.sm),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(
            label,
            style: HollowTypography.micro
                .copyWith(color: hollow.textTertiary),
          ),
          const SizedBox(height: HollowSpacing.xxs),
          SelectableText(
            value,
            style: HollowTypography.bodySmall
                .copyWith(color: hollow.textPrimary),
          ),
        ],
      ),
    );
  }
}

class _HashRow extends StatelessWidget {
  final String hash;
  final HollowTheme hollow;

  const _HashRow({required this.hash, required this.hollow});

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.only(bottom: HollowSpacing.sm),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(
            'Content hash',
            style: HollowTypography.micro
                .copyWith(color: hollow.textTertiary),
          ),
          const SizedBox(height: HollowSpacing.xxs),
          Row(
            children: [
              Expanded(
                child: Text(
                  hash,
                  maxLines: 2,
                  overflow: TextOverflow.ellipsis,
                  style: HollowTypography.monoSmall
                      .copyWith(color: hollow.textSecondary),
                ),
              ),
              HollowTooltip(
                message: 'Copy hash',
                child: HollowPressable(
                  onTap: () async {
                    await Clipboard.setData(ClipboardData(text: hash));
                    if (context.mounted) {
                      HollowToast.show(context, 'Hash copied',
                          type: HollowToastType.success);
                    }
                  },
                  semanticLabel: 'Copy content hash',
                  borderRadius: BorderRadius.circular(hollow.radiusMd),
                  padding: const EdgeInsets.all(HollowSpacing.xxs),
                  child: Icon(LucideIcons.copy,
                      size: 14, color: hollow.textSecondary),
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }
}
