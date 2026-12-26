import 'dart:math' as math;

/// Mirror of the node's SDP gate (`rust/hollow_core/src/node/sdp_gate.rs`,
/// HOL-SEC-274): a description opening more media sections than this never
/// reaches a peer connection. Change both.
///
/// Sections not rejected (port 0): every one becomes a transceiver for the
/// leg's life, about 1 MB each on desktop.
const maxSdpLiveSections = 32;

/// Every `m=` line, rejected ones included.
const maxSdpMediaSections = 64;

/// Thrown instead of applying a description past the section cap.
class SdpSectionCapExceeded implements Exception {
  const SdpSectionCapExceeded(this.total, this.live);
  final int total;
  final int live;
  @override
  String toString() => 'SDP over the section cap: $total sections ($live live)';
}

/// (every `m=` line, the ones not rejected); a port-0 section marked
/// bundle-only still carries media.
({int total, int live}) sdpSectionCounts(String sdp) {
  var total = 0, live = 0;
  bool? rejected;
  var bundleOnly = false;
  void close() {
    if (rejected == null) return;
    if (!rejected || bundleOnly) live++;
  }

  for (var line in sdp.split('\n')) {
    if (line.endsWith('\r')) line = line.substring(0, line.length - 1);
    if (line.startsWith('m=')) {
      close();
      total++;
      final parts = line.substring(2).split(RegExp(r'\s+'));
      final port = parts.length > 1 ? parts[1].split('/').first : '';
      rejected = port == '0';
      bundleOnly = false;
    } else if (sdpHasAttribute(line, 'bundle-only')) {
      bundleOnly = true;
    }
  }
  close();
  return (total: total, live: live);
}

/// libwebrtc's `HasAttribute` (pc/webrtc_sdp.cc): `a=` + [name], then the end
/// of the line, `:` or a space. Anything looser or stricter lets a section the
/// stack treats as live pass as rejected.
bool sdpHasAttribute(String line, String name) {
  final prefix = 'a=$name';
  if (!line.startsWith(prefix)) return false;
  if (line.length == prefix.length) return true;
  final next = line[prefix.length];
  return next == ':' || next == ' ';
}

/// Throws [SdpSectionCapExceeded] for a description the node's gate refuses.
void checkSdpSections(String sdp) {
  final c = sdpSectionCounts(sdp);
  if (c.total > maxSdpMediaSections || c.live > maxSdpLiveSections) {
    throw SdpSectionCapExceeded(c.total, c.live);
  }
}

bool sdpOverSectionCap(String sdp) {
  try {
    checkSdpSections(sdp);
    return false;
  } on SdpSectionCapExceeded {
    return true;
  }
}

/// The mids a description's sender may send on: live sections marked
/// sendrecv or sendonly (no direction attribute means sendrecv).
Set<String> sdpSendingMids(String sdp) {
  final out = <String>{};
  String? mid;
  var live = false;
  var sends = true;
  void close() {
    if (mid != null && live && sends) out.add(mid);
  }

  for (var line in sdp.split('\n')) {
    if (line.endsWith('\r')) line = line.substring(0, line.length - 1);
    if (line.startsWith('m=')) {
      close();
      final parts = line.substring(2).split(RegExp(r'\s+'));
      live = parts.length > 1 && parts[1].split('/').first != '0';
      mid = null;
      sends = true;
    } else if (line.startsWith('a=mid:')) {
      mid = line.substring(6).trim();
    } else if (sdpHasAttribute(line, 'bundle-only')) {
      live = true;
    } else if (sdpHasAttribute(line, 'recvonly') ||
        sdpHasAttribute(line, 'inactive')) {
      sends = false;
    } else if (sdpHasAttribute(line, 'sendrecv') ||
        sdpHasAttribute(line, 'sendonly')) {
      sends = true;
    }
  }
  close();
  return out;
}

/// Every media section of [sdp], read as [sdpSectionCounts] reads them; no
/// direction attribute means sendrecv.
List<({String kind, String? mid, bool live, bool sends, bool receives})>
    sdpMediaSections(String sdp) {
  final out =
      <({String kind, String? mid, bool live, bool sends, bool receives})>[];
  String? kind, mid;
  var live = false, sends = true, receives = true;
  void close() {
    if (kind == null) return;
    out.add((
      kind: kind,
      mid: mid,
      live: live,
      sends: sends,
      receives: receives,
    ));
  }

  for (var line in sdp.split('\n')) {
    if (line.endsWith('\r')) line = line.substring(0, line.length - 1);
    if (line.startsWith('m=')) {
      close();
      final parts = line.substring(2).split(RegExp(r'\s+'));
      kind = parts.first;
      live = parts.length > 1 && parts[1].split('/').first != '0';
      mid = null;
      sends = receives = true;
    } else if (line.startsWith('a=mid:')) {
      mid = line.substring(6).trim();
    } else if (sdpHasAttribute(line, 'bundle-only')) {
      live = true;
    } else if (sdpHasAttribute(line, 'sendrecv')) {
      sends = receives = true;
    } else if (sdpHasAttribute(line, 'sendonly')) {
      (sends, receives) = (true, false);
    } else if (sdpHasAttribute(line, 'recvonly')) {
      (sends, receives) = (false, true);
    } else if (sdpHasAttribute(line, 'inactive')) {
      sends = receives = false;
    }
  }
  close();
  return out;
}

/// Whether [sdp], a description of OURS, lets the far end send us media of
/// [kinds]: a live section of one marked sendrecv or recvonly (no direction
/// attribute means sendrecv).
bool sdpReceives(String sdp, Set<String> kinds) =>
    _sdpFlows(sdp, kinds, 'recvonly', 'sendonly');

/// Whether [sdp]'s sender may send audio or video on it.
bool sdpSendsMedia(String sdp) =>
    _sdpFlows(sdp, const {'audio', 'video'}, 'sendonly', 'recvonly');

/// Whether [sdp] lists an audio or video section at all, live or not.
bool sdpListsMedia(String sdp) =>
    sdp.split('\n').any((l) => l.startsWith('m=') && !_isDataSection(l));

bool _isDataSection(String mLine) => mLine.startsWith('m=application ');

/// A live section of [kinds] whose direction is [on], sendrecv or not said.
bool _sdpFlows(String sdp, Set<String> kinds, String on, String off) {
  var counts = false, live = false, flows = false;
  bool open() => counts && live && flows;
  for (var line in sdp.split('\n')) {
    if (line.endsWith('\r')) line = line.substring(0, line.length - 1);
    if (line.startsWith('m=')) {
      if (open()) return true;
      final parts = line.substring(2).split(RegExp(r'\s+'));
      counts = kinds.contains(parts.first);
      live = parts.length > 1 && parts[1].split('/').first != '0';
      flows = true;
    } else if (sdpHasAttribute(line, 'bundle-only')) {
      live = true;
    } else if (sdpHasAttribute(line, off) ||
        sdpHasAttribute(line, 'inactive')) {
      flows = false;
    } else if (sdpHasAttribute(line, 'sendrecv') || sdpHasAttribute(line, on)) {
      flows = true;
    }
  }
  return open();
}

/// Spaces out leg rebuilds a peer can ask for (an over-cap description, a
/// voice lost to a stopped section): the first runs at once, each further one
/// waits twice as long as the last, up to [max]; a quiet [forgetAfter] starts
/// over. A hostile peer gets one rebuild per growing interval, never a loop.
class RebuildBackoff {
  RebuildBackoff({
    this.first = const Duration(seconds: 30),
    this.max = const Duration(minutes: 5),
    this.forgetAfter = const Duration(minutes: 10),
    DateTime Function()? clock,
  }) : _now = clock ?? DateTime.now;

  final Duration first;
  final Duration max;
  final Duration forgetAfter;
  final DateTime Function() _now;
  final Map<String, ({int n, DateTime at})> _last = {};

  /// Zero when a rebuild for [key] may run now (and is counted), else how
  /// long until one may.
  Duration admit(String key) {
    final now = _now();
    final last = _last[key];
    if (last == null || now.difference(last.at) >= forgetAfter) {
      _last[key] = (n: 1, at: now);
      return Duration.zero;
    }
    final waitMs = math.min(
        first.inMilliseconds * math.pow(2, last.n - 1), max.inMilliseconds);
    final due = last.at.add(Duration(milliseconds: waitMs.toInt()));
    if (!now.isBefore(due)) {
      _last[key] = (n: last.n + 1, at: now);
      return Duration.zero;
    }
    return due.difference(now);
  }

  void clear() => _last.clear();
}
