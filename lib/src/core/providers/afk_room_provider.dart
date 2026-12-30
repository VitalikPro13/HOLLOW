import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/speaking_provider.dart';
import 'package:hollow/src/core/afk_clock.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/seat_notice_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/system_idle.dart';
import 'package:hollow/src/core/voice_seat.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;

/// A server's AFK voice room (#109), null = none. Read again on every server update.
final serverAfkVoiceProvider =
    FutureProvider.family<crdt_api.AfkVoiceFfi?, String>((ref, serverId) =>
        serverId.startsWith('conf:')
            ? null
            : crdt_api.serverAfkVoice(serverId: serverId));

/// Whether this device goes to a server's AFK room by itself while the person is away.
/// Local to this device: the move tells the room that this computer sat idle.
final afkMoveEnabledProvider =
    AsyncNotifierProvider<AfkMoveEnabledNotifier, bool>(
        AfkMoveEnabledNotifier.new);

class AfkMoveEnabledNotifier extends AsyncNotifier<bool> {
  @override
  Future<bool> build() async =>
      await storage_api.loadSetting(key: 'afk_move') != 'false';

  /// Rethrows on a persistence failure; call sites show it.
  Future<void> setEnabled(bool enabled) async {
    await storage_api.saveSetting(key: 'afk_move', value: '$enabled');
    state = AsyncData(enabled);
  }
}

/// The computer's idle time, null where none can be trusted ([SystemIdle.forPlatform]).
final systemIdleProvider = Provider<SystemIdle?>((_) => SystemIdle.forPlatform());

final idleSupportProvider = Provider<IdleSupport>(
    (ref) => IdleSupport.of(ref.watch(systemIdleProvider)));

/// Watches whether the person in our voice room is away, and takes them to the server's AFK
/// room once they are away for as long as the server says.
final afkWatchProvider = Provider<AfkWatch>((ref) {
  final watch = AfkWatch(ref);
  ref.onDispose(watch._stop);
  return watch;
});

class AfkWatch {
  AfkWatch(this._ref) {
    _ref.listen(
        voiceChannelProvider
            .select((v) => (v.currentServerId, v.currentChannelId)),
        (_, seat) => _onSeat(seat.$1, seat.$2),
        fireImmediately: true);
    _ref.listen(vcLocalSpeakingProvider, (_, _) => _clock?.active(clock()));
  }

  /// From here on nobody is taken to notice their microphone: a move by someone else then
  /// arrives muted, in a server without an AFK room too. The shortest time one may ask for.
  static const awayAfter = Duration(minutes: 5);

  static const _look = Duration(seconds: 15);

  final Ref _ref;
  AfkClock? _clock;
  Timer? _timer;
  bool _looking = false;

  @visibleForTesting
  static DateTime Function() clock = DateTime.now;

  void _onSeat(String? serverId, String? channelId) {
    _stop();
    if (serverId == null || channelId == null || serverId.startsWith('conf:')) {
      return;
    }
    _clock = AfkClock(seatedAt: clock());
    if (_ref.read(systemIdleProvider) == null) return;
    _timer = Timer.periodic(_look, (_) => unawaited(look()));
  }

  void _stop() {
    _timer?.cancel();
    _timer = null;
    _clock = null;
  }

  /// How long the person has been away; zero where this system cannot say.
  Duration awayFor() {
    final own = _clock;
    if (own == null) return Duration.zero;
    final now = clock();
    final vc = _ref.read(voiceChannelProvider);
    if (_ref.read(vcLocalSpeakingProvider) ||
        vc.isCameraOn ||
        vc.isScreenSharing ||
        vc.isWatchingAnyShare) {
      own.active(now);
    }
    Duration? idle;
    try {
      idle = _ref.read(systemIdleProvider)?.idleFor();
    } catch (_) {}
    return own.awayFor(now, idle);
  }

  bool get isAway => awayFor() >= awayAfter;

  /// One look at the clock. Everything that says no, or cannot be read, leaves the person
  /// where they are.
  @visibleForTesting
  Future<void> look() async {
    if (awayFor() < awayAfter || _looking) return;
    _looking = true;
    try {
      final vc = _ref.read(voiceChannelProvider);
      final server = vc.currentServerId, from = vc.currentChannelId;
      if (server == null || from == null || vc.isSilent) return;
      final afk = await crdt_api.serverAfkVoice(serverId: server);
      if (afk == null || afk.channelId == from) return;
      if (!await _ref.read(afkMoveEnabledProvider.future)) return;
      final room = (await ChannelListNotifier.fetchChannels(server))[afk.channelId];
      if (room == null || !_ref.read(ageGateProvider).showsChannel(room)) return;
      final away = Duration(minutes: afk.minutes);
      if (awayFor() < away) return;
      final moved = await _ref.read(voiceChannelProvider.notifier).moveSeat(
          serverId: server,
          fromChannel: from,
          toChannel: afk.channelId,
          hand: SeatHand.afk,
          away: true);
      if (!moved) return;
      await _ref.read(seatNoticeProvider.notifier).onSentAway(
          serverId: server,
          from: from,
          to: afk.channelId,
          minutes: afk.minutes);
    } catch (e) {
      debugPrint('[HOLLOW-VC] AFK look failed: $e');
    } finally {
      _looking = false;
    }
  }
}
