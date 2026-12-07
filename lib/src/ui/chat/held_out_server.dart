import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/device_proof_copy.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_empty_state.dart';
import 'package:hollow/src/ui/server_settings/server_settings_catalog.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// The name a held-out server is called by inside its copy ([serverNameShown]).
String heldOutServerName(WidgetRef ref, String serverId) => serverNameShown(
    ref.watch(keptServersProvider.select((s) => s[serverId]?.name)),
    inSentence: true);

/// The desktop centre for the open server when our own app no longer counts
/// us there, or a restore holds us there, whatever channel was open; null
/// otherwise.
Widget? heldOutPaneForOpenServer(WidgetRef ref) {
  final open = ref.watch(selectedServerProvider);
  if (open == null || !ref.watch(serverChannelsWithheldProvider(open))) {
    return null;
  }
  return HeldOutServerPane(key: ValueKey('held-out:$open'), serverId: open);
}

/// What a server shows in place of its channels when our own app no longer
/// counts us in it (`serverHeldOutProvider`): Leave drops it on this device
/// only. While a restore holds our seat (`serverRestoringProvider`) it says we
/// wait to learn whether we are still a member, and Leave waits for that answer.
class HeldOutServerPane extends ConsumerWidget {
  final String serverId;

  /// Phone sizing for the button.
  final bool touch;

  const HeldOutServerPane({
    super.key,
    required this.serverId,
    this.touch = false,
  });

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final name = heldOutServerName(ref, serverId);
    final restoring = ref.watch(serverRestoringProvider(serverId));
    return HollowEmptyState(
      key: ValueKey(restoring ? 'restoring-pane' : 'held-out-pane'),
      glyph: restoring ? LucideIcons.hourglass : LucideIcons.userX,
      title: restoring ? restoringTitle(name) : heldOutTitle(name),
      description: restoring ? kRestoringDescription : kHeldOutDescription,
      action: HollowButton.outline(
        key: const ValueKey('held-out-leave'),
        danger: true,
        touch: touch,
        onPressed: () => confirmLeaveServer(context, ref, serverId),
        child: const Text('Leave server'),
      ),
    );
  }
}
