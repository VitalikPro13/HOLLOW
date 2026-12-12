import 'package:flutter_webrtc/flutter_webrtc.dart';

/// The newest video receiver of [pc] whose section the peer currently sends
/// on; null when none does.
///
/// Every video section lists a receiver with a track, also one only we send
/// on (our camera, the peer's off) or one the peer stopped. Desktop native
/// knows a remote track only from `onTrack` until `onRemoveTrack`, so an idle
/// receiver's track cannot be added to a stream ("track is null") and is no
/// remote camera anyway.
Future<RTCRtpReceiver?> videoReceiverInUse(RTCPeerConnection pc) async {
  RTCRtpReceiver? found;
  for (final t in await pc.getTransceivers()) {
    if (t.receiver.track?.kind != 'video') continue;
    final dir = await t.getCurrentDirection();
    if (dir == TransceiverDirection.SendRecv ||
        dir == TransceiverDirection.RecvOnly) {
      found = t.receiver;
    }
  }
  return found;
}
