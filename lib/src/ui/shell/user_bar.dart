import 'package:flutter/material.dart';
import 'package:hollow/src/core/providers/name_color_provider.dart';
import 'package:hollow/src/ui/components/name_text.dart';
import 'package:hollow/src/core/color_utils.dart';
import 'package:hollow/src/ui/animations/hollow_curves.dart';
import 'package:hollow/src/ui/components/overlay_anchor.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/relay_denial_provider.dart';
import 'package:hollow/src/core/providers/room_budget_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/connection_visual.dart';
import 'package:hollow/src/ui/components/hollow_avatar.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/hollow_pressable.dart';
import 'package:hollow/src/ui/components/hollow_tooltip.dart';
import 'package:hollow/src/ui/components/download_icon_button.dart';
import 'package:hollow/src/ui/components/overlay_mic_indicator.dart';
import 'package:hollow/src/ui/components/profile_card_popup.dart';
import 'package:hollow/src/ui/components/status_dot.dart';
import 'package:hollow/src/ui/dialogs/access_key_full_dialog.dart';
import 'package:hollow/src/ui/dialogs/mnemonic_dialog.dart';
import 'package:hollow/src/ui/dialogs/relay_denied_dialog.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// The status line, tappable while the relay refuses our login (the dialog that
/// says why and asks again, the only retry once that is closed) or our access
/// key is full (what to do about it).
Widget _refusalTap(BuildContext context, String? refusal, bool keyFull,
    String label, Widget line) {
  if (refusal == null && !keyFull) return line;
  return HollowPressable(
    subtle: true,
    semanticLabel: '$label, show why',
    onTap: () => refusal != null
        ? showRelayLoginDenial(context, refusal)
        : showAccessKeyFull(context),
    borderRadius: BorderRadius.circular(HollowTheme.of(context).radiusXs),
    child: line,
  );
}

/// Bottom bar in the channel sidebar, showing the local identity and status.
class UserBar extends ConsumerWidget {
  const UserBar({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final identity = ref.watch(identityProvider);
    final selectedServerId = ref.watch(selectedServerProvider);

    final localPeerId = identity.peerId;
    final localProfile = localPeerId != null
        ? ref.watch(profileProvider.select((p) => p[localPeerId]))
        : null;
    final myDisplayName = localPeerId != null
        ? displayNameForPeer(localProfile, localPeerId)
        : '---';

    // MY connection state, the same source the Dock bar uses so both layouts
    // read identically. Never derived from whether OTHER people are online:
    // sitting alone in your own server is still "Online".
    final amInvisible = ref.watch(invisibleModeProvider);
    final overall = ref.watch(overallConnectionProvider);
    var visual = connectionVisual(hollow, overall, invisible: amInvisible);

    // With a server open, its sync pipeline is the more specific thing to
    // report. It only ever REFINES "Online": a stalled sync cannot mean "not
    // connected".
    if (!amInvisible && overall.isOnline && selectedServerId != null) {
      final syncStatus = ref.watch(serverSyncStatusProvider(selectedServerId));
      visual = switch (syncStatus) {
        ServerSyncStatus.syncing => ConnectionVisual(
            label: 'Syncing...',
            color: hollow.textSecondary,
            filled: false,
          ),
        ServerSyncStatus.retrying => ConnectionVisual(
            label: 'Retrying...',
            color: hollow.warning,
            filled: false,
          ),
        ServerSyncStatus.failed => ConnectionVisual(
            label: 'Sync failed',
            color: hollow.error,
            filled: false,
          ),
        ServerSyncStatus.idle ||
        ServerSyncStatus.synced ||
        ServerSyncStatus.connecting =>
          visual,
      };
    }

    final refusal = overall == OverallConnection.refused
        ? ref.watch(relayLoginDenialProvider)
        : null;
    final statusText = visual.label;
    final statusColor = visual.color;
    final statusFilled = visual.filled;

    final roomBudget = ref.watch(roomBudgetProvider);

    return Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        // Its own line, at the bar's leading edge: the sidebar is too narrow
        // to fit it beside the name.
        const Align(
          alignment: AlignmentDirectional.centerStart,
          child: OverlayMicIndicator(
              padding: EdgeInsets.fromLTRB(HollowSpacing.md, HollowSpacing.sm,
                  HollowSpacing.md, HollowSpacing.sm)),
        ),
        if (roomBudget.usage > 0.5)
          _RoomBudgetBar(budget: roomBudget),
        Container(
      // A minimum, not a fixed height: even with the label scale capped below,
      // name and status stacked in a hard box overflow at a large OS text size,
      // which desktop passes through unclamped.
      constraints: const BoxConstraints(minHeight: 52),
      padding: const EdgeInsets.symmetric(horizontal: HollowSpacing.md),
      decoration: BoxDecoration(
        color: hollow.opaqueSurface,
        border: Border(
          top: BorderSide(color: hollow.border),
        ),
      ),
      child: Row(
        children: [
          if (localPeerId != null)
            HollowAvatar(peerId: localPeerId, size: 32)
          else
            Container(
              width: 32,
              height: 32,
              decoration: BoxDecoration(
                color: hollow.elevated,
                borderRadius: BorderRadius.circular(hollow.avatarRadius(32)),
              ),
            ),

          const SizedBox(width: HollowSpacing.sm),

          Expanded(
            child: HollowTooltip(
              message: 'Your profile and status',
              child: HollowPressable(
                borderRadius: BorderRadius.circular(hollow.radiusMd),
                onTap: () {
                  if (localPeerId != null) {
                    // The card's bottom edge sits just above the user bar,
                    // re-read on resize so it stays there (issue #54).
                    showProfileCardPopup(
                      context: context,
                      ref: ref,
                      peerId: localPeerId,
                      anchorOf: () {
                        final pos = overlayAnchorOf(context);
                        return Offset(pos.dx, pos.dy - 8);
                      },
                      anchorBottom: true,
                    );
                  }
                },
                padding: const EdgeInsets.symmetric(
                  vertical: HollowSpacing.xs,
                ),
                // Fixed-height chrome, so the label scale is capped and the two
                // lines stay in the bar at high OS text size.
                child: MediaQuery.withClampedTextScaling(
                  maxScaleFactor: 1.3,
                  child: Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    NameText(
                      myDisplayName,
                      paint: ref.chosenNamePaintOf(
                              ref.watch(ownNameMasterProvider), hollow) ??
                          NamePaint([hollow.textPrimary]),
                      style: HollowTypography.label,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                    _refusalTap(
                      context,
                      refusal,
                      overall == OverallConnection.keyFull,
                      statusText,
                      Row(
                      children: [
                        StatusDot(
                          color: statusColor,
                          size: 7,
                          // Shape cue: only a settled "Online" is a solid disc,
                          // and the adjacent status word labels the rest.
                          filled: statusFilled,
                          semanticLabel: statusText,
                        ),
                        const SizedBox(width: HollowSpacing.xs),
                        // A bare Text here overflows the sidebar once the OS
                        // text size grows a long status past the room left
                        // beside the avatar and the trailing icons.
                        Flexible(
                          child: Text(
                            statusText,
                            style: HollowTypography.caption.copyWith(
                              color: hollow.textSecondary,
                            ),
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                          ),
                        ),
                      ],
                    ),
                    ),
                  ],
                ),
                ),
              ),
            ),
          ),

          const DownloadIconButton(),
          const SizedBox(width: HollowSpacing.xs),
          HollowIconButton(
            icon: LucideIcons.settings,
            label: 'Settings',
            selected: ref.watch(settingsTabOpenProvider),
            onPressed: () => toggleSettings(ref.read),
          ),
          if (identity.mnemonic != null) ...[
            const SizedBox(width: HollowSpacing.xs),
            HollowIconButton(
              icon: LucideIcons.keyRound,
              label: 'Recovery phrase',
              onPressed: () => showMnemonicDialog(context, identity.mnemonic!),
            ),
          ],
        ],
      ),
    ),
      ],
    );
  }
}

class _RoomBudgetBar extends StatelessWidget {
  final RoomBudget budget;
  const _RoomBudgetBar({required this.budget});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    // Not a control, so never the accent: grey until it is a problem.
    final color = budget.isAtLimit
        ? hollow.error
        : budget.isNearLimit
            ? hollow.warning
            : hollow.textTertiary;

    return HollowTooltip(
      message: '${budget.joined} / ${budget.limit} connections used',
      child: Container(
        height: 3,
        decoration: BoxDecoration(
          color: hollow.border,
        ),
        alignment: Alignment.centerLeft,
        child: FractionallySizedBox(
          widthFactor: budget.usage.clamp(0.0, 1.0),
          child: AnimatedContainer(
            duration: HollowDurations.slow,
            decoration: BoxDecoration(
              color: color,
              borderRadius: BorderRadius.horizontal(
                right: Radius.circular(hollow.radiusXs),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
