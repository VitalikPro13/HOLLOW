import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/relay_domain_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/ui/chat/hollow_link_utils.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_copy_field.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';

/// Why the owner's invite links are paused (HOL-SEC-235), on Access and here.
const String kInvitePausedReason =
    'Nobody can join with them, since a device you cut off may still know '
    'them. Reset the link to get one that works.';

const String kInvitePausedResetFailed =
    "Couldn't reset the invite link. Try again.";

/// Said while a reset waits for this device's clock to pass the owner's
/// cut-off (a recovery may be dated a few minutes ahead of it).
const String kInvitePausedStartsSoon =
    'The new link starts working in a few minutes. Keep Hollow open until '
    'then.';

/// Said when a reset went through but the pause never lifted.
const String kInvitePausedStill =
    'Your invite links are still paused. Try resetting the link again in a few '
    'minutes.';

/// Said to anyone but the owner while the links are paused: only the owner
/// can reset them.
const String kInvitePausedAskOwner =
    'Invite links for this server are paused, so nobody can join with them. '
    'Ask the owner to reset the link.';

/// The same, under the "Invite links are paused" row on Access.
const String kInvitePausedAskOwnerShort =
    'Nobody can join with them. Ask the owner to reset the link.';

/// Said when Rust could not tell whether the invite link works (the node is
/// down or slow): no link is shown that might let nobody in.
const String kInviteLinkUnknown =
    "Couldn't check the invite link. Close this and try again in a moment.";

/// How long a sent reset waits for the `ServerUpdated` that lifts the pause
/// (past the time Rust named for a held reset) before saying it did not lift.
const Duration kInvitePausedSettle = Duration(seconds: 10);

/// The paused-link reset of Access and the invite dialog (HOL-SEC-235): it
/// says "reset" only once Rust reads the pause as lifted after a reset sent
/// HERE, says when a held reset starts working, and says so if the pause never
/// lifts. A read that cannot answer never counts as lifted.
mixin PausedInviteReset<W extends ConsumerStatefulWidget> on ConsumerState<W> {
  String get pausedServerId;

  /// The reset call is in flight.
  bool pausedResetCalling = false;

  /// A reset was sent and the pause has not lifted yet.
  bool pausedResetWaiting = false;

  /// Shown in place of the reason while a held reset waits for the clock.
  String? pausedResetNote;

  Timer? _pausedSettle;

  void onPausedResetLifted();
  void onPausedResetFailed(String message);

  @override
  void dispose() {
    _pausedSettle?.cancel();
    super.dispose();
  }

  /// Call from `build`.
  void listenForPausedLift() {
    ref.listen<AsyncValue<crdt_api.InviteLinkFfi?>>(
        inviteLinkProvider(pausedServerId), (_, next) {
      if (pausedResetWaiting &&
          next is AsyncData<crdt_api.InviteLinkFfi?> &&
          !ownLinksPaused(next.value)) {
        _endPausedReset(null);
      }
    });
  }

  Future<void> resetPausedLinks() async {
    if (pausedResetWaiting) return;
    setState(() {
      pausedResetCalling = true;
      pausedResetWaiting = true;
      pausedResetNote = null;
    });
    final crdt_api.InviteResetFfi answer;
    try {
      answer = await crdt_api.resetServerInviteLink(serverId: pausedServerId);
    } catch (e) {
      if (mounted && pausedResetWaiting) {
        _endPausedReset(friendlyError(e, fallback: kInvitePausedResetFailed));
      }
      return;
    }
    if (!mounted) return;
    setState(() => pausedResetCalling = false);
    if (!pausedResetWaiting) return;
    var window = kInvitePausedSettle;
    final startsAt = answer.startsAtMs?.toInt();
    if (startsAt != null) {
      final wait = startsAt - DateTime.now().millisecondsSinceEpoch;
      if (wait > 0) window += Duration(milliseconds: wait);
      setState(() => pausedResetNote = kInvitePausedStartsSoon);
    }
    _pausedSettle?.cancel();
    _pausedSettle = Timer(window, () {
      if (mounted && pausedResetWaiting) _endPausedReset(kInvitePausedStill);
    });
  }

  /// [failure] null = the pause lifted.
  void _endPausedReset(String? failure) {
    _pausedSettle?.cancel();
    setState(() {
      pausedResetCalling = false;
      pausedResetWaiting = false;
      pausedResetNote = null;
    });
    if (failure == null) {
      onPausedResetLifted();
    } else {
      onPausedResetFailed(failure);
    }
  }
}

/// Shows the invite link for the server [serverId], built from its current key
/// on every build, so a reset made here or on another device shows at once.
/// The link already carries the id, so the id itself is not shown. While the
/// links are paused the dialog shows no link that lets nobody in: the owner is
/// offered the reset, anyone else is told to ask the owner.
void showInviteDialog(BuildContext context, String serverId) {
  showHollowDialog(
    context: context,
    builder: (_) => _InviteDialog(serverId: serverId),
  );
}

class _InviteDialog extends ConsumerStatefulWidget {
  final String serverId;
  const _InviteDialog({required this.serverId});

  @override
  ConsumerState<_InviteDialog> createState() => _InviteDialogState();
}

class _InviteDialogState extends ConsumerState<_InviteDialog>
    with PausedInviteReset {
  String? _error;

  @override
  String get pausedServerId => widget.serverId;

  @override
  void onPausedResetLifted() {
    setState(() => _error = null);
    HollowToast.show(context, 'Invite link reset',
        type: HollowToastType.success);
  }

  @override
  void onPausedResetFailed(String message) => setState(() => _error = message);

  Future<void> _reset() {
    setState(() => _error = null);
    return resetPausedLinks();
  }

  @override
  Widget build(BuildContext context) {
    final serverId = widget.serverId;
    listenForPausedLift();
    final name = ref.watch(serverListProvider)[serverId]?.name ?? '';
    final full = serverIsFull(ref.watch(serverCapacityProvider(serverId)));
    final read = ref.watch(inviteLinkProvider(serverId));
    final paused = ownLinksPaused(read.valueOrNull);
    final askOwner = othersLinksPaused(read.valueOrNull);
    // Only a key the live read judged usable becomes a link: unknown shows none.
    final key = usableInviteKey(read.valueOrNull);
    final link = key == null
        ? null
        : serverInviteLinkFor(serverId,
            relay: ref.watch(relayDomainProvider), key: key);
    return HollowDialog(
      title: 'Invite link',
      showClose: true,
      width: 420,
      busy: pausedResetCalling,
      error: paused ? _error : null,
      actions: [
        if (paused)
          HollowButton.filled(
            loading: pausedResetWaiting,
            onPressed: _reset,
            child: const Text('Reset invite link'),
          ),
      ],
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (paused)
            HollowDialogText(pausedResetNote ??
                'Your invite links are paused. $kInvitePausedReason')
          else if (askOwner)
            const HollowDialogText(kInvitePausedAskOwner)
          else if (link != null) ...[
            HollowDialogText(name.isEmpty
                ? 'Anyone with this link can join your server.'
                : 'Anyone with this link can join $name.'),
            const SizedBox(height: HollowSpacing.lg),
            HollowCopyField(value: link, name: 'invite link', wrap: false),
          ] else if (read.isLoading)
            const Center(child: HollowSpinner.medium(delayed: true))
          else
            const HollowDialogText(kInviteLinkUnknown),
          if (full) ...[
            const SizedBox(height: HollowSpacing.md),
            const HollowDialogText(
                'This server is full. New people can join once someone leaves.'),
          ],
        ],
      ),
    );
  }
}
