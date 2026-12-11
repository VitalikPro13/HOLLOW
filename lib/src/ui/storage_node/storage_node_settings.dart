import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/models/storage_node_view.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_copy_field.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_progress_bar.dart';
import 'package:hollow/src/ui/components/hollow_text_field.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/status_dot.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/settings_shared.dart';
import 'package:hollow/src/ui/storage_node/storage_node_copy.dart';

/// Settings > Storage node. A computer sets the node up and changes it; a
/// phone (touch density) shows how it is doing and can test it.
class StorageNodeSettingsPage extends ConsumerWidget {
  /// The clock the "Checked ... ago" line reads; tests pin it.
  final DateTime? now;

  const StorageNodeSettingsPage({super.key, this.now});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final node = ref.watch(ownNodeViewProvider);
    final touch = SettingsDensity.touchOf(context);
    final clock = now ?? DateTime.now();
    return SettingsPage(
      title: kNodePageTitle,
      intro: kNodeIntro,
      children: [
        if (node == null && touch)
          const SettingsSection(children: [SettingsNote(kNodePhoneNone)])
        else if (node == null)
          SettingsSection(
            title: kNodeYourNode,
            children: [
              SettingsRow(
                title: kNodeNotConnected,
                subtitle: kNodeSetupNote,
                trailing: HollowButton.outline(
                  compact: true,
                  onPressed: () => showNodeConnectDialog(context),
                  child: const Text(kNodeConnect),
                ),
              ),
            ],
          )
        else ...[
          SettingsSection(
            title: kNodeYourNode,
            children: [
              _StatusRow(node: node, now: clock),
              SettingsRow(
                title: kNodeAddress,
                subtitleWidget: _Mono(node.endpoint),
                trailing: touch
                    ? null
                    : HollowButton.ghost(
                        compact: true,
                        onPressed: () => showNodeConnectDialog(context,
                            endpoint: node.endpoint),
                        child: const Text(kNodeChange),
                      ),
              ),
              SettingsRow(
                title: kNodeFingerprint,
                subtitleWidget: _Mono(node.fingerprint),
              ),
              _SpaceRow(node: node),
              SettingsRow(
                title: kNodeFriendsUsing,
                subtitle: nodeFriendsUsingText([
                  for (final m in node.friendsUsing)
                    displayNameFor(ref.watch(profileProvider), m),
                ]),
              ),
              if (touch) const SettingsNote(kNodePhoneManage),
            ],
          ),
          if (!touch)
            SettingsAdvanced(
              children: [
                SettingsRow(
                  title: kNodeRemoveTitle,
                  subtitle: kNodeRemoveSubtitle,
                  trailing: HollowButton.outline(
                    compact: true,
                    danger: true,
                    onPressed: () => showHollowConfirm(
                      context: context,
                      title: 'Remove your storage node?',
                      message: kNodeRemoveSubtitle,
                      confirmLabel: kNodeRemove,
                      destructive: true,
                      onConfirm: () => ref.read(nodeActionsProvider).removeOwn(),
                    ),
                    child: const Text(kNodeRemove),
                  ),
                ),
              ],
            ),
        ],
      ],
    );
  }
}

class _Mono extends StatelessWidget {
  final String text;
  const _Mono(this.text);

  @override
  Widget build(BuildContext context) => Text(
        text,
        style: HollowTypography.monoSmall
            .copyWith(color: HollowTheme.of(context).textSecondary),
      );
}

/// What a health state reads as: a dot colour (never colour alone, the words
/// say it too).
Color nodeToneColor(HollowTheme hollow, NodeTone tone) => switch (tone) {
      NodeTone.good => hollow.success,
      NodeTone.neutral => hollow.textTertiary,
      NodeTone.problem => hollow.warning,
    };

NodeTone _ownTone(OwnNodeHealth h) => switch (h) {
      OwnNodeHealth.ok => NodeTone.good,
      OwnNodeHealth.checking => NodeTone.neutral,
      _ => NodeTone.problem,
    };

/// A dot and a sentence, the one shape every node status takes.
class NodeStatusLine extends StatelessWidget {
  final String text;
  final NodeTone tone;

  /// Error rather than warning: something someone else may be doing.
  final bool alarm;
  final bool touch;

  const NodeStatusLine(this.text, this.tone,
      {super.key, this.alarm = false, this.touch = false});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final style = (touch ? HollowTypography.body : HollowTypography.bodySmall)
        .copyWith(color: hollow.textSecondary);
    final scaler = MediaQuery.textScalerOf(context);
    return Row(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        SizedBox(
          height: scaler.scale(style.fontSize!) * style.height!,
          child: Center(
            widthFactor: 1,
            child: StatusDot(
              color: alarm ? hollow.error : nodeToneColor(hollow, tone),
              filled: tone != NodeTone.neutral,
            ),
          ),
        ),
        const SizedBox(width: HollowSpacing.sm),
        Expanded(child: Text(text, style: style)),
      ],
    );
  }
}

class _StatusRow extends ConsumerStatefulWidget {
  final OwnNodeView node;
  final DateTime now;
  const _StatusRow({required this.node, required this.now});

  @override
  ConsumerState<_StatusRow> createState() => _StatusRowState();
}

class _StatusRowState extends ConsumerState<_StatusRow> {
  bool _testing = false;

  Future<void> _test() async {
    setState(() => _testing = true);
    try {
      await ref.read(nodeActionsProvider).test();
    } catch (e) {
      if (mounted) {
        HollowToast.show(context, friendlyError(e),
            type: HollowToastType.error);
      }
    } finally {
      if (mounted) setState(() => _testing = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final node = widget.node;
    final touch = SettingsDensity.touchOf(context);
    final keyChanged = node.health == OwnNodeHealth.keyChanged;
    return SettingsRow(
      title: kNodeStatus,
      stackWhenNarrow: true,
      // A phone puts the test under the status, which can run to four lines.
      wideTrailing: touch,
      subtitleWidget: NodeStatusLine(
        _testing
            ? nodeStatusText(
                OwnNodeView(endpoint: node.endpoint, nodeId: node.nodeId),
                widget.now)
            : nodeStatusText(node, widget.now),
        _testing ? NodeTone.neutral : _ownTone(node.health),
        alarm: keyChanged && !_testing,
      ),
      trailing: keyChanged && !touch
          ? HollowButton.outline(
              compact: true,
              onPressed: () => showNodeKeyChangedDialog(context, node),
              child: const Text(kNodeCheckKey),
            )
          : HollowButton.outline(
              compact: true,
              touch: touch,
              loading: _testing,
              onPressed: _test,
              child: const Text(kNodeTest),
            ),
    );
  }
}

/// The space bar reads as a gauge, not a rule across the page.
const double _kSpaceBarWidth = 320;

class _SpaceRow extends StatelessWidget {
  final OwnNodeView node;
  const _SpaceRow({required this.node});

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final used = node.usedBytes, quota = node.quotaBytes;
    final limit = nodeFileLimitText(node);
    final share = used != null && quota != null && quota > 0
        ? (used / quota).clamp(0.0, 1.0)
        : null;
    return SettingsRow(
      title: kNodeSpace,
      subtitleWidget: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: [
          Text(nodeSpaceText(node)),
          if (share != null) ...[
            const SizedBox(height: HollowSpacing.sm),
            Align(
              alignment: Alignment.centerLeft,
              child: ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: _kSpaceBarWidth),
                child: SizedBox(
                  width: double.infinity,
                  child: HollowProgressBar(
                    value: share,
                    color:
                        node.health == OwnNodeHealth.full ? hollow.warning : null,
                    semanticLabel: nodeSpaceText(node),
                  ),
                ),
              ),
            ),
          ],
          if (limit != null) ...[
            const SizedBox(height: HollowSpacing.sm),
            Text(limit,
                style: HollowTypography.caption
                    .copyWith(color: hollow.textTertiary)),
          ],
        ],
      ),
    );
  }
}

// -- Connecting a node, and first trust (TOFU, Q12) --

/// Address and setup token, then the fingerprint to compare before anything
/// is trusted. [endpoint] prefills a change of address.
Future<void> showNodeConnectDialog(BuildContext context, {String? endpoint}) =>
    showHollowDialog<void>(
      context: context,
      builder: (_) => _NodeConnectDialog(endpoint: endpoint),
    );

class _NodeConnectDialog extends ConsumerStatefulWidget {
  final String? endpoint;
  const _NodeConnectDialog({this.endpoint});

  @override
  ConsumerState<_NodeConnectDialog> createState() => _NodeConnectDialogState();
}

class _NodeConnectDialogState extends ConsumerState<_NodeConnectDialog>
    with HollowDialogAction {
  late final _address = TextEditingController(text: widget.endpoint ?? '');
  final _token = TextEditingController();

  /// Set once the node named its id: the compare step.
  String? _nodeId;

  @override
  void dispose() {
    _address.dispose();
    _token.dispose();
    super.dispose();
  }

  bool get _filled =>
      _address.text.trim().isNotEmpty && _token.text.trim().isNotEmpty;

  Future<void> _fetch() async {
    final actions = ref.read(nodeActionsProvider);
    String? id;
    final done = await runDialogAction(
        () async => id = await actions.fetchNodeId(_address.text.trim()));
    if (done && mounted) {
      setState(() {
        actionRunning = false;
        _nodeId = id;
      });
    }
  }

  Future<void> _trust() async {
    final actions = ref.read(nodeActionsProvider);
    final done = await runDialogAction(
        () => actions.claim(_address.text.trim(), _token.text.trim()));
    if (done && mounted) Navigator.of(context).pop();
  }

  @override
  Widget build(BuildContext context) {
    final id = _nodeId;
    return HollowDialog(
      title: id == null ? 'Connect a storage node' : kNodeTrustTitle,
      width: 420,
      busy: actionRunning,
      error: actionError,
      content: id == null
          ? Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                const HollowDialogText(kNodeSetupNote),
                const SizedBox(height: HollowSpacing.lg),
                const SettingsFieldLabel(label: kNodeAddressLabel),
                const SizedBox(height: HollowSpacing.xs),
                HollowTextField(
                  controller: _address,
                  hintText: kNodeAddressHint,
                  autofocus: true,
                  keyboardType: TextInputType.url,
                  onChanged: (_) => setState(() {}),
                ),
                const SizedBox(height: HollowSpacing.md),
                const SettingsFieldLabel(label: kNodeTokenLabel),
                const SizedBox(height: HollowSpacing.xs),
                HollowTextField(
                  controller: _token,
                  hintText: kNodeTokenHint,
                  onChanged: (_) => setState(() {}),
                  onSubmitted: (_) => _filled ? _fetch() : null,
                ),
              ],
            )
          : Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                const HollowDialogText(kNodeTrustBody),
                const SizedBox(height: HollowSpacing.lg),
                HollowCopyField(
                  value: nodeFingerprint(id),
                  label: kNodeFingerprint,
                ),
              ],
            ),
      actions: [
        HollowButton.ghost(
          onPressed: actionRunning ? null : () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        if (id == null)
          HollowButton.filled(
            onPressed: _filled ? _fetch : null,
            loading: actionRunning,
            child: const Text(kNodeConnect),
          )
        else
          HollowButton.filled(
            onPressed: _trust,
            loading: actionRunning,
            child: const Text(kNodeTrustConfirm),
          ),
      ],
    );
  }
}

/// The trusted key no longer answers at the address: compare the new one, or
/// leave the node unused.
Future<void> showNodeKeyChangedDialog(BuildContext context, OwnNodeView node) =>
    showHollowDialog<void>(
      context: context,
      builder: (_) => _KeyChangedDialog(node: node),
    );

class _KeyChangedDialog extends ConsumerStatefulWidget {
  final OwnNodeView node;
  const _KeyChangedDialog({required this.node});

  @override
  ConsumerState<_KeyChangedDialog> createState() => _KeyChangedDialogState();
}

class _KeyChangedDialogState extends ConsumerState<_KeyChangedDialog>
    with HollowDialogAction {
  Future<void> _trust() async {
    final actions = ref.read(nodeActionsProvider);
    if (await runDialogAction(actions.trustNewKey) && mounted) {
      Navigator.of(context).pop();
    }
  }

  @override
  Widget build(BuildContext context) {
    final newId = widget.node.newNodeId;
    return HollowDialog(
      title: kNodeKeyChangedTitle,
      width: 420,
      busy: actionRunning,
      error: actionError,
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          const HollowDialogText(kNodeKeyChangedBody),
          const SizedBox(height: HollowSpacing.lg),
          HollowCopyField(
            value: widget.node.fingerprint,
            label: 'Fingerprint you trusted',
          ),
          if (newId != null) ...[
            const SizedBox(height: HollowSpacing.md),
            HollowCopyField(
              value: nodeFingerprint(newId),
              label: 'New fingerprint',
            ),
          ],
        ],
      ),
      actions: [
        HollowButton.ghost(
          onPressed: actionRunning ? null : () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        HollowButton.filled(
          onPressed: newId == null ? null : _trust,
          loading: actionRunning,
          child: const Text(kNodeKeyChangedConfirm),
        ),
      ],
    );
  }
}
