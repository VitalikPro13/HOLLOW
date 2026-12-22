import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/composer_focus_provider.dart';
import 'package:hollow/src/core/providers/composer_insert_provider.dart';
import 'package:hollow/src/core/providers/selected_peer_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/shell_tab.dart';

/// Open [channelId] of [serverId] in the desktop shell from anywhere (a
/// notification, Home's inbox): loads that server's channels and layout, then
/// batches the selection providers in one synchronous block.
///
/// Takes the container, not a `WidgetRef`: the caller is often torn down by the
/// very selection this makes, and the batch runs after the awaits.
/// One this device does not list opens its server instead: a banner or an archive
/// row may outlive the access, or the channel may be hidden as NSFW since.
/// [focusComposer] when a person picked it by hand (#105).
Future<void> openServerChannel(
    ProviderContainer container, String serverId, String channelId,
    {bool focusComposer = false}) async {
  final channels = await ChannelListNotifier.fetchChannels(serverId);
  final layout = await ChannelLayoutNotifier.fetchLayout(serverId);
  final read = container.read;
  final shown = shownChannels(read(ageGateProvider), channels,
      ownRoom: read(ownVoiceRoomProvider(serverId)));
  final opens = channels.containsKey(channelId) && !shown.containsKey(channelId)
      ? channelToOpen(shown, layout)
      : channelId;
  setShellTab(read, null);
  read(selectedPeerProvider.notifier).state = null;
  read(serverSettingsOpenProvider.notifier).state = false;
  read(channelListProvider.notifier).setChannels(channels, serverId: serverId);
  read(channelLayoutProvider.notifier).setLayout(layout, serverId: serverId);
  read(selectedChannelProvider.notifier).state = opens;
  read(selectedServerProvider.notifier).state = serverId;
  if (opens == null) return;
  read(lastChannelPerServerProvider.notifier).state = {
    ...read(lastChannelPerServerProvider),
    serverId: opens,
  };
  if (focusComposer) {
    requestComposerFocus(
        read, ComposerInsert.channelScope(serverId, opens));
  }
}
