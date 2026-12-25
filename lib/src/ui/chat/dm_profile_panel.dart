import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/brand_icons.dart';
import 'package:hollow/src/core/color_utils.dart';
import 'package:hollow/src/core/models/showcase_board.dart';
import 'package:hollow/src/core/providers/banner_provider.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/layout_prefs_provider.dart';
import 'package:hollow/src/core/providers/local_nickname_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/profile_anim_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/saved_messages_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/ui/storage_node/node_link_status.dart';
import 'package:hollow/src/ui/storage_node/storage_node_copy.dart';
import 'package:hollow/src/core/providers/showcase_assets_provider.dart';
import 'package:hollow/src/core/providers/support_marks_provider.dart';
import 'package:hollow/src/core/providers/verified_peers_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/animated_gif_image.dart';
import 'package:hollow/src/ui/components/hollow_avatar.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/hollow_menu.dart';
import 'package:hollow/src/ui/components/hollow_section_header.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/overlay_anchor.dart';
import 'package:hollow/src/ui/components/panel_resize_handle.dart';
import 'package:hollow/src/ui/components/profile_card_body.dart';
import 'package:hollow/src/ui/components/showcase_blocks.dart';
import 'package:hollow/src/ui/components/status_dot.dart';
import 'package:hollow/src/ui/dialogs/profile_dialog.dart';
import 'package:hollow/src/ui/dialogs/report_user_dialog.dart';
import 'package:hollow/src/ui/dialogs/verify_contact_dialog.dart';
import 'package:hollow/src/ui/dialogs/confirm_remove_friend.dart';
import 'package:hollow/src/ui/components/name_text.dart';
import 'package:hollow/src/core/providers/name_color_provider.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:url_launcher/url_launcher.dart';

/// The ring of panel colour that lifts the avatar off the banner.
const double _kAvatarRing = HollowSpacing.xs;

/// Nickname, mute and More: three 32 px buttons, [HollowSpacing.xs] apart.
const double _kActionsWidth = 3 * 32 + 2 * HollowSpacing.xs;

/// Below this content width the Encryption row puts Verify under its text.
const double _kVerificationStackWidth = 220;

/// The avatar scales with the banner, 72 at the default width, so a narrow
/// panel never pushes it into the icon strip.
double _avatarSizeFor(double width) => (width * 0.26).clamp(48.0, 88.0);

/// The person you are talking to, on the right of a DM, built like a server's
/// member panel and sharing its width and seam.
///
/// Identity first, then what they chose to share, then whether you have
/// verified them. Block and Report wait in the More menu, never at rest.
class DmProfilePanel extends ConsumerWidget {
  final String peerId;

  /// The most the pane can spare. The saved width yields to it and is kept.
  final double maxWidth;

  const DmProfilePanel(
      {super.key, required this.peerId, this.maxWidth = double.infinity});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final saved = ref.watch(memberPanelWidthProvider);
    final width = math.min(saved, maxWidth);
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        PanelResizeHandle(
          label: 'Resize the profile panel',
          panelOnRight: true,
          width: width,
          onResize: (w) {
            // Asking for more than fits must not save the smaller shown width.
            if (saved > maxWidth && w >= width) return;
            ref
                .read(memberPanelWidthProvider.notifier)
                .setWidth(math.min(w, maxWidth));
          },
          onReset: () => ref.read(memberPanelWidthProvider.notifier).reset(),
        ),
        SizedBox(width: width, child: _Panel(peerId: peerId, width: width)),
      ],
    );
  }
}

class _Panel extends ConsumerWidget {
  final String peerId;
  final double width;

  const _Panel({required this.peerId, required this.width});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    // Block, report, verification and the profile all key on the MASTER.
    final master = ref.watch(deviceLinkProvider).identityOf(peerId);
    final profile = ref.watch(profileProvider.select((p) => p[peerId]));
    final localNick = ref.watch(localNicknameProvider)[peerId];
    final savedId = ref.watch(savedMessagesPeerIdProvider);
    final isSaved = savedId != null && master == savedId;
    final verifiedTwitch = ref.watch(twitchLoginProvider(peerId));

    // Their own name: under our private nickname it shows what everyone else sees.
    final profileName = publicNameForPeer(profile, peerId);
    final hasNick = localNick != null && localNick.isNotEmpty;
    final status = profile?.status ?? '';
    final aboutMe = profile?.aboutMe ?? '';
    final board = ShowcaseBoard.decode(profile?.showcaseBoard);
    final nowPlaying = [...board.left, ...board.right]
        .where((b) => b.type == ShowcaseBlockType.nowPlaying)
        .firstOrNull;

    final bannerHeight = width / 2.5;
    final avatarSize = _avatarSizeFor(width);
    final avatarLeft = HollowSpacing.lg - _kAvatarRing;
    final avatarTop = bannerHeight - avatarSize / 2 - _kAvatarRing;
    // Too narrow for avatar and strip side by side: the strip moves under the
    // name instead of sliding beneath the avatar.
    final actionsBeside = avatarLeft +
            avatarSize +
            2 * _kAvatarRing +
            HollowSpacing.lg +
            _kActionsWidth +
            HollowSpacing.md <=
        width;
    final actions = isSaved ? null : _Actions(peerId: peerId, master: master);

    final sections = <Widget>[
      // First, so a long About never pushes it out of view.
      if (!isSaved && ref.watch(nodeLinkShownProvider(master)))
        _Section(
          title: kNodeLinkSection,
          child: NodeLinkSummary(peerId: peerId),
        ),
      if (aboutMe.isNotEmpty)
        _Section(
          title: 'About Me',
          child: Text(
            aboutMe,
            style: HollowTypography.body.copyWith(color: hollow.textPrimary),
          ),
        ),
      if (nowPlaying != null)
        _Section(
          title: 'Now Playing',
          child: ShowcaseGameRow(
            block: nowPlaying,
            assets:
                ref.watch(showcaseAssetsProvider(peerId)).valueOrNull ??
                    const {},
          ),
        ),
      if (!isSaved) _Section(title: 'Encryption', child: _Verification(master)),
    ];

    return ColoredBox(
      color: hollow.surface,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          SizedBox(
            height: bannerHeight + avatarSize / 2 + _kAvatarRing,
            child: Stack(
              children: [
                Positioned(
                  left: 0,
                  right: 0,
                  top: 0,
                  height: bannerHeight,
                  child: _Banner(peerId: peerId, height: bannerHeight),
                ),
                Positioned(
                  left: avatarLeft,
                  top: avatarTop,
                  child: _RingedAvatar(peerId: peerId, size: avatarSize),
                ),
                if (actions != null && actionsBeside)
                  Positioned(
                    right: HollowSpacing.md,
                    top: bannerHeight + HollowSpacing.sm,
                    child: actions,
                  ),
              ],
            ),
          ),
          Padding(
            padding: const EdgeInsets.fromLTRB(
                HollowSpacing.lg, HollowSpacing.md, HollowSpacing.lg, 0),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                NameText(
                  hasNick ? localNick : profileName,
                  paint: ref.chosenNamePaintOf(master, hollow) ??
                      NamePaint([hollow.textPrimary]),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: HollowTypography.heading,
                ),
                if (hasNick)
                  Text(
                    profileName,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: HollowTypography.caption
                        .copyWith(color: hollow.textTertiary),
                  ),
                if (status.isNotEmpty) ...[
                  const SizedBox(height: HollowSpacing.xs),
                  Text(
                    status,
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                    style: HollowTypography.bodySmall
                        .copyWith(color: hollow.textSecondary),
                  ),
                ],
                // VERIFIED accounts only: the profile's own `twitch_username`
                // is a self-declaration and draws nothing.
                if (verifiedTwitch != null) ...[
                  const SizedBox(height: HollowSpacing.sm),
                  _TwitchBadge(login: verifiedTwitch),
                ],
              ],
            ),
          ),
          if (actions != null && !actionsBeside)
            // The first glyph lines up with the name: a 20 px icon sits 6 px
            // inside its 32 px button.
            Padding(
              padding: const EdgeInsets.only(
                left: HollowSpacing.lg - HollowSpacing.xs - HollowSpacing.xxs,
                top: HollowSpacing.sm,
              ),
              child: Align(alignment: Alignment.centerLeft, child: actions),
            ),
          Expanded(
            child: ListView(
              padding: const EdgeInsets.fromLTRB(HollowSpacing.lg,
                  HollowSpacing.xl, HollowSpacing.lg, HollowSpacing.lg),
              children: [
                for (var i = 0; i < sections.length; i++) ...[
                  if (i > 0) const SizedBox(height: HollowSpacing.xl),
                  sections[i],
                ],
              ],
            ),
          ),
          Padding(
            padding: const EdgeInsets.only(
                left: HollowSpacing.md,
                right: HollowSpacing.md,
                bottom: HollowSpacing.md),
            child: HollowButton.ghost(
              expand: true,
              onPressed: () => showProfileDialog(context, peerId: peerId),
              child: const Text('View full profile'),
            ),
          ),
        ],
      ),
    );
  }
}

class _Section extends StatelessWidget {
  final String title;
  final Widget child;

  const _Section({required this.title, required this.child});

  @override
  Widget build(BuildContext context) => Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [HollowSectionHeader(title, dense: true), child],
      );
}

/// The person's banner, or a flat tone of their colour when they have none.
class _Banner extends ConsumerWidget {
  final String peerId;
  final double height;

  const _Banner({required this.peerId, required this.height});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final bytes = watchAnimatedBanner(ref, peerId) ??
        ref.watch(bannerProvider(peerId)).valueOrNull;
    final hsl = HSLColor.fromColor(colorFromId(peerId));
    final flat = ColoredBox(
      color: hsl.withSaturation(0.35).withLightness(0.28).toColor(),
    );
    if (bytes == null || bytes.isEmpty) return flat;
    return AnimatedGifImage(
      bytes: bytes,
      height: height,
      width: double.infinity,
      fit: BoxFit.cover,
      errorWidget: flat,
    );
  }
}

class _RingedAvatar extends ConsumerWidget {
  final String peerId;
  final double size;

  const _RingedAvatar({required this.peerId, required this.size});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final online = identityIsOnline(ref, peerId);
    return Stack(
      clipBehavior: Clip.none,
      children: [
        Container(
          padding: const EdgeInsets.all(_kAvatarRing),
          decoration: BoxDecoration(
            color: hollow.surface,
            borderRadius: BorderRadius.circular(
                hollow.avatarRadius(size, ring: _kAvatarRing)),
          ),
          child: HollowAvatar(peerId: peerId, size: size, animate: true),
        ),
        Positioned(
          right: hollow.avatarDotInset(size),
          bottom: hollow.avatarDotInset(size),
          child: Container(
            padding: const EdgeInsets.all(HollowSpacing.xxs),
            decoration:
                BoxDecoration(color: hollow.surface, shape: BoxShape.circle),
            child: StatusDot(
              color: online ? hollow.success : hollow.textSecondary,
              size: HollowSpacing.md,
              filled: online,
              semanticLabel: online ? 'Online' : 'Offline',
            ),
          ),
        ),
      ],
    );
  }
}

/// Nickname, mute and the More menu. Block and Report live in the menu.
class _Actions extends ConsumerWidget {
  final String peerId;
  final String master;

  const _Actions({required this.peerId, required this.master});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final localNick = ref.watch(localNicknameProvider)[peerId];
    final notifying = ref.watch(notificationSettingsProvider
        .select((s) => s.dmEnabled[peerId] ?? true));
    // Nothing of theirs can notify us while blocked; the phone header agrees.
    final blocked = ref.watch(peerBlockedProvider(master));
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        HollowIconButton(
          icon: LucideIcons.tag,
          label: (localNick?.isNotEmpty ?? false)
              ? 'Edit nickname'
              : 'Set nickname',
          onPressed: () => showLocalNicknameDialog(context, ref, peerId,
              currentNickname: localNick ?? ''),
        ),
        if (!blocked) ...[
          const SizedBox(width: HollowSpacing.xs),
          HollowIconButton(
            icon: notifying ? LucideIcons.bell : LucideIcons.bellOff,
            label: notifying ? 'Mute notifications' : 'Unmute notifications',
            selected: !notifying,
            onPressed: () => ref
                .read(notificationSettingsProvider.notifier)
                .setDmEnabled(peerId, !notifying),
          ),
        ],
        const SizedBox(width: HollowSpacing.xs),
        Builder(
          builder: (buttonContext) => HollowIconButton(
            icon: LucideIcons.moreHorizontal,
            label: 'More',
            onPressed: () => _openMenu(buttonContext, ref),
          ),
        ),
      ],
    );
  }

  void _openMenu(BuildContext buttonContext, WidgetRef ref) {
    final box = buttonContext.findRenderObject() as RenderBox?;
    if (box == null) return;
    final profile = ref.read(profileProvider)[peerId];
    final name = displayNameForPeer(profile, peerId);
    final isFriend = ref.read(friendsProvider)[peerId]?.status == 'accepted';
    final isBlocked = ref.read(blockedUsersProvider).contains(master);
    showHollowMenu(
      context: buttonContext,
      anchor: overlayAnchorOf(buttonContext,
          localOffset: Offset(box.size.width, box.size.height)),
      alignEnd: true,
      builder: (menuContext, _) => [
        HollowMenuItem(
          icon: LucideIcons.copy,
          label: 'Copy user ID',
          onTap: () async {
            await Clipboard.setData(ClipboardData(text: master));
            if (buttonContext.mounted) {
              HollowToast.show(buttonContext, 'User ID copied',
                  type: HollowToastType.success);
            }
          },
        ),
        if (isFriend)
          HollowMenuItem(
            icon: LucideIcons.userMinus,
            label: 'Remove friend',
            onTap: () => confirmRemoveFriend(buttonContext, ref,
                peerId: peerId, name: name),
          ),
        const HollowMenuDivider(),
        HollowMenuItem(
          icon: LucideIcons.ban,
          label: isBlocked ? 'Unblock' : 'Block',
          isDanger: !isBlocked,
          onTap: isBlocked
              ? () => unblockUser(buttonContext, masterId: master)
              : () => confirmAndBlockUser(buttonContext,
                  masterId: master, displayName: name),
        ),
        HollowMenuItem(
          icon: LucideIcons.flag,
          label: 'Report',
          isDanger: true,
          onTap: () => showReportUserDialog(buttonContext,
              masterId: master, displayName: name),
        ),
      ],
    );
  }
}

/// Encrypted is a given; whether you have checked it is the one thing to do.
class _Verification extends ConsumerWidget {
  final String master;

  const _Verification(this.master);

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hollow = HollowTheme.of(context);
    final verified = ref.watch(isPeerVerifiedProvider(master));
    void open() => showVerifyContactDialog(context, peerId: master);
    final button = verified
        ? HollowButton.ghost(
            compact: true,
            onPressed: open,
            child: const Text('View'),
          )
        : HollowButton.outline(
            compact: true,
            onPressed: open,
            child: const Text('Verify'),
          );
    final text = Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          verified ? 'Verified' : 'Not verified yet',
          style: HollowTypography.label.copyWith(
              color: verified ? hollow.success : hollow.textPrimary),
        ),
        Text(
          'End-to-end encrypted',
          style: HollowTypography.caption.copyWith(color: hollow.textTertiary),
        ),
      ],
    );
    return LayoutBuilder(builder: (context, constraints) {
      final stacked = constraints.maxWidth < _kVerificationStackWidth;
      return Row(
        crossAxisAlignment:
            stacked ? CrossAxisAlignment.start : CrossAxisAlignment.center,
        children: [
          Icon(
            verified ? LucideIcons.shieldCheck : LucideIcons.shield,
            size: 20,
            color: verified ? hollow.success : hollow.textSecondary,
          ),
          const SizedBox(width: HollowSpacing.md),
          Expanded(
            child: stacked
                ? Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      text,
                      const SizedBox(height: HollowSpacing.sm),
                      button,
                    ],
                  )
                : text,
          ),
          if (!stacked) ...[
            const SizedBox(width: HollowSpacing.sm),
            button,
          ],
        ],
      );
    });
  }
}

class _TwitchBadge extends StatelessWidget { // design-ignore: Twitch brand mark, drawn only from a verified credential
  final String login;

  const _TwitchBadge({required this.login});

  @override
  Widget build(BuildContext context) { // design-ignore: Twitch's brand purple, rendered only from a verified credential
    const purple = Color(0xFF9146FF); // design-ignore: Twitch brand colour
    final hollow = HollowTheme.of(context);
    return GestureDetector(
      onTap: () => launchUrl(
        Uri.parse('https://twitch.tv/$login'),
        mode: LaunchMode.externalApplication,
      ),
      child: Container(
        padding: const EdgeInsets.symmetric(
          horizontal: HollowSpacing.sm,
          vertical: HollowSpacing.xxs,
        ),
        decoration: BoxDecoration(
          color: purple.withValues(alpha: 0.12),
          borderRadius: BorderRadius.circular(hollow.radiusXs),
        ),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            const Icon(BrandIcons.twitch, size: 14, color: purple),
            const SizedBox(width: HollowSpacing.xs),
            Text(
              login,
              style: HollowTypography.caption.copyWith(
                color: purple,
                fontWeight: FontWeight.w500,
              ),
            ),
          ],
        ),
      ),
    );
  }
}
