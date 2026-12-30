import 'dart:async';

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

/// Settings > Storage box. A computer sets the node up and changes it; a
/// phone (touch density) shows how it is doing and can test it.
class StorageNodeSettingsPage extends ConsumerStatefulWidget {
  /// The clock the "Checked ... ago" line reads; tests pin it.
  final DateTime? now;

  const StorageNodeSettingsPage({super.key, this.now});

  @override
  ConsumerState<StorageNodeSettingsPage> createState() =>
      _StorageNodeSettingsPageState();
}

/// How often an open page reads the node's state again: the hourly look and
/// downloads move it without an event, and "Checked ... ago" ages. An upload of
/// ours that landed is followed by a look and an event of its own (Rust).
const _kRefresh = Duration(seconds: 30);

class _StorageNodeSettingsPageState
    extends ConsumerState<StorageNodeSettingsPage> {
  Timer? _refresh;
  bool _looking = false;

  @override
  void initState() {
    super.initState();
    _refresh = Timer.periodic(_kRefresh, (_) {
      if (!mounted) return;
      ref.read(storageNodeRevisionProvider.notifier).state++;
      _lookIfUnseen();
    });
    WidgetsBinding.instance.addPostFrameCallback((_) => _look());
  }

  /// Only one device of ours looks at the node by itself, so on every other
  /// one its state is unknown until someone looks: the open page does again
  /// with its refresh while no answer came.
  Future<void> _lookIfUnseen() async {
    if (!mounted ||
        ref.read(ownNodeViewProvider)?.health != OwnNodeHealth.checking) {
      return;
    }
    await _look();
  }

  /// Asks the node as the page opens: what this device knows of its space can
  /// be from before an upload another device made. Rust answers asks closer
  /// together than ten seconds from the last one. Quiet on a failure, since
  /// nobody pressed anything.
  Future<void> _look() async {
    if (!mounted || _looking || ref.read(ownNodeViewProvider) == null) return;
    _looking = true;
    try {
      await ref.read(nodeActionsProvider).test();
    } catch (_) {
      // Rust notes what the look found, or the next one tries again.
    } finally {
      _looking = false;
    }
  }

  @override
  void dispose() {
    _refresh?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final now = widget.now;
    // A node another device of ours just connected, seen by nobody here.
    ref.listen(ownNodeViewProvider.select((n) => n?.nodeId), (_, id) {
      if (id != null) _lookIfUnseen();
    });
    final node = ref.watch(ownNodeViewProvider);
    final failed = ref.watch(ownNodeReadFailedProvider);
    final touch = SettingsDensity.touchOf(context);
    final clock = now ?? DateTime.now();
    // Our own devices on that network reach it, so with nobody else let in
    // there is nothing to warn about.
    final homeWarning = node != null &&
        node.homeNetwork &&
        ref.watch(nodeSharingProvider).mode != 'none';
    return SettingsPage(
      title: kNodePageTitle,
      intro: kNodeIntro,
      children: [
        // A read that failed is not "none": nothing here offers Connect.
        if (failed)
          SettingsSection(
            title: kNodeYourNode,
            children: [
              SettingsRow(
                title: kNodeReadFailedTitle,
                subtitle: kNodeReadFailedNote,
                trailing: HollowButton.outline(
                  compact: true,
                  touch: touch,
                  onPressed: () =>
                      ref.read(storageNodeRevisionProvider.notifier).state++,
                  child: const Text(kNodeTryAgain),
                ),
              ),
            ],
          )
        else if (node == null && touch)
          const SettingsSection(children: [SettingsNote(kNodePhoneNone)])
        else if (node == null)
          SettingsSection(
            title: kNodeYourNode,
            children: [
              SettingsRow(
                title: kNodeNotConnected,
                subtitle: kNodeSetupLine,
                info: kNodeSetupInfo,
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
                info: homeWarning ? kNodeHomeInfo : null,
                subtitleWidget: homeWarning
                    ? Column(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          _Mono(node.endpoint),
                          const SizedBox(height: HollowSpacing.xs),
                          const NodeStatusLine(
                              kNodeHomeWarning, NodeTone.problem),
                        ],
                      )
                    : _Mono(node.endpoint),
                trailing: touch
                    ? null
                    : HollowButton.ghost(
                        compact: true,
                        onPressed: () =>
                            showNodeConnectDialog(context, replacing: node),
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
                      title: 'Remove your storage box?',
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
                OwnNodeView(
                    endpoint: node.endpoint,
                    nodeId: node.nodeId,
                    fingerprint: node.fingerprint),
                widget.now)
            : nodeStatusText(node, widget.now),
        _testing ? NodeTone.neutral : _ownTone(node.health),
        alarm: keyChanged && !_testing,
      ),
      trailing: keyChanged && !touch
          ? HollowButton.outline(
              compact: true,
              onPressed: () => showNodeConnectDialog(context,
                  replacing: node, keyChanged: true),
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

/// The address, then the fingerprint of the key the node proved, to compare
/// with what hollow-blobd printed, before anything is trusted. [replacing] is
/// our node when its address changes or its key did ([keyChanged]: the
/// dialog reads the new key at once and shows both fingerprints).
Future<void> showNodeConnectDialog(BuildContext context,
        {OwnNodeView? replacing, bool keyChanged = false}) =>
    showHollowDialog<void>(
      context: context,
      builder: (_) =>
          NodeConnectDialog(replacing: replacing, keyChanged: keyChanged),
    );

class NodeConnectDialog extends ConsumerStatefulWidget {
  final OwnNodeView? replacing;
  final bool keyChanged;
  const NodeConnectDialog({super.key, this.replacing, this.keyChanged = false});

  @override
  ConsumerState<NodeConnectDialog> createState() => _NodeConnectDialogState();
}

class _NodeConnectDialogState extends ConsumerState<NodeConnectDialog>
    with HollowDialogAction {
  late final _address =
      TextEditingController(text: widget.replacing?.endpoint ?? '');
  final _token = TextEditingController();

  /// Set once the node proved a key: the compare step shows its fingerprint,
  /// and only its node id is ever handed to connect.
  NodeProbeView? _probe;

  /// A key-changed read finished without a key: the dialog says so instead of
  /// reading forever.
  bool _readFailed = false;

  @override
  void initState() {
    super.initState();
    if (widget.keyChanged) WidgetsBinding.instance.addPostFrameCallback((_) => _read());
  }

  @override
  void dispose() {
    _address.dispose();
    _token.dispose();
    super.dispose();
  }

  bool get _needsToken => _probe != null && !_probe!.claimed;

  bool get _ready => _probe == null
      ? _address.text.trim().isNotEmpty
      : (!_needsToken || _token.text.trim().isNotEmpty);

  Future<void> _read() async {
    final actions = ref.read(nodeActionsProvider);
    NodeProbeView? probe;
    final done = await runDialogAction(
        () async => probe = await actions.probe(_address.text.trim()));
    if (!mounted) return;
    setState(() {
      _readFailed = !done;
      if (done) {
        actionRunning = false;
        _probe = probe;
      }
    });
  }

  Future<void> _trust(NodeProbeView probe) async {
    final actions = ref.read(nodeActionsProvider);
    final done = await runDialogAction(() => actions.connect(
        probe.endpoint, probe.nodeId, _needsToken ? _token.text.trim() : ''));
    if (done && mounted) Navigator.of(context).pop();
  }

  Widget _compare(NodeProbeView probe) {
    final old = widget.replacing;
    final moved = old != null && old.nodeId != probe.nodeId;
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        HollowDialogText(moved ? kNodeKeyChangedBody : kNodeTrustBody),
        const SizedBox(height: HollowSpacing.lg),
        if (moved) ...[
          HollowCopyField(
              value: nodeFingerprintLines(old.fingerprint),
              copyValue: old.fingerprint,
              label: kNodeFingerprintTrusted),
          const SizedBox(height: HollowSpacing.md),
          HollowCopyField(
              value: nodeFingerprintLines(probe.fingerprint),
              copyValue: probe.fingerprint,
              label: kNodeFingerprintNew),
        ] else
          HollowCopyField(
              value: nodeFingerprintLines(probe.fingerprint),
              copyValue: probe.fingerprint,
              label: kNodeFingerprint),
        if (_needsToken) ...[
          const SizedBox(height: HollowSpacing.lg),
          const HollowDialogText(kNodeTrustTokenNote),
          const SizedBox(height: HollowSpacing.sm),
          const SettingsFieldLabel(label: kNodeTokenLabel),
          const SizedBox(height: HollowSpacing.xs),
          HollowTextField(
            key: const ValueKey('node-token'),
            controller: _token,
            autocorrect: false,
            enableSuggestions: false,
            hintText: kNodeTokenHint,
            onChanged: (_) => setState(() {}),
            onSubmitted: (_) => _ready ? _trust(probe) : null,
          ),
        ],
      ],
    );
  }

  Widget _addressStep() => Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          HollowDialogText(
              widget.replacing == null ? kNodeSetupNote : kNodeAddressNote),
          const SizedBox(height: HollowSpacing.lg),
          const SettingsFieldLabel(label: kNodeAddressLabel),
          const SizedBox(height: HollowSpacing.xs),
          HollowTextField(
            key: const ValueKey('node-address'),
            controller: _address,
            hintText: kNodeAddressHint,
            autofocus: true,
            keyboardType: TextInputType.url,
            onChanged: (_) => setState(() {}),
            onSubmitted: (_) => _ready ? _read() : null,
          ),
        ],
      );

  @override
  Widget build(BuildContext context) {
    final probe = _probe;
    final moved = probe != null &&
        widget.replacing != null &&
        widget.replacing!.nodeId != probe.nodeId;
    final String title;
    if (probe != null) {
      title = moved ? kNodeKeyChangedTitle : kNodeTrustTitle;
    } else if (widget.keyChanged) {
      title = kNodeKeyChangedTitle;
    } else {
      title = widget.replacing == null ? kNodeConnectTitle : kNodeChangeTitle;
    }
    return HollowDialog(
      title: title,
      width: 420,
      busy: actionRunning,
      error: actionError,
      content: probe != null
          ? _compare(probe)
          : widget.keyChanged
              ? HollowDialogText(_readFailed && !actionRunning
                  ? kNodeKeyReadFailed
                  : kNodeKeyReading)
              : _addressStep(),
      actions: [
        HollowButton.ghost(
          onPressed: actionRunning ? null : () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        if (probe == null)
          HollowButton.filled(
            onPressed: _ready ? _read : null,
            loading: actionRunning,
            child: Text(widget.keyChanged ? kNodeTryAgain : kNodeNext),
          )
        else
          HollowButton.filled(
            onPressed: _ready ? () => _trust(probe) : null,
            loading: actionRunning,
            child: Text(moved ? kNodeKeyChangedConfirm : kNodeTrustConfirm),
          ),
      ],
    );
  }
}
