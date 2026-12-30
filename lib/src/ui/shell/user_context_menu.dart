import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/ui/shell/voice_move.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/composer_insert_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/dm_navigation.dart';
import 'package:hollow/src/core/providers/favourite_friends_provider.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/local_nickname_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/core/providers/verified_peers_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/role_hierarchy.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/call/call_actions.dart';
import 'package:hollow/src/ui/chat/channel_chat_pane.dart';
import 'package:hollow/src/ui/components/hollow_menu.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/profile_card_popup.dart';
import 'package:hollow/src/ui/dialogs/confirm_remove_friend.dart';
import 'package:hollow/src/ui/dialogs/report_user_dialog.dart';
import 'package:hollow/src/ui/dialogs/verify_contact_dialog.dart';
import 'package:hollow/src/ui/settings/manage_member_dialog.dart';
import 'package:hollow/src/ui/settings/moderation_dialogs.dart';
import 'package:hollow/src/ui/settings/stream_overlay/overlay_tick.dart';
import 'package:hollow/src/ui/components/hollow_slider.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// The right-click menu for a person (issue #61).
///
/// ONE menu behind every surface that shows a user: the member panel, a sender
/// in chat, a voice participant row, a DM tile. Left click still opens the
/// profile card, which is an identity surface a list of text rows cannot
/// replace, so the menu carries "Profile" as its first row instead.
///
/// Everything about a PERSON is master-keyed (friendship, blocking, verified
/// contacts, roles, nicknames), and [peerId] may arrive as either form, so it is
/// collapsed through the resolver first. Per-peer call volume stays
/// device-keyed, because it is a property of an audio stream: [routablePeerId].

/// Which surface opened the menu. Rows that make sense in only one place hang
/// off this rather than off a pile of booleans.
enum UserMenuSurface {
  /// Member panel, chat sender, anywhere with no extra context.
  generic,

  /// A DM row in the home sidebar: adds the conversation and friendship rows.
  dmTile,

  /// A voice channel participant row: adds the per-peer volume slider.
  voice,
}

/// Opens the user menu for [peerId] at [anchor], in overlay space.
///
/// [serverId] unlocks the moderation rows, so pass it from any server-scoped
/// surface. [routablePeerId] is the device id a voice row is keyed by.
void showUserContextMenu({
  required BuildContext context,
  required WidgetRef ref,
  required String peerId,
  required Offset anchor,
  String? serverId,
  String? nickname,
  String? role,
  List<crdt_api.LabelFfi>? labels,
  UserMenuSurface surface = UserMenuSurface.generic,
  String? routablePeerId,
}) {
  final openChannel = openChannelAt(context, ref);
  showHollowMenu(
    context: context,
    anchor: anchor,
    // menuRef is deliberately NOT named `ref`: it dies with the menu, while
    // actions run AFTER the menu closes and need the caller's longer-lived ref.
    // Shadowing it makes every row silently do nothing
    // (test/menu_builder_ref_guard_test.dart).
    builder: (_, menuRef) => userMenuEntries(
      context: context,
      menuRef: menuRef,
      ref: ref,
      peerId: peerId,
      anchor: anchor,
      serverId: serverId,
      nickname: nickname,
      role: role,
      labels: labels,
      surface: surface,
      routablePeerId: routablePeerId,
      openChannel: openChannel,
    ),
  );
}

/// The channel whose composer a menu opened at [context] types into.
///
/// Read when the menu opens, never from the menu's own ref: that one sits above
/// a split and knows only the left pane. The chat around [context] decides first:
/// a meeting's is open with no channel selected.
({String serverId, String channelId})? openChannelAt(
    BuildContext context, WidgetRef ref) {
  final chat = context.findAncestorWidgetOfExactType<ChannelChatPane>();
  if (chat != null) return (serverId: chat.serverId, channelId: chat.channelId);
  final serverId = ref.read(selectedServerProvider);
  final channelId = ref.read(selectedChannelProvider);
  if (serverId == null || channelId == null) return null;
  return (serverId: serverId, channelId: channelId);
}

/// The rows, exposed for tests.
///
/// [menuRef] watches live state for display and dies with the menu; every action
/// uses [ref], the caller's. [context] is the caller's too, so a dialog opened
/// by a row is parented above the menu rather than under a closing route.
/// [openChannel] is [openChannelAt] of where the menu opened.
List<HollowMenuEntry> userMenuEntries({
  required BuildContext context,
  required WidgetRef menuRef,
  required WidgetRef ref,
  required String peerId,
  required Offset anchor,
  String? serverId,
  String? nickname,
  String? role,
  List<crdt_api.LabelFfi>? labels,
  UserMenuSurface surface = UserMenuSurface.generic,
  String? routablePeerId,
  required ({String serverId, String channelId})? openChannel,
}) {
  final master = menuRef.watch(deviceLinkProvider).identityOf(peerId);
  final myMaster = menuRef.watch(identityProvider).peerId;
  final isSelf = master == myMaster;

  final profile = menuRef.watch(profileProvider.select((p) => p[master]));
  final localNick = menuRef.watch(localNicknameProvider)[master];
  final name = nickname == null && serverId != null
      ? menuRef.serverName(serverId, master)
      : serverDisplayNameForPeer(profile, master, nickname: nickname ?? '');

  final entries = <HollowMenuEntry>[];

  // The volume slider comes FIRST on a voice row: a live control belongs above
  // a list of one-shot actions.
  if (surface == UserMenuSurface.voice && !isSelf) {
    entries.add(HollowMenuCustom(
      _PeerVolumeRow(peerId: routablePeerId ?? peerId),
      alignToRows: true,
    ));
    entries.add(const HollowMenuDivider());
  }

  entries.add(HollowMenuItem(
    icon: LucideIcons.user,
    label: 'Profile',
    onTap: () => _openProfile(
      context,
      ref,
      peerId: master,
      anchor: anchor,
      nickname: nickname,
      role: role,
      labels: labels,
      serverId: serverId,
    ),
  ));

  if (!isSelf) {
    // Mention types into the composer of the channel the menu opened beside, so
    // no open channel means no row. A voice channel has no composer.
    if (openChannel != null &&
        menuRef.watch(channelInfoProvider(openChannel))?.channelType !=
            ChannelType.voice) {
      final mentionScope = ComposerInsert.channelScope(
          openChannel.serverId, openChannel.channelId);
      // Posted to that channel, so the name its server knows, never our nickname.
      final openServer = openChannel.serverId;
      final sentName = publicNameForPeer(profile, master,
          nickname: openServer.startsWith('conf:')
              ? ''
              : menuRef.watch(serverNicknamesProvider(openServer)
                      .select((m) => m[master])) ??
                  '');
      entries.add(HollowMenuItem(
        icon: LucideIcons.atSign,
        label: 'Mention',
        onTap: () => ref
            .read(composerInsertProvider.notifier)
            .request(mentionScope, '@$sentName '),
      ));
    }

    entries.add(HollowMenuItem(
      icon: LucideIcons.messageCircle,
      label: 'Message',
      onTap: () => openDmConversation(ref, master),
    ));

    final online = menuRef.watch(onlineIdentitiesProvider).contains(master);
    final inCall =
        menuRef.watch(callProvider.select((c) => c.status)) != CallStatus.idle;
    final blocked = menuRef.watch(peerBlockedProvider(master));
    // The node drops a call invite from anyone but a friend, so a stranger
    // would never ring.
    final isFriend =
        menuRef.watch(friendsProvider)[master]?.status == 'accepted';
    if (online && !inCall && !blocked && isFriend) {
      entries.add(HollowMenuItem(
        icon: LucideIcons.phone,
        label: 'Start a call',
        onTap: () => startDmCallFlow(context, ref, master),
      ));
    }
  }

  if (surface == UserMenuSurface.dmTile) {
    final dmMuted = !menuRef
        .watch(notificationSettingsProvider)
        .isDmEnabled(master);
    final isFavourite =
        menuRef.watch(favouriteFriendsProvider).contains(master);
    entries.add(const HollowMenuDivider());
    entries.add(HollowMenuItem(
      icon: LucideIcons.checkCheck,
      label: 'Mark as read',
      onTap: () => _report(
        context,
        ref.read(unreadProvider.notifier).markDmSeenLatest(master),
        'Could not mark the conversation read',
      ),
    ));
    entries.add(HollowMenuItem(
      icon: dmMuted ? LucideIcons.bell : LucideIcons.bellOff,
      label: dmMuted ? 'Unmute conversation' : 'Mute conversation',
      onTap: () => _report(
        context,
        ref
            .read(notificationSettingsProvider.notifier)
            .setDmEnabled(master, dmMuted),
        'Could not change notifications',
      ),
    ));
    if (!isSelf) {
      entries.add(HollowMenuItem(
        icon: isFavourite ? LucideIcons.starOff : LucideIcons.star,
        label: isFavourite ? 'Remove favourite' : 'Add to favourites',
        onTap: () => _report(
          context,
          ref.read(favouriteFriendsProvider.notifier).toggle(master),
          'Could not update favourites',
        ),
      ));
    }
  }

  if (!isSelf) {
    entries.add(const HollowMenuDivider());
    entries.add(HollowMenuItem(
      icon: localNick != null ? LucideIcons.pencil : LucideIcons.tag,
      label: localNick != null ? 'Edit nickname' : 'Set nickname',
      onTap: () => showLocalNicknameDialog(context, ref, master,
          currentNickname: localNick ?? ''),
    ));
    final isVerified = menuRef.watch(isPeerVerifiedProvider(master));
    entries.add(HollowMenuItem(
      icon: isVerified ? LucideIcons.shieldCheck : LucideIcons.shield,
      label: isVerified ? 'Safety number' : 'Verify contact',
      onTap: () => showVerifyContactDialog(context, peerId: master),
    ));
    if (surface == UserMenuSurface.voice) {
      final tick = overlayTickMenuItem(
          context: context,
          menuRef: menuRef,
          ref: ref,
          peerId: master,
          name: name);
      if (tick != null) entries.add(tick);
      if (serverId != null) {
        final move = moveToMenuItem(
            menuRef: menuRef,
            ref: ref,
            serverId: serverId,
            device: routablePeerId ?? peerId,
            master: master,
            name: name);
        if (move != null) entries.add(move);
      }
    }

    entries.addAll(_moderationEntries(
      context: context,
      menuRef: menuRef,
      ref: ref,
      serverId: serverId,
      master: master,
      role: role,
      name: name,
    ));

    entries.add(const HollowMenuDivider());
    final isBlocked = menuRef.watch(blockedUsersProvider).contains(master);
    entries.add(HollowMenuItem(
      icon: LucideIcons.ban,
      label: isBlocked ? 'Unblock' : 'Block',
      isDanger: !isBlocked,
      onTap: () => isBlocked
          ? unblockUser(context, masterId: master)
          : confirmAndBlockUser(context, masterId: master, displayName: name),
    ));
    entries.add(HollowMenuItem(
      icon: LucideIcons.flag,
      label: 'Report',
      isDanger: true,
      onTap: () =>
          showReportUserDialog(context, masterId: master, displayName: name),
    ));

    // Removing a friend belongs where the friendship is visible: from a chat
    // sender's name it would be an easy misclick.
    if (surface == UserMenuSurface.dmTile) {
      entries.add(HollowMenuItem(
        icon: LucideIcons.userMinus,
        label: 'Remove friend',
        isDanger: true,
        onTap: () =>
            confirmRemoveFriend(context, ref, peerId: master, name: name),
      ));
    }
  }

  entries.add(const HollowMenuDivider());
  entries.add(HollowMenuItem(
    icon: LucideIcons.copy,
    label: 'Copy user ID',
    onTap: () => _copyUserId(context, master),
  ));

  return entries;
}

/// The rows that need a server AND a permission. Each is hidden rather than
/// disabled when unavailable: a greyed row still says the action exists.
List<HollowMenuEntry> _moderationEntries({
  required BuildContext context,
  required WidgetRef menuRef,
  required WidgetRef ref,
  required String? serverId,
  required String master,
  required String? role,
  required String name,
}) {
  if (serverId == null) return const [];

  final myRole = menuRef.watch(myRoleProvider(serverId)).valueOrNull ?? 'member';
  final perms = menuRef.watch(myPermissionsProvider(serverId)).valueOrNull ?? 0;
  // Read live, falling back to what the calling tile knew: a promotion landing
  // while the menu is open must close the moderation rows.
  final members = menuRef.watch(serverMembersProvider(serverId)).valueOrNull;
  final targetRole = members
          ?.where((m) => m.peerId == master)
          .map((m) => m.role)
          .firstOrNull ??
      role ??
      'member';
  // Not a member of this server means no moderation rows, even for an owner.
  if (members != null && !members.any((m) => m.peerId == master)) {
    return const [];
  }

  final outranks = canManageRole(myRole, targetRole);
  final canModerate = outranks && (perms & Permission.kickMembers) != 0;
  final canManage = (outranks && assignableRoles(myRole).isNotEmpty) ||
      (perms & Permission.manageRoles) != 0 ||
      (perms & Permission.manageChannels) != 0;

  if (!canManage && !canModerate) return const [];

  final entries = <HollowMenuEntry>[const HollowMenuDivider()];
  if (canManage) {
    entries.add(HollowMenuItem(
      icon: LucideIcons.userCog,
      label: 'Manage member',
      onTap: () =>
          showManageMemberDialog(context, serverId: serverId, peerId: master),
    ));
  }
  if (canModerate) {
    entries.add(HollowMenuItem(
      icon: LucideIcons.volumeX,
      label: 'Mute member',
      onTap: () => showMuteMemberDialog(context, ref,
          serverId: serverId, peerId: master, displayName: name),
    ));
    entries.add(HollowMenuItem(
      icon: LucideIcons.userMinus,
      label: 'Kick member',
      isDanger: true,
      onTap: () => showKickMemberDialog(context, ref,
          serverId: serverId, peerId: master, displayName: name),
    ));
    entries.add(HollowMenuItem(
      icon: LucideIcons.ban,
      label: 'Ban member',
      isDanger: true,
      onTap: () => showBanMemberDialog(context, ref,
          serverId: serverId, peerId: master, displayName: name),
    ));
  }
  return entries;
}

/// Runs an un-awaited write and reports failure instead of letting it reach the
/// zone crash handler.
///
/// A menu row is a VoidCallback, so every provider write from one is a dangling
/// Future and a sync try/catch around it catches NOTHING.
void _report(BuildContext context, Future<void> work, String failure) {
  work.catchError((Object _) {
    if (context.mounted) {
      HollowToast.show(context, failure, type: HollowToastType.error);
    }
  });
}

void _openProfile(
  BuildContext context,
  WidgetRef ref, {
  required String peerId,
  required Offset anchor,
  String? nickname,
  String? role,
  List<crdt_api.LabelFfi>? labels,
  String? serverId,
}) {
  showProfileCardPopup(
    context: context,
    ref: ref,
    peerId: peerId,
    nickname: (nickname != null && nickname.isNotEmpty) ? nickname : null,
    role: role,
    labels: (labels != null && labels.isNotEmpty) ? labels : null,
    serverId: serverId,
    // Nothing to follow: the menu row is already gone, so the card keeps the
    // point the menu was opened at.
    anchorOf: () => anchor,
  );
}

Future<void> _copyUserId(BuildContext context, String master) async {
  await Clipboard.setData(ClipboardData(text: master));
  if (context.mounted) {
    HollowToast.show(context, 'User ID copied', type: HollowToastType.success);
  }
}

/// The per-peer voice volume slider, as a menu row.
///
/// Folded in as a custom row so the participant row keeps this control AND
/// gains every other user action.
class _PeerVolumeRow extends ConsumerStatefulWidget {
  final String peerId;

  const _PeerVolumeRow({required this.peerId});

  @override
  ConsumerState<_PeerVolumeRow> createState() => _PeerVolumeRowState();
}

class _PeerVolumeRowState extends ConsumerState<_PeerVolumeRow> {
  late double _volume =
      ref.read(voiceChannelProvider).getPeerVolume(widget.peerId);

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    return Semantics(
      slider: true,
      label: 'Volume',
      value: '${(_volume * 100).round()} percent',
      child: Row(
        children: [
          Icon(LucideIcons.volume2, size: 14, color: hollow.textSecondary),
          Expanded(
            child: HollowSlider(
              value: _volume,
              min: 0.0,
              max: 2.0,
              onChanged: (v) {
                  setState(() => _volume = v);
                  ref
                      .read(voiceChannelProvider.notifier)
                      .setPeerVolume(widget.peerId, v);
                },
            ),
          ),
          SizedBox(
            width: 34,
            child: Text(
              '${(_volume * 100).round()}%',
              style: HollowTypography.caption
                  .copyWith(color: hollow.textTertiary),
              textAlign: TextAlign.right,
            ),
          ),
        ],
      ),
    );
  }
}
