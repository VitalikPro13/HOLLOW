import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/storage_node/storage_node_copy.dart';
import 'package:hollow/src/ui/components/status_dot.dart';
import 'package:hollow/src/ui/storage_node/storage_node_settings.dart';

/// The node link with one friend, both ways: is it working for both of you,
/// and the way out. It lives in the friend's profile panel (phone: the
/// profile sheet).

/// The friend's (MASTER id) node link has a problem: the profile button wears
/// a warning dot.
final nodeLinkProblemProvider = Provider.family<bool, String>((ref, master) {
  if (!ref.watch(nodeLinkShownProvider(master))) return false;
  final v = ref.watch(nodeLinkViewProvider(master));
  return v != null && nodeLinkHasProblem(v);
});

/// A warning dot on the corner of the control that opens [peerId]'s profile,
/// while their node link has a problem; nothing otherwise (status by
/// exception). The control's own label says it too ([kNodeLinkProblemLabel]).
class NodeLinkWarningDot extends ConsumerWidget {
  final String peerId;
  final Widget child;

  /// From the child's top right corner to the dot's.
  final double inset;

  const NodeLinkWarningDot(
      {super.key, required this.peerId, required this.child, this.inset = 0});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final master = ref.watch(deviceLinkProvider).identityOf(peerId);
    if (!ref.watch(nodeLinkProblemProvider(master))) return child;
    final hollow = HollowTheme.of(context);
    return Stack(
      clipBehavior: Clip.none,
      children: [
        child,
        Positioned(
          top: inset,
          right: inset,
          child: IgnorePointer(
            child: Container(
              key: const ValueKey('node-link-warning-dot'),
              padding: const EdgeInsets.all(HollowSpacing.xxs),
              decoration:
                  BoxDecoration(color: hollow.surface, shape: BoxShape.circle),
              child: StatusDot(color: hollow.warning, size: 8),
            ),
          ),
        ),
      ],
    );
  }
}

String _nameOf(WidgetRef ref, String master) => displayNameForPeer(
    ref.watch(profileProvider.select((p) => p[master])), master);

/// The node-link actions.
class _LinkActions {
  final WidgetRef ref;
  final BuildContext context;
  final String master;
  _LinkActions(this.ref, this.context, this.master);

  Future<void> _run(Future<void> Function() f) async {
    try {
      await f();
    } catch (e) {
      if (context.mounted) {
        HollowToast.show(context, friendlyError(e),
            type: HollowToastType.error);
      }
    }
  }

  /// Our node stops being offered to this friend: they leave the picks, and
  /// "All friends" becomes every other friend.
  Future<void> stopOffering() => _run(() {
        final sharing = ref.read(nodeSharingProvider);
        final picks = sharing.mode == 'all'
            ? [
                for (final f in ref.read(friendsProvider).values)
                  if (f.status == 'accepted') f.peerId,
              ]
            : [...sharing.picks];
        picks.remove(master);
        return ref.read(nodeActionsProvider).setGrants('picked', picks);
      });

  /// A signed decline (Q9), or the accept that undoes one.
  Future<void> answer(bool accept) =>
      _run(() => ref.read(nodeActionsProvider).answerOffer(master, accept));
}

/// One row per direction the link runs.
class NodeLinkSummary extends ConsumerWidget {
  final String peerId;
  final bool touch;

  const NodeLinkSummary({super.key, required this.peerId, this.touch = false});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final master = ref.watch(deviceLinkProvider).identityOf(peerId);
    final v = ref.watch(nodeLinkViewProvider(master));
    if (v == null) return const SizedBox.shrink();
    final name = _nameOf(ref, master);
    final act = _LinkActions(ref, context, master);
    final rows = <Widget>[
      if (v.weOffer)
        _LinkRow(
          title: kNodeYourNode,
          line: nodeOwnerLine(v, name),
          touch: touch,
          action: v.theyAccepted == false
              ? null
              : (kNodeStopOffering, act.stopOffering),
        ),
      if (v.theyOffer)
        _LinkRow(
          title: nodeTheirNode(name),
          line: nodeFriendLine(v, name),
          touch: touch,
          action: switch (v.weAccepted) {
            true => (kNodeStopUsing, () => act.answer(false)),
            false => (kNodeUseIt, () => act.answer(true)),
            null => null,
          },
        ),
    ];
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: [
        for (var i = 0; i < rows.length; i++) ...[
          if (i > 0) const SizedBox(height: HollowSpacing.md),
          rows[i],
        ],
      ],
    );
  }
}

class _LinkRow extends StatelessWidget {
  final String title;
  final NodeLine line;
  final (String, Future<void> Function())? action;
  final bool touch;

  const _LinkRow({
    required this.title,
    required this.line,
    required this.action,
    required this.touch,
  });

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final action = this.action;
    // The action sits on the title's line, so the status runs the full width
    // of a narrow panel.
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: [
        Row(
          children: [
            Expanded(
              child: Text(
                title,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: (touch ? HollowTypography.bodyTouch : HollowTypography.label)
                    .copyWith(color: hollow.textPrimary),
              ),
            ),
            if (action != null) ...[
              const SizedBox(width: HollowSpacing.sm),
              HollowButton.ghost(
                compact: !touch,
                touch: touch,
                onPressed: action.$2,
                child: Text(action.$1),
              ),
            ],
          ],
        ),
        const SizedBox(height: HollowSpacing.xxs),
        NodeStatusLine(line.text, line.tone, touch: touch),
      ],
    );
  }
}
