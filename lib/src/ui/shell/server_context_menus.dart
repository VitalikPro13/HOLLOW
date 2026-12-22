/// Right-click menus for the server strip and the Home button (issue #61).
///
/// Both shells show the same strip, [ServerStrip] in Classic layout and
/// [BottomBar] in Dock, so the menus live here and both call them: a row in one
/// and not the other is a bug nobody notices until they switch layouts.
library;

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/models/strip_item.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_strip_layout_provider.dart';
import 'package:hollow/src/core/providers/shell_tab.dart';
import 'package:hollow/src/core/providers/sidebar_items_provider.dart';
import 'package:hollow/src/core/shop_availability.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_menu.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/server_folder_popup.dart';
import 'package:hollow/src/ui/dialogs/invite_dialog.dart';
import 'package:hollow/src/ui/shell/sidebar_places.dart';
import 'package:hollow/src/ui/server_settings/server_settings_catalog.dart'
    show confirmDeleteServer, confirmLeaveServer;
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// The right-click menu for one server icon in the strip.
///
/// [onOpenSettings] selects the server and shows its settings. The two shells
/// reach that differently, so the caller supplies it.
void showServerIconMenu({
  required BuildContext context,
  required WidgetRef ref,
  required String serverId,
  required Offset anchor,
  required VoidCallback onOpenSettings,
}) {
  showHollowMenu(
    context: context,
    anchor: anchor,
    // `menuRef` deliberately not named `ref`: it dies with the menu, and every
    // row below runs after the menu has closed.
    builder: (menuContext, menuRef) =>
        _serverIconEntries(context, menuContext, menuRef, ref, serverId,
            onOpenSettings),
  );
}

List<HollowMenuEntry> _serverIconEntries(
  BuildContext context,
  BuildContext menuContext,
  WidgetRef menuRef,
  WidgetRef ref,
  String serverId,
  VoidCallback onOpenSettings,
) {
  final isOwner =
      menuRef.watch(myRoleProvider(serverId)).valueOrNull == 'owner';
  final muted = menuRef
      .watch(notificationSettingsProvider)
      .isServerMuted(serverId);
  // An invite from a server that no longer counts us hands out a key it may
  // have retired.
  final withheld = menuRef.watch(serverChannelsWithheldProvider(serverId));

  return <HollowMenuEntry>[
    HollowMenuItem(
      icon: LucideIcons.checkCheck,
      label: 'Mark as read',
      onTap: () => markServerRead(ref, serverId),
    ),
    HollowMenuItem(
      icon: muted ? LucideIcons.bell : LucideIcons.bellOff,
      label: muted ? 'Unmute server' : 'Mute server',
      // Un-awaited, so the failure is caught here: a sync try/catch around a
      // dangling Future catches nothing and the rejection reaches the zone
      // crash handler.
      onTap: () {
        final notifier = ref.read(notificationSettingsProvider.notifier);
        // Unmuting goes back to the default, never to an explicit "All messages".
        (muted
                ? notifier.resetServerLevel(serverId)
                : notifier.setServerLevel(serverId, NotificationLevel.nothing))
            .catchError((Object _) {
          if (context.mounted) {
            HollowToast.show(context, 'Could not change notifications',
                type: HollowToastType.error);
          }
        });
      },
    ),
    const HollowMenuDivider(),
    if (!withheld)
    HollowMenuItem(
      icon: LucideIcons.userPlus,
      label: 'Invite people',
      onTap: () =>
          showInviteDialog(context, serverId),
    ),
    HollowMenuItem(
      icon: LucideIcons.settings,
      label: 'Server settings',
      onTap: onOpenSettings,
    ),
    const HollowMenuDivider(),
    HollowMenuItem(
      icon: LucideIcons.folder,
      label: 'Move to folder',
      trailing: _currentFolderName(menuRef, serverId),
      submenu: _folderSubmenu(context, menuRef, ref, serverId),
    ),
    const HollowMenuDivider(),
    // An owner cannot leave (Rust refuses it); they delete instead.
    if (isOwner)
      HollowMenuItem(
        icon: LucideIcons.trash2,
        label: 'Delete server',
        isDanger: true,
        onTap: () => confirmDeleteServer(context, ref, serverId),
      )
    else
      HollowMenuItem(
        icon: LucideIcons.logOut,
        label: 'Leave server',
        isDanger: true,
        onTap: () => confirmLeaveServer(context, ref, serverId),
      ),
  ];
}

String? _currentFolderName(WidgetRef ref, String serverId) {
  final notifier = ref.read(serverStripLayoutProvider.notifier);
  ref.watch(serverStripLayoutProvider);
  final folderId = notifier.folderIdOf(serverId);
  if (folderId == null) return null;
  return notifier
      .folders()
      .where((f) => f.id == folderId)
      .map((f) => f.name)
      .firstOrNull;
}

/// Every folder plus "New folder", with the one holding this server checked.
List<HollowMenuEntry> _folderSubmenu(
  BuildContext context,
  WidgetRef menuRef,
  WidgetRef ref,
  String serverId,
) {
  menuRef.watch(serverStripLayoutProvider);
  final notifier = ref.read(serverStripLayoutProvider.notifier);
  final folders = notifier.folders();
  final currentId = notifier.folderIdOf(serverId);

  return <HollowMenuEntry>[
    for (final folder in folders)
      HollowMenuItem(
        icon: LucideIcons.folder,
        label: folder.name,
        isChecked: folder.id == currentId,
        onTap: () => ref
            .read(serverStripLayoutProvider.notifier)
            .addToFolder(folder.id, serverId),
      ),
    if (folders.isNotEmpty) const HollowMenuDivider(),
    HollowMenuItem(
      icon: LucideIcons.folderPlus,
      label: 'New folder',
      onTap: () => promptForName(
        context: context,
        title: 'New folder',
        hintText: 'Folder name',
        confirmLabel: 'Create',
        onSubmit: (name) => ref
            .read(serverStripLayoutProvider.notifier)
            .createFolderWith(serverId, name),
      ),
    ),
    if (currentId != null)
      HollowMenuItem(
        icon: LucideIcons.folderMinus,
        label: 'Remove from folder',
        onTap: () => ref
            .read(serverStripLayoutProvider.notifier)
            .moveOutOfFolder(serverId),
      ),
  ];
}

/// Marks every channel of [serverId] seen, open or not, each up to its newest
/// message (`latestIdOf`, the same read channel selection uses, else the stored
/// one). One hidden here as NSFW keeps its place: nobody read it. Never throws; a
/// channel that could not be read keeps its badge.
Future<void> markServerRead(WidgetRef ref, String serverId) async {
  // Read before the first await: the menu's ref may be gone after it.
  final chats = ref.read(channelChatProvider.notifier);
  final unread = ref.read(unreadProvider.notifier);
  final gate = ref.read(ageGateProvider);
  final channelIds = unread.countedChannels(serverId);
  var channels = const <String, ChannelInfo>{};
  try {
    channels = await ChannelListNotifier.fetchChannels(serverId);
  } catch (_) {}
  for (final channelId in {...channelIds, ...channels.keys}) {
    // Its own mark, just read, and not the hidden set, which hears of one later.
    final channel = channels[channelId];
    if (channel != null && channel.nsfw && !gate.showsChannel(channel)) continue;
    try {
      await unread.markChannelSeenLatest(
          serverId, channelId, chats.latestIdOf(serverId, channelId));
    } catch (_) {}
  }
}

/// The right-click menu for a folder icon.
void showFolderIconMenu({
  required BuildContext context,
  required WidgetRef ref,
  required FolderStripItem folder,
  required Offset anchor,
}) {
  showHollowMenu(
    context: context,
    anchor: anchor,
    builder: (menuContext, menuRef) {
      // Read live, so a rename landing while the menu is open shows.
      final live = menuRef
              .watch(serverStripLayoutProvider)
              .whereType<FolderStripItem>()
              .where((f) => f.id == folder.id)
              .firstOrNull ??
          folder;
      return <HollowMenuEntry>[
        HollowMenuItem(
          icon: LucideIcons.checkCheck,
          label: 'Mark all as read',
          onTap: () {
            for (final serverId in live.serverIds) {
              markServerRead(ref, serverId);
            }
          },
        ),
        const HollowMenuDivider(),
        HollowMenuItem(
          icon: LucideIcons.pencil,
          label: 'Rename folder',
          onTap: () =>
              showFolderRenameDialog(context: context, ref: ref, folder: live),
        ),
        HollowMenuItem(
          icon: LucideIcons.folderMinus,
          label: 'Dissolve folder',
          onTap: () => ref
              .read(serverStripLayoutProvider.notifier)
              .dissolveFolder(live.id),
        ),
      ];
    },
  );
}

/// The Home button's menu (right click, the Menu key, or a long press on
/// touch). "Mark all DMs as read" earns its place: Home's unread badge comes
/// from the DM counts, and an unreachable conversation leaves one behind with
/// no tile to click. Below it, the hidden places, so each stays one click away
/// (#141).
void showHomeMenu({
  required BuildContext context,
  required WidgetRef ref,
  required Offset anchor,
  required void Function(SidebarItem item) openPlace,
}) {
  showHollowMenu(
    context: context,
    anchor: anchor,
    builder: (menuContext, menuRef) {
      final unread = menuRef.watch(dmUnreadBadgeProvider);
      final hidden = sidebarItemsHidden(
        menuRef.watch(hiddenSidebarItemsProvider),
        shopAvailable: menuRef.watch(shopAvailableProvider),
        open: menuRef.watch(openShellTabProvider),
      );
      return <HollowMenuEntry>[
        HollowMenuItem(
          icon: LucideIcons.checkCheck,
          label: 'Mark all DMs as read',
          trailing: unread > 0 ? '$unread' : null,
          onTap: () => _markAllDmsRead(context, ref),
        ),
        ...hiddenPlaceMenuEntries(hidden: hidden, open: openPlace),
      ];
    },
  );
}

Future<void> _markAllDmsRead(BuildContext context, WidgetRef ref) async {
  final cleared = await ref.read(unreadProvider.notifier).markAllDmsSeen();
  if (!context.mounted) return;
  HollowToast.show(
    context,
    cleared == 0
        ? 'No unread direct messages'
        : 'Marked $cleared conversation${cleared == 1 ? '' : 's'} as read',
    type: HollowToastType.success,
  );
}
