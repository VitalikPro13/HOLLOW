import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/profile_registry.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/storage_provider.dart';
import 'package:hollow/src/core/services/recording_service.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_chip.dart';
import 'package:hollow/src/ui/components/hollow_menu.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/overlay_anchor.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:url_launcher/url_launcher.dart';

/// The rows of Settings > Files & Storage below its usage summary.

/// A megabyte count as the sliders read it out.
String _mbLabel(int mb) =>
    mb >= 1024 ? '${(mb / 1024).toStringAsFixed(1)} GB' : '$mb MB';

/// Every cap and threshold here saves as it moves; a failed write says so.
void _save(BuildContext context, Future<void> write) {
  write.catchError((_) {
    if (context.mounted) {
      HollowToast.show(context, 'Could not save that setting',
          type: HollowToastType.error);
    }
  });
}

class StorageDownloadsSection extends StatelessWidget {
  const StorageDownloadsSection({super.key});

  @override
  Widget build(BuildContext context) {
    return const SettingsSection(
      title: 'Downloads',
      children: [
        _AutoDownloadSlider(),
        MediaBudgetRow(),
        _ImageQualityRow(),
      ],
    );
  }
}

class _AutoDownloadSlider extends ConsumerWidget {
  const _AutoDownloadSlider();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final threshold =
        ref.watch(autoDownloadThresholdProvider).valueOrNull ?? 169;
    final off = threshold == 0;
    return SettingsSliderRow(
      title: 'Download automatically',
      subtitle: 'Bigger files wait for a click. Voice messages always play.',
      value: off ? 0 : threshold.toDouble().clamp(34, 2048),
      min: 0,
      max: 2048,
      divisions: 50,
      valueLabel: off ? 'Off' : _mbLabel(threshold),
      // Below the 34 MB direct-transfer cap the range has no meaning, so
      // anything dragged there snaps to Off.
      onChanged: (value) => _save(
          context,
          ref
              .read(autoDownloadThresholdProvider.notifier)
              .setThreshold(value.round() < 34 ? 0 : value.round())),
    );
  }
}

/// How a media budget reads: an offered limit as whole GB, anything else as itself.
String mediaBudgetLabel(int? mb) {
  if (mb == null) return 'No limit';
  if (mb >= 1024 && mb % 1024 == 0) return '${mb ~/ 1024} GB';
  return _mbLabel(mb);
}

/// The server media limit (S10). A menu, not chips: seven options wrap badly on a phone.
class MediaBudgetRow extends ConsumerWidget {
  const MediaBudgetRow({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final budget = ref.watch(mediaBudgetProvider).valueOrNull;
    final current = budget?.limitMb;
    final label = budget == null ? '' : mediaBudgetLabel(current);
    return SettingsRow(
      title: 'Server media limit',
      subtitle: 'Photos, videos and files from your servers that this device '
          'keeps. Past the limit, Hollow first removes the ones you haven\'t '
          'opened for the longest time, and you can download them again from '
          'the chat. Files in direct messages, Saved messages and your own '
          'posts always stay.',
      trailing: Builder(
        builder: (chipContext) => HollowChip(
          label: label,
          trailingIcon: LucideIcons.chevronDown,
          semanticLabel: 'Server media limit, $label',
          onTap: budget == null
              ? null
              : () => showHollowMenu(
                    context: chipContext,
                    alignEnd: true,
                    anchor: overlayAnchorOf(
                      chipContext,
                      localOffset: Offset(chipContext.size?.width ?? 0,
                          (chipContext.size?.height ?? 0) + HollowSpacing.xs),
                    ),
                    builder: (_, _) => [
                      for (final mb in <int?>[...kMediaBudgetOptionsMb, null])
                        HollowMenuItem(
                          label: mediaBudgetLabel(mb),
                          isChecked: mb == current,
                          onTap: () => _choose(context, ref, mb),
                        ),
                    ],
                  ),
        ),
      ),
    );
  }

  void _choose(BuildContext context, WidgetRef ref, int? mb) {
    final used = ref.read(storageBreakdownProvider).valueOrNull?.serverMediaBytes;
    final over =
        mb != null && used != null && used > BigInt.from(mb) * BigInt.from(1 << 20);
    _save(
        context,
        ref.read(mediaBudgetProvider.notifier).setLimit(mb).then((_) {
          ref.invalidate(storageBreakdownProvider);
          if (over && context.mounted) {
            HollowToast.show(
                context, 'Trimming server media to ${mediaBudgetLabel(mb)}');
          }
        }));
  }
}

/// How much server history this device keeps (T4). Local to this device and
/// never synced; a server's own retention shows beside it.
class StorageHistorySection extends StatelessWidget {
  const StorageHistorySection({super.key});

  @override
  Widget build(BuildContext context) {
    return const SettingsSection(
      title: 'Message history',
      children: [_HistoryWindowRow(), _ServerRetentionNotes()],
    );
  }
}

class _HistoryWindowRow extends ConsumerWidget {
  const _HistoryWindowRow();

  static const _options = <(int?, String)>[
    (7, '1 week'),
    (30, '30 days'),
    (90, '90 days'),
    (365, '1 year'),
    (null, 'All'),
  ];

  static String _span(int days) => switch (days) {
        7 => '1 week',
        365 => '1 year',
        _ => '$days days',
      };

  /// "the last week", "the last 30 days".
  static String _last(int days) => switch (days) {
        7 => 'the last week',
        365 => 'the last year',
        _ => 'the last $days days',
      };

  Future<void> _pick(BuildContext context, WidgetRef ref, int? current, int? days) async {
    if (days == current) return;
    final notifier = ref.read(historyWindowProvider.notifier);
    final narrower = days != null && (current == null || days < current);
    if (!narrower) {
      try {
        await notifier.set(days);
        if (context.mounted) {
          HollowToast.show(context, "Older messages return from other members when they're online.");
        }
      } catch (e) {
        if (context.mounted) {
          HollowToast.show(context, friendlyError(e, fallback: 'Could not save that setting'),
              type: HollowToastType.error);
        }
      }
      return;
    }
    final span = _span(days);
    await showHollowConfirm(
      context: context,
      title: 'Keep only ${_last(days)}?',
      message: 'Server messages older than $span are deleted from this device, '
          'with their downloaded files. Other members keep their copies. '
          'Choose a longer time later to get them back from members who still '
          'have them.',
      confirmLabel: 'Keep $span',
      destructive: true,
      onConfirm: () => notifier.set(days),
    );
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final async = ref.watch(historyWindowProvider);
    final current = async.valueOrNull;
    return SettingsChoiceRow<int?>(
      title: 'Keep server messages',
      subtitle: current == null
          ? 'Every server message stays on this device.'
          : 'Only ${_last(current)} ${current == 7 || current == 365 ? 'stays' : 'stay'} '
              'on this device. Other members keep theirs.',
      value: current,
      options: _options,
      // Until the saved value loads, a pick could narrow from the wrong one.
      onChanged: async.hasValue ? (days) => _pick(context, ref, current, days) : null,
    );
  }
}

/// The servers whose owner set a message retention: what this device holds of
/// them follows it too.
class _ServerRetentionNotes extends ConsumerWidget {
  const _ServerRetentionNotes();

  static const _shown = 3;

  static String? _span(String policy) => switch (policy) {
        '30d' => '30 days',
        '90d' => '90 days',
        '180d' => '180 days',
        '365d' => '365 days',
        _ => null,
      };

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    // A hidden server's name stays out of every list.
    final hidden = ref.watch(ageGateProvider.select((g) => g.hidden));
    final servers = ref.watch(serverListProvider);
    final kept = <(String, String)>[];
    for (final entry in servers.entries) {
      if (hidden.contains(entry.key)) continue;
      final policy = ref
          .watch(serverSettingProvider((serverId: entry.key, key: 'retention_messages')))
          .valueOrNull;
      final span = policy == null ? null : _span(policy);
      if (span != null) kept.add((entry.value.name, span));
    }
    if (kept.isEmpty) return const SizedBox.shrink();
    kept.sort((a, b) => a.$1.toLowerCase().compareTo(b.$1.toLowerCase()));
    final rest = kept.length - _shown;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: [
        for (final (name, span) in kept.take(_shown))
          SettingsNote('$name keeps messages for $span.'),
        if (rest > 0)
          SettingsNote(rest == 1
              ? '1 more server keeps messages for a limited time.'
              : '$rest more servers keep messages for a limited time.'),
      ],
    );
  }
}

class _ImageQualityRow extends ConsumerWidget {
  const _ImageQualityRow();

  static String _label(ImageQuality q) => switch (q) {
        ImageQuality.lossless => 'Lossless',
        ImageQuality.balanced => 'Balanced',
        ImageQuality.small => 'Small',
      };

  static String _description(ImageQuality q) => switch (q) {
        ImageQuality.lossless =>
          'Pixel-perfect (100%), for art, diagrams and screenshots.',
        ImageQuality.balanced => 'At 50%, looks the same and is about 95% '
            'smaller.',
        ImageQuality.small => 'At 30%, strong compression for slow '
            'connections.',
      };

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final current =
        ref.watch(imageQualityProvider).valueOrNull ?? ImageQuality.balanced;
    return SettingsChoiceRow<ImageQuality>(
      title: 'Image quality',
      subtitle: '${_description(current)} Sent as WebP; people can still '
          'save them as PNG or JPG.',
      value: current,
      options: [for (final q in ImageQuality.values) (q, _label(q))],
      onChanged: (q) =>
          _save(context, ref.read(imageQualityProvider.notifier).setQuality(q)),
    );
  }
}

/// Where this profile's identity, database and files live. Desktop only.
class DataFolderRow extends StatelessWidget {
  const DataFolderRow({super.key});

  /// Portable mode and a pinned profile resolve their own root; otherwise it
  /// mirrors the Rust core's `dirs::data_dir()/hollow`.
  static String _dataLocationPath() {
    if (isPortableMode || isPinnedProfile) return hollowDataDir;
    return defaultDesktopDataRoot();
  }

  Future<void> _openDataFolder(BuildContext context) async {
    final dir = _dataLocationPath();
    try {
      if (Platform.isWindows) {
        await Process.start('explorer.exe', [dir]);
      } else if (Platform.isMacOS) {
        await Process.run('open', [dir]);
      } else {
        await launchUrl(Uri.file(dir));
      }
    } catch (e) {
      if (!context.mounted) return;
      HollowToast.show(
          context, friendlyError(e, fallback: 'Could not open folder'),
          type: HollowToastType.error);
    }
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: [
        SettingsRow(
          title: 'Data folder',
          subtitleWidget: SelectableText(
            _dataLocationPath(),
            style:
                HollowTypography.monoSmall.copyWith(color: hollow.textSecondary),
          ),
          trailing: HollowButton.ghost(
            compact: true,
            onPressed: () => _openDataFolder(context),
            child: const Text('Open'),
          ),
        ),
        if (isPortableMode)
          const SettingsNote(
              'Portable mode keeps your identity and files with the app '
              'folder.'),
      ],
    );
  }
}

/// Where call and screen recordings go. Every profile shares the folder; a wipe
/// takes only the recordings its own identity made.
class RecordingsFolderRow extends StatelessWidget {
  const RecordingsFolderRow({super.key});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return SettingsRow(
      title: 'Recordings',
      subtitleWidget: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        mainAxisSize: MainAxisSize.min,
        children: [
          SelectableText(
            RecordingService.recordingsFolderPath,
            style:
                HollowTypography.monoSmall.copyWith(color: hollow.textSecondary),
          ),
          const Text('Call and screen recordings are saved here. Erasing this '
              'identity also deletes the ones you made with it.'),
        ],
      ),
    );
  }
}

/// The cache few people tune: the emote and GIF images.
class StorageAdvancedSettings extends ConsumerWidget {
  const StorageAdvancedSettings({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final assetsAsync = ref.watch(assetCacheCapProvider);
    final assets = assetsAsync.valueOrNull ?? 512;
    return SettingsAdvanced(
      // Decided again once the cap has loaded, so a changed one opens it.
      key: ValueKey(assetsAsync.hasValue),
      initiallyOpen: assets != 512,
      children: [
        SettingsSliderRow(
          title: 'Emotes and GIFs',
          subtitle: 'The ones your servers use are always kept',
          value: assets.toDouble().clamp(64, 4096),
          min: 64,
          max: 4096,
          divisions: 63,
          valueLabel: _mbLabel(assets),
          onChanged: (value) => _save(context,
              ref.read(assetCacheCapProvider.notifier).setCap(value.round())),
        ),
      ],
    );
  }
}
