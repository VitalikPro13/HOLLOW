import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/label_channels.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_empty_state.dart';
import 'package:hollow/src/ui/components/hollow_list_row.dart';
import 'package:hollow/src/ui/components/hollow_section_header.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/components/label_visuals.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// Which gate the picker sets.
enum AccessLabelGate { see, post }

/// What one gate is set to: a role tier, or labels.
class GateSetting {
  final String tier;
  final List<String> labels;

  const GateSetting.tier(this.tier) : labels = const [];

  /// Labels carry the Admin+ stamp Rust pairs with them. An emptied pick keeps
  /// that tier: writing a bare clear would uncover whatever tier lies under
  /// the gate, which another admin may have set to Everyone meanwhile.
  GateSetting.labels(Iterable<String> ids)
      : tier = 'admin',
        labels = List.unmodifiable(ids);

  /// [channel] as it reads once this is written.
  ChannelInfo on(ChannelInfo channel, AccessLabelGate gate) =>
      gate == AccessLabelGate.see
          ? channel.copyWith(visibility: tier, visibilityLabels: labels)
          : channel.copyWith(posting: tier, postingLabels: labels);

  /// Rust clears a gate's labels when its tier is set.
  Future<void> write({
    required String serverId,
    required String channelId,
    required AccessLabelGate gate,
  }) =>
      switch ((gate, labels.isEmpty)) {
        (AccessLabelGate.see, true) => crdt_api.setChannelVisibility(
            serverId: serverId, channelId: channelId, visibility: tier),
        (AccessLabelGate.see, false) => crdt_api.setChannelVisibilityLabels(
            serverId: serverId, channelId: channelId, labels: labels),
        (AccessLabelGate.post, true) => crdt_api.setChannelPosting(
            serverId: serverId, channelId: channelId, posting: tier),
        (AccessLabelGate.post, false) => crdt_api.setChannelPostingLabels(
            serverId: serverId, channelId: channelId, labels: labels),
      };
}

/// The picker's title, owned here so every surface asks the same question.
/// [target] names what the gate is on: "#general", "the channels in General".
String accessLabelPickerTitle(AccessLabelGate gate, String target) =>
    gate == AccessLabelGate.see
        ? 'Who can see $target'
        : 'Who can post in $target';

/// Multi-select picker for the labels on a channel's gate, access and cosmetic.
/// Returns what the gate becomes, or null on cancel and when nothing changed.
Future<GateSetting?> showAccessLabelPicker({
  required BuildContext context,
  required String serverId,
  required Set<String> initial,
  required String target,
  AccessLabelGate gate = AccessLabelGate.see,
}) async {
  final picked = await showHollowDialog<Set<String>>(
    context: context,
    builder: (_) => _AccessLabelPickerDialog(
      serverId: serverId,
      title: accessLabelPickerTitle(gate, target),
      gate: gate,
      initial: initial,
    ),
  );
  if (picked == null || setEquals(picked, initial)) return null;
  return GateSetting.labels(picked);
}

class _AccessLabelPickerDialog extends ConsumerStatefulWidget {
  final String serverId;
  final String title;
  final AccessLabelGate gate;
  final Set<String> initial;

  const _AccessLabelPickerDialog({
    required this.serverId,
    required this.title,
    required this.gate,
    required this.initial,
  });

  @override
  ConsumerState<_AccessLabelPickerDialog> createState() =>
      _AccessLabelPickerDialogState();
}

class _AccessLabelPickerDialogState
    extends ConsumerState<_AccessLabelPickerDialog> {
  late Set<String> _selected;

  @override
  void initState() {
    super.initState();
    _selected = {...widget.initial};
  }

  @override
  Widget build(BuildContext context) {
    final labelsAsync = ref.watch(serverLabelsProvider(widget.serverId));
    final all = labelsAsync.valueOrNull ?? const <crdt_api.LabelFfi>[];
    final see = widget.gate == AccessLabelGate.see;

    final Widget labels;
    if (labelsAsync.isLoading && all.isEmpty) {
      labels = const HollowSpinner.medium();
    } else if (labelsAsync.hasError && all.isEmpty) {
      labels = const HollowEmptyState(
        dense: true,
        title: "Couldn't load the labels",
        description: 'Close this and try again.',
      );
    } else if (all.isEmpty) {
      labels = const HollowEmptyState(
        dense: true,
        title: 'No labels yet',
        description: 'Create one under Labels first.',
      );
    } else {
      final access = all.where((l) => l.access).toList();
      final cosmetic = all.where((l) => !l.access).toList();
      labels = Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (access.isNotEmpty)
            ..._group('Access labels', 'Staff hand these out', access),
          if (access.isNotEmpty && cosmetic.isNotEmpty)
            const SizedBox(height: HollowSpacing.lg),
          if (cosmetic.isNotEmpty)
            ..._group('Cosmetic labels',
                'Anyone can pick these on their Profile page', cosmetic),
        ],
      );
    }

    return HollowDialog(
      title: widget.title,
      width: 420,
      scrollable: false,
      content: _ScrollAboveNote(
        note: _note(all, see: see),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            HollowDialogText(see
                ? 'Members with any of these labels can see it. Admins and the '
                    'owner always can.'
                : 'Members with any of these labels can post. Admins and the '
                    'owner always can.'),
            const SizedBox(height: HollowSpacing.lg),
            labels,
          ],
        ),
      ),
      actions: [
        HollowButton.ghost(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        HollowButton.filled(
          onPressed: () => Navigator.of(context).pop(_selected),
          child: const Text('Apply'),
        ),
      ],
    );
  }

  List<Widget> _group(
          String title, String who, List<crdt_api.LabelFfi> labels) =>
      [
        HollowSectionHeader(title, subtitle: who, dense: true),
        Wrap(
          spacing: HollowSpacing.sm,
          runSpacing: HollowSpacing.sm,
          children: [
            for (final l in labels)
              LabelChip(
                label: l,
                selected: _selected.contains(l.labelId),
                onTap: () => setState(() {
                  if (!_selected.remove(l.labelId)) {
                    _selected.add(l.labelId);
                  }
                }),
              ),
          ],
        ),
      ];

  /// What Apply does that the chips alone do not say, or null.
  Widget? _note(List<crdt_api.LabelFfi> all, {required bool see}) {
    if (_selected.isEmpty) {
      if (widget.initial.isEmpty) return null;
      return HollowDialogText('With no label, only admins and the owner can '
          '${see ? 'see it' : 'post'}.');
    }
    final names = [
      for (final l in all)
        if (!l.access && _selected.contains(l.labelId)) l.name,
    ];
    if (names.isEmpty) return null;
    // Beside access labels too, since one label is enough. Posting needs sight of
    // the channel as well, and that may be staff's to give.
    return _Warning('Anyone ${see ? '' : 'who can see it '}can pick '
        '${joinNames(names, last: 'or')} and ${see ? 'get in' : 'post'}.');
  }
}

/// [child] scrolls and [note] stays under it, beside the actions: a server with
/// dozens of labels would push it out of sight.
class _ScrollAboveNote extends StatelessWidget {
  final Widget child;
  final Widget? note;
  const _ScrollAboveNote({required this.child, required this.note});

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, box) => Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Flexible(
            // As HollowDialog's own scroll: focus rings are not clipped at the
            // text edge.
            child: HollowBleed(
              horizontal: HollowSpacing.lg,
              child: SingleChildScrollView(
                padding:
                    const EdgeInsets.symmetric(horizontal: HollowSpacing.lg),
                child: child,
              ),
            ),
          ),
          if (note != null)
            // Three long names at a large text size would leave the labels no
            // room, so past this the note scrolls too.
            ConstrainedBox(
              constraints: BoxConstraints(maxHeight: box.maxHeight * 0.7),
              child: SingleChildScrollView(
                padding: const EdgeInsets.only(top: HollowSpacing.lg),
                child: note,
              ),
            ),
        ],
      ),
    );
  }
}

class _Warning extends StatelessWidget {
  final String text;
  const _Warning(this.text);

  @override
  Widget build(BuildContext context) {
    return Row(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Padding(
          // Level with the first line's x-height.
          padding: const EdgeInsets.only(top: HollowSpacing.xxs),
          child: Icon(LucideIcons.triangleAlert,
              size: 16, color: HollowTheme.of(context).warning),
        ),
        const SizedBox(width: HollowSpacing.sm),
        Expanded(child: HollowDialogText(text)),
      ],
    );
  }
}
