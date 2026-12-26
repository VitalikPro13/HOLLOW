import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/brand_icons.dart';
import 'package:hollow/src/core/build_variant.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/providers/owner_notice_provider.dart';
import 'package:hollow/src/core/providers/relay_status_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/twitch.dart' as twitch_api;
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/follow_days_steps.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_text_field.dart';
import 'package:hollow/src/ui/components/hollow_text_link.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/dialogs/invite_dialog.dart'
    show
        PausedInviteReset,
        kInvitePausedAskOwnerShort,
        kInvitePausedReason,
        kInvitePausedStartsSoon;
import 'package:hollow/src/ui/server_settings/server_settings_widgets.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/settings_shared.dart';

/// What the member limit row says: the upper bound a blank field means, or that
/// the server is full.
String _memberLimitText(crdt_api.ServerCapacityFfi? capacity) {
  if (capacity == null) {
    return 'Blank means no limit. Nobody already here is removed.';
  }
  if (serverIsFull(capacity)) {
    final members = capacity.limit == 1 ? 'member' : 'members';
    return 'This server is full (${capacity.limit} $members). New people can '
        'join once someone leaves.';
  }
  return 'Blank means up to ${capacity.hardCap}. Nobody already here is removed.';
}

const String kJoinsWaitingTitle = 'New members are waiting to join';
const String kJoinsWaitingText = "Today's limit on new members is full. Raise "
    "it, or reset the invite link if people you don't know are using it up.";
const String kCheckpointTooLargeTitle =
    "Hollow can't save a fresh copy of this server";
const String kCheckpointTooLargeText = 'Its channels, roles and member records '
    'have outgrown the copy, so joining and syncing get slower. This version '
    "of Hollow can't make it smaller. An update will. Until then, a lower "
    'limit on new members per day slows how fast it grows.';

/// Absent means on at three days, matching Rust's `relay_catchup_secs()`.
const int _kCatchupDefaultDays = 3;

/// Who gets in, and what the relay keeps for members while they're away.
/// Switches, chips and menus write at once; the member limit is a field and
/// waits for the unsaved bar.
class AccessPage extends ConsumerStatefulWidget {
  final String serverId;
  const AccessPage({super.key, required this.serverId});

  @override
  ConsumerState<AccessPage> createState() => _AccessPageState();
}

class _AccessPageState extends ConsumerState<AccessPage>
    with PausedInviteReset {
  final Map<String, String> _values = {};
  bool _loaded = false;

  /// A failed read hides the controls: shown with blank values, one tap
  /// would overwrite the real ones.
  bool _loadFailed = false;

  /// The new members per day field, which Raise limit takes the owner to.
  final _paceFocus = FocusNode();

  static const _keys = [
    'is_private',
    'is_nsfw',
    'relay_catchup_secs',
    'twitch_verification_enabled',
    'twitch_channel_name',
    'twitch_channel_id',
    'twitch_min_follow_days',
    'twitch_require_sub',
    'twitch_owner_verify',
  ];

  String get _sid => widget.serverId;

  @override
  void initState() {
    super.initState();
    _load();
  }

  @override
  void dispose() {
    _paceFocus.dispose();
    super.dispose();
  }

  @override
  String get pausedServerId => _sid;

  @override
  void onPausedResetLifted() => HollowToast.show(context, 'Invite link reset',
      type: HollowToastType.success);

  @override
  void onPausedResetFailed(String message) =>
      HollowToast.show(context, message, type: HollowToastType.error);

  Future<void> _load() async {
    try {
      for (final key in _keys) {
        _values[key] = await ref
            .read(serverSettingProvider((serverId: _sid, key: key)).future);
      }
    } catch (_) {
      if (mounted) setState(() => _loadFailed = true);
      return;
    }
    if (mounted) setState(() => _loaded = true);
  }

  void _retry() {
    for (final key in _keys) {
      ref.invalidate(serverSettingProvider((serverId: _sid, key: key)));
    }
    setState(() => _loadFailed = false);
    _load();
  }

  bool _flag(String key) => _values[key] == 'true';

  int get _catchupDays {
    final raw = _values['relay_catchup_secs'] ?? '';
    if (raw.isEmpty) return _kCatchupDefaultDays;
    final secs = int.tryParse(raw) ?? 0;
    if (secs <= 0) return 0;
    return secs <= 86400 ? 1 : (secs <= 3 * 86400 ? 3 : 7);
  }

  /// Writes [changes] with the page already showing them; reverts and says so
  /// on failure.
  Future<void> _write(Map<String, String> changes) async {
    final before = {for (final k in changes.keys) k: _values[k] ?? ''};
    setState(() => _values.addAll(changes));
    try {
      for (final e in changes.entries) {
        await crdt_api.updateServerSetting(
            serverId: _sid, key: e.key, value: e.value);
      }
      if (changes.containsKey('is_nsfw')) {
        ref.invalidate(serverIsNsfwProvider(_sid));
      }
    } catch (e) {
      if (!mounted) return;
      setState(() => _values.addAll(before));
      HollowToast.show(
          context, friendlyError(e, fallback: "Couldn't save that. Try again."),
          type: HollowToastType.error);
    }
  }

  Future<void> _setTwitch(bool on) async {
    if (on && (_values['twitch_channel_id'] ?? '').isEmpty) {
      // Nothing to check against yet: ask for the channel first.
      final picked = await _editTwitchChannel();
      if (picked == null) return;
      await _write({
        'twitch_channel_name': picked.name,
        'twitch_channel_id': picked.id,
        'twitch_verification_enabled': 'true',
      });
      return;
    }
    await _write({'twitch_verification_enabled': on ? 'true' : 'false'});
  }

  Future<({String name, String id})?> _editTwitchChannel() {
    return showHollowDialog<({String name, String id})>(
      context: context,
      builder: (_) => TwitchChannelDialog(
        name: _values['twitch_channel_name'] ?? '',
        id: _values['twitch_channel_id'] ?? '',
      ),
    );
  }

  Future<void> _changeTwitchChannel() async {
    final picked = await _editTwitchChannel();
    if (picked == null) return;
    await _write({
      'twitch_channel_name': picked.name,
      'twitch_channel_id': picked.id,
    });
  }

  /// Owner only: a new join key, so every invite link out there stops working.
  Future<void> _confirmResetInviteLink() async {
    var held = false;
    final done = await showHollowConfirm(
      context: context,
      title: 'Reset the invite link?',
      message: 'Every invite link to this server stops working, including '
          'ones already shared. Anyone still waiting to join through an old '
          'link is turned away. People already here stay, and Invite people '
          'gives you the new link.',
      confirmLabel: 'Reset link',
      destructive: true,
      onConfirm: () async => held =
          (await crdt_api.resetServerInviteLink(serverId: _sid)).startsAtMs !=
              null,
    );
    if (done) {
      ref
          .read(ownerNoticeProvider.notifier)
          .dismiss(_sid, OwnerNotice.joinsWaiting);
    }
    if (done && mounted) {
      // A reset held for this device's clock has no new link yet.
      HollowToast.show(context, held ? kInvitePausedStartsSoon : 'Invite link reset',
          type: held ? HollowToastType.info : HollowToastType.success);
    }
  }

  void _raisePace() {
    final field = ref.read(serverSettingsDraftProvider(_sid).notifier).freshMemberPace;
    _paceFocus.requestFocus();
    field.selection =
        TextSelection(baseOffset: 0, extentOffset: field.text.length);
  }

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final draft = ref.read(serverSettingsDraftProvider(_sid).notifier);
    final capacity = ref.watch(serverCapacityProvider(_sid));
    final isOwner = ref.watch(myRoleProvider(_sid)).valueOrNull == 'owner';
    final oldRelay =
        isOwner && relayPredatesDeviceLock(ref.watch(relayStatusProvider));
    listenForPausedLift();
    // Unknown shows neither notice: Access offers no link, and the plain reset
    // below works whatever the pause.
    final read = ref.watch(inviteLinkProvider(_sid)).valueOrNull;
    final paused = isOwner && ownLinksPaused(read);
    final askOwner = !isOwner && othersLinksPaused(read);
    // Paused links come first: Rust never says joins wait while they are.
    final notice = isOwner ? ref.watch(ownerNoticeForServerProvider(_sid)) : null;
    final twitchOn = _flag('twitch_verification_enabled');
    final catchup = _catchupDays;
    final channelName = _values['twitch_channel_name'] ?? '';
    final channelId = _values['twitch_channel_id'] ?? '';
    final minDays =
        effectiveFollowStep(int.tryParse(_values['twitch_min_follow_days'] ?? '') ?? 0);

    const intro = "Who can get in, and what the relay keeps for members "
        "while they're away.";
    if (!_loaded) {
      return SettingsPage(
        title: 'Access',
        intro: intro,
        children: [
          if (_loadFailed)
            SettingsLoadFailed(
              title: "The access settings didn't load",
              onRetry: _retry,
            ),
        ],
      );
    }

    return SettingsPage(
      title: 'Access',
      intro: intro,
      children: [
        SettingsSection(
          title: 'Joining',
          children: [
            if (oldRelay)
              const SettingsNote(
                "This server's relay needs an update before it can keep "
                'removed devices out of your invite lock. Ask the person who '
                'runs it to update.',
              ),
            SettingsSwitchRow(
              title: 'Private server',
              subtitle: 'Nobody new can join, even with an invite link. '
                  'Everyone already here stays.',
              value: _flag('is_private'),
              onChanged: _loaded
                  ? (v) => _write({'is_private': v ? 'true' : 'false'})
                  : null,
            ),
            SettingsSwitchRow(
              title: 'NSFW server',
              // What the switch costs every phone member stays in view.
              subtitle: "People confirm they're 18 or older before they join. "
                  'Phones hide it until each person allows NSFW on them.',
              value: _flag('is_nsfw'),
              onChanged: _loaded
                  ? (v) => _write({'is_nsfw': v ? 'true' : 'false'})
                  : null,
            ),
            SettingsRow(
              title: 'Member limit',
              subtitle: _memberLimitText(capacity),
              trailing: SizedBox(
                width: 112,
                child: HollowTextField(
                  controller: draft.maxMembers,
                  hintText: capacity == null ? 'No limit' : 'Up to ${capacity.hardCap}',
                  isDense: true,
                  keyboardType: TextInputType.number,
                  inputFormatters: [FilteringTextInputFormatter.digitsOnly],
                ),
              ),
            ),
            if (isOwner)
              SettingsRow(
                title: 'New members per day',
                stackWhenNarrow: true,
                stackLeadShare: 0.6,
                subtitle: 'How many new people can join each day. Blank '
                    'means $kFreshMemberPaceDefault.',
                info: 'People past the limit wait and get in later on their '
                    'own.',
                trailing: SizedBox(
                  width: 112,
                  child: HollowTextField(
                    controller: draft.freshMemberPace,
                    focusNode: _paceFocus,
                    hintText: '$kFreshMemberPaceDefault',
                    isDense: true,
                    keyboardType: TextInputType.number,
                    inputFormatters: [
                      FilteringTextInputFormatter.digitsOnly,
                      LengthLimitingTextInputFormatter(4),
                    ],
                  ),
                ),
              ),
            // Paused links stop nothing that works, so the reset needs no confirm.
            if (paused)
              SettingsRow(
                title: 'Invite links are paused',
                stackWhenNarrow: true,
                stackLeadShare: 0.6,
                subtitle: pausedResetNote ?? kInvitePausedReason,
                trailing: HollowButton.outline(
                  compact: true,
                  loading: pausedResetWaiting,
                  onPressed: resetPausedLinks,
                  child: const Text('Reset link'),
                ),
              )
            else if (askOwner)
              const SettingsRow(
                title: 'Invite links are paused',
                subtitle: kInvitePausedAskOwnerShort,
              )
            else if (isOwner) ...[
              if (notice == OwnerNotice.joinsWaiting)
                SettingsRow(
                  title: kJoinsWaitingTitle,
                  stackWhenNarrow: true,
                  stackLeadShare: 0.6,
                  subtitle: kJoinsWaitingText,
                  trailing: HollowButton.outline(
                    compact: true,
                    onPressed: _raisePace,
                    child: const Text('Raise limit'),
                  ),
                )
              else if (notice == OwnerNotice.checkpointTooLarge)
                const SettingsRow(
                  title: kCheckpointTooLargeTitle,
                  subtitle: kCheckpointTooLargeText,
                ),
              SettingsRow(
                title: 'Reset invite link',
                stackWhenNarrow: true,
                stackLeadShare: 0.6,
                subtitle: 'Every invite link shared so far stops working. '
                    'People already here stay.',
                trailing: HollowButton.outline(
                  danger: true,
                  compact: true,
                  onPressed: _confirmResetInviteLink,
                  child: const Text('Reset link'),
                ),
              ),
            ],
          ],
        ),
        if (ref.watch(twitchAvailableProvider))
          SettingsSection(
            title: 'Twitch verification',
            children: [
              SettingsRow(
                title: 'Check join requests against Twitch',
                subtitle: 'Only followers or subscribers of the channel can join',
                enabled: _loaded,
                leading: const _TwitchMark(),
                trailing: HollowToggle(
                  value: twitchOn,
                  semanticLabel: 'Check join requests against Twitch',
                  onChanged: _loaded ? _setTwitch : null,
                ),
              ),
              if (twitchOn) ...[
                SettingsRow(
                  title: 'Channel',
                  subtitleWidget: Text.rich(TextSpan(children: [
                    TextSpan(text: channelName.isEmpty ? 'No name' : channelName),
                    const TextSpan(text: ' · '),
                    TextSpan(
                      text: channelId,
                      style: HollowTypography.monoSmall
                          .copyWith(color: hollow.textSecondary),
                    ),
                  ])),
                  trailing: HollowButton.ghost(
                    compact: true,
                    semanticLabel: 'Change the Twitch channel',
                    onPressed: _changeTwitchChannel,
                    child: const Text('Change'),
                  ),
                ),
                SettingsRow(
                  title: 'Followed for at least',
                  subtitle: 'Any means following is enough',
                  trailing: SettingsMenuPicker<int>(
                    value: minDays,
                    semanticLabel: 'Followed for at least',
                    options: [
                      for (final d in kFollowDaySteps)
                        (d, d == 0 ? 'Any' : (d == 1 ? '1 day' : '$d days')),
                    ],
                    onChanged: (d) =>
                        _write({'twitch_min_follow_days': '$d'}),
                  ),
                ),
                SettingsSwitchRow(
                  title: 'Subscribers only',
                  subtitle: "Following isn't enough, they must subscribe",
                  value: _flag('twitch_require_sub'),
                  onChanged: (v) =>
                      _write({'twitch_require_sub': v ? 'true' : 'false'}),
                ),
                SettingsSwitchRow(
                  title: 'Only I accept requests',
                  subtitle: "A modified client can't get around it, but "
                      "requests wait until you're online",
                  value: _flag('twitch_owner_verify'),
                  onChanged: (v) =>
                      _write({'twitch_owner_verify': v ? 'true' : 'false'}),
                ),
              ],
            ],
          ),
        if (!ref.watch(twitchAvailableProvider) && twitchOn)
          _TwitchReadOnly(
            channel: channelName.isEmpty ? channelId : channelName,
            subscribersOnly: _flag('twitch_require_sub'),
            minDays: minDays,
            ownerAccepts: _flag('twitch_owner_verify'),
          ),
        SettingsSection(
          title: 'While members are away',
          children: [
            SettingsSwitchRow(
              title: 'Offline catch-up',
              subtitle: 'The relay keeps encrypted channel messages so '
                  "members can catch up. It can't read them.",
              info: 'Members catch up from it when nobody else is online. It '
                  'keeps text and file cards only, never the files.',
              value: catchup > 0,
              onChanged: _loaded
                  ? (v) => _write({
                        'relay_catchup_secs':
                            '${(v ? _kCatchupDefaultDays : 0) * 86400}'
                      })
                  : null,
            ),
            if (catchup > 0)
              SettingsChoiceRow<int>(
                title: 'Keep them for',
                value: catchup,
                options: const [(1, '1 day'), (3, '3 days'), (7, '7 days')],
                onChanged: (d) =>
                    _write({'relay_catchup_secs': '${d * 86400}'}),
              ),
          ],
        ),
      ],
    );
  }
}

/// Twitch verification in a build without Twitch: what is on, and where to
/// change it. Nothing here writes.
class _TwitchReadOnly extends StatelessWidget {
  final String channel;
  final bool subscribersOnly;
  final int minDays;
  final bool ownerAccepts;

  const _TwitchReadOnly({
    required this.channel,
    required this.subscribersOnly,
    required this.minDays,
    required this.ownerAccepts,
  });

  String get _who {
    final days = minDays == 1 ? '1 day' : '$minDays days';
    if (minDays == 0) {
      return 'Only ${subscribersOnly ? 'subscribers' : 'followers'} of $channel '
          'can join.';
    }
    return subscribersOnly
        ? 'Only subscribers who have followed $channel for at least $days can '
            'join.'
        : 'Only people who have followed $channel for at least $days can join.';
  }

  @override
  Widget build(BuildContext context) {
    return SettingsSection(
      title: 'Twitch verification',
      children: [
        SettingsRow(
          title: 'Join requests are checked against Twitch',
          subtitle: '$_who You can change this in Hollow on a computer.',
          leading: const _TwitchMark(),
        ),
        if (ownerAccepts)
          const SettingsRow(
            title: 'Only the owner accepts requests',
            subtitle: 'Requests wait until the owner is online',
          ),
      ],
    );
  }
}

class _TwitchMark extends StatelessWidget {
  const _TwitchMark();

  @override
  Widget build(BuildContext context) => const SizedBox.square(
        dimension: HollowSpacing.xl + HollowSpacing.sm,
        child: Center(
          child:
              Icon(BrandIcons.twitch, size: 20, color: BrandIconColors.twitch),
        ),
      );
}

/// The Twitch channel a join request is checked against: its name for the
/// joiner's messages and its numeric id for the check itself. Typing a name
/// looks the id up; the id field only shows when that cannot run.
@visibleForTesting
class TwitchChannelDialog extends StatefulWidget {
  final String name;
  final String id;
  const TwitchChannelDialog({super.key, required this.name, required this.id});

  @override
  State<TwitchChannelDialog> createState() => _TwitchChannelDialogState();
}

enum _Lookup { idle, looking, found, missing, failed }

class _TwitchChannelDialogState extends State<TwitchChannelDialog> {
  late final _name = TextEditingController(text: widget.name);
  late final _id = TextEditingController(text: widget.id);
  Timer? _debounce;
  _Lookup _lookup = _Lookup.idle;
  String _found = '';
  String? _lookupError;
  String? _error;
  bool _filling = false;

  /// The id typed by hand: an id with no name to look it up by, or chosen.
  late bool _manual = widget.id.isNotEmpty && widget.name.isEmpty;

  /// Bumped per lookup, so a slow answer for an older name is ignored.
  int _gen = 0;

  @override
  void dispose() {
    _debounce?.cancel();
    _name.dispose();
    _id.dispose();
    super.dispose();
  }

  void _onName(String _) {
    _debounce?.cancel();
    _error = null;
    final login = _name.text.trim();
    if (login.isEmpty) {
      _gen++;
      setState(() => _lookup = _Lookup.idle);
      return;
    }
    _debounce = Timer(const Duration(milliseconds: 600), () => _find(login));
  }

  Future<void> _find(String login) async {
    final gen = ++_gen;
    setState(() => _lookup = _Lookup.looking);
    try {
      final found = await twitch_api.twitchLookupChannel(login: login);
      if (!mounted || gen != _gen) return;
      setState(() {
        if (found == null) {
          _lookup = _Lookup.missing;
        } else {
          _lookup = _Lookup.found;
          _found = found.displayName;
          _id.text = found.id;
        }
      });
    } catch (e) {
      if (!mounted || gen != _gen) return;
      setState(() {
        _lookup = _Lookup.failed;
        _lookupError = friendlyError(e,
            fallback: "Couldn't look that channel up. Enter its ID below.");
      });
    }
  }

  /// Enter on the name: save once the id is known, else look it up now.
  void _submitName() {
    if (_id.text.trim().isNotEmpty && _lookup != _Lookup.looking) {
      _save();
      return;
    }
    final login = _name.text.trim();
    if (login.isEmpty) return;
    _debounce?.cancel();
    _find(login);
  }

  Future<void> _fill() async {
    setState(() {
      _filling = true;
      _error = null;
    });
    try {
      final userId = await twitch_api.twitchGetUserId();
      final username = await twitch_api.twitchGetUsername();
      if (!mounted) return;
      if (userId == null) {
        setState(() =>
            _error = 'Connect Twitch in Settings, Profile first.');
        return;
      }
      _gen++;
      _debounce?.cancel();
      setState(() {
        _id.text = userId;
        if (username != null) _name.text = username;
        _lookup = username == null ? _Lookup.idle : _Lookup.found;
        _found = username ?? '';
      });
    } catch (e) {
      if (mounted) {
        setState(() => _error = friendlyError(e,
            fallback: "Couldn't read your Twitch account. Try again."));
      }
    } finally {
      if (mounted) setState(() => _filling = false);
    }
  }

  void _save() {
    final id = _id.text.trim();
    if (id.isEmpty) return;
    final name = _lookup == _Lookup.found ? _found : _name.text.trim();
    Navigator.of(context).pop((name: name, id: id));
  }

  /// The quiet line under the name, while nothing is wrong.
  String? get _nameHint => switch (_lookup) {
        _Lookup.idle => _id.text.trim().isEmpty
            ? 'Type the channel name and Hollow finds it'
            : null,
        _Lookup.looking => 'Looking it up…',
        _Lookup.found => 'Found $_found',
        _ => null,
      };

  String? get _nameError => switch (_lookup) {
        _Lookup.missing => 'No Twitch channel has that name',
        _Lookup.failed => _lookupError,
        _ => null,
      };

  @override
  Widget build(BuildContext context) {
    final hollow = HollowTheme.of(context);
    final showIdField = _manual ||
        _lookup == _Lookup.missing ||
        _lookup == _Lookup.failed;
    final id = _id.text.trim();
    final hint = _nameHint;
    return HollowDialog(
      title: 'Twitch channel',
      width: 420,
      error: _error,
      content: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: [
          const SettingsFieldLabel(label: 'Channel name'),
          const SizedBox(height: HollowSpacing.xs),
          HollowTextField(
            controller: _name,
            hintText: 'As it appears in twitch.tv/name',
            maxLength: 25,
            showCounter: false,
            autofocus: true,
            errorText: _nameError,
            onChanged: _onName,
            onSubmitted: (_) => _submitName(),
          ),
          if (hint != null && _nameError == null) ...[
            const SizedBox(height: HollowSpacing.xs),
            Text(hint,
                style: HollowTypography.bodySmall
                    .copyWith(color: hollow.textSecondary)),
          ],
          const SizedBox(height: HollowSpacing.md),
          if (showIdField) ...[
            const SettingsFieldLabel(label: 'Twitch user ID'),
            const SizedBox(height: HollowSpacing.xs),
            HollowTextField(
              controller: _id,
              hintText: 'The number, like 123456789',
              maxLength: 32,
              showCounter: false,
              keyboardType: TextInputType.number,
              inputFormatters: [FilteringTextInputFormatter.digitsOnly],
              onChanged: (_) => setState(() {}),
              onSubmitted: (_) => _save(),
            ),
            const SizedBox(height: HollowSpacing.md),
          ],
          Wrap(
            spacing: HollowSpacing.md,
            runSpacing: HollowSpacing.xs,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              if (!showIdField && id.isNotEmpty)
                Text('ID $id',
                    style: HollowTypography.monoSmall
                        .copyWith(color: hollow.textSecondary)),
              if (!showIdField)
                HollowTextLink(
                  'Enter the ID yourself',
                  onTap: () => setState(() => _manual = true),
                ),
              if (_filling)
                Text('Reading your account…',
                    style: HollowTypography.bodySmall
                        .copyWith(color: hollow.textSecondary))
              else
                HollowTextLink('Use my own channel', onTap: _fill),
            ],
          ),
        ],
      ),
      actions: [
        HollowButton.ghost(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        ListenableBuilder(
          listenable: _id,
          builder: (context, _) => HollowButton.filled(
            onPressed: _id.text.trim().isEmpty ? null : _save,
            child: const Text('Save'),
          ),
        ),
      ],
    );
  }
}
