import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart'
    show HollowDialogSurface;
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/media/fullscreen_media_chrome.dart'
    show isMobileMediaPlatform;
import 'package:hollow/src/ui/mobile/tabs/mobile_settings_tab.dart'
    show openMobileSettingsPage;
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

/// The Offer a DM composer's refused large file carries: null unless our node
/// may go to the DM's friend ([nodeOfferableProvider]). The toast outlives the
/// chat, so this and [openNodeSettingFrom] keep nothing of it.
Future<bool> Function()? offerNodeFrom(WidgetRef ref, String peerId) {
  final master = ref.read(deviceLinkProvider).identityOf(peerId);
  if (!ref.read(nodeOfferableProvider(master))) return null;
  final app = ProviderScope.containerOf(ref.context, listen: false);
  return () => app
      .read(nodeActionsProvider)
      .offerTo(app.read(nodeSharingProvider), master);
}

/// Opens the setting that keeps everyone out, for that refusal while nobody
/// may use our node ([nodeForNobodyProvider]); null otherwise.
VoidCallback? openNodeSettingFrom(WidgetRef ref, String peerId,
    {required bool phone}) {
  final master = ref.read(deviceLinkProvider).identityOf(peerId);
  if (!ref.read(nodeForNobodyProvider(master))) return null;
  if (phone) {
    final root = Navigator.of(ref.context, rootNavigator: true);
    return () => openMobileSettingsPage(root.context, SettingsCategory.security,
        target: SettingsTarget.whoMayUseMyNode);
  }
  final read = ProviderScope.containerOf(ref.context, listen: false).read;
  return () => openSettings(read,
      category: SettingsCategory.security,
      target: SettingsTarget.whoMayUseMyNode);
}

/// Settings > Storage node: the desktop's pane, or the phone's page over the chat.
void openStorageNodeSettings(BuildContext context, WidgetRef ref) {
  // Where the shell is the phone's (a narrow desktop window too).
  if (isMobileMediaPlatform || HollowDialogSurface.isCompact(context)) {
    openMobileSettingsPage(context, SettingsCategory.storageNode);
  } else {
    openSettings(ref.read, category: SettingsCategory.storageNode);
  }
}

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

  /// Our node stops being offered to this friend alone: under "All friends"
  /// they are left out (friends added later still get an offer), under
  /// "Picked friends" they leave the picks.
  Future<void> stopOffering() => _run(() {
        final sharing = ref.read(nodeSharingProvider);
        final actions = ref.read(nodeActionsProvider);
        if (sharing.mode == 'all') {
          return actions.setGrants('all',
              picks: sharing.picks,
              leftOut: {...sharing.leftOut, master}.toList()..sort());
        }
        return actions.setGrants('picked',
            picks: [...sharing.picks]..remove(master),
            leftOut: sharing.leftOut);
      });

  /// Our node goes to this friend too ([NodeActions.offerTo]).
  Future<void> offer() => _run(() => ref
      .read(nodeActionsProvider)
      .offerTo(ref.read(nodeSharingProvider), master));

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
      if (!v.weOffer && ref.watch(nodeOfferableProvider(master)))
        _LinkRow(
          title: kNodeYourNode,
          line: NodeLine(nodeNotOfferedLine(name), NodeTone.neutral),
          touch: touch,
          actions: [(kNodeOffer, act.offer, true)],
          semanticLabel: nodeOfferActionLabel(name),
        ),
      if (v.weOffer)
        _LinkRow(
          title: kNodeYourNode,
          line: nodeOwnerLine(v, name),
          touch: touch,
          actions: [
            if (v.theyAccepted != false)
              (kNodeStopOffering, act.stopOffering, false),
          ],
        ),
      if (v.theyOffer)
        _LinkRow(
          title: nodeTheirNode(name),
          line: nodeFriendLine(v, name),
          touch: touch,
          // Unanswered: the note's own pair, so an offer whose note scrolled
          // out of the loaded chat is still answerable here.
          actions: switch (v.weAccepted) {
            true => [(kNodeStopUsing, () => act.answer(false), false)],
            false => [(kNodeUseIt, () => act.answer(true), false)],
            null => [
                (kNodeOfferNotNow, () => act.answer(false), false),
                (kNodeUseIt, () => act.answer(true), true),
              ],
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

/// (label, action, outline): ghost unless it is the row's yes.
typedef _LinkAction = (String, Future<void> Function(), bool);

class _LinkRow extends StatefulWidget {
  final String title;
  final NodeLine line;
  final List<_LinkAction> actions;
  final bool touch;

  /// What a screen reader hears for a lone action whose label does not say
  /// what it acts on.
  final String? semanticLabel;

  const _LinkRow({
    required this.title,
    required this.line,
    required this.actions,
    required this.touch,
    this.semanticLabel,
  });

  @override
  State<_LinkRow> createState() => _LinkRowState();
}

class _LinkRowState extends State<_LinkRow> {
  /// The action whose request runs: it shows busy, the others wait.
  int? _running;

  Future<void> _press(int i) async {
    setState(() => _running = i);
    try {
      await widget.actions[i].$2();
    } finally {
      if (mounted) setState(() => _running = null);
    }
  }

  Widget _button(int i) {
    final (label, _, outline) = widget.actions[i];
    final touch = widget.touch;
    final onPressed = _running != null ? null : () => _press(i);
    final child = Text(label, semanticsLabel: widget.semanticLabel);
    return outline
        ? HollowButton.outline(
            compact: !touch,
            touch: touch,
            loading: _running == i,
            onPressed: onPressed,
            child: child)
        : HollowButton.ghost(
            compact: !touch,
            touch: touch,
            loading: _running == i,
            onPressed: onPressed,
            child: child);
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final touch = widget.touch;
    final actions = widget.actions;
    // One action sits on the title's line, so the status runs the full width
    // of a narrow panel; a pair goes under the status, where both fit.
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: [
        Row(
          children: [
            Expanded(
              child: Text(
                widget.title,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: (touch ? HollowTypography.bodyTouch : HollowTypography.label)
                    .copyWith(color: hollow.textPrimary),
              ),
            ),
            if (actions.length == 1) ...[
              const SizedBox(width: HollowSpacing.sm),
              _button(0),
            ],
          ],
        ),
        const SizedBox(height: HollowSpacing.xxs),
        NodeStatusLine(widget.line.text, widget.line.tone, touch: touch),
        if (actions.length > 1) ...[
          const SizedBox(height: HollowSpacing.sm),
          Row(
            children: [
              for (var i = 0; i < actions.length; i++) ...[
                if (i > 0) const SizedBox(width: HollowSpacing.sm),
                _button(i),
              ],
            ],
          ),
        ],
      ],
    );
  }
}
