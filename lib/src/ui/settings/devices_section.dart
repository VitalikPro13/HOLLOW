
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/roster_provider.dart';
import 'package:hollow/src/rust/api/roster.dart' as roster_api;
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_badge.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/hollow_menu.dart';
import 'package:hollow/src/ui/components/overlay_anchor.dart';
import 'package:hollow/src/ui/dialogs/device_link_dialog.dart';
import 'package:hollow/src/ui/shell/roster_lock.dart' show rosterDateLabel;
import 'package:hollow/src/ui/settings/device_management_shared.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/sync_check_card.dart';
import 'package:hollow/src/core/peer_id_label.dart';
import 'package:hollow/src/ui/components/peer_id_text.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// Settings > Devices: the devices on this identity, linking another, and the
/// sync check and list reset for when devices disagree.
class DevicesCategoryView extends ConsumerStatefulWidget {
  const DevicesCategoryView({super.key});

  @override
  ConsumerState<DevicesCategoryView> createState() =>
      _DevicesCategoryViewState();
}

class _DevicesCategoryViewState extends ConsumerState<DevicesCategoryView> {
  /// Reveals the offline, unlabelled ghosts left by past re-link cycles.
  bool _showAll = false;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) => refreshMyDevices(ref));
  }

  @override
  Widget build(BuildContext context) {
    final devices = ref.watch(myDevicesProvider);
    final ghosts = devices.where((d) => !deviceIsActive(d)).length;
    final shown = _showAll ? devices : devices.where(deviceIsActive).toList();
    final roster = ref.watch(rosterStatusProvider).valueOrNull;
    final waiting = roster?.devices.where((d) => d.state == 'pending').toList() ?? const [];
    final removed = roster?.devices.where((d) => d.state == 'removed').toList() ?? const [];

    return SettingsPage(
      title: 'Devices',
      intro: devices.length <= 1
          ? "Only this device is linked. Link another to sync your messages, "
              "friends and profile."
          : "Every device here reads your messages. Remove one you lost and "
              "it can't any more.",
      children: [
        SettingsSection(
          title: 'Your devices',
          children: [
            for (final d in shown) _DeviceRow(key: ValueKey(d.peerId), device: d),
            if (ghosts > 0)
              Align(
                alignment: Alignment.centerLeft,
                child: HollowButton.ghost(
                  compact: true,
                  onPressed: () => setState(() => _showAll = !_showAll),
                  child: Text(
                      _showAll ? 'Hide old devices' : 'Show all ($ghosts offline)'),
                ),
              ),
            for (final d in waiting)
              _WaitingDeviceRow(
                key: ValueKey('waiting-${d.devicePeerId}'),
                device: d,
                joinsByWaiting: roster?.backupWait ?? true,
              ),
            SettingsRow(
              title: 'Link another device',
              subtitle: "Show a code here, type it on the new device. Keep both "
                  "online until it's done.",
              // As the waiting row above it: under the text once beside it the
              // text would break inside words.
              stackWhenNarrow: true,
              stackLeadShare: 0.6,
              trailing: HollowDialogActionRow(
                leadingCount: 0,
                children: [
                  HollowButton.filled(
                    compact: !SettingsDensity.touchOf(context),
                    touch: SettingsDensity.touchOf(context),
                    onPressed: () =>
                        showDeviceLinkDialog(context, mode: DeviceLinkMode.showCode),
                    child: const Text('Link a device'),
                  ),
                ],
              ),
            ),
          ],
        ),
        if (removed.isNotEmpty)
          SettingsSection(
            title: 'Removed devices',
            children: [
              for (final d in removed)
                SettingsRow(
                  key: ValueKey('removed-${d.devicePeerId}'),
                  title: _rosterDeviceTitle(ref, d.devicePeerId),
                  subtitle: 'Gets nothing of yours. Only your recovery phrase '
                      'can bring it back.',
                ),
            ],
          ),
        SettingsAdvanced(
          children: [
            const SyncCheckCard(),
            SettingsRow(
              title: 'Reset the device list',
              subtitle: 'Removes every other device. Use it when old '
                  "devices won't go away.",
              trailing: HollowButton.outline(
                danger: true,
                compact: true,
                onPressed: () => resetDeviceListsFlow(context),
                child: const Text('Reset list'),
              ),
            ),
          ],
        ),
      ],
    );
  }
}

/// One device: what it is, its short id and whether it is reachable. Removing
/// a device lives behind More, never a red icon at rest.
class _DeviceRow extends ConsumerWidget {
  final MyDevice device;
  const _DeviceRow({super.key, required this.device});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final buttonSize = SettingsDensity.touchOf(context) ? 44.0 : 32.0;
    return SettingsRow(
      title: deviceTitle(device),
      titleTrailing:
          device.isThisDevice ? const HollowBadge('This device') : null,
      leading: _DeviceKindTile(device: device),
      subtitleWidget: Row(
        crossAxisAlignment: CrossAxisAlignment.baseline,
        textBaseline: TextBaseline.alphabetic,
        children: [
          // A device titled by its id already shows it once.
          if (deviceTitle(device) != shortPeerLabel(device.peerId)) ...[
            Flexible(
              child: PeerIdText(
                device.peerId,
                style: HollowTypography.monoSmall
                    .copyWith(color: hollow.textSecondary),
              ),
            ),
            const Text(' · '),
          ],
          Text(
            device.online ? 'online' : 'offline',
            style: device.online ? TextStyle(color: hollow.success) : null,
          ),
        ],
      ),
      trailing: device.isThisDevice
          ? HollowIconButton(
              icon: LucideIcons.pencil,
              label: 'Rename this device',
              size: buttonSize,
              onPressed: () => renameDeviceFlow(context, ref, device),
            )
          : Builder(
              builder: (buttonContext) => HollowIconButton(
                icon: LucideIcons.ellipsis,
                label: 'More options for ${deviceTitle(device)}',
                tooltip: 'More',
                size: buttonSize,
                onPressed: () => showHollowMenu(
                  context: buttonContext,
                  anchor: overlayAnchorOf(
                    buttonContext,
                    localOffset: Offset(buttonContext.size?.width ?? 0,
                        (buttonContext.size?.height ?? 0) + HollowSpacing.xs),
                  ),
                  alignEnd: true,
                  builder: (_, _) => [
                    // Pulls FROM that device, which is why ours has no such row.
                    HollowMenuItem(
                      icon: LucideIcons.refreshCw,
                      label: 'Sync servers and friends from this device',
                      enabled: device.online,
                      onTap: () => syncFromDeviceFlow(context, ref, device),
                    ),
                    HollowMenuItem(
                      icon: LucideIcons.pencil,
                      label: 'Rename',
                      onTap: () => renameDeviceFlow(context, ref, device),
                    ),
                    const HollowMenuDivider(),
                    HollowMenuItem(
                      icon: LucideIcons.trash2,
                      label: 'Remove device',
                      isDanger: true,
                      onTap: () => removeDeviceFlow(context, ref, device),
                    ),
                  ],
                ),
              ),
            ),
    );
  }
}

String _rosterDeviceTitle(WidgetRef ref, String id) =>
    deviceGivenName(id,
        labels: ref.watch(deviceLabelProvider),
        kinds: ref.watch(deviceKindProvider)) ??
    shortPeerLabel(id);

/// A device that asks to join: restored from a backup, or cut off by a recovery
/// (named so). Unless the phrase turned it off, it joins on its own once seven
/// days pass with nobody refusing it.
class _WaitingDeviceRow extends ConsumerStatefulWidget {
  final roster_api.RosterDevice device;
  final bool joinsByWaiting;
  const _WaitingDeviceRow({
    super.key,
    required this.device,
    required this.joinsByWaiting,
  });

  @override
  ConsumerState<_WaitingDeviceRow> createState() => _WaitingDeviceRowState();
}

class _WaitingDeviceRowState extends ConsumerState<_WaitingDeviceRow> {
  bool? _approving;

  Future<void> _answer(bool approve) async {
    setState(() => _approving = approve);
    try {
      final id = widget.device.devicePeerId;
      await (approve
          ? roster_api.approveDevice(devicePeerId: id)
          : roster_api.refuseDevice(devicePeerId: id));
      ref.read(pendingDeviceAsksProvider.notifier).answered(id);
    } catch (e) {
      if (mounted) {
        HollowToast.show(context, friendlyError(e), type: HollowToastType.error);
      }
    } finally {
      if (mounted) setState(() => _approving = null);
    }
  }

  /// A device the recovery cut off was cut off because someone else may hold it:
  /// letting it back in hands that holder our messages, so it takes a second step.
  Future<void> _approve() async {
    if (widget.device.cutOffAtMs == null) return _answer(true);
    final id = widget.device.devicePeerId;
    final name = deviceGivenName(id,
            labels: ref.read(deviceLabelProvider), kinds: ref.read(deviceKindProvider)) ??
        shortPeerLabel(id);
    const risk = ' If you approve it, whoever holds it gets your messages again, '
        'including everything sent since the recovery. Approve it only if you '
        'have it with you.';
    final approved = await showHollowConfirm(
      context: context,
      title: 'Let this device back in?',
      message: widget.device.cutOff == 'ours'
          ? 'Your recovery phrase cut $name off in case someone else holds it.$risk'
          : '$name may be one of your old devices, or a copy someone else holds.$risk',
      confirmLabel: 'Approve',
      destructive: true,
      onConfirm: () => roster_api.approveDevice(devicePeerId: id),
    );
    if (approved) ref.read(pendingDeviceAsksProvider.notifier).answered(id);
  }

  @override
  Widget build(BuildContext context) {
    final seen = widget.device.firstSeenMs;
    final joins = seen == null || !widget.joinsByWaiting
        ? null
        : DateTime.fromMillisecondsSinceEpoch(seen.toInt()).add(const Duration(days: 7));
    final cutOff = widget.device.cutOffAtMs;
    final String subtitle;
    if (cutOff != null) {
      // HOL-SEC-229: never a restored backup, and approving it here is the one way back.
      final cut = rosterDateLabel(context, DateTime.fromMillisecondsSinceEpoch(cutOff.toInt()));
      final again = joins == null ? '' : ' If nobody refuses it, it joins again on ${rosterDateLabel(context, joins)}.';
      subtitle = widget.device.cutOff == 'ours'
          ? 'Your recovery phrase cut it off on $cut. Approve it only if you '
              'have it with you.$again'
          : 'Your recovery phrase cut off your old devices on $cut. It may be '
              'one of them, or a copy someone else has. Approve it only if you '
              'have it with you.$again';
    } else {
      subtitle = joins == null
          ? 'Restored from a backup. It asks to join your identity.'
          : 'Restored from a backup. It joins on ${rosterDateLabel(context, joins)} '
              'unless you refuse it.';
    }
    final id = widget.device.devicePeerId;
    final title = _rosterDeviceTitle(ref, id);
    final touch = SettingsDensity.touchOf(context);
    return SettingsRow(
      title: title,
      // One line beside its badge: a name ellipsizes, an id keeps its ending.
      titleWidget: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Flexible(
            child: title == shortPeerLabel(id)
                ? PeerIdText(id,
                    style: HollowTypography.mono.copyWith(color: HollowTheme.of(context).textPrimary))
                : Text(title, maxLines: 1, overflow: TextOverflow.ellipsis),
          ),
          const SizedBox(width: HollowSpacing.sm),
          const HollowBadge('Waiting'),
        ],
      ),
      leading: const _KindTile(LucideIcons.monitorSmartphone),
      subtitle: subtitle,
      // Beside a three-line explanation the buttons leave it a word a line on a
      // phone; short of three fifths of the row they go below it.
      stackWhenNarrow: true,
      stackLeadShare: 0.6,
      trailingTop: true,
      // One line when both fit, else full width, as a dialog's actions do.
      trailing: HollowDialogActionRow(
        leadingCount: 0,
        children: [
          HollowButton.ghost(
            compact: !touch,
            touch: touch,
            onPressed: _approving != null ? null : () => _answer(false),
            loading: _approving == false,
            child: const Text('Refuse'),
          ),
          HollowButton.outline(
            compact: !touch,
            touch: touch,
            onPressed: _approving != null ? null : _approve,
            loading: _approving == true,
            child: const Text('Approve'),
          ),
        ],
      ),
    );
  }
}

/// The device-kind tile: a sibling that has not said what it is yet takes the
/// generic mark.
class _DeviceKindTile extends StatelessWidget {
  final MyDevice device;
  const _DeviceKindTile({required this.device});

  @override
  Widget build(BuildContext context) => _KindTile(switch (device.kind) {
        'phone' => LucideIcons.smartphone,
        'desktop' => LucideIcons.monitor,
        _ => LucideIcons.monitorSmartphone,
      });
}

class _KindTile extends StatelessWidget {
  final IconData icon;
  const _KindTile(this.icon);

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Container(
      width: 32,
      height: 32,
      decoration: BoxDecoration(
        color: hollow.elevated,
        borderRadius: BorderRadius.circular(hollow.radiusMd),
      ),
      child: Icon(icon, size: 16, color: hollow.textSecondary),
    );
  }
}
