/// How a screen-share leg tells whether the far side keeps a share's SFrame
/// cryptors per direction (#194).
///
/// Both directions of a share between two people use the cryptor name
/// `screen:<peer>`. A 0.15.0 build drops BOTH whenever it closes either leg:
/// stopping its own share, or its watch of ours, takes the cryptor of the
/// other direction with it, and that share freezes (no cryptor, so nothing
/// reports a failure). A build that drops only the closing direction names
/// [kShareSframeMark] as the session name of every share description it SENDS
/// (offers and answers, rooms now and DM calls later), so the far side knows
/// when it must rebuild a leg after the old build's drop. libwebrtc ignores
/// the value.
library;

const String kShareSframeMark = 'hollow-share-sframe1';

/// [sdp] with its session name replaced by [kShareSframeMark].
String markShareSframe(String sdp) {
  final crlf = sdp.contains('\r\n');
  final lines = sdp.split(crlf ? '\r\n' : '\n');
  for (var i = 0; i < lines.length; i++) {
    if (lines[i].startsWith('m=')) break;
    if (lines[i].startsWith('s=')) {
      lines[i] = 's=$kShareSframeMark';
      break;
    }
  }
  return lines.join(crlf ? '\r\n' : '\n');
}

/// Whether a remote share [sdp] names [kShareSframeMark] as its session name.
bool sdpMarksShareSframe(String sdp) {
  for (final raw in sdp.split('\n')) {
    final line = raw.trimRight();
    if (line.startsWith('m=')) return false;
    if (line.startsWith('s=')) return line == 's=$kShareSframeMark';
  }
  return false;
}
