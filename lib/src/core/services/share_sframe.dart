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
/// the value. A DM call's share offer adds the kinds its leg seals to that
/// name ([markShareSeals]): the node re-sends only `call_id` and `sdp`, so the
/// SDP carries it. A 0.15.0 peer, which seals only its first leg of each kind
/// per voice session, is matched leg by leg.
library;

const String kShareSframeMark = 'hollow-share-sframe1';

/// [sdp] with its session name replaced by [kShareSframeMark].
String markShareSframe(String sdp) => _setSessionName(sdp, kShareSframeMark);

String _setSessionName(String sdp, String name) {
  final crlf = sdp.contains('\r\n');
  final lines = sdp.split(crlf ? '\r\n' : '\n');
  for (var i = 0; i < lines.length; i++) {
    if (lines[i].startsWith('m=')) break;
    if (lines[i].startsWith('s=')) {
      lines[i] = 's=$name';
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

/// [sdp] (a DM share offer) with its session name saying it seals [kinds].
String markShareSeals(String sdp, Iterable<String> kinds) =>
    _setSessionName(sdp, '$kShareSframeMark seals=${kinds.join(',')}');

/// The kinds a DM share offer [sdp] says its leg seals; null when it says
/// nothing (a 0.15.0 build). Only the two share kinds count.
Set<String>? shareSdpSeals(String sdp) {
  const prefix = 's=$kShareSframeMark seals=';
  for (final raw in sdp.split('\n')) {
    final line = raw.trimRight();
    if (line.startsWith('m=')) return null;
    if (line.startsWith('s=')) {
      if (!line.startsWith(prefix)) return null;
      return line
          .substring(prefix.length)
          .split(',')
          .where((k) => k == 'screen_video' || k == 'screen_audio')
          .toSet();
    }
  }
  return null;
}

/// The cryptor kinds (`screen_video`, `screen_audio`) of a share [sdp]'s media
/// sections, as both ends name a share leg's cryptors.
Set<String> shareSdpKinds(String sdp) {
  final kinds = <String>{};
  for (final raw in sdp.split('\n')) {
    if (raw.startsWith('m=video')) kinds.add('screen_video');
    if (raw.startsWith('m=audio')) kinds.add('screen_audio');
  }
  return kinds;
}
