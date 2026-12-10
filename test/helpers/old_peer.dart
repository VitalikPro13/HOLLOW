import 'dart:convert';

import 'package:flutter_webrtc/flutter_webrtc.dart';

import 'fake_jsep.dart';
import 'vc_pair.dart';

/// A voice channel member as 0.14.x behaves on the wire: every mic re-capture
/// is removeTrack + addTrack + a re-offer, and nothing is ever stopped, so its
/// leg grows one audio section per re-capture. It answers a fresh offer with a
/// fresh connection and honours `leg_restart` when it is the dialing side.
class OldPeer {
  OldPeer(this.id, this.wire, this.built);

  final String id;
  final WireApi wire;
  final List<FakeJsepPc> built;
  late FakeJsepPc pc;
  late FakeJsepTrack mic = FakeJsepTrack('$id-mic-0');
  int _mics = 1;

  void _send(String to, String type, String sdp) {
    final m = WireMsg(id, to, type, jsonEncode({'sdp': sdp}));
    wire.queue.add(m);
    wire.sent.add(m);
  }

  FakeJsepPc _freshPc() {
    pc = FakeJsepPc('$id#${built.length}');
    built.add(pc);
    return pc;
  }

  Future<void> dial(String to) async {
    final pc = _freshPc();
    await pc.addTrack(mic);
    final offer = await pc.createOffer();
    await pc.setLocalDescription(offer);
    _send(to, 'sdp_offer', offer.sdp!);
  }

  Future<void> recapture(String to) async {
    for (final s in await pc.getSenders()) {
      if (s.track != null) {
        await pc.removeTrack(s);
        break;
      }
    }
    mic = FakeJsepTrack('$id-mic-${_mics++}');
    await pc.addTrack(mic);
    final offer = await pc.createOffer();
    await pc.setLocalDescription(offer);
    _send(to, 'reneg_offer', offer.sdp!);
  }

  Future<void> handleSignal(
      String from, String type, String payload, String sid, String cid) async {
    final sdp = payload.isEmpty || payload == '{}'
        ? ''
        : (jsonDecode(payload) as Map)['sdp'] as String? ?? '';
    switch (type) {
      case 'sdp_offer':
        final pc = _freshPc();
        await pc.addTrack(mic);
        await pc.setRemoteDescription(RTCSessionDescription(sdp, 'offer'));
        final answer = await pc.createAnswer();
        await pc.setLocalDescription(answer);
        _send(from, 'sdp_answer', answer.sdp!);
      case 'reneg_offer':
        if (pc.signalingState ==
            RTCSignalingState.RTCSignalingStateHaveLocalOffer) {
          if (id.compareTo(from) < 0) return;
          await pc.setLocalDescription(RTCSessionDescription(null, 'rollback'));
        }
        await pc.setRemoteDescription(RTCSessionDescription(sdp, 'offer'));
        final answer = await pc.createAnswer();
        await pc.setLocalDescription(answer);
        _send(from, 'reneg_answer', answer.sdp!);
      case 'sdp_answer' || 'reneg_answer':
        if (pc.signalingState !=
            RTCSignalingState.RTCSignalingStateHaveLocalOffer) {
          return;
        }
        await pc.setRemoteDescription(RTCSessionDescription(sdp, 'answer'));
      case 'leg_restart':
        if (id.compareTo(from) < 0) await dial(from);
    }
  }
}
