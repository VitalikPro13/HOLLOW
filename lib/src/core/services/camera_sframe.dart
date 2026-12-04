/// How a voice channel leg tells whether the far side moves its camera
/// cryptors when a camera sender or receiver changes (HOL-SEC-276).
///
/// A 0.14.x member binds its camera decryptor once per leg, to the first video
/// receiver, and never moves it: a camera that comes back on a new section
/// reaches it as frames it cannot open. A member that moves both halves names
/// [kCameraSframeMark] as the session name of every description it SENDS (its
/// own local description keeps the native one); libwebrtc ignores the value.
library;

const String kCameraSframeMark = 'hollow-cam-sframe1';

/// [sdp] with its session name replaced by [kCameraSframeMark].
String markCameraSframe(String sdp) {
  final crlf = sdp.contains('\r\n');
  final lines = sdp.split(crlf ? '\r\n' : '\n');
  for (var i = 0; i < lines.length; i++) {
    if (lines[i].startsWith('m=')) break;
    if (lines[i].startsWith('s=')) {
      lines[i] = 's=$kCameraSframeMark';
      break;
    }
  }
  return lines.join(crlf ? '\r\n' : '\n');
}

/// Whether a remote [sdp] names [kCameraSframeMark] as its session name.
bool sdpMarksCameraSframe(String sdp) {
  for (final raw in sdp.split('\n')) {
    final line = raw.trimRight();
    if (line.startsWith('m=')) return false;
    if (line.startsWith('s=')) return line == 's=$kCameraSframeMark';
  }
  return false;
}
