import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/name_color_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/ui/components/hollow_avatar.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_empty_state.dart';
import 'package:hollow/src/ui/components/hollow_list_row.dart';
import 'package:hollow/src/ui/components/hollow_text_field.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/settings_target.dart';
import 'package:hollow/src/ui/storage_node/storage_node_copy.dart';

/// Settings > Security > Privacy: who our node is offered to (never anyone
/// automatically; an offer waits for the friend's yes) and what we do with
/// offers friends make us.
class StorageNodePrivacyRows extends ConsumerWidget {
  const StorageNodePrivacyRows({super.key});

  Future<void> _run(BuildContext context, Future<void> Function() f) async {
    try {
      await f();
    } catch (e) {
      if (context.mounted) {
        HollowToast.show(context, friendlyError(e),
            type: HollowToastType.error);
      }
    }
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final sharing = ref.watch(nodeSharingProvider);
    final hasNode = ref.watch(ownNodeViewProvider) != null;
    final actions = ref.read(nodeActionsProvider);
    final profiles = ref.watch(profileProvider);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: [
        SettingsTargetRow(
          target: SettingsTarget.whoMayUseMyNode,
          child: SettingsChoiceRow<String>(
            title: kNodeWhoTitle,
            subtitle: hasNode
                ? nodeWhoSubtitle(sharing.mode,
                    leftOut: sharing.mode == 'all' ? sharing.leftOut.length : 0)
                : kNodeWhoNoNode,
            info: hasNode ? kNodeWhoInfo : null,
            value: sharing.mode,
            options: kNodeWhoOptions,
            // Each list belongs to its own choice: switching back finds it.
            onChanged: hasNode
                ? (mode) => _run(
                    context,
                    () => actions.setGrants(mode,
                        picks: sharing.picks, leftOut: sharing.leftOut))
                : null,
          ),
        ),
        if (hasNode && sharing.mode == 'all')
          SettingsRow(
            title: kNodeLeftOutTitle,
            subtitle: nodeLeftOutText([
              for (final m in sharing.leftOut) displayNameFor(profiles, m),
            ]),
            trailing: HollowButton.outline(
              compact: true,
              touch: SettingsDensity.touchOf(context),
              onPressed: () => showNodePickDialog(context),
              child: const Text(kNodeChoose),
            ),
          ),
        if (hasNode && sharing.mode == 'picked')
          SettingsRow(
            title: kNodePickedTitle,
            subtitle: nodePickedText([
              for (final m in sharing.picks) displayNameFor(profiles, m),
            ]),
            trailing: HollowButton.outline(
              compact: true,
              touch: SettingsDensity.touchOf(context),
              onPressed: () => showNodePickDialog(context),
              child: const Text(kNodeChoose),
            ),
          ),
        SettingsChoiceRow<String>(
          title: kNodeOffersTitle,
          subtitle: nodeOffersSubtitle(sharing.offerDefault),
          info: kNodeOffersInfo,
          value: sharing.offerDefault,
          options: kNodeOffersOptions,
          onChanged: (v) => _run(context, () => actions.setOfferDefault(v)),
        ),
      ],
    );
  }
}

/// The friends our node is offered to: under "Picked friends" the ones
/// switched on, under "All friends" everyone but the ones switched off.
Future<void> showNodePickDialog(BuildContext context) => showHollowDialog<void>(
      context: context,
      builder: (_) => const _PickDialog(),
    );

class _PickDialog extends ConsumerStatefulWidget {
  const _PickDialog();

  @override
  ConsumerState<_PickDialog> createState() => _PickDialogState();
}

/// Past this many friends the pick list gets a filter.
const _kFilterFrom = 8;

class _PickDialogState extends ConsumerState<_PickDialog>
    with HollowDialogAction {
  late final bool _all = ref.read(nodeSharingProvider).mode == 'all';

  /// Under "All friends", the friends left out; otherwise the friends picked.
  late final Set<String> _list = {
    ...(_all
        ? ref.read(nodeSharingProvider).leftOut
        : ref.read(nodeSharingProvider).picks)
  };

  bool _offered(String m) => _all ? !_list.contains(m) : _list.contains(m);

  void _set(String m, bool offered) => setState(() {
        if (offered != _all) {
          _list.add(m);
        } else {
          _list.remove(m);
        }
      });
  final _filter = TextEditingController();

  @override
  void dispose() {
    _filter.dispose();
    super.dispose();
  }

  Future<void> _save() async {
    final actions = ref.read(nodeActionsProvider);
    final sharing = ref.read(nodeSharingProvider);
    final list = _list.toList()..sort();
    if (await runDialogAction(() => _all
            ? actions.setGrants('all', picks: sharing.picks, leftOut: list)
            : actions.setGrants('picked',
                picks: list, leftOut: sharing.leftOut)) &&
        mounted) {
      Navigator.of(context).pop();
    }
  }

  @override
  Widget build(BuildContext context) {
    final profiles = ref.watch(profileProvider);
    final friends = [
      for (final f in ref.watch(friendsProvider).values)
        if (f.status == 'accepted') f.peerId,
    ]..sort((a, b) => displayNameFor(profiles, a)
        .toLowerCase()
        .compareTo(displayNameFor(profiles, b).toLowerCase()));
    final touch = SettingsDensity.touchOf(context);
    final query = _filter.text.trim().toLowerCase();
    final shown = query.isEmpty
        ? friends
        : [
            for (final m in friends)
              if (displayNameFor(profiles, m).toLowerCase().contains(query)) m,
          ];
    return HollowDialog(
      title: kNodePickTitle,
      width: 420,
      busy: actionRunning,
      error: actionError,
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          HollowDialogText(_all ? kNodeLeftOutBody : kNodePickBody),
          const SizedBox(height: HollowSpacing.md),
          if (friends.length > _kFilterFrom) ...[
            HollowTextField(
              controller: _filter,
              hintText: kNodePickFilter,
              onChanged: (_) => setState(() {}),
            ),
            const SizedBox(height: HollowSpacing.sm),
          ],
          if (friends.isEmpty)
            const HollowEmptyState(
                title: kNodePickNoFriends,
                description: kNodePickNoFriendsHint,
                dense: true)
          else if (shown.isEmpty)
            const HollowEmptyState(title: kNodePickNoMatch, dense: true),
          for (final m in shown)
            HollowListRow(
              touch: touch,
              leading: HollowAvatar(peerId: m, size: 32),
              title: displayNameFor(profiles, m),
              titlePaint: ref.chosenNamePaintOf(m, HollowTheme.of(context)),
              onTap: () => _set(m, !_offered(m)),
              trailing: HollowToggle(
                value: _offered(m),
                semanticLabel: displayNameFor(profiles, m),
                onChanged: (v) => _set(m, v),
              ),
            ),
        ],
      ),
      actions: [
        HollowButton.ghost(
          onPressed: actionRunning ? null : () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        HollowButton.filled(
          onPressed: _save,
          loading: actionRunning,
          child: const Text(kNodePickSave),
        ),
      ],
    );
  }
}
