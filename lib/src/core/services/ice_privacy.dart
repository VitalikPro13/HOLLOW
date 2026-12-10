/// What our WebRTC legs may tell a peer about our network address (HOL-SEC-237).
///
/// Who gets a relay-only leg is Rust's verdict (`peerLegRelayOnlyProvider`);
/// this file holds what such a leg may send. A relay-only leg never sends a
/// host or server-reflexive candidate, in its SDP or trickled, whatever
/// libwebrtc gathered; the node scrubs the same lines again before a signal
/// leaves (`node/ice_privacy.rs`). A forwarder leg to the relay's own forwarder
/// carries no LAN address ([stripPrivateHosts]).
library;

import 'dart:io';

/// Whether an ICE config asks for relay candidates only.
bool isRelayOnlyConfig(Map<String, dynamic> config) =>
    config['iceTransportPolicy'] == 'relay';

/// True for a candidate (`candidate:...` or `a=candidate:...`) of type relay.
/// Judged by the `typ` token, never a substring: a foundation or an address
/// may contain the letters too.
bool isRelayCandidate(String candidate) {
  final tokens = candidate.trim().split(RegExp(r'\s+'));
  final at = tokens.indexOf('typ');
  return at >= 0 && at + 1 < tokens.length && tokens[at + 1] == 'relay';
}

/// A relay candidate with its related address zeroed: gathered without the
/// relay policy, `raddr` names our server-reflexive address (libwebrtc's relay
/// filter zeroes it the same way).
String cleanRelayCandidate(String candidate) {
  final tokens = candidate.split(' ');
  for (var i = 0; i + 1 < tokens.length; i++) {
    if (tokens[i] == 'raddr') tokens[i + 1] = '0.0.0.0';
    if (tokens[i] == 'rport') tokens[i + 1] = '0';
  }
  return tokens.join(' ');
}

/// One of our trickled candidates as it may leave on a leg; null when it must
/// not leave at all.
String? candidateForLeg(String candidate, {required bool relayOnly}) {
  if (!relayOnly) return candidate;
  return isRelayCandidate(candidate) ? cleanRelayCandidate(candidate) : null;
}

/// Our SDP as a relay-only leg may send it: every non-relay `a=candidate` line
/// is dropped and the connection addresses (`c=`, `a=rtcp:`) are zeroed, since
/// a description taken after gathering names the default candidate there.
String scrubSdpForRelayOnly(String sdp) {
  final sep = sdp.contains('\r\n') ? '\r\n' : '\n';
  final out = <String>[];
  for (final line in sdp.split(sep)) {
    if (line.startsWith('a=candidate:')) {
      if (isRelayCandidate(line)) out.add(cleanRelayCandidate(line));
      continue;
    }
    if (line.startsWith('c=IN IP4 ')) {
      out.add('c=IN IP4 0.0.0.0');
      continue;
    }
    if (line.startsWith('c=IN IP6 ')) {
      out.add('c=IN IP6 ::');
      continue;
    }
    if (line.startsWith('a=rtcp:')) {
      final parts = line.split(' ');
      if (parts.length == 4 && parts[1] == 'IN') {
        out.add(
          '${parts[0]} IN ${parts[2]} '
          '${parts[2] == 'IP6' ? '::' : '0.0.0.0'}',
        );
        continue;
      }
    }
    out.add(line);
  }
  return out.join(sep);
}

/// [sdp] as it may leave on a leg built from [config].
String sdpForLeg(String sdp, Map<String, dynamic> config) =>
    isRelayOnlyConfig(config) ? scrubSdpForRelayOnly(sdp) : sdp;

/// Whether [address] (a candidate's or a `c=` line's) may reach the relay's
/// forwarder: a public unicast address. Private (RFC 1918), shared (CGNAT
/// 100.64/10), unique-local, link-local, loopback, unspecified, multicast and
/// mDNS names are not. Mirrors `ice_privacy::is_public_address` in Rust.
bool isPublicAddress(String address) {
  final ip = InternetAddress.tryParse(
    address.replaceAll('[', '').replaceAll(']', ''),
  );
  if (ip == null) return false;
  final b = ip.rawAddress;
  bool v4(List<int> o) =>
      !(o[0] == 10 ||
          (o[0] == 172 && o[1] >= 16 && o[1] < 32) ||
          (o[0] == 192 && o[1] == 168) ||
          (o[0] == 100 && o[1] >= 64 && o[1] < 128) ||
          (o[0] == 169 && o[1] == 254) ||
          o[0] == 127 ||
          o[0] == 0 ||
          o[0] >= 224);
  if (ip.type == InternetAddressType.IPv4) return v4(b);
  final zeros10 = b.sublist(0, 10).every((x) => x == 0);
  if (zeros10 && b[10] == 0xff && b[11] == 0xff) return v4(b.sublist(12));
  if (b.sublist(0, 15).every((x) => x == 0) && (b[15] == 0 || b[15] == 1)) {
    return false;
  }
  if ((b[0] & 0xfe) == 0xfc) return false;
  if (b[0] == 0xfe && (b[1] & 0xc0) == 0x80) return false;
  return b[0] != 0xff;
}

/// [sdp] for a leg to the relay's forwarder: every candidate whose address is
/// not public is dropped, a reflexive candidate's private related address is
/// zeroed and a non-public connection address (`c=`, `a=rtcp:`) zeroed, so the
/// operator's box never learns our LAN. Public candidates stay, or the leg
/// would not form.
String stripPrivateHosts(String sdp) {
  final sep = sdp.contains('\r\n') ? '\r\n' : '\n';
  final out = <String>[];
  for (final line in sdp.split(sep)) {
    if (line.startsWith('a=candidate:')) {
      final tokens = line.trim().split(RegExp(r'\s+'));
      if (tokens.length < 5 || !isPublicAddress(tokens[4])) continue;
      final at = tokens.indexOf('raddr');
      final raddr = at >= 0 && at + 1 < tokens.length ? tokens[at + 1] : null;
      out.add(
        raddr != null && !isPublicAddress(raddr)
            ? cleanRelayCandidate(line)
            : line,
      );
      continue;
    }
    if (line.startsWith('c=IN IP4 ')) {
      out.add(isPublicAddress(line.substring(9)) ? line : 'c=IN IP4 0.0.0.0');
      continue;
    }
    if (line.startsWith('c=IN IP6 ')) {
      out.add(isPublicAddress(line.substring(9)) ? line : 'c=IN IP6 ::');
      continue;
    }
    if (line.startsWith('a=rtcp:')) {
      final parts = line.split(' ');
      if (parts.length == 4 && parts[1] == 'IN' && !isPublicAddress(parts[3])) {
        out.add(
          '${parts[0]} IN ${parts[2]} '
          '${parts[2] == 'IP6' ? '::' : '0.0.0.0'}',
        );
        continue;
      }
    }
    out.add(line);
  }
  return out.join(sep);
}

/// [sdp] for a forwarder leg to [forwarder]: stripped ([stripPrivateHosts])
/// when it is the relay's own forwarder [infraForwarder]; a member's engine
/// (a friend, maybe on our LAN) gets every host candidate.
String sdpForForwarder(
  String sdp, {
  required String forwarder,
  required String infraForwarder,
}) => infraForwarder.isNotEmpty && forwarder == infraForwarder
    ? stripPrivateHosts(sdp)
    : sdp;
