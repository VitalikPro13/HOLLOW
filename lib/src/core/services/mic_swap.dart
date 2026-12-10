import 'package:flutter_webrtc/flutter_webrtc.dart';

/// One leg's retired send sections (#176): the mic's across live re-captures,
/// the camera's across toggles and device switches.
///
/// A live swap or a camera toggle is removeTrack + addTrack, and a transceiver
/// that once sent is never reused by its own side, so without a stop every
/// re-capture (a noise suppression flip, a device switch) and every camera
/// on/off left both ends one more transceiver: 56 per leg after 30 on/off
/// cycles, about 1 MB each on the peer.
///
/// The retired section is stopped only at our next offer, judged then: the
/// PEER's addTrack reuses the first sender of its own of that kind that never
/// sent, which is its mirror of exactly that section, so the peer's own
/// re-capture or camera may already ride it, and stopping it would kill it.
class RetiredSections {
  /// Sender ids a re-capture or camera off moved a track off, not yet judged.
  final Set<String> retired = {};

  /// Mids we stopped: a later peer offer that still sends on one lost that
  /// voice or camera to our stop.
  final Set<String> stoppedMids = {};

  void clear() {
    retired.clear();
    stoppedMids.clear();
  }

  /// Whether a peer description sending on [sendingMids] sends on a section
  /// we stopped.
  bool peerSendsOnStopped(Set<String> sendingMids) =>
      sendingMids.any(stoppedMids.contains);
}

/// Stops each retired section of [book] that only WE send on, right before an
/// offer; returns how many it stopped. [settled] says the leg is stable with
/// no remote description being applied; it is read again after each direction
/// read with no await between that read and the stop, so no description of
/// the peer's lands in between. A section the peer still sends on stays
/// retired and is judged again at a later offer: the peer has sent on it, so
/// its addTrack never reuses it, and once both ends retired it (a camera both
/// had on) nobody else would ever stop it.
Future<int> stopRetiredSections(
    RTCPeerConnection pc, RetiredSections book, bool Function() settled) async {
  if (book.retired.isEmpty || !settled()) return 0;
  List<RTCRtpTransceiver> list;
  try {
    list = await pc.getTransceivers();
  } catch (_) {
    return 0;
  }
  var stopped = 0;
  for (final t in list) {
    final id = t.sender.senderId;
    if (!book.retired.contains(id)) continue;
    TransceiverDirection? dir;
    try {
      dir = await t.getCurrentDirection();
    } catch (_) {
      continue;
    }
    if (!settled()) return stopped;
    // Back in use (a sender that never sent can be reused), or gone already.
    if (t.sender.track != null || dir == TransceiverDirection.Stopped) {
      book.retired.remove(id);
      continue;
    }
    if (dir != TransceiverDirection.SendOnly &&
        dir != TransceiverDirection.Inactive) {
      continue;
    }
    book.retired.remove(id);
    if (t.mid.isNotEmpty) book.stoppedMids.add(t.mid);
    stopped++;
    try {
      await t.stop().timeout(const Duration(seconds: 5));
    } catch (_) {}
  }
  // A sender gone from the list went with a section the peer stopped.
  final listed = {for (final t in list) t.sender.senderId};
  book.retired.removeWhere((id) => !listed.contains(id));
  return stopped;
}

/// Null while [track] rides a live section of [pc]; otherwise our voice (or
/// camera) is lost on this leg: the section carrying it was stopped (the peer
/// judged it its own send-only one while our addTrack reused it), or none
/// carries it.
Future<SectionLoss?> sectionLost(
    RTCPeerConnection pc, MediaStreamTrack track) async {
  List<RTCRtpTransceiver> list;
  try {
    list = await pc.getTransceivers();
  } catch (_) {
    return null;
  }
  for (final t in list) {
    if (t.sender.track?.id != track.id) continue;
    TransceiverDirection? dir;
    try {
      dir = await t.getCurrentDirection();
    } catch (_) {
      return null;
    }
    if (!t.stoped && dir != TransceiverDirection.Stopped) return null;
    return SectionLoss(t.sender);
  }
  return const SectionLoss(null);
}

class SectionLoss {
  const SectionLoss(this.stale);

  /// The stopped section's sender, removed before the mic is added again.
  final RTCRtpSender? stale;
}
