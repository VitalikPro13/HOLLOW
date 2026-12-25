import 'package:flutter_webrtc/flutter_webrtc.dart';

import 'sdp_sections.dart';

/// Offers and answers for connections that play no sound of their far end:
/// screen shares and the general data-channel legs, which carry no media at
/// all. The one exception is a watched share's own sound, on the one section
/// its caller judged ([createAnswer]).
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
  /// Answered with the sharer's picture, and its sound only when named.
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
  ///
  /// [hears] is the mid of the one audio section this leg may receive: a share
  /// we asked to hear on a track, whose sharer sealed it. The connection then
  /// runs under a `RemoteAudioGuard`, never without one.
  Future<RTCSessionDescription> createAnswer(RTCPeerConnection pc,
      {String? hears}) async {
    assert(hears == null || this == share);
    final first = await pc.createAnswer();
    if (!_hearsMore(first, hears)) return first;
    for (final t in await pc.getTransceivers()) {
      if (refused.contains(t.receiver.track?.kind) &&
          (hears == null || t.mid != hears)) {
        await t.setDirection(TransceiverDirection.Inactive);
      }
    }
    final answer = await pc.createAnswer();
    if (_hearsMore(answer, hears)) throw LegHearsPeer(this);
    return answer;
  }

  /// Whether [ours] receives a refused kind anywhere but on [hears].
  bool _hearsMore(RTCSessionDescription ours, String? hears) =>
      sdpMediaSections(ours.sdp!).any((s) =>
          refused.contains(s.kind) &&
          s.live &&
          s.receives &&
          (hears == null || s.mid != hears || s.kind != 'audio'));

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
