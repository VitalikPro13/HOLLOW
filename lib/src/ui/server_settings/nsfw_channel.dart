import 'package:flutter/widgets.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/shell_tab.dart' show ProviderRead;
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';

const kNsfwChannelTitle = 'NSFW channel';
const kNsfwChannelSubtitle = 'Hidden until a member chooses to see it. Apps '
    'older than 0.15.3 still show it.';
const kNsfwChannelInfo = "Hollow keeps the channel, its messages, files and "
    "notifications off a member's screen until they turn on Show NSFW "
    'channels.\n\n'
    "Each person makes that choice in their own app. Nobody's age is checked, "
    'and the messages still reach their device.';

/// What marking does on a phone that hides NSFW channels, to [one] of them or more.
String markedHereText(ProviderRead read, {bool one = true}) =>
    'This phone hides NSFW channels, so ${one ? 'it' : 'they'} will leave your list '
    'here. ${read(ageGateModeProvider) == AgeGateMode.phoneLocal ? 'To see ${one ? 'it' : 'them'} again, allow NSFW on this phone in Settings, Network.' : 'To change ${one ? 'it' : 'them'} back you need Hollow on a computer.'}';

/// Asks before a phone that hides NSFW channels marks one, since it goes from this
/// phone's list and this phone alone may not bring it back.
Future<bool> confirmMarkNsfw(
    BuildContext context, ProviderRead read, String channelName) async {
  if (read(ageGateProvider).allowedHere) return true;
  return showHollowConfirm(
    context: context,
    title: 'Mark #$channelName as NSFW?',
    message: markedHereText(read),
    confirmLabel: 'Mark as NSFW',
  );
}

/// Marks or unmarks [channel] from a menu, over an optimistic update that a failed
/// write takes back. [context] is the screen under the menu.
Future<void> toggleChannelNsfw(BuildContext context, ProviderRead read,
    String serverId, ChannelInfo channel,
    {VoidCallback? onChanged}) async {
  final host = Overlay.maybeOf(context, rootOverlay: true);
  final mark = !channel.nsfw;
  if (mark && !await confirmMarkNsfw(context, read, channel.name)) return;
  final list = read(channelListProvider.notifier);
  list.updateChannel(channel.channelId, (c) => c.copyWith(nsfw: mark));
  try {
    await crdt_api.setChannelNsfw(
        serverId: serverId, channelId: channel.channelId, nsfw: mark);
    onChanged?.call();
  } catch (_) {
    list.updateChannel(channel.channelId, (c) => c.copyWith(nsfw: !mark));
    if (host != null && host.mounted) {
      HollowToast.show(host.context, 'Could not update channel',
          type: HollowToastType.error, overlayState: host);
    }
  }
}
