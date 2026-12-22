import 'package:flutter_webrtc/flutter_webrtc.dart';

import 'sdp_sections.dart';

/// Offers and answers for connections that never play their far end's sound:
/// screen shares (their sound rides the 0x03 data channel) and the general
/// data-channel legs, which carry no media at all.
///
/// libwebrtc plays every audio track a connection receives with no Dart
/// involved, past deafen and every volume slider. The plugin's default
/// constraints ask for one, so a bare createOffer lists a section the far end
/// can answer with sound. What we receive is bounded by OUR description, so
/// that is what is judged, before it is applied. Never by volume: a receiver's
/// volume covers only the SSRC its peer's SDP names, and sound under another
/// one plays at full level.
///
/// Whoever offers a leg is the one that sends on it, so our own offer takes
/// nothing back on either kind.
enum SilentLeg {
  /// Answered with the sharer's picture, never its sound.
  share({'audio'}),

  /// Answered with neither.
  data(_media);

  const SilentLeg(this.refused);

  static const _media = {'audio', 'video'};

  /// The media kinds our answer on this leg never receives.
  final Set<String> refused;

  /// False also takes the receiving half off a track of ours.
  static const offerConstraints = <String, dynamic>{
    'mandatory': {'OfferToReceiveAudio': false, 'OfferToReceiveVideo': false},
    'optional': <Object>[],
  };

  Future<RTCSessionDescription> createOffer(RTCPeerConnection pc) async {
    final offer = await pc.createOffer(offerConstraints);
    _judge(offer, _media);
    return offer;
  }

  /// An answer with every refused section turned off. Peers up to 0.15.2 list
  /// empty ones in each offer, so a section alone is no reason to refuse.
  Future<RTCSessionDescription> createAnswer(RTCPeerConnection pc) async {
    final first = await pc.createAnswer();
    if (!sdpReceives(first.sdp!, refused)) return first;
    for (final t in await pc.getTransceivers()) {
      if (refused.contains(t.receiver.track?.kind)) {
        await t.setDirection(TransceiverDirection.Inactive);
      }
    }
    final answer = await pc.createAnswer();
    _judge(answer, refused);
    return answer;
  }

  void _judge(RTCSessionDescription ours, Set<String> kinds) {
    if (sdpReceives(ours.sdp!, kinds)) throw LegHearsPeer(this);
  }
}

/// Our own description would let the far end send media this leg never takes.
class LegHearsPeer implements Exception {
  const LegHearsPeer(this.leg);
  final SilentLeg leg;

  @override
  String toString() => 'LegHearsPeer: a ${leg.name} leg would receive media';
}
