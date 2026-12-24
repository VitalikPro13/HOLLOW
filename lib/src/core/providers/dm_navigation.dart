import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/composer_focus_provider.dart';
import 'package:hollow/src/core/providers/composer_insert_provider.dart';
import 'package:hollow/src/core/providers/selected_peer_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/shell_tab.dart';
import 'package:hollow/src/core/providers/split_view_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';

/// Open the DM conversation with [peerId] (MASTER identity) in the desktop
/// shell: in the split pane [ref] sits in, else the focused one, which takes the
/// focus. Closes any exclusive centre tab and batches the selection providers in
/// one synchronous block. Every caller is a person's own action, so the composer
/// takes the keyboard (#105).
void openDmConversation(WidgetRef ref, String peerId) {
  final split = ref.read(splitViewProvider);
  final pane =
      split.isSplit ? SplitPane.of(ref.context) ?? split.focusedPane : 0;
  ref.read(splitViewProvider.notifier).setFocus(pane);
  if (pane == 1) {
    ref.read(splitViewProvider.notifier).navigateRightToPeer(peerId);
  } else {
    setShellTab(ref.read, null);
    ref.read(selectedPeerProvider.notifier).state = peerId;
    ref.read(selectedServerProvider.notifier).state = null;
    ref.read(channelListProvider.notifier).clear();
    ref.read(selectedChannelProvider.notifier).state = null;
    ref.read(serverSettingsOpenProvider.notifier).state = false;
  }
  ref.read(unreadProvider.notifier).markDmSeen(peerId, null);
  requestComposerFocus(ref.read, ComposerInsert.dmScope(peerId));
}
