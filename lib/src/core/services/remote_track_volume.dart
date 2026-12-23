import 'package:flutter/foundation.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';

/// Stands in for the native call on receivers no plugin made.
@visibleForTesting
Future<void> Function(double volume, RTCRtpReceiver receiver)?
    debugSetReceiverVolume;

/// Sets the playback volume of ONE received voice, named by its connection
/// and receiver, never by its track id: the sender writes that id, and a
/// lookup by it reached our own microphone or another member (HOL-SEC-190).
/// A voice or call leg sets it only through its `RemoteAudioGuard`.
///
/// A failure is logged and swallowed (false) so one dead connection never
/// aborts the caller's loop part-way through the mesh.
Future<bool> setRemoteReceiverVolume(
    double volume, RTCRtpReceiver receiver) async {
  try {
    await (debugSetReceiverVolume?.call(volume, receiver) ??
        Helper.setReceiverVolume(volume, receiver));
    return true;
  } catch (e) {
    debugPrint('[HOLLOW-AUDIO] setVolume skipped for '
        '${receiver.receiverId}: $e');
    return false;
  }
}
