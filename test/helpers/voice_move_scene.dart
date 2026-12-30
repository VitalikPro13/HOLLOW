import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/models/node_status.dart';
import 'package:hollow/src/core/providers/afk_room_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/seat_notice_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/system_idle.dart';
import 'package:hollow/src/rust/api/crdt.dart' show AfkVoiceFfi;
import 'package:hollow/src/rust/api/storage.dart' show UserProfile;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/ui/shell/channel_sidebar.dart';

import 'test_app.dart';
import 'test_data.dart';

/// A server with voice rooms "Lobby" (we sit there with Mira), "Raid", "Staff" and "Away",
/// for the pages of #109.
const kLobby = 'v-lobby', kRaid = 'v-raid', kStaff = 'v-staff', kAway = 'v-away';

/// The device Mira talks from.
const kMiraDevice = '12D3KooWMiraLaptop000000000000000000000000000000000';

ChannelInfo _room(String id, String name) => ChannelInfo(
    channelId: id,
    name: name,
    channelType: ChannelType.voice,
    visibility: 'everyone',
    posting: 'everyone');

final moveChannels = <String, ChannelInfo>{
  kChannelId1: testChannels[kChannelId1]!,
  kLobby: _room(kLobby, 'Lobby'),
  kRaid: _room(kRaid, 'Raid'),
  kStaff: _room(kStaff, 'Staff'),
  kAway: _room(kAway, 'Away'),
};

VoiceChannelState seated(
        {String room = kLobby,
        bool silent = false,
        bool falls = false,
        bool muted = false}) =>
    VoiceChannelState(
      currentServerId: kServerId1,
      currentChannelId: room,
      currentChannelName: moveChannels[room]!.name,
      joinedAt: DateTime.now().subtract(const Duration(minutes: 4)),
      isSilent: silent,
      fallsSilent: falls,
      isMuted: muted,
      participants: {
        kServerId1: {
          kLobby: {if (room == kLobby) kLocalPeerId, kMiraDevice},
          kRaid: {if (room == kRaid) kLocalPeerId, kFriendPeerId2},
          if (room == kAway) kAway: {kLocalPeerId, kFriendPeerId3},
        }
      },
    );

class SceneRoom extends VoiceChannelNotifier {
  SceneRoom(this.initial);
  final VoiceChannelState initial;
  final joins = <String>[];

  @override
  VoiceChannelState build() => initial;

  void put(VoiceChannelState next) => state = next;

  @override
  Future<void> joinChannel(String serverId, String channelId) async =>
      joins.add(channelId);

  @override
  Future<void> seatLanded() async {}
}

class SceneNotice extends SeatNoticeNotifier {
  SceneNotice(this.initial);
  final SeatNotice? initial;

  @override
  SeatNotice? build() {
    super.build();
    return initial;
  }
}

class _Links extends DeviceLinkNotifier {
  @override
  DeviceLinkState build() =>
      const DeviceLinkState(links: {kMiraDevice: kFriendPeerId1});
}

class _Profiles extends ProfileNotifier {
  @override
  Map<String, UserProfile> build() => {
        for (final (id, name) in [
          (kFriendPeerId1, 'Mira'),
          (kFriendPeerId2, 'Juno'),
          (kFriendPeerId3, 'Tomasz'),
        ])
          id: UserProfile(
              peerId: id,
              displayName: name,
              status: '',
              aboutMe: '',
              updatedAt: 0,
              twitchUsername: '',
              showcaseBoard: '',
              avatarFrame: '',
              avatarAnim: '',
              bannerAnim: '',
              supportCreds: '',
              nameColor: '',
              background: ''),
      };
}

class _Idle implements SystemIdle {
  @override
  Duration? idleFor() => Duration.zero;
}

/// The node's answers: which rooms take Mira, and what it was asked.
class MoveNode implements RustLibApi {
  Set<String> rooms = {};
  AfkVoiceFfi? afk;
  Object? error;
  final moves = <String>[];
  final afkSet = <(String, int)>[];
  final refused = <String>[];

  MoveNode() {
    reset();
  }

  void reset() {
    rooms = {kRaid, kAway};
    afk = const AfkVoiceFfi(channelId: kAway, minutes: 15);
    error = null;
    moves.clear();
    afkSet.clear();
    refused.clear();
  }

  @override
  Future<List<String>> crateApiCrdtVoiceMoveRooms(
          {required String serverId,
          required String from,
          required String device}) async =>
      device == kMiraDevice && from == kLobby ? rooms.toList() : const [];

  @override
  Future<AfkVoiceFfi?> crateApiCrdtServerAfkVoice(
          {required String serverId}) async =>
      afk;

  @override
  Future<void> crateApiCrdtSetServerAfkVoice(
      {required String serverId,
      required String channelId,
      required int minutes}) async {
    final e = error;
    if (e != null) throw e;
    afkSet.add((channelId, minutes));
  }

  @override
  Future<void> crateApiNetworkVoiceMoveMember(
          {required String serverId,
          required String from,
          required String to,
          required String device}) async =>
      moves.add('$device $from -> $to');

  @override
  Future<void> crateApiNetworkVoiceRefuseMover({required String mover}) async =>
      refused.add(mover);

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      null;

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<Null>.value()
          : super.noSuchMethod(invocation);
}

List<Override> moveScene({
  VoiceChannelState? room,
  SeatNotice? notice,
  bool mayMove = true,
}) =>
    hollowTestOverrides(extra: [
      voiceChannelProvider.overrideWith(() => SceneRoom(room ?? seated())),
      seatNoticeProvider.overrideWith(() => SceneNotice(notice)),
      deviceLinkProvider.overrideWith(_Links.new),
      profileProvider.overrideWith(_Profiles.new),
      systemIdleProvider.overrideWithValue(_Idle()),
      localDevicePeerIdProvider.overrideWith((_) async => null),
      serverChannelsProvider.overrideWith((_, _) async => moveChannels),
      serverSettingProvider.overrideWith((_, _) async => ''),
      myRoleProvider.overrideWith((_, _) async => 'moderator'),
      myPermissionsProvider.overrideWith(
          (_, _) async => mayMove ? Permission.kickMembers : 0),
      serverMembersProvider.overrideWith((_, _) async => const []),
    ]);

/// The server's channel list as the desktop shell shows it.
Widget moveSidebar() => ChannelSidebar(
      peers: const {},
      lastMessages: const {},
      selectedPeerId: null,
      nodeStatus: NodeStatus.connected,
      onPeerSelected: (_) {},
      lastMessage: (_) => null,
      formatTime: (_) => '',
      selectedServer: testServers[kServerId1]!,
      channels: moveChannels,
      showUserBar: false,
    );

SeatNotice movedNotice({String room = kRaid}) => SeatNotice(
    kind: SeatNoticeKind.moved,
    serverId: kServerId1,
    channelId: room,
    from: kLobby,
    by: kFriendPeerId2);
