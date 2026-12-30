import 'dart:async';
import 'dart:typed_data';

import 'package:flutter/services.dart' show PlatformException;
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart'
    show RTCPeerConnection, RTCRtpSender;
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_mic.dart';
import 'helpers/room_plugin.dart';
import 'helpers/test_app.dart';

/// Which key seals a voice room: a restricted room's own, never the one every
/// member of its server holds, whatever server is on screen.
///
/// The real provider and service over a fake plugin that records each key.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final plugin = RoomPlugin();
  final api = _Api();
  setUpAll(() {
    RustLib.initMock(api: api);
    SoundService.enabled = false;
    plugin.install();
  });
  setUp(() {
    plugin.reset();
    api.reset();
    debugOverlayMic = overlayMicOn(FakeMic([]));
  });

  const server = 1, own = 2, server2 = 3, own2 = 4;
  Uint8List key(int n) => Uint8List(32)..fillRange(0, 32, n);
  Future<void> settle([int ms = 60]) =>
      Future<void>.delayed(Duration(milliseconds: ms));

  late ProviderContainer c;
  late VoiceChannelNotifier vc;
  late bool ramped;

  /// [onScreen] = the channels of the server on screen.
  void open([Map<String, ChannelInfo> onScreen = const {}]) {
    c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      voiceChannelProvider.overrideWith(VoiceChannelNotifier.new),
      channelListProvider.overrideWith(() => _OnScreen(onScreen)),
      eventStreamProvider.overrideWith(EventStreamNotifier.new),
    ]));
    final held = c;
    ramped = false;
    addTearDown(() async {
      await held.read(voiceChannelProvider.notifier).leaveChannel();
      // A server event re-reads the server on a ramp of 1.4 s. Its container
      // is only dropped: disposing it now and then throws inside Riverpod
      // ("Future already completed"), more often on a busy machine.
      await settle(ramped ? 1500 : 60);
      if (!ramped) held.dispose();
    });
    vc = c.read(voiceChannelProvider.notifier);
  }

  void event(network_api.NetworkEvent e) {
    ramped |= e is! network_api.NetworkEvent_MlsEpochChanged;
    c.read(eventStreamProvider.notifier).debugDispatch(e);
  }

  Future<void> epoch(int n, int k, {String? room, String sid = 'srv'}) async {
    event(network_api.NetworkEvent.mlsEpochChanged(
        serverId: sid, epoch: BigInt.from(n), sframeKey: key(k), channelId: room));
    await settle();
  }

  Future<void> join([String sid = 'srv', String room = 'vc']) async {
    await vc.onLocalJoined(sid, room);
    await settle();
  }

  const elsewhere = {'other': ChannelInfo(channelId: 'other', name: 'other')};

  Future<void> offerFrom(String peer) =>
      vc.handleSignal(peer, 'sdp_offer', '{"sdp":"v=0\\r\\n"}', 'srv', 'vc');

  for (final (what, screen) in [
    ('another server', elsewhere),
    ('a DM', const <String, ChannelInfo>{}),
  ]) {
    group('a restricted room with $what on screen', () {
      setUp(() {
        api.restrict('vc');
        open(screen);
      });

      test('a server key arriving never seals it', () async {
        await join();
        await epoch(7, own, room: 'vc');
        expect(plugin.keys, [own], reason: 'control');
        await epoch(8, server);
        expect(plugin.keys, isNot(contains(server)));
        await epoch(8, own2, room: 'vc');
        expect(plugin.keys, [own, own2]);
      });

      test('the first key at join is its own or none', () async {
        await epoch(5, server);
        await join();
        expect(plugin.keys, isEmpty, reason: 'it waits for the room');
        await epoch(1, own, room: 'vc');
        expect(plugin.keys, [own]);
      });

      test('its own key held before the join is the first', () async {
        await epoch(5, server);
        await epoch(1, own, room: 'vc');
        await join();
        expect(plugin.keys, [own]);
      });

      test('a heal never reaches for the server key', () async {
        await epoch(5, server);
        await join();
        await vc.debugSframeHealReapply('peer');
        expect(plugin.keys, isEmpty);
      });
    });
  }

  test('an open room of another server takes the server key', () async {
    api.open('vc');
    open(elsewhere);
    await epoch(5, server);
    await join();
    expect(plugin.keys, [server]);
    await epoch(6, server2);
    expect(plugin.keys, [server, server2]);
    await vc.debugSframeHealReapply('peer');
    expect(plugin.keys, [server, server2, server2]);
  });

  test('the list on screen decides nothing, even for the same id', () async {
    api.restrict('vc');
    open(const {'vc': ChannelInfo(channelId: 'vc', name: 'vc')});
    await epoch(5, server);
    await join();
    expect(plugin.keys, isEmpty);
  });

  test('a room we cannot look up takes no server key', () async {
    open(elsewhere);
    api.fail = true;
    await epoch(5, server);
    await join();
    await epoch(6, server2);
    expect(plugin.keys, isEmpty);
    api
      ..fail = false
      ..channels.clear();
    await epoch(7, server2);
    expect(plugin.keys, isEmpty, reason: 'a room its server does not list');
    await epoch(1, own, room: 'vc');
    expect(plugin.keys, [own], reason: 'the node named this room as its own');
  });

  test('a key that comes before there is anything to key is set after it',
      () async {
    api.restrict('vc');
    open(elsewhere);
    final gate = plugin.hold('frameCryptorFactoryCreateKeyProvider');
    final joining = vc.onLocalJoined('srv', 'vc');
    await settle();
    await epoch(1, own, room: 'vc');
    expect(plugin.keys, isEmpty, reason: 'control');
    gate.complete();
    await joining;
    expect(plugin.keys, [own]);
  });

  test('a share that began without a key is sealed once the room opens',
      () async {
    api.restrict('vc');
    open(elsewhere);
    await epoch(5, server);
    await join();
    final share = _SharePc(), leg = _ShareLeg(share);
    vc.debugAdoptShare(originPeer: 'me', outgoingShares: {'viewer': leg});
    expect(share.sealings, 0);
    api.open('vc');
    event(const network_api.NetworkEvent.serverUpdated(serverId: 'srv'));
    await settle();
    expect(plugin.keys, [server]);
    expect(share.sealings, 1);
    event(const network_api.NetworkEvent.serverUpdated(serverId: 'srv'));
    await settle();
    expect(share.sealings, 1, reason: 'no new key, nothing to seal');
  });

  test('a meeting has one group and no channel list', () async {
    open(elsewhere);
    await epoch(1, server, sid: 'conf:abc');
    await join('conf:abc', 'main');
    expect(plugin.keys, [server]);
    await epoch(2, server2, sid: 'conf:abc');
    expect(plugin.keys, [server, server2]);
  });

  test('a room restricted while we sit in it moves to its own key', () async {
    api.open('vc');
    open(elsewhere);
    await epoch(5, server);
    await join();
    api.restrict('vc');
    event(const network_api.NetworkEvent.serverUpdated(serverId: 'srv'));
    await settle();
    expect(plugin.keys, [server]);
    expect(api.heals, isNotEmpty, reason: 'it asks the node for the key');
    await epoch(6, server2);
    expect(plugin.keys, [server]);
    await epoch(1, own, room: 'vc');
    expect(plugin.keys, [server, own]);
  });

  test('a restriction that comes with a catch-up counts as well', () async {
    api.open('vc');
    open(elsewhere);
    await epoch(5, server);
    await epoch(1, own, room: 'vc');
    await join();
    expect(plugin.keys, [server]);
    api.restrict('vc');
    await epoch(1, own, room: 'vc');
    expect(plugin.keys, [server, own]);
    api.open('vc');
    event(const network_api.NetworkEvent.syncCompleted(
        serverId: 'srv', opsApplied: 1));
    await settle();
    expect(plugin.keys, [server, own, server]);
  });

  test('a room we may no longer see is left with another server on screen',
      () async {
    api.restrict('vc');
    open(elsewhere);
    await join();
    event(const network_api.NetworkEvent.serverUpdated(serverId: 'srv'));
    await settle(300);
    expect(api.leaves, isEmpty, reason: 'control');
    api.restrict('vc', visible: false);
    event(const network_api.NetworkEvent.serverUpdated(serverId: 'srv'));
    await settle(300);
    expect(api.leaves.toSet(), {'srv/vc'});
  });

  test('a room opened while we sit in it moves to the server key', () async {
    api.restrict('vc');
    open(elsewhere);
    await epoch(5, server);
    await epoch(1, own, room: 'vc');
    await join();
    expect(plugin.keys, [own]);
    api.open('vc');
    event(const network_api.NetworkEvent.serverUpdated(serverId: 'srv'));
    await settle();
    expect(plugin.keys, [own, server]);

    // Restricted again: the key of its first life is not its key now.
    api.restrict('vc');
    event(const network_api.NetworkEvent.serverUpdated(serverId: 'srv'));
    await settle();
    expect(plugin.keys, [own, server]);
    await epoch(1, own2, room: 'vc');
    expect(plugin.keys, [own, server, own2]);
  });

  test('a room off screen marked NSFW keeps us, and lost access ends it',
      () async {
    api.open('vc');
    open(elsewhere);
    await epoch(5, server);
    await join();
    api.markNsfw('vc');
    event(const network_api.NetworkEvent.serverUpdated(serverId: 'srv'));
    await settle(1500);
    expect(c.read(voiceChannelProvider).currentChannelId, 'vc');
    expect(api.leaves, isEmpty);
    api.restrict('vc', visible: false);
    event(const network_api.NetworkEvent.serverUpdated(serverId: 'srv'));
    await settle(300);
    expect(api.leaves, ['srv/vc']);
  });

  test('a server update that changes nothing re-keys nothing', () async {
    api.restrict('vc');
    open(elsewhere);
    await epoch(1, own, room: 'vc');
    await join();
    event(const network_api.NetworkEvent.serverUpdated(serverId: 'srv'));
    event(const network_api.NetworkEvent.serverUpdated(serverId: 'elsewhere'));
    await settle();
    expect(plugin.keys, [own]);
    expect(api.heals, isEmpty);
  });

  group('a leg landing while a key is set', () {
    setUp(() {
      api.open('vc');
      open(elsewhere);
    });

    test('stops no dial of the join', () async {
      await epoch(5, server);
      vc.onPeerJoined('srv', 'vc', 'z');
      final mic = plugin.hold('getUserMedia');
      final joining = vc.onLocalJoined('srv', 'vc');
      await settle();
      final offers = [offerFrom('b'), offerFrom('c')];
      await settle();
      final keying = plugin.hold('getTransceivers');
      mic.complete();
      await settle();
      expect(plugin.held, contains('getTransceivers'), reason: 'control');
      offers.add(offerFrom('d'));
      await settle();
      keying.complete();
      await joining;
      await Future.wait(offers);
      expect(api.signals, contains('z sdp_offer'));
    });

    test('loses no newer key', () async {
      await epoch(5, server);
      await join();
      await offerFrom('b');
      await offerFrom('c');
      final keying = plugin.hold('getTransceivers');
      await epoch(6, server2);
      expect(plugin.held, contains('getTransceivers'), reason: 'control');
      final offer = offerFrom('d');
      await settle();
      await epoch(7, 9);
      keying.complete();
      await offer;
      await settle();
      expect(plugin.keys, [server, server2, 9]);
    });
  });

  group('a key that will not go on', () {
    /// Runs [arrives], whose key the plugin refuses, with [meanwhile] before
    /// the refusal.
    Future<void> refused(Future<void> Function() arrives,
        [Future<void> Function()? meanwhile]) async {
      final gate = plugin.hold('keyProviderSetSharedKey');
      final done = arrives();
      await settle();
      expect(plugin.held, contains('keyProviderSetSharedKey'));
      await meanwhile?.call();
      gate.completeError(PlatformException(code: 'gone'));
      await done;
      await settle();
    }

    test('stops no dial of the join', () async {
      api.open('vc');
      open(elsewhere);
      await epoch(5, server);
      vc.onPeerJoined('srv', 'vc', 'z');
      await refused(join);
      expect(api.signals, contains('z sdp_offer'));
    });

    test('holds back no newer one', () async {
      api.open('vc');
      open(elsewhere);
      await join();
      await refused(() => epoch(5, server), () => epoch(6, server2));
      expect(plugin.keys, [server2]);
    });

    test('is asked for again, though an older one is on', () async {
      api.restrict('vc');
      open(elsewhere);
      await join();
      await epoch(1, own, room: 'vc');
      vc.debugSframeKeylessTick(); // keyed: the watch after a join ends
      api.heals.clear();
      await refused(() => epoch(2, own2, room: 'vc'));
      await settle(5300);
      expect(api.heals, isNotEmpty);
      await epoch(2, own2, room: 'vc');
      expect(plugin.keys, [own, own2]);
    });

    test('leaves nothing to count as on', () async {
      api.open('vc');
      open(elsewhere);
      await epoch(5, server);
      await join();
      api.restrict('vc');
      await refused(() => epoch(1, own, room: 'vc'));
      api.open('vc');
      event(const network_api.NetworkEvent.serverUpdated(serverId: 'srv'));
      await settle();
      expect(plugin.keys, [server, server]);
    });
  });

  test('an answer from before the restriction never wins', () async {
    api.open('vc');
    open(elsewhere);
    await join();
    final slow = api.gate = Completer<void>();
    final asked = epoch(5, server);
    await settle();
    api.restrict('vc');
    await epoch(1, own, room: 'vc');
    slow.complete();
    await asked;
    await settle();
    expect(plugin.keys.last, own);
  });

  test('an answer for a room we left keys nothing', () async {
    api.open('vc');
    api.restrict('vc2');
    open(elsewhere);
    await join();
    final slow = api.gate = Completer<void>();
    final asked = epoch(5, server);
    await settle();
    await vc.leaveChannel();
    vc.onLocalLeft();
    await settle();
    await join('srv', 'vc2');
    slow.complete();
    await asked;
    await settle();
    expect(plugin.keys, isEmpty);
  });

  test('a lookup that never answers holds no later room', () async {
    api.open('vc');
    api.open('vc2');
    open(elsewhere);
    await join();
    api.gate = Completer<void>();
    unawaited(epoch(5, server));
    await settle();
    await vc.leaveChannel();
    vc.onLocalLeft();
    await settle();
    await join('srv', 'vc2');
    expect(plugin.keys, [server]);
  });

  test('an answer for our last seat takes no key from the next', () async {
    api.open('vc');
    open(elsewhere);
    await join();
    final slow = api.gate = Completer<void>();
    final asked = epoch(5, server);
    await settle();
    await vc.leaveChannel();
    vc.onLocalLeft();
    api.restrict('vc');
    await epoch(1, own, room: 'vc');
    await join();
    expect(plugin.keys, [own]);
    slow.complete();
    await asked;
    await vc.debugSframeHealReapply('peer');
    expect(plugin.keys, [own, own]);
  });

  test('a room without its key keeps asking for it', () async {
    api.open('vc');
    open(elsewhere);
    await epoch(5, server);
    await join();
    vc.debugSframeKeylessTick();
    expect(api.heals, isEmpty, reason: 'keyed, so the watchdog stops');
    api.restrict('vc');
    event(const network_api.NetworkEvent.serverUpdated(serverId: 'srv'));
    await settle();
    api.heals.clear();
    await settle(5500);
    expect(api.heals, ['srv/vc'],
        reason: 'the server key it still runs on does not count');
    await epoch(1, own, room: 'vc');
    api.heals.clear();
    vc.debugSframeKeylessTick();
    expect(api.heals, isEmpty);
  });

  test('a room still on another key asks for its own for as long as it takes',
      () async {
    api.open('vc');
    open(elsewhere);
    await epoch(5, server);
    await join();
    api.restrict('vc');
    event(const network_api.NetworkEvent.serverUpdated(serverId: 'srv'));
    await settle();
    int asksIn(int ticks) {
      api.heals.clear();
      for (var i = 0; i < ticks; i++) {
        vc.debugSframeKeylessTick();
      }
      return api.heals.length;
    }

    expect(asksIn(24), 24);
    expect(asksIn(60), 10, reason: 'every voice has a decryptor: none asks');
    await epoch(1, own, room: 'vc');
    expect(asksIn(60), 0);
  });

  test('a room with no key at all leaves the asking to its silent voices',
      () async {
    api.restrict('vc');
    open(elsewhere);
    await join();
    for (var i = 0; i < 25; i++) {
      vc.debugSframeKeylessTick();
    }
    api.heals.clear();
    vc.service!.onVoiceKeyless!();
    vc.service!.onVoiceKeyless!();
    expect(api.heals, ['srv/vc']);
    await epoch(1, own, room: 'vc');
    expect(plugin.keys, [own]);
  });
}

class _ShareLeg extends ScreenShareService {
  _ShareLeg(this._pc) : super(localPeerId: 'me', iceServers: const {});
  final RTCPeerConnection _pc;

  @override
  RTCPeerConnection? get pc => _pc;

  @override
  Future<void> close() async {}
}

class _SharePc extends Fake implements RTCPeerConnection {
  int sealings = 0;

  @override
  Future<List<RTCRtpSender>> getSenders() async {
    sealings++;
    return const [];
  }
}

class _OnScreen extends ChannelListNotifier {
  _OnScreen(this.initial);
  final Map<String, ChannelInfo> initial;
  @override
  Map<String, ChannelInfo> build() => initial;
}

class _Api implements RustLibApi {
  final channels = <String, crdt_api.ChannelFfi>{};
  final heals = <String>[];
  final signals = <String>[];
  final leaves = <String>[];
  bool fail = false;

  /// Holds the next lookup, which answers with what was true when asked.
  Completer<void>? gate;

  void reset() {
    channels.clear();
    heals.clear();
    signals.clear();
    leaves.clear();
    fail = false;
    gate = null;
  }

  void restrict(String id, {bool visible = true}) =>
      channels[id] = _room(id, 'moderator', visible: visible);
  void open(String id) => channels[id] = _room(id, 'everyone');

  /// Marked NSFW and hidden on this device, whose person still has access.
  void markNsfw(String id) =>
      channels[id] = _room(id, 'everyone', visible: false, nsfw: true);

  crdt_api.ChannelFfi _room(String id, String visibility,
          {bool visible = true, bool nsfw = false}) =>
      crdt_api.ChannelFfi(
        channelId: id,
        name: id,
        channelType: 'voice',
        visibility: visibility,
        posting: 'everyone',
        slowMode: 0,
        mediaOnly: false,
        visibilityLabels: const [],
        postingLabels: const [],
        meCanSee: visible,
        meCanPost: true,
        chatOpen: true,
        voiceChat: 'server',
        nsfw: nsfw,
        nsfwHidden: nsfw,
      );

  @override
  Future<List<crdt_api.ChannelFfi>> crateApiCrdtGetServerChannels(
      {required String serverId}) async {
    if (fail) throw 'Message store is not open';
    final now = channels.values.toList();
    final held = gate;
    gate = null;
    await held?.future;
    return now;
  }

  @override
  Future<void> crateApiNetworkVoiceChannelSendSignal({
    required String serverId,
    required String channelId,
    required String peerId,
    required String signalType,
    required String payload,
  }) async =>
      signals.add('$peerId $signalType');

  @override
  Future<String?> crateApiNetworkGetLocalDevicePeerId() async => 'me';

  @override
  Future<void> crateApiNetworkVoiceChannelLeave(
          {required String serverId, required String channelId}) async =>
      leaves.add('$serverId/$channelId');

  @override
  Future<void> crateApiNetworkVoiceSframeHeal({
    required String serverId,
    required String channelId,
    required String peerId,
    required bool escalate,
  }) async =>
      heals.add('$serverId/$channelId');

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<Null>.value()
          : super.noSuchMethod(invocation);
}
