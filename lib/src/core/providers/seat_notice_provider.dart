import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/afk_room_provider.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart'
    show showEventToast;
import 'package:hollow/src/core/providers/member_panel_provider.dart';
import 'package:hollow/src/core/providers/system_notification_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/voice_seat.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;

/// Said in the room, and as a toast to someone whose page is another one.
const kFallsSilentLine = 'This is now the AFK room. In a few seconds everyone '
    'here goes silent.';

enum SeatNoticeKind {
  /// Someone allowed to moderate moved us here.
  moved,

  /// Our own app took us to the AFK room.
  away,

  /// Our room is no AFK room any more: people are heard, our mic waits to be opened.
  opened,
}

/// Why this device sits where it sits, when its person did not choose it (#109). Stays in
/// the room until it is closed or the room is left.
@immutable
class SeatNotice {
  const SeatNotice({
    required this.kind,
    required this.serverId,
    required this.channelId,
    this.from,
    this.by,
    this.minutes = 0,
    this.first = false,
  });

  final SeatNoticeKind kind;
  final String serverId;

  /// The room we were taken to, and the one we came from.
  final String channelId;
  final String? from;

  /// The mover's master id.
  final String? by;
  final int minutes;

  /// The first time ever our own app did it: the notice then says where to turn it off.
  final bool first;
}

final seatNoticeProvider =
    NotifierProvider<SeatNoticeNotifier, SeatNotice?>(SeatNoticeNotifier.new);

class SeatNoticeNotifier extends Notifier<SeatNotice?> {
  @override
  SeatNotice? build() {
    ref.listen<VoiceChannelState>(voiceChannelProvider, (was, now) {
      final notice = state;
      if (notice != null && !_sitsIn(now, notice.serverId, notice.channelId)) {
        state = null;
      } else if (notice?.kind == SeatNoticeKind.opened && !now.isMuted) {
        state = null;
      }
      if (!(was?.fallsSilent ?? false) &&
          now.fallsSilent &&
          ref.read(selectedChannelProvider) != now.currentChannelId) {
        showEventToast(
            '${now.currentChannelName} is now the AFK room. In a few seconds '
            'everyone in it goes silent.',
            kind: 'voice_falls_silent', id: now.currentServerId);
      }
      if (was != null &&
          was.isSilent &&
          !now.isSilent &&
          now.isInVoiceChannel &&
          _sitsIn(now, was.currentServerId, was.currentChannelId)) {
        state = SeatNotice(
            kind: SeatNoticeKind.opened,
            serverId: now.currentServerId!,
            channelId: now.currentChannelId!);
      }
    });
    return null;
  }

  static bool _sitsIn(VoiceChannelState vc, String? server, String? channel) =>
      vc.currentServerId == server && vc.currentChannelId == channel;

  void close() => state = null;

  /// The node judged a move by [by] (a master): the one switch runs, unasked, and the
  /// person hears of it.
  Future<void> onMoveAsked({
    required String serverId,
    required String from,
    required String to,
    required String by,
  }) async {
    final vc = ref.read(voiceChannelProvider.notifier);
    final moved = await vc.moveSeat(
        serverId: serverId,
        fromChannel: from,
        toChannel: to,
        hand: SeatHand.other,
        away: ref.read(afkWatchProvider).isAway);
    if (!moved || !await _landed(serverId, to)) return;
    state = SeatNotice(
        kind: SeatNoticeKind.moved,
        serverId: serverId,
        channelId: to,
        from: from,
        by: by);
    final inFront = Platform.isAndroid || Platform.isIOS
        ? !ref.read(appLifecycleProvider).isBackground
        : ref.read(windowVisibleProvider) && ref.read(windowFocusedProvider);
    if (inFront) {
      // The banner stands in the room, which may not be the page that is open.
      if (ref.read(selectedChannelProvider) != to) {
        final profiles = ref.read(profileProvider);
        final room = ref.read(voiceChannelProvider).currentChannelName;
        showEventToast(
            '${displayNameFor(profiles, by)} moved you to ${room ?? 'another room'}',
            kind: 'voice_moved',
            id: serverId);
      }
      return;
    }
    await ref
        .read(systemNotificationProvider.notifier)
        .notifyMoved(serverId: serverId, channelId: to, by: by);
  }

  /// Our own app took us to the AFK room [to].
  Future<void> onSentAway({
    required String serverId,
    required String from,
    required String to,
    required int minutes,
  }) async {
    if (!await _landed(serverId, to)) return;
    var first = false;
    try {
      first = await storage_api.loadSetting(key: _toldKey) != 'true';
    } catch (_) {}
    if (!_sitsIn(ref.read(voiceChannelProvider), serverId, to)) return;
    state = SeatNotice(
        kind: SeatNoticeKind.away,
        serverId: serverId,
        channelId: to,
        from: from,
        minutes: minutes,
        first: first);
    if (first) {
      storage_api
          .saveSetting(key: _toldKey, value: 'true')
          .catchError((_) {});
    }
  }

  static const _toldKey = 'afk_move_told';

  Future<bool> _landed(String serverId, String to) async {
    final vc = ref.read(voiceChannelProvider.notifier);
    await vc.seatLanded();
    vc.movingTo = null;
    return _sitsIn(ref.read(voiceChannelProvider), serverId, to);
  }

  /// Back to the room we came from. A person who moved us may not do it again for ten
  /// minutes: refused first, or their next move could overtake us.
  Future<void> goBack() async {
    final notice = state;
    final from = notice?.from;
    if (notice == null || from == null) return;
    state = null;
    final by = notice.by;
    if (by != null) {
      try {
        await network_api.voiceRefuseMover(mover: by);
      } catch (e) {
        debugPrint('[HOLLOW-VC] refusing the mover failed: $e');
      }
    }
    final vc = ref.read(voiceChannelProvider.notifier)..movingTo = from;
    try {
      await vc.joinChannel(notice.serverId, from);
      await vc.seatLanded();
    } finally {
      vc.movingTo = null;
    }
  }
}

/// Asks a member's app to change rooms (#109), and says so when nothing came of it: a
/// refusal is never answered, since its reason could tell what is hidden from us.
final voiceMoverProvider = Provider<VoiceMover>(VoiceMover.new);

class VoiceMover {
  VoiceMover(this._ref);
  final Ref _ref;

  /// How long the person's own leave may take to reach us.
  @visibleForTesting
  static Duration wait = const Duration(seconds: 5);

  /// False when [device] (one device of a person) still sits in [from] after [wait].
  Future<bool> move({
    required String serverId,
    required String from,
    required String to,
    required String device,
  }) async {
    await network_api.voiceMoveMember(
        serverId: serverId, from: from, to: to, device: device);
    final left = Completer<void>();
    final sub = _ref.listen<bool>(
        voiceChannelProvider.select((v) =>
            v.getParticipants(serverId, from).contains(device)),
        (_, sits) {
          if (!sits && !left.isCompleted) left.complete();
        },
        fireImmediately: true);
    try {
      await left.future.timeout(wait);
      return true;
    } on TimeoutException {
      return false;
    } finally {
      sub.close();
    }
  }
}

/// The voice rooms the node says we may move a device to: none when it may not be moved.
typedef MoveSubject = ({String serverId, String from, String device});

final voiceMoveRoomsProvider =
    FutureProvider.autoDispose.family<Set<String>, MoveSubject>((ref, s) async {
  // Read again with the rooms: a role or an access may move while a menu is open.
  ref.watch(serverChannelsProvider(s.serverId));
  return (await crdt_api.voiceMoveRooms(
          serverId: s.serverId, from: s.from, device: s.device))
      .toSet();
});
