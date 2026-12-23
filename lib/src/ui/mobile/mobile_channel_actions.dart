import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/ui/server_settings/nsfw_channel.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/label_channels.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/animations/hollow_curves.dart';
import 'package:hollow/src/ui/components/hollow_divider.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/hollow_list_row.dart';
import 'package:hollow/src/ui/components/hollow_sheet.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/server_settings/delete_channel_confirm.dart';
import 'package:hollow/src/ui/settings/access_label_picker.dart';
import 'package:hollow/src/ui/settings/channel_grants_dialog.dart';
import 'package:hollow/src/ui/shell/channel_context_menus.dart'
    show accessTierLabel, confirmClearLabelGate, renameChannelFlow;
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// The phone's long-press sheet for a channel: the desktop channel menu's rows.
/// A voice channel has nothing for someone who cannot manage it (no messages
/// to read or mute), so it opens no sheet at all.
void showMobileChannelActions({
  required BuildContext context,
  required String serverId,
  required ChannelInfo channel,
  required bool canManage,
  VoidCallback? onChanged,
}) {
  if (!canManage && channel.channelType == ChannelType.voice) return;
  showHollowSheet(
    context: context,
    scrollControlled: true,
    builder: (_) => _ChannelActionsSheet(
      hostContext: context,
      serverId: serverId,
      channel: channel,
      canManage: canManage,
      onChanged: onChanged,
    ),
  );
}

enum _SheetView { actions, visibility, posting }

class _ChannelActionsSheet extends ConsumerStatefulWidget {
  /// The screen that opened the sheet: dialogs and toasts started from a row
  /// outlive the sheet, so they run against it.
  final BuildContext hostContext;
  final String serverId;
  final ChannelInfo channel;
  final bool canManage;
  final VoidCallback? onChanged;

  const _ChannelActionsSheet({
    required this.hostContext,
    required this.serverId,
    required this.channel,
    required this.canManage,
    this.onChanged,
  });

  @override
  ConsumerState<_ChannelActionsSheet> createState() =>
      _ChannelActionsSheetState();
}

class _ChannelActionsSheetState extends ConsumerState<_ChannelActionsSheet> {
  _SheetView _view = _SheetView.actions;

  /// The channel with the gates this sheet has written, ahead of a reload.
  late ChannelInfo _channel = widget.channel;

  ({String tier, List<String> labels}) _gate(AccessLabelGate gate) =>
      gate == AccessLabelGate.see
          ? (tier: _channel.visibility, labels: _channel.visibilityLabels)
          : (tier: _channel.posting, labels: _channel.postingLabels);

  BuildContext get _host => widget.hostContext;

  @override
  Widget build(BuildContext context) {
    return SafeArea(
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          AnimatedSize(
            duration: HollowDurations.fast,
            curve: HollowCurves.enter,
            child: switch (_view) {
              _SheetView.actions => _buildActionsView(),
              _SheetView.visibility =>
                _buildAccessView('Visibility', AccessLabelGate.see),
              _SheetView.posting =>
                _buildAccessView('Who can post', AccessLabelGate.post),
            },
          ),
          const SizedBox(height: HollowSpacing.sm),
        ],
      ),
    );
  }

  Widget _row(IconData icon, String label, VoidCallback onTap,
      {String? trailing}) {
    final hollow = HollowTheme.of(context);
    return HollowListRow(
      touch: true,
      title: label,
      leading: Icon(icon, size: 20, color: hollow.textSecondary),
      trailing: trailing == null
          ? null
          : Text(trailing,
              style: HollowTypography.bodySmall
                  .copyWith(color: hollow.textSecondary)),
      onTap: onTap,
    );
  }

  /// A row that closes the sheet, then acts on the screen beneath it.
  Widget _closingRow(IconData icon, String label, VoidCallback onTap) =>
      _row(icon, label, () {
        Navigator.pop(context);
        onTap();
      });

  String _accessSummary(AccessLabelGate gate) {
    final (:tier, :labels) = _gate(gate);
    if (labels.isEmpty) return accessTierLabel(tier);
    final all = ref.watch(serverLabelsProvider(widget.serverId)).valueOrNull;
    if (gateIsOptIn(labels, all ?? const [])) return 'Opt-in';
    return '${labels.length} label${labels.length == 1 ? '' : 's'}';
  }

  Widget _buildActionsView() {
    final channel = widget.channel;
    final isVoice = channel.channelType == ChannelType.voice;
    final notifications = ref.read(notificationSettingsProvider.notifier);
    ref.watch(notificationSettingsProvider);
    final isMuted =
        notifications.channelOverride(widget.serverId, channel.channelId) ==
            ChannelNotificationLevel.nothing;

    return Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        HollowSheetTitle(channel.name),
        // A voice channel carries no messages, so read state and muting mean
        // nothing for it.
        if (!isVoice) ...[
          _closingRow(LucideIcons.checkCheck, 'Mark as read', _markRead),
          _closingRow(
            isMuted ? LucideIcons.bell : LucideIcons.bellOff,
            isMuted ? 'Unmute channel' : 'Mute channel',
            () => notifications.setChannelOverride(
              widget.serverId,
              channel.channelId,
              isMuted
                  ? ChannelNotificationLevel.inherit
                  : ChannelNotificationLevel.nothing,
            ),
          ),
        ],
        if (widget.canManage) ...[
          if (!isVoice) const HollowDivider(),
          _closingRow(LucideIcons.pencil, 'Rename channel', () {
            renameChannelFlow(_host, ref, widget.serverId, channel,
                onRenamed: widget.onChanged);
          }),
          _row(
            LucideIcons.eye,
            'Visibility',
            () => setState(() => _view = _SheetView.visibility),
            trailing: _accessSummary(AccessLabelGate.see),
          ),
          if (!isVoice)
            _row(
              LucideIcons.messageSquare,
              'Who can post',
              () => setState(() => _view = _SheetView.posting),
              trailing: _accessSummary(AccessLabelGate.post),
            ),
          _closingRow(LucideIcons.userPlus, 'Temporary access', () {
            showChannelGrantsDialog(
              _host,
              serverId: widget.serverId,
              channelId: channel.channelId,
              channelName: channel.name,
            );
          }),
          _closingRow(
            LucideIcons.eyeOff,
            channel.nsfw ? 'Remove NSFW mark' : 'Mark as NSFW',
            () => toggleChannelNsfw(
                _host,
                ProviderScope.containerOf(_host, listen: false).read,
                widget.serverId,
                channel,
                onChanged: widget.onChanged),
          ),
          const HollowDivider(),
          _closingRow(LucideIcons.trash2, 'Delete channel', _delete),
        ],
      ],
    );
  }

  void _markRead() {
    final latestId = ref
        .read(channelChatProvider.notifier)
        .latestIdOf(widget.serverId, widget.channel.channelId);
    ref
        .read(unreadProvider.notifier)
        .markChannelSeenLatest(
            widget.serverId, widget.channel.channelId, latestId)
        .catchError((Object _) {});
  }

  Future<void> _delete() async {
    final onChanged = widget.onChanged;
    final deleted = await confirmDeleteChannel(
      _host,
      serverId: widget.serverId,
      channelId: widget.channel.channelId,
      channelName: widget.channel.name,
    );
    if (deleted) onChanged?.call();
  }

  Widget _buildAccessView(String title, AccessLabelGate gate) {
    final hollow = HollowTheme.of(context);
    final current = _gate(gate);
    final gated = current.labels.isNotEmpty;
    // A label gate outranks the tier, so no tier reads as chosen while one is
    // set.
    Widget option(String label, bool selected, VoidCallback onTap) =>
        HollowListRow(
          touch: true,
          title: label,
          selected: selected,
          trailing: selected
              ? Icon(LucideIcons.check, size: 20, color: hollow.accentText)
              : null,
          onTap: onTap,
        );

    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(
              HollowSpacing.xs, 0, HollowSpacing.lg, HollowSpacing.xs),
          child: Row(
            children: [
              HollowIconButton(
                icon: LucideIcons.arrowLeft,
                label: 'Back',
                size: 44,
                onPressed: () => setState(() => _view = _SheetView.actions),
              ),
              const SizedBox(width: HollowSpacing.xs),
              Expanded(
                child: Text(
                  title,
                  style: HollowTypography.subheading
                      .copyWith(color: hollow.textPrimary),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
              ),
            ],
          ),
        ),
        for (final tier in const ['everyone', 'moderator', 'admin'])
          option(accessTierLabel(tier), !gated && current.tier == tier,
              () => _setTier(gate, tier)),
        option(
          gated ? 'Edit labels (${current.labels.length})' : 'Require labels',
          gated,
          () => _editGateLabels(gate),
        ),
      ],
    );
  }

  /// Opens the label picker for one of this channel's gates.
  Future<void> _editGateLabels(AccessLabelGate gate) async {
    final picked = await showAccessLabelPicker(
      context: context,
      serverId: widget.serverId,
      gate: gate,
      target: '#${widget.channel.name}',
      initial: _gate(gate).labels.toSet(),
    );
    if (picked == null || !mounted) return;
    await _writeGate(gate, picked);
  }

  Future<void> _setTier(AccessLabelGate gate, String tier) async {
    // A plain tier clears any label gate; Rust authors that op too.
    if (_gate(gate).labels.isNotEmpty &&
        !await confirmClearLabelGate(context,
            channelName: widget.channel.name,
            tier: tier,
            forVisibility: gate == AccessLabelGate.see)) {
      return;
    }
    await _writeGate(gate, GateSetting.tier(tier));
  }

  Future<void> _writeGate(AccessLabelGate gate, GateSetting setting) async {
    try {
      await setting.write(
          serverId: widget.serverId,
          channelId: widget.channel.channelId,
          gate: gate);
    } catch (e) {
      _failed(e);
      return;
    }
    if (!mounted) return;
    setState(() => _channel = setting.on(_channel, gate));
    widget.onChanged?.call();
  }

  void _failed(Object e) {
    if (mounted) {
      HollowToast.show(
          context, friendlyError(e, fallback: "Couldn't update the channel"),
          type: HollowToastType.error);
    }
  }
}
