import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/fold_text.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/label_channels.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/node_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_avatar.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_chip.dart';
import 'package:hollow/src/ui/components/hollow_empty_state.dart';
import 'package:hollow/src/ui/components/hollow_text_field.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/components/label_visuals.dart';
import 'package:hollow/src/ui/server_settings/pages/labels_page.dart'
    show LabelDot;
import 'package:hollow/src/ui/server_settings/server_settings_catalog.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/settings_shared.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// How many different labels a member may ever pick alone in one server, dropped
/// ones included: Rust's `MAX_SELF_REMEMBERED_LABELS`.
const kLabelsAMemberCanPick = 12;

/// What the node says when it refuses a label change (`handle_label_op`).
const _refusal = 'cannot manage labels';

/// A label switched here and not settled yet, over what the server says: a read
/// right after a queued write returns the set from before the tap.
class _Tap {
  final bool on;

  /// The node said no to a label change since this tap.
  bool refused = false;
  Timer? check;
  _Tap(this.on);
}

/// How you show up in one server: a nickname, the channels you joined by
/// picking their label, your other labels, and leaving. The nickname waits for
/// the unsaved bar; labels apply at once.
class ServerProfilePage extends ConsumerStatefulWidget {
  final String serverId;
  const ServerProfilePage({super.key, required this.serverId});

  @override
  ConsumerState<ServerProfilePage> createState() => _ServerProfilePageState();
}

class _ServerProfilePageState extends ConsumerState<ServerProfilePage> {
  /// The last tap on each label, by label id.
  final Map<String, _Tap> _taps = {};
  static const _settleAfter = Duration(seconds: 3);

  /// How often to look for a pick the node has neither made nor refused.
  static const _settleTries = 10;

  String get _sid => widget.serverId;

  @override
  void dispose() {
    for (final tap in _taps.values) {
      tap.check?.cancel();
    }
    super.dispose();
  }

  Future<void> _set(crdt_api.LabelFfi label, bool on) async {
    final me = ref.read(identityProvider).peerId ?? '';
    if (me.isEmpty) return;
    final id = label.labelId;
    _taps[id]?.check?.cancel();
    final tap = _Tap(on);
    setState(() => _taps[id] = tap);
    _settleLater(label, tap, _settleTries);
    try {
      await (on
          ? crdt_api.assignLabel(serverId: _sid, labelId: id, peerId: me)
          : crdt_api.unassignLabel(serverId: _sid, labelId: id, peerId: me));
    } catch (e) {
      if (!mounted) return;
      // A newer tap on the same label owns it now.
      if (identical(_taps[id], tap)) {
        tap.check?.cancel();
        setState(() => _taps.remove(id));
      }
      HollowToast.show(
          context,
          friendlyError(e, fallback: "Couldn't change that. Try again."),
          type: HollowToastType.error);
    }
  }

  void _settleLater(crdt_api.LabelFfi label, _Tap tap, int tries) =>
      tap.check = Timer(
          _settleAfter, () => unawaited(_settle(label, tap, tries - 1)));

  /// Hands a tap over to what the server says. Not stored alone never reads as
  /// refused: a busy node is only late, so without its no the tap waits.
  Future<void> _settle(crdt_api.LabelFfi label, _Tap tap, int triesLeft) async {
    bool? stored;
    try {
      stored = _stored(await ref.refresh(serverMembersProvider(_sid).future))
              ?.contains(label.labelId) ??
          false;
    } catch (_) {
      // The list keeps its last answer.
    }
    if (!mounted || !identical(_taps[label.labelId], tap)) return;
    final kept = stored == tap.on;
    if (!kept && !tap.refused && triesLeft > 0) {
      _settleLater(label, tap, triesLeft);
      return;
    }
    setState(() => _taps.remove(label.labelId));
    if (kept) return;
    // The node never says why, so this is what can be true and what helps.
    final said = !tap.refused
        ? "${label.name} isn't saved yet. Check again in a moment."
        : tap.on
            ? "Couldn't pick ${label.name}. You can pick at most "
                '$kLabelsAMemberCanPick different labels in one server, and ones '
                'you dropped count too. Staff can still give it to you.'
            : "Couldn't take ${label.name} off. Staff can do that for you.";
    HollowToast.show(context, said,
        type: HollowToastType.error, duration: const Duration(seconds: 8));
  }

  /// The labels the server says we have.
  Set<String>? _stored(List<crdt_api.MemberFfi>? members) {
    final me = ref.read(identityProvider).peerId ?? '';
    return members
        ?.where((m) => m.peerId == me)
        .firstOrNull
        ?.labels
        .map((l) => l.labelId)
        .toSet();
  }

  /// What a label's channels are to you. Only a channel you do not get into yet
  /// is something the switch opens; for the rest it says what is so, since a
  /// role, a grant or another label may let you in as well. [off] is a switch
  /// that is off and settled: just switched off, its channels are still closing.
  /// A channel this device hides as NSFW is counted, never named: a label opens it,
  /// and the device still will not show it.
  String _optInLine(LabelChannels all, AgeGateState gate, {required bool off}) {
    final already = off ? 'already ' : '';
    bool marked(ChannelInfo c) => c.nsfw && !gate.showNsfwChannels;
    final opens = LabelChannels(
      see: [for (final c in all.see) if (!marked(c)) c],
      post: [for (final c in all.post) if (!marked(c)) c],
    );
    String hidden(int count) =>
        '$count NSFW channel${count == 1 ? '' : 's'}, hidden on this device';
    final hiddenSee = all.see.where(marked).length;
    final hiddenPost = all.post.where(marked).length;
    return [
      for (final (lead, channels) in [
        ('Opens', opens.see.where((c) => !c.meCanSee)),
        ('Lets you post in', opens.post.where((c) => !c.meCanPost)),
        ('You ${already}see', opens.see.where((c) => c.meCanSee)),
        ('You can ${already}post in', opens.post.where((c) => c.meCanPost)),
      ])
        if (channels.isNotEmpty) '$lead ${nameChannels(channels.toList())}',
      if (hiddenSee > 0) 'Opens ${hidden(hiddenSee)}',
      if (hiddenPost > 0) 'Lets you post in ${hidden(hiddenPost)}',
    ].join('. ');
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final me = ref.watch(identityProvider).peerId ?? '';
    final profiles = ref.watch(profileProvider);
    final myName = displayNameFor(profiles, me);
    final serverName = ref.watch(serverListProvider)[_sid]?.name ?? 'this server';
    final isOwner = ref.watch(myRoleProvider(_sid)).valueOrNull == 'owner';
    final draft = ref.read(serverSettingsDraftProvider(_sid).notifier);
    final labelsAsync = ref.watch(serverLabelsProvider(_sid));
    final labels = labelsAsync.valueOrNull;
    final stored = _stored(ref.watch(serverMembersProvider(_sid)).valueOrNull);
    bool has(String id) => _taps[id]?.on ?? stored?.contains(id) ?? false;
    ref.listen(nodeProvider, (_, node) {
      if (!'${node.error}'.contains(_refusal)) return;
      for (final tap in _taps.values) {
        tap.refused = true;
      }
    });

    // By server id, so a phone settings page of a server that is not the
    // selected one hears its updates too.
    final channelsAsync = ref.watch(serverChannelsProvider(_sid));
    final channels = channelsAsync.valueOrNull;
    final gate = ref.watch(ageGateProvider);
    final optIn = <(crdt_api.LabelFfi, LabelChannels)>[];
    final others = <crdt_api.LabelFfi>[];
    for (final l in labels ?? const <crdt_api.LabelFfi>[]) {
      final opens = l.access || channels == null
          ? const LabelChannels()
          : _nameable(LabelChannels.of(l.labelId, channels.values)
              .sayable(gate.namesMarked));
      opens.isEmpty ? others.add(l) : optIn.add((l, opens));
    }
    final loading =
        labels == null || (channels == null && !channelsAsync.hasError);

    return SettingsPage(
      title: 'Profile',
      intro: 'How you show up in $serverName. Everywhere else you stay '
          '$myName.',
      children: [
        Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          mainAxisSize: MainAxisSize.min,
          children: [
            const SettingsFieldLabel(label: 'Nickname'),
            const SizedBox(height: HollowSpacing.xs),
            HollowTextField(
              controller: draft.nickname,
              hintText: myName,
              maxLength: 32,
              inputFormatters:
                  FoldText.nameFormatters(FoldText.nicknameChars),
            ),
            const SizedBox(height: HollowSpacing.md),
            // A message as others will see it, live from the field.
            ListenableBuilder(
              listenable: draft.nickname,
              builder: (context, _) {
                final shown = draft.nickname.text.trim();
                return Row(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    HollowAvatar(peerId: me, size: 32),
                    const SizedBox(width: HollowSpacing.md),
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Text(shown.isEmpty ? myName : shown,
                              style: HollowTypography.label
                                  .copyWith(color: hollow.accentText)),
                          Text('Anyone up for a patch swap tonight?',
                              style: HollowTypography.body
                                  .copyWith(color: hollow.textPrimary)),
                        ],
                      ),
                    ),
                  ],
                );
              },
            ),
          ],
        ),
        if (!loading && optIn.isNotEmpty)
          SettingsSection(
            title: 'Opt-in channels',
            subtitle: 'Switch a label on to join its channels. Others see the '
                'label on your profile.',
            children: [
              for (final (l, opens) in optIn)
                SettingsRow(
                  key: ValueKey(l.labelId),
                  title: l.name,
                  subtitle: _optInLine(opens, gate,
                      off: !has(l.labelId) && !_taps.containsKey(l.labelId)),
                  leading: LabelDot(color: parseLabelColor(l.color)),
                  trailing: HollowToggle(
                    value: has(l.labelId),
                    onChanged: (on) => _set(l, on),
                    semanticLabel: l.name,
                  ),
                ),
            ],
          ),
        // With every label a switch above, there is nothing left to pick here.
        if (loading || others.isNotEmpty || optIn.isEmpty)
          SettingsSection(
            title: 'Your labels',
            subtitle: '${SettingsDensity.touchOf(context) ? 'Tap' : 'Click'} '
                'one to pick it or take it off. Access labels come from staff.',
            children: [
              if (labels == null && labelsAsync.hasError)
                SettingsLoadFailed(
                  title: "The labels didn't load",
                  onRetry: () => ref.invalidate(serverLabelsProvider(_sid)),
                )
              else if (loading)
                const SizedBox.shrink()
              else if (labels.isEmpty)
                const HollowEmptyState(
                  dense: true,
                  title: 'This server has no labels yet',
                )
              else
                Wrap(
                  spacing: HollowSpacing.sm,
                  runSpacing: HollowSpacing.sm,
                  children: [
                    for (final l in others)
                      HollowChip(
                        label: l.name,
                        leading: LabelDot(color: parseLabelColor(l.color)),
                        selected: has(l.labelId),
                        trailingIcon: l.access ? LucideIcons.lock : null,
                        semanticLabel: l.access
                            ? '${l.name}, an access label staff hand out'
                            : l.name,
                        onTap: l.access
                            ? () => HollowToast.show(
                                context, 'Access labels come from staff')
                            : () => _set(l, !has(l.labelId)),
                      ),
                  ],
                ),
            ],
          ),
        if (!isOwner)
          SettingsSection(
            title: 'Danger zone',
            children: [
              SettingsRow(
                title: 'Leave $serverName',
                subtitle: "You'll need a new invite to come back",
                trailing: HollowButton.outline(
                  danger: true,
                  compact: true,
                  onPressed: () => confirmLeaveServer(context, ref, _sid),
                  child: const Text('Leave server'),
                ),
              ),
            ],
          ),
      ],
    );
  }
}

/// The channels a cosmetic label may name to anyone: it lets them in itself, or
/// they are in already. A posting gate alone would name a channel staff keep
/// closed.
LabelChannels _nameable(LabelChannels opens) => LabelChannels(
      see: opens.see,
      post: [
        for (final c in opens.post)
          if (c.hasAccess) c,
      ],
    );
