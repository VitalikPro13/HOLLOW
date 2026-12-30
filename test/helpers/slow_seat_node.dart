import 'dart:async';
import 'dart:convert';

import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' show AfkVoiceFfi;
import 'package:hollow/src/rust/frb_generated.dart';

/// The node under a real voice room (#109): seats follow the calls, the events that say so
/// arrive later, and any of its answers can be held back.
class SlowSeatNode implements RustLibApi {
  late VoiceChannelNotifier vc;
  final log = <String>[];
  final signals = <({String to, String type, String payload})>[];

  /// The server's AFK room.
  String? afk;

  /// Held answers: the AFK setting, our device id, a leave, and the word that we joined.
  Completer<void>? afkGate, deviceGate, leaveGate, seatGate;

  /// A join the node refuses: it says nothing.
  bool refuses = false;

  /// It takes every call and tells nothing: the test says what the node would.
  bool quiet = false;
  Object? joinError;

  void reset() {
    log.clear();
    signals.clear();
    afk = null;
    afkGate = deviceGate = leaveGate = seatGate = null;
    refuses = quiet = false;
    joinError = null;
  }

  List<Map<String, dynamic>> audioTo(String peer) => [
        for (final s in signals)
          if (s.to == peer && s.type == 'audio_state')
            jsonDecode(s.payload) as Map<String, dynamic>,
      ];

  @override
  Future<String?> crateApiNetworkGetLocalDevicePeerId() async {
    await deviceGate?.future;
    return 'me';
  }

  @override
  Future<AfkVoiceFfi?> crateApiCrdtServerAfkVoice(
      {required String serverId}) async {
    await afkGate?.future;
    final room = afk;
    return room == null ? null : AfkVoiceFfi(channelId: room, minutes: 5);
  }

  @override
  Future<void> crateApiNetworkVoiceChannelJoin(
      {required String serverId, required String channelId}) async {
    final error = joinError, gate = seatGate;
    if (error != null) throw error;
    log.add('join $channelId');
    if (refuses || quiet) return;
    Timer.run(() async {
      await gate?.future;
      unawaited(vc.onLocalJoined(serverId, channelId));
    });
  }

  @override
  Future<void> crateApiNetworkVoiceChannelLeave(
      {required String serverId, required String channelId}) async {
    await leaveGate?.future;
    log.add('leave $channelId');
    if (quiet) return;
    Timer.run(vc.onLocalLeft);
  }

  @override
  Future<void> crateApiNetworkVoiceChannelSendSignal({
    required String serverId,
    required String channelId,
    required String peerId,
    required String signalType,
    required String payload,
  }) async =>
      signals.add((to: peerId, type: signalType, payload: payload));

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<Null>.value()
          : super.noSuchMethod(invocation);
}
