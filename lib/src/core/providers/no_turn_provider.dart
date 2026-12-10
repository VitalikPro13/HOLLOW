import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/ice_config_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';

/// Which sentence a call screen shows on a relay with no TURN server.
enum NoTurnLine {
  /// Someone here is not a friend, and neither side allowed them direct.
  nonFriends,

  /// Someone here is not a friend; we allowed direct, they may not have.
  nonFriendsTheyAllow,

  /// Always relay calls is on, so no leg here can form at all.
  alwaysRelay,
}

/// Moves whenever a leg's verdict may have changed: the friend list (loaded
/// from the store, so it moves after the write), a block that landed, a device
/// link or revocation, Always relay as Dart holds it (the verdict reads it
/// there too), and either toggle once Rust holds it: "Direct connections with
/// non-friends" moves before its write, so its own state would be judged
/// early. Watching here never rebuilds [IceConfigNotifier], whose
/// credentials a rebuild would drop.
final legTrustRevisionProvider = Provider<Object>((ref) {
  ref.watch(friendsProvider);
  ref.watch(blockListLandedProvider);
  ref.watch(deviceLinkProvider);
  ref.watch(alwaysRelayCallsProvider);
  ref.watch(legSettingLandedProvider);
  return Object();
});

/// The other people's DEVICE ids in a call, as the key of [noTurnLineProvider]:
/// sorted, so one set of people is one entry.
String noTurnPeersKey(Iterable<String> deviceIds) =>
    (deviceIds.toList()..sort()).join('\n');

/// What a relay without TURN means for the people under [peersKey]
/// ([noTurnPeersKey]); null when nothing needs saying. Asked once per set of
/// people, toggle state and trust revision, never per frame.
final noTurnLineProvider =
    Provider.autoDispose.family<NoTurnLine?, String>((ref, peersKey) {
  if (peersKey.isEmpty || !ref.watch(relayLacksTurnProvider)) return null;
  if (ref.watch(alwaysRelayCallsProvider)) return NoTurnLine.alwaysRelay;
  ref.watch(legTrustRevisionProvider);
  final trusted = ref.read(peerLegTrustedProvider);
  if (peersKey.split('\n').every(trusted)) return null;
  return ref.watch(directWithNonFriendsProvider)
      ? NoTurnLine.nonFriendsTheyAllow
      : NoTurnLine.nonFriends;
});
