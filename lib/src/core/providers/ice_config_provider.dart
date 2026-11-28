import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../rust/api/network.dart' as network_api;
import 'identity_provider.dart';
import 'relay_domain_provider.dart';
import 'relay_status_provider.dart';
import 'settings_provider.dart';

/// Log to hollow_debug.log (visible in release builds + debug file).
void _iceLog(String msg) {
  network_api.logFromDart(message: msg);
}

/// ICE server configuration with STUN and TURN servers.
///
/// TURN credentials arrive over the AUTHENTICATED relay WebSocket, refreshed
/// on every reconnect plus a 50-minute interval. NEVER re-add an HTTP fetch:
/// the old one died permanently on a single non-200 and silently degraded
/// calls to STUN-only until restart. Starts STUN-only until the first set lands.
///
/// Also the single chokepoint for "Always relay calls"
/// ([alwaysRelayCallsProvider]) and the per-peer relay-only rule for non-friends
/// ([directWithNonFriendsProvider], HOL-SEC-237): every leg is built from
/// [forPeer], so the policy cannot be forgotten at a call site. [state] is the
/// config for a TRUSTED peer (a friend or one of our devices); listeners use it
/// only as a "credentials changed" signal. Hollow Share is deliberately NOT
/// covered ([shareIceConfigProvider]).
///
/// STUN is the relay's own coturn only: a third-party STUN server would learn
/// the address of every device that opens a direct leg.
class IceConfigNotifier extends Notifier<Map<String, dynamic>> {
  // Latest TURN credentials, kept so the config can be recomposed when the
  // privacy toggle flips without waiting for the next 50-minute refresh.
  String? _turnUsername;
  String? _turnPassword;
  List<String> _turnUris = const [];

  @override
  Map<String, dynamic> build() {
    // ref.listen, NEVER ref.watch: watching re-runs build(), which would reset
    // the cached credentials above and silently drop every later connection to
    // STUN-only until the relay refreshed them.
    ref.listen<bool>(alwaysRelayCallsProvider, (_, next) {
      _iceLog('[HOLLOW-ICE] Always-relay toggled → $next; recomposing config');
      state = _compose(relayOnly: next);
    });
    return _compose(relayOnly: ref.read(alwaysRelayCallsProvider));
  }

  /// Whether a leg with [peerId] must be relay-only on our side. Read when the
  /// leg is built, so a toggle, a block or an unfriend reaches the next leg at
  /// once. The verdict is Rust's ([peerLegRelayOnlyProvider]); "Always relay
  /// calls" as Dart holds it can only make it stricter.
  bool relayOnlyWith(String peerId) =>
      ref.read(alwaysRelayCallsProvider) ||
      ref.read(peerLegRelayOnlyProvider)(peerId);

  /// The ICE config for a leg with [peerId], offer and answer side alike:
  /// every WebRTC lane except Share and the forwarder legs.
  Map<String, dynamic> forPeer(String peerId) =>
      _compose(relayOnly: relayOnlyWith(peerId));

  String get _domain => ref.read(relayDomainProvider);

  List<Map<String, dynamic>> _stunServers() => [
        {'urls': 'stun:$_domain:3478'},
      ];

  /// IMPORTANT: each TURN URI must stay a SEPARATE iceServer entry — the
  /// native layer holds one `uri` per struct.
  List<Map<String, dynamic>> _turnServers() => _turnUris
      .map((uri) => <String, dynamic>{
            'urls': uri,
            'username': _turnUsername,
            'credential': _turnPassword,
          })
      .toList();

  /// Build the config for the current credentials and one leg's policy.
  ///
  /// A relay-only leg asks for `iceTransportPolicy: 'relay'` and drops the
  /// STUN entries: under that policy no host or server-reflexive candidate is
  /// gathered, so the peer only ever sees the TURN address.
  ///
  /// It FAILS CLOSED: with no credentials the server list is empty and the
  /// connection simply doesn't form, never a quiet fall back to a direct path.
  Map<String, dynamic> _compose({required bool relayOnly}) {
    final turnServers = _turnServers();
    if (relayOnly) {
      if (turnServers.isEmpty) {
        _iceLog('[HOLLOW-ICE] Relay-only leg but no TURN credentials yet — '
            'it will not form until they arrive (failing closed)');
      }
      return {
        'iceServers': turnServers,
        'iceTransportPolicy': 'relay',
      };
    }
    // The policy is named, never left out: the desktop native layer used to
    // keep the last connection's policy for a map without one.
    return {
      'iceServers': [..._stunServers(), ...turnServers],
      'iceTransportPolicy': 'all',
    };
  }

  /// Whether a relayed path is available at all. A relay with no TURN server
  /// never sends credentials, and a call there needs a direct route.
  bool get hasTurnCredentials => _turnUris.isNotEmpty;

  /// Whether the relay we are on offers no relayed path: its status said it
  /// has no TURN server and no credentials ever came. A relay whose status is
  /// unknown is not one without TURN, and credentials outrank the status.
  bool get relayLacksTurn =>
      !hasTurnCredentials && ref.read(relayStatusProvider)?.turn == false;

  /// Called by the event dispatcher when relay TURN credentials arrive.
  void setTurnCredentials({
    required String username,
    required String password,
    required List<String> uris,
  }) {
    if (uris.isEmpty) return;
    _turnUsername = username;
    _turnPassword = password;
    _turnUris = uris;
    state = _compose(relayOnly: ref.read(alwaysRelayCallsProvider));
    _iceLog(
        '[HOLLOW-ICE] TURN credentials OK (WS): ${uris.length} URIs, username=${username.split(':').first}...');
  }
}

final iceConfigProvider =
    NotifierProvider<IceConfigNotifier, Map<String, dynamic>>(
        IceConfigNotifier.new);

/// [IceConfigNotifier.relayLacksTurn], rebuilt when credentials land (they
/// recompose the config) or the relay's status arrives.
final relayLacksTurnProvider = Provider<bool>((ref) {
  ref.watch(iceConfigProvider);
  ref.watch(relayStatusProvider);
  return ref.read(iceConfigProvider.notifier).relayLacksTurn;
});

/// STUN-only ICE config used by Hollow Share data channels.
///
/// Per HOLLOW_PLAN.md §7A share traffic must NOT consume relay (TURN)
/// bandwidth; that capacity is reserved for messaging and voice. About 85% of
/// peers connect via STUN.
///
/// Builds its own server list on purpose: it must stay STUN-only even when
/// "Always relay calls" is ON. NEVER add TURN or an `iceTransportPolicy` here.
/// The ONE per-peer verdict (HOL-SEC-237): Rust's `peer_leg_relay_only`, the
/// function the node scrubs our signals by, so Dart and Rust never disagree on
/// who is a friend, a sibling, blocked or a bare master id. A connection built
/// with policy `all` toward someone that verdict relays would send checks from
/// our host sockets and hand them our address, whatever the signals said.
/// Fails closed: an FFI error means relay-only.
final peerLegRelayOnlyProvider = Provider<bool Function(String peerId)>((ref) {
  return (peerId) {
    try {
      return network_api.peerLegRelayOnly(
          localMaster: ref.read(identityProvider).peerId ?? '', peerId: peerId);
    } catch (e) {
      _iceLog('[HOLLOW-ICE] Leg verdict unavailable ($e), relay-only');
      return true;
    }
  };
});

/// Whether a leg with a DEVICE is trusted: Rust's `peer_leg_trusted`, the half
/// of [peerLegRelayOnlyProvider] that no toggle moves (a friend's or our own
/// device, not blocked, revoked or a bare master). Only the no-TURN line reads
/// it; legs are built from the verdict. An FFI error means not trusted.
final peerLegTrustedProvider = Provider<bool Function(String peerId)>((ref) {
  return (peerId) {
    try {
      return network_api.peerLegTrusted(
          localMaster: ref.read(identityProvider).peerId ?? '', peerId: peerId);
    } catch (e) {
      _iceLog('[HOLLOW-ICE] Trust read unavailable ($e), not trusted');
      return false;
    }
  };
});

final shareIceConfigProvider = Provider<Map<String, dynamic>>((ref) {
  final domain = ref.watch(relayDomainProvider);
  return {
    'iceServers': [
      {'urls': 'stun:$domain:3478'},
    ],
  };
});

/// ICE config for hidden Share connections (video streaming, large files).
/// STUN-only — large file transfers through TURN would saturate relay bandwidth.
final streamIceConfigProvider = Provider<Map<String, dynamic>>((ref) {
  return ref.watch(shareIceConfigProvider);
});
