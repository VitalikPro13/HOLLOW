import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/models/channel_layout.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/unsent_files_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;

class ChannelListNotifier extends Notifier<Map<String, ChannelInfo>> {
  String? _serverId;
  String? _wantedId;
  String? _failedId;

  /// The server whose channels these are, null until some are loaded. Not the
  /// selected one: a load can be on its way, or have failed.
  String? get serverId => _serverId;

  /// Whether [serverId]'s list was asked for and could not be read: no more is on
  /// its way. A list already held stays, whatever a later read does.
  bool failed(String serverId) =>
      _failedId == serverId && _serverId != serverId;

  void _setFailed(String? serverId) {
    if (_failedId == serverId) return;
    _failedId = serverId;
    // The channels are the same; what [failed] answers is not.
    state = Map.of(state);
  }

  /// Reads the list again if it is [serverId]'s whose read failed. False when
  /// it is not [serverId]'s list that is open.
  bool retry(String serverId) {
    if (_wantedId != serverId) return false;
    if (_serverId != serverId) {
      _setFailed(null);
      loadForServer(serverId);
    }
    return true;
  }

  @override
  Map<String, ChannelInfo> build() {
    _serverId = _wantedId = _failedId = null;
    return {};
  }

  Future<void> loadForServer(String serverId) async {
    _wantedId = serverId;
    try {
      final channels = await fetchChannels(serverId);
      // Another server was opened during the read, and its list stays.
      if (_wantedId != serverId) return;
      _serverId = serverId;
      _failedId = null;
      state = channels;
    } catch (e) {
      debugPrint('[HOLLOW] Failed to load channels: $e');
      if (_wantedId == serverId && _serverId != serverId) {
        _setFailed(serverId);
      }
    }
  }

  /// Fetch channels without publishing to state, so callers can batch updates.
  static Future<Map<String, ChannelInfo>> fetchChannels(String serverId) async {
    final channels = await crdt_api.getServerChannels(serverId: serverId);
    final map = <String, ChannelInfo>{};
    for (final ch in channels) {
      map[ch.channelId] = ChannelInfo(
        channelId: ch.channelId,
        name: ch.name,
        category: ch.category,
        channelType: ch.channelType == 'voice'
            ? ChannelType.voice
            : ChannelType.text,
        visibility: ch.visibility,
        posting: ch.posting,
        slowModeSecs: ch.slowMode,
        mediaOnly: ch.mediaOnly,
        visibilityLabels: ch.visibilityLabels,
        postingLabels: ch.postingLabels,
        meCanSee: ch.meCanSee,
        meCanPost: ch.meCanPost,
        chatOpen: ch.chatOpen,
        voiceChat: ch.voiceChat,
        nsfw: ch.nsfw,
        nsfwHidden: ch.nsfwHidden,
      );
    }
    return map;
  }

  void setChannels(Map<String, ChannelInfo> channels,
      {required String serverId}) {
    _serverId = _wantedId = serverId;
    _failedId = null;
    state = channels;
  }

  void updateChannel(String channelId, ChannelInfo Function(ChannelInfo) updater) {
    final ch = state[channelId];
    if (ch == null) return;
    final updated = Map.of(state);
    updated[channelId] = updater(ch);
    state = updated;
  }

  // The next three ask whose list this IS, never the selection, which moves
  // before the list does: another server's channel would ride the next write.

  void onChannelAdded(String serverId, String channelId, String name,
      {String channelType = 'text'}) {
    if (_serverId != serverId) return;

    final updated = Map.of(state);
    updated[channelId] = ChannelInfo(
      channelId: channelId,
      name: name,
      channelType:
          channelType == 'voice' ? ChannelType.voice : ChannelType.text,
    );
    state = updated;
  }

  void onChannelRemoved(String serverId, String channelId) {
    ref
        .read(unsentFilesProvider.notifier)
        .dropChannel(serverId, channelId)
        .catchError((_) {});
    if (_serverId != serverId) return;

    state = Map.of(state)..remove(channelId);
  }

  /// Called when a ChannelRenamed event arrives. copyWith keeps every other
  /// property; rebuilding the record used to silently reset visibility/posting.
  void onChannelRenamed(String serverId, String channelId, String newName) {
    if (_serverId != serverId) return;

    final existing = state[channelId];
    if (existing == null) return;

    final updated = Map.of(state);
    updated[channelId] = existing.copyWith(name: newName);
    state = updated;
  }

  void clear() {
    _serverId = _wantedId = _failedId = null;
    state = {};
  }
}

final channelListProvider =
    NotifierProvider<ChannelListNotifier, Map<String, ChannelInfo>>(
        ChannelListNotifier.new);

/// Channels for a specific server from the local DB. Unlike
/// [channelListProvider] (the *selected* server), this works for any server.
final serverChannelsProvider = FutureProvider.autoDispose
    .family<Map<String, ChannelInfo>, String>((ref, serverId) {
  return ChannelListNotifier.fetchChannels(serverId);
});

/// The voice room of a server this device sits in, if any.
final ownVoiceRoomProvider = Provider.family<String?, String>((ref, serverId) =>
    ref.watch(voiceChannelProvider.select((v) =>
        v.isInVoiceChannel && v.currentServerId == serverId
            ? v.currentChannelId
            : null)));

/// The [channels] of a server this device lists: access is Rust's whole
/// predicate (never re-implement the ladder), hiding is
/// [AgeGateState.showsChannel].
Map<String, ChannelInfo> shownChannels(
        AgeGateState gate, Map<String, ChannelInfo> channels,
        {String? ownRoom}) =>
    {
      for (final e in channels.entries)
        if (gate.showsChannel(e.value, ownRoom: ownRoom)) e.key: e.value,
    };

Map<String, ChannelInfo> _shown(
        Ref ref, String serverId, Map<String, ChannelInfo> channels) =>
    shownChannels(ref.watch(ageGateProvider), channels,
        ownRoom: channels.values.any((c) => c.nsfw)
            ? ref.watch(ownVoiceRoomProvider(serverId))
            : null);

/// [shownChannels] of the selected server.
final visibleChannelsProvider =
    Provider<Map<String, ChannelInfo>>(visibleChannels);

/// [visibleChannelsProvider]'s own reading, for a scope with a list of its own to
/// override it with: without that it would answer for the open server there.
Map<String, ChannelInfo> visibleChannels(Ref ref) {
  final channels = ref.watch(channelListProvider);
  final selectedServer = ref.watch(selectedServerProvider);
  if (selectedServer == null) return const {};
  return _shown(ref, selectedServer, channels);
}

/// One channel of any server: from the loaded list, else (a split's right pane,
/// a call elsewhere) from its own server's. Never watches the selection, which a
/// split pane overrides. Null until read.
final channelInfoProvider =
    Provider.family<ChannelInfo?, ({String serverId, String channelId})>(
        (ref, args) =>
            ref.watch(channelListProvider)[args.channelId] ??
            ref
                .watch(serverChannelsProvider(args.serverId))
                .valueOrNull?[args.channelId]);

/// [shownChannels] of any server, null until its list is read. A surface that
/// names a channel by its id reads this, never [serverChannelsProvider].
final shownServerChannelsProvider = Provider.autoDispose
    .family<Map<String, ChannelInfo>?, String>((ref, serverId) {
  final channels = ref.watch(serverChannelsProvider(serverId)).valueOrNull;
  return channels == null ? null : _shown(ref, serverId, channels);
});

/// Whether what is open from a channel has to go: this device hides it as NSFW, or its
/// whole server. The room it sits in stays, and so does everything on a phone that only
/// waits for the relay or has not read the marks yet.
final channelGoneProvider = Provider.autoDispose
    .family<bool, ({String serverId, String channelId})>((ref, at) {
  final gate = ref.watch(ageGateProvider);
  if (gate.hidden.contains(at.serverId)) return true;
  return gate.hiddenChannels.contains('${at.serverId}:${at.channelId}') &&
      (!gate.allowedHere ||
          ref.watch(ownVoiceRoomProvider(at.serverId)) != at.channelId);
});

/// Whether a surface that knows a channel only by its id leaves it out, the phone that
/// waits for the relay included: only the channel's own mark tells it there, so one it
/// cannot read yet stays out. A channel its server no longer has is no NSFW channel.
final channelUnlistedProvider = Provider.autoDispose
    .family<bool, ({String serverId, String channelId})>((ref, at) {
  final gate = ref.watch(ageGateProvider);
  if (gate.hidden.contains(at.serverId) ||
      gate.hidesChannel(at.serverId, at.channelId)) {
    return true;
  }
  if (!gate.held) return false;
  final channels = ref.watch(serverChannelsProvider(at.serverId)).valueOrNull;
  return channels == null || (channels[at.channelId]?.nsfw ?? false);
});

/// How many channels the person has access to and does not see because they are
/// NSFW. Zero where this device may not speak of them.
int hiddenChannelCount(AgeGateState gate, Map<String, ChannelInfo> channels,
        {String? ownRoom}) =>
    !gate.namesMarked
        ? 0
        : channels.values
            .where((c) =>
                c.hasAccess && !gate.showsChannel(c, ownRoom: ownRoom))
            .length;

/// The channel a server opens on: the one last open there, else its first text
/// channel, else any. [shown] holds only what this device lists.
String? channelToOpen(Map<String, ChannelInfo> shown, String layoutJson,
        {String? last}) =>
    shown.containsKey(last)
        ? last
        : firstTextChannelInLayout(shown, layoutJson) ?? shown.keys.firstOrNull;

/// Whether the user can post here. `meCanPost` folds in the posting
/// tier/labels/grants and SEND_MESSAGES; mute is a separate composer check.
final canPostInChannelProvider =
    Provider.family<bool, ({String serverId, String channelId})>((ref, args) {
  final channel = ref.watch(channelInfoProvider(args));
  if (channel == null) return true;
  // A room marked NSFW while we sit in it keeps its chat. Rust answers no for a
  // hidden channel whoever may post there, and checks every post itself.
  return channel.meCanPost ||
      (channel.nsfwHidden &&
          ref.watch(ownVoiceRoomProvider(args.serverId)) == args.channelId);
});

/// Whether this channel's text chat shows: false for a voice room whose chat is
/// off, by its own setting or the server's (#107). Rust decides.
final channelChatOpenProvider =
    Provider.family<bool, ({String serverId, String channelId})>((ref, args) =>
        ref.watch(channelInfoProvider(args))?.chatOpen ?? true);

/// Active mutes for a server. Invalidated on ServerUpdated via the event
/// provider's ramp, because the CrdtStore write is fire-and-forget.
final mutedMembersProvider = FutureProvider.autoDispose
    .family<List<crdt_api.MutedMemberFfi>, String>(
        (ref, serverId) => crdt_api.getMutedMembers(serverId: serverId));

/// My mute status in a server: null = not muted, else the FFI record
/// (permanent flag + expiry ms). Master-keyed. Invalidated on ServerUpdated.
final myMuteStatusProvider = FutureProvider.autoDispose
    .family<crdt_api.MutedMemberFfi?, String>((ref, serverId) async {
  final myDeviceId = await ref.watch(localDevicePeerIdProvider.future);
  if (myDeviceId == null) return null;
  final myMaster = ref.watch(deviceLinkProvider).identityOf(myDeviceId);
  try {
    final muted = await crdt_api.getMutedMembers(serverId: serverId);
    for (final m in muted) {
      if (m.peerId == myMaster || m.peerId == myDeviceId) {
        // Timed mute: self-invalidate past expiry so the input bar unlocks.
        if (!m.permanent) {
          final remaining =
              m.expiresAtMs - DateTime.now().millisecondsSinceEpoch;
          if (remaining <= 0) return null;
          final t = Timer(Duration(milliseconds: remaining + 500),
              () => ref.invalidateSelf());
          ref.onDispose(t.cancel);
        }
        return m;
      }
    }
  } catch (_) {
    // Node not running / server unknown — treat as not muted.
  }
  return null;
});

/// Active temporary grants for one channel. Self-invalidates just past the
/// earliest expiry, because grant expiry emits no op.
final channelGrantsProvider = FutureProvider.autoDispose
    .family<List<crdt_api.ChannelGrantFfi>,
        ({String serverId, String channelId})>((ref, args) async {
  List<crdt_api.ChannelGrantFfi> grants;
  try {
    grants = await crdt_api.getChannelGrants(
        serverId: args.serverId, channelId: args.channelId);
  } catch (_) {
    return const [];
  }
  final now = DateTime.now().millisecondsSinceEpoch;
  int? soonest;
  for (final g in grants) {
    if (g.permanent) continue;
    final remaining = g.expiresAtMs - now;
    if (remaining > 0 && (soonest == null || remaining < soonest)) {
      soonest = remaining;
    }
  }
  if (soonest != null) {
    final t = Timer(Duration(milliseconds: soonest + 500),
        () => ref.invalidateSelf());
    ref.onDispose(t.cancel);
  }
  return grants;
});

/// MY active grant for a channel (null = none). Master-keyed like mutes. On
/// expiry this also reloads the channel list so `meCanSee`/`meCanPost` flip:
/// expiry produces NO network event.
final myChannelGrantProvider = FutureProvider.autoDispose
    .family<crdt_api.ChannelGrantFfi?,
        ({String serverId, String channelId})>((ref, args) async {
  final myDeviceId = await ref.watch(localDevicePeerIdProvider.future);
  if (myDeviceId == null) return null;
  final myMaster = ref.watch(deviceLinkProvider).identityOf(myDeviceId);
  try {
    final grants = await crdt_api.getChannelGrants(
        serverId: args.serverId, channelId: args.channelId);
    for (final g in grants) {
      if (g.peerId != myMaster && g.peerId != myDeviceId) continue;
      if (!g.permanent) {
        final remaining =
            g.expiresAtMs - DateTime.now().millisecondsSinceEpoch;
        if (remaining <= 0) return null;
        final t = Timer(Duration(milliseconds: remaining + 500), () {
          // Reload so meCanSee re-evaluates (the grant just lapsed). Only over
          // the same server's list: the open one may be another's.
          final list = ref.read(channelListProvider.notifier);
          if (list.serverId == args.serverId) list.loadForServer(args.serverId);
          ref.invalidate(serverChannelsProvider(args.serverId));
          ref.invalidateSelf();
        });
        ref.onDispose(t.cancel);
      }
      return g;
    }
  } catch (_) {
    // Node not running / server unknown — treat as no grant.
  }
  return null;
});

final selectedChannelProvider = StateProvider<String?>((ref) => null);

/// Remembers the last selected channel per server so switching back restores it.
final lastChannelPerServerProvider =
    StateProvider<Map<String, String>>((ref) => {});

/// What a person reads when a channel list edit has nothing sound to edit.
const kChannelsNotLoaded =
    "This server's channels haven't loaded yet. Try again.";

/// The same, for an edit whose channel list went away under its dialog, where
/// trying again can't help.
const kChannelListGone =
    'The channel list changed while this was open. Close this and try again.';

/// Where the category [name] is that a dialog was opened on at [index]. Someone
/// else's change can move it while the dialog is open. Throws when it is gone, or
/// when another of the same name makes it a guess.
int categoryIndexOf(List<LayoutItem> layout, int index, String name) {
  bool named(LayoutItem item) => item is CategoryItem && item.name == name;
  if (index < layout.length && named(layout[index])) return index;
  final at = layout.indexWhere(named);
  if (at < 0 || layout.lastIndexWhere(named) != at) {
    throw const FriendlyException(kChannelListGone);
  }
  return at;
}

/// Channel layout JSON for the currently selected server.
class ChannelLayoutNotifier extends Notifier<String> {
  @override
  String build() {
    _disposed = false;
    _serverId = _wantedId = _pendingServerId = null;
    ref.onDispose(() => _disposed = true);
    return '[]';
  }

  /// The layout held, as JSON.
  String get saved => state;

  /// [layout] with every channel of the list placed.
  List<LayoutItem> placed(List<LayoutItem> layout) =>
      effectiveLayoutFrom(layout, ref.read(channelListProvider));

  /// The server whose layout [state] is, null until one is read: '[]' after a
  /// failed read is not a layout to edit.
  String? _serverId;
  String? _wantedId;

  /// Server whose layout has an in-flight local write, and its generation. See [mutate].
  String? _pendingServerId;
  int _writeGen = 0;
  bool _disposed = false;

  /// A layout read the guard held back, made up when it ends ([_endGuard]).
  bool _heldBack = false;

  /// What the guarded writes replaced, as [layoutToJson] writes it.
  final _replaced = <String>{};

  /// How long a local write shields itself from a DB reload (one CRDT op round trip).
  static const _pendingWindow = Duration(milliseconds: 1500);

  /// How many windows a held back read waits for the node to save our write.
  static const _guardWindows = 5;

  /// Whether a read for [serverId] must wait for a local write; notes that one did.
  bool _guarded(String serverId) {
    if (_pendingServerId != serverId) return false;
    return _heldBack = true;
  }

  Future<void> loadForServer(String serverId) async {
    _wantedId = serverId;
    // A local write for THIS server is still settling: `update_channel_layout`
    // only queues a CRDT op, so a reload here would stomp it with the older DB.
    if (_guarded(serverId)) return;
    final gen = _writeGen;
    // The await gives a local write a chance to start, or another server to open.
    bool stale() =>
        _disposed || _guarded(serverId) || _wantedId != serverId;
    try {
      final json = await fetchLayout(serverId);
      if (stale()) return;
      // A write started and settled meanwhile: this answer may predate it.
      if (_writeGen != gen) return await loadForServer(serverId);
      _pendingServerId = null;
      _serverId = serverId;
      state = json;
    } catch (_) {
      // A failed RE-read leaves the layout we hold.
      if (stale() || _serverId == serverId) return;
      _pendingServerId = null;
      _serverId = null;
      state = '[]';
    }
  }

  static Future<String> fetchLayout(String serverId) async {
    return await crdt_api.getChannelLayout(serverId: serverId);
  }

  /// Set the layout for [serverId] directly, from a navigate flow that just read
  /// it: a read for the server whose local write is still queued is stale by
  /// construction and would undo the edit.
  void setLayout(String json, {required String serverId}) {
    _wantedId = serverId;
    if (_guarded(serverId)) return;
    _pendingServerId = null;
    _serverId = serverId;
    state = json;
  }

  /// Refuses an edit of [serverId]'s channels (a [FriendlyException], for the
  /// person to read) unless the channel list and the layout held are both its own:
  /// the loaded ones can be another server's, or not read yet.
  void requireLoaded(String serverId) {
    if (_disposed) throw const FriendlyException(kChannelListGone);
    final listed = ref.read(channelListProvider.notifier).serverId;
    if (_serverId == serverId && listed == serverId) return;
    debugPrint('[HOLLOW-LAYOUT] refused an edit for $serverId: '
        'the list is $listed, the layout $_serverId');
    // What the message asks for must be able to work.
    final open = ref.read(channelListProvider.notifier).retry(serverId) &&
        _wantedId == serverId;
    if (open && _serverId != serverId) loadForServer(serverId);
    throw FriendlyException(open ? kChannelsNotLoaded : kChannelListGone);
  }

  /// THE way to change a channel layout. A write goes to every member, so
  /// [requireLoaded] judges it first.
  ///
  /// Three more things must not drift apart.
  ///
  /// 1. **Normalisation.** [mutator] receives an EFFECTIVE layout: the stored
  ///    layout plus every channel not yet in it, in sidebar order. Without it a
  ///    new category appended to `[]` named a category and no channels.
  /// 2. **Optimistic state.** The new JSON is published BEFORE the FFI call,
  ///    because the write only queues an op and a read-back returns the old value.
  /// 3. **A pending guard.** [loadForServer] waits until the op lands.
  void mutate(
    String serverId,
    List<LayoutItem> Function(List<LayoutItem> layout) mutator,
  ) {
    requireLoaded(serverId);
    final effective = effectiveLayout(state, ref.read(channelListProvider));
    final json = layoutToJson(mutator(effective));

    final gen = ++_writeGen;
    if (_pendingServerId != serverId) {
      _heldBack = false;
      _replaced.clear();
    }
    _replaced.add(layoutToJson(parseLayoutJson(state)));
    _pendingServerId = serverId;
    state = json;

    // try/catch AND catchError: an uninitialised bridge throws SYNCHRONOUSLY,
    // which catchError cannot intercept, while a later rejection escapes try/catch.
    try {
      crdt_api
          .updateChannelLayout(serverId: serverId, layoutJson: json)
          .catchError((_) {});
    } catch (_) {}

    _endGuard(serverId, gen);
  }

  /// Ends the guard of write [gen] once its op has had time to persist, unless a
  /// newer write took over.
  ///
  /// With nothing held back there is no re-read: the DB can only be equal to or
  /// behind what we wrote. A held back read may carry someone else's edit, which
  /// our next write would undo for everyone, so it is made up here. No answer, or
  /// one we already wrote over (the op is still queued), waits another window. After
  /// [_guardWindows] the store is believed: someone may have put that layout back.
  Future<void> _endGuard(String serverId, int gen,
      {int windows = _guardWindows}) async {
    bool over() =>
        _disposed || _writeGen != gen || _pendingServerId != serverId;
    await Future<void>.delayed(_pendingWindow);
    if (over()) return;
    if (_heldBack && _wantedId == serverId) {
      _heldBack = false;
      String? json;
      try {
        json = await fetchLayout(serverId).timeout(_pendingWindow);
      } catch (_) {
        // Failed or too slow: the layout we hold stays.
      }
      if (over()) return;
      if (_wantedId == serverId) {
        final read =
            json == null ? null : layoutToJson(parseLayoutJson(json));
        final behind =
            read == null || (read != state && _replaced.contains(read));
        if (behind && windows > 1) {
          _heldBack = true;
          return _endGuard(serverId, gen, windows: windows - 1);
        }
        if (json != null) state = json;
      }
    }
    _pendingServerId = null;
    // One more came in during the read above, which may have missed its edit.
    if (_heldBack && _wantedId == serverId) loadForServer(serverId);
  }

  void clear() {
    _pendingServerId = null;
    _serverId = _wantedId = null;
    state = '[]';
  }
}

/// The stored layout plus any channel missing from it, appended in the order
/// the sidebar renders unplaced channels, with dead references dropped.
///
/// ONE definition, shared by the sidebar menus and the Channels settings editor.
List<LayoutItem> effectiveLayoutFrom(
    List<LayoutItem> base, Map<String, ChannelInfo> channels) {
  final layout = List<LayoutItem>.from(base)
    ..removeWhere(
        (item) => item is ChannelItem && !channels.containsKey(item.channelId));

  final placed =
      layout.whereType<ChannelItem>().map((item) => item.channelId).toSet();

  final unplaced = channels.values
      .where((ch) => !placed.contains(ch.channelId))
      .toList()
    ..sort((a, b) => a.name.compareTo(b.name));

  return [...layout, ...unplaced.map((ch) => ChannelItem(ch.channelId))];
}

/// The rows of a channel list, each with its place in the FULL effective layout:
/// an edit addresses that one, so a list that leaves channels out never moves or
/// renames the wrong item. A category left empty by hiding NSFW channels goes
/// too, since its name would tell.
List<({int index, LayoutItem item})> shownLayout(List<LayoutItem> base,
    Map<String, ChannelInfo> channels, Map<String, ChannelInfo> shown) {
  final full = effectiveLayoutFrom(base, channels);
  final rows = <({int index, LayoutItem item})>[];
  for (final (index, item) in full.indexed) {
    switch (item) {
      case ChannelItem(:final channelId):
        if (!shown.containsKey(channelId)) continue;
      case CategoryItem():
        final under = [
          for (final i in full.skip(index + 1).takeWhile((i) => i is ChannelItem))
            channels[(i as ChannelItem).channelId]!,
        ];
        if (!under.any((c) => shown.containsKey(c.channelId)) &&
            under.any((c) => c.nsfw)) {
          continue;
        }
      case SeparatorItem():
    }
    rows.add((index: index, item: item));
  }
  return rows;
}

List<LayoutItem> effectiveLayout(
        String layoutJson, Map<String, ChannelInfo> channels) =>
    effectiveLayoutFrom(parseLayoutJson(layoutJson), channels);

final channelLayoutProvider =
    NotifierProvider<ChannelLayoutNotifier, String>(ChannelLayoutNotifier.new);

/// The first text channel ID in visual sidebar order (placed first, then unplaced).
String? firstTextChannelInLayout(
    Map<String, ChannelInfo> channels, String layoutJson) {
  // The effective layout IS sidebar order, so "first in the sidebar" is one
  // walk, not a second copy of the ordering rule that can drift from it.
  for (final item in effectiveLayout(layoutJson, channels)) {
    if (item is! ChannelItem) continue;
    final channel = channels[item.channelId];
    if (channel != null && channel.channelType == ChannelType.text) {
      return item.channelId;
    }
  }
  return null;
}
