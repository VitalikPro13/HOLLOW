import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/shell_tab.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/settings/access_label_picker.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/components/hollow_chip.dart';

/// What the category bulk-access dialog resolved to. `visLabels`/`postLabels`
/// non-empty gates that dimension by label.
class CategoryBulkAccess {
  final bool changeVisibility;
  final String visMode;
  final List<String> visLabels;
  final bool changePosting;
  final String postMode;
  final List<String> postLabels;

  const CategoryBulkAccess({
    required this.changeVisibility,
    required this.visMode,
    required this.visLabels,
    required this.changePosting,
    required this.postMode,
    required this.postLabels,
  });

  GateSetting get see => _setting(visMode, visLabels);
  GateSetting get post => _setting(postMode, postLabels);

  static GateSetting _setting(String mode, List<String> labels) =>
      labels.isEmpty ? GateSetting.tier(mode) : GateSetting.labels(labels);
}

/// Shows the bulk-access dialog for [channelIds] and applies the result to all
/// of them, inside the dialog: "Apply" loads until the last write lands.
///
/// Shared by the Channels settings editor and the sidebar's category
/// right-click menu (issue #61), so the two cannot drift on what "apply to the
/// category" means. The caller resolves the channel set, because each surface
/// reads the layout from a different place. Each channel is updated
/// optimistically and rolled back individually, so one failure never leaves the
/// list showing a change that did not happen.
///
/// A phone that may not say a channel is NSFW changes only the channels it lists and
/// says just that, whether or not it leaves one out.
Future<void> runCategoryBulkAccess({
  required BuildContext context,
  required WidgetRef ref,
  required String serverId,
  required String categoryName,
  required List<String> channelIds,
}) async {
  final namesMarked = ref.read(ageGateProvider).namesMarked;
  final channels = ref.read(channelListProvider);
  channelIds = [
    for (final id in channelIds)
      if (namesMarked || !(channels[id]?.nsfw ?? false)) id,
  ];
  if (channelIds.isEmpty) {
    HollowToast.show(context, 'No channels in this category');
    return;
  }
  // The container, not [ref]: a menu that opened this may be gone by the
  // time the writes run. [ref]'s container, not [context]'s: a menu's context
  // sits outside a split pane's scope, over the other server's channels.
  final read = ProviderScope.containerOf(ref.context, listen: false).read;

  final result = await showCategoryBulkAccessDialog(
    context,
    serverId: serverId,
    categoryName: categoryName,
    channelCount: channelIds.length,
    onlyListed: !namesMarked,
    onApply: (access) => applyCategoryBulkAccess(
      read: read,
      serverId: serverId,
      channelIds: channelIds,
      access: access,
    ),
  );
  if (result == null || !context.mounted) return;
  HollowToast.show(
      context,
      channelIds.length == 1
          ? 'Access changed on 1 channel'
          : 'Access changed on ${channelIds.length} channels',
      type: HollowToastType.success);
}

/// Writes [access] to each of [channelIds], optimistically, one at a time.
/// Throws a [FriendlyException] naming the channels that did not change, but for one
/// this phone may not name; the others keep their new setting.
Future<void> applyCategoryBulkAccess({
  required ProviderRead read,
  required String serverId,
  required List<String> channelIds,
  required CategoryBulkAccess access,
}) async {
  final notifier = read(channelListProvider.notifier);
  final failed = <String>[];
  var unnamed = false;

  for (final id in channelIds) {
    final info = read(channelListProvider)[id];
    if (info == null) continue;
    final prev = info;
    try {
      for (final (change, gate, setting) in [
        (access.changeVisibility, AccessLabelGate.see, access.see),
        // Voice channels have no posting gate to set.
        (
          access.changePosting && info.channelType != ChannelType.voice,
          AccessLabelGate.post,
          access.post
        ),
      ]) {
        if (!change) continue;
        notifier.updateChannel(id, (ch) => setting.on(ch, gate));
        await setting.write(serverId: serverId, channelId: id, gate: gate);
      }
    } catch (_) {
      notifier.updateChannel(id, (_) => prev);
      prev.nsfw && !read(ageGateProvider).namesMarked
          ? unnamed = true
          : failed.add('#${prev.name}');
    }
  }

  if (unnamed) {
    throw const FriendlyException("Not every channel changed. Try again.");
  }
  if (failed.isNotEmpty) {
    throw FriendlyException("${failed.join(', ')} didn't change. Try again.");
  }
}

/// Picks access settings to stamp onto every channel of a category. With
/// [onApply] the dialog runs it before closing; without, it only picks. Null on
/// cancel.
Future<CategoryBulkAccess?> showCategoryBulkAccessDialog(
  BuildContext context, {
  required String serverId,
  required String categoryName,
  required int channelCount,
  bool onlyListed = false,
  Future<void> Function(CategoryBulkAccess access)? onApply,
}) {
  return showHollowDialog<CategoryBulkAccess>(
    context: context,
    builder: (_) => _CategoryBulkAccessDialog(
      serverId: serverId,
      categoryName: categoryName,
      channelCount: channelCount,
      onlyListed: onlyListed,
      onApply: onApply,
    ),
  );
}

class _CategoryBulkAccessDialog extends StatefulWidget {
  final String serverId;
  final String categoryName;
  final int channelCount;
  final bool onlyListed;
  final Future<void> Function(CategoryBulkAccess access)? onApply;

  const _CategoryBulkAccessDialog({
    required this.serverId,
    required this.categoryName,
    required this.channelCount,
    required this.onlyListed,
    required this.onApply,
  });

  @override
  State<_CategoryBulkAccessDialog> createState() =>
      _CategoryBulkAccessDialogState();
}

class _CategoryBulkAccessDialogState extends State<_CategoryBulkAccessDialog>
    with HollowDialogAction {
  bool _changeVisibility = false;
  String _visMode = 'everyone';
  List<String> _visLabels = const [];
  bool _changePosting = false;
  String _postMode = 'everyone';
  List<String> _postLabels = const [];

  CategoryBulkAccess get _access => CategoryBulkAccess(
        changeVisibility: _changeVisibility,
        visMode: _visMode,
        visLabels: _visLabels,
        changePosting: _changePosting,
        postMode: _postMode,
        postLabels: _postLabels,
      );

  Future<void> _apply() async {
    final access = _access;
    final onApply = widget.onApply;
    if (onApply != null && !await runDialogAction(() => onApply(access))) {
      return;
    }
    if (mounted) Navigator.of(context).pop(access);
  }

  @override
  Widget build(BuildContext context) {
    final canApply = _changeVisibility || _changePosting;
    final n = widget.channelCount;

    return HollowDialog(
      title: 'Set access for ${widget.categoryName}',
      width: 480,
      busy: actionRunning,
      error: actionError,
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          HollowDialogText(
            'Changes the $n channel${n == 1 ? '' : 's'} '
            '${widget.onlyListed ? 'listed under ${widget.categoryName}' : 'in this category now'}. '
            "Nothing stays linked, so a channel added later won't follow this "
            'setting.',
          ),
          const SizedBox(height: HollowSpacing.md),
          ..._section(
            title: 'Change who can see them',
            enabled: _changeVisibility,
            onToggled: (v) => setState(() => _changeVisibility = v),
            mode: _visMode,
            labels: _visLabels,
            onMode: (m) => setState(() {
              _visMode = m;
              _visLabels = const [];
            }),
            onCustom: () => _pickLabels(forVisibility: true),
          ),
          ..._section(
            title: 'Change who can post',
            enabled: _changePosting,
            onToggled: (v) => setState(() => _changePosting = v),
            mode: _postMode,
            labels: _postLabels,
            onMode: (m) => setState(() {
              _postMode = m;
              _postLabels = const [];
            }),
            onCustom: () => _pickLabels(forVisibility: false),
          ),
        ],
      ),
      actions: [
        HollowButton.ghost(
          onPressed: actionRunning ? null : () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        HollowButton.filled(
          onPressed: canApply ? _apply : null,
          loading: actionRunning,
          child: Text('Apply to $n'),
        ),
      ],
    );
  }

  Future<void> _pickLabels({required bool forVisibility}) async {
    final picked = await showAccessLabelPicker(
      context: context,
      serverId: widget.serverId,
      gate: forVisibility ? AccessLabelGate.see : AccessLabelGate.post,
      target: 'the channels in ${widget.categoryName}',
      initial: (forVisibility ? _visLabels : _postLabels).toSet(),
    );
    if (picked == null || !mounted) return;
    // With no label left the tier chip shows who that leaves: Admin+.
    setState(() {
      if (forVisibility) {
        _visLabels = picked.labels;
        _visMode = picked.tier;
      } else {
        _postLabels = picked.labels;
        _postMode = picked.tier;
      }
    });
  }

  /// One switch row, with the tier chips under it once it is on.
  List<Widget> _section({
    required String title,
    required bool enabled,
    required ValueChanged<bool> onToggled,
    required String mode,
    required List<String> labels,
    required ValueChanged<String> onMode,
    required VoidCallback onCustom,
  }) {
    final locked = actionRunning;
    return [
      SettingsSwitchRow(
        title: title,
        value: enabled,
        onChanged: locked ? null : onToggled,
      ),
      if (enabled) ...[
        Wrap(
          spacing: HollowSpacing.sm,
          runSpacing: HollowSpacing.sm,
          children: [
            for (final (value, text) in const [
              ('everyone', 'Everyone'),
              ('moderator', 'Mod+'),
              ('admin', 'Admin+'),
            ])
              HollowChip(
                label: text,
                selected: labels.isEmpty && mode == value,
                onTap: locked ? null : () => onMode(value),
              ),
            HollowChip(
              label: labels.isEmpty
                  ? 'Labels…'
                  : labels.length == 1
                      ? '1 label'
                      : '${labels.length} labels',
              selected: labels.isNotEmpty,
              onTap: locked ? null : onCustom,
            ),
          ],
        ),
        const SizedBox(height: HollowSpacing.sm),
      ],
    ];
  }
}
