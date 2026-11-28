// HOL-SEC-237: a WebRTC leg with anyone who is not a friend or one of our own
// devices is relay-only on OUR side, offer and answer alike, so the far side
// never learns our LAN or public address; friends stay direct unless "Always
// relay calls" is on, and "Direct connections with non-friends" opens the rest.
//
// Who is relayed is Rust's verdict (`peer_leg_relay_only`, decision table in
// node/ice_privacy.rs); here: every leg asks it, fails closed, and sends only
// what a relay-only leg may.
//
// What a wrong build would silently get wrong: a lane building its connection
// from the global config instead of the peer's, Dart deciding on its own
// (a blocked friend or a bare master id going direct), the answer side
// forgetting the policy (a stranger's offer then pulls our candidates), a
// gathered host candidate trickled out anyway, a LAN address sent to the
// relay's forwarder, or a third-party STUN server back in the list.
import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/ice_config_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/no_turn_provider.dart';
import 'package:hollow/src/core/providers/relay_domain_provider.dart';
import 'package:hollow/src/core/providers/relay_status_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/ice_privacy.dart';
import 'package:hollow/src/core/services/local_meter_loopback.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/core/services/webrtc_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_mic.dart';

const _host =
    'candidate:1 1 udp 2122260223 192.168.77.20 50000 typ host generation 0';
const _srflx =
    'candidate:2 1 udp 1686052607 203.0.113.77 50001 typ srflx '
    'raddr 192.168.77.20 rport 50000';
const _mdns = 'candidate:4 1 udp 2122260223 4b1e-ab.local 50002 typ host';
const _relay =
    'candidate:3 1 udp 41885439 198.51.100.9 60000 typ relay '
    'raddr 203.0.113.77 rport 50001';
const _relayClean =
    'candidate:3 1 udp 41885439 198.51.100.9 60000 typ relay '
    'raddr 0.0.0.0 rport 0';

const _me = '12D3KooWMeMasterAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA';
const _myPhone = '12D3KooWMyPhoneAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA';
const _friend = '12D3KooWFriendBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB';
const _friendLaptop = '12D3KooWFriendLaptopBBBBBBBBBBBBBBBBBBBBBBBBBBBB';
const _stranger = '12D3KooWStrangerCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC';

String _sdp() => [
  'v=0',
  'o=- 1 2 IN IP4 127.0.0.1',
  's=-',
  't=0 0',
  'm=audio 50001 UDP/TLS/RTP/SAVPF 111',
  'c=IN IP4 203.0.113.77',
  'a=rtcp:50001 IN IP4 203.0.113.77',
  'a=ice-ufrag:self',
  'a=ice-pwd:0123456789abcdef01234567',
  'a=mid:0',
  'a=rtpmap:111 opus/48000/2',
  'a=$_host',
  'a=$_srflx',
  'a=$_mdns',
  'a=$_relay',
  'm=video 9 UDP/TLS/RTP/SAVPF 96',
  'c=IN IP6 2001:db8::77',
  'a=rtcp:9 IN IP6 2001:db8::77',
  'a=mid:1',
  '',
].join('\r\n');

/// Our LAN, public or v6 address, or an mDNS name, in what left.
bool _leaks(String s) =>
    s.contains('192.168.77.20') ||
    s.contains('203.0.113.77') ||
    s.contains('2001:db8::77') ||
    s.contains('.local');

const _relayConfig = {
  'iceServers': [
    {'urls': 'turn:relay.test:3478', 'username': 'u', 'credential': 'p'},
  ],
  'iceTransportPolicy': 'relay',
};
const _directConfig = {
  'iceServers': [
    {'urls': 'stun:relay.test:3478'},
    {'urls': 'turn:relay.test:3478', 'username': 'u', 'credential': 'p'},
  ],
};

Map<String, dynamic> _configFor(String peer) =>
    peer == _friend ? _directConfig : _relayConfig;

/// Every signal the Dart lanes handed to Rust.
class _Api implements RustLibApi {
  final sent = <({String lane, String peer, String type, String payload})>[];

  /// The peers Rust's verdict keeps relay-only, and the master it was asked as.
  final relayed = <String>{};
  final askedAs = <String>[];
  bool verdictThrows = false;

  /// The devices Rust's trust read counts as a friend's or ours, and the
  /// master it was asked as.
  final trusted = <String>{};
  final trustAskedAs = <String>[];

  void clear() {
    sent.clear();
    relayed.clear();
    askedAs.clear();
    verdictThrows = false;
    trusted.clear();
    trustAskedAs.clear();
    blockGate = null;
  }

  /// Holds a block or unblock in Rust until completed.
  Completer<void>? blockGate;

  @override
  Future<void> crateApiStorageBlockPeer({required String peerId}) =>
      blockGate?.future ?? Future<void>.value();

  @override
  Future<void> crateApiStorageUnblockPeer({required String peerId}) =>
      blockGate?.future ?? Future<void>.value();

  @override
  bool crateApiNetworkPeerLegTrusted({
    required String localMaster,
    required String peerId,
  }) {
    trustAskedAs.add(localMaster);
    if (verdictThrows) throw StateError('store not open');
    return trusted.contains(peerId);
  }

  @override
  bool crateApiNetworkPeerLegRelayOnly({
    required String localMaster,
    required String peerId,
  }) {
    askedAs.add(localMaster);
    if (verdictThrows) throw StateError('store not open');
    return relayed.contains(peerId);
  }

  List<String> payloads(String lane, String type) => [
    for (final s in sent)
      if (s.lane == lane && s.type == type) s.payload,
  ];

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  Future<void> crateApiNetworkWebrtcSendSignal({
    required String peerId,
    required String signalType,
    required String payload,
    required String connId,
  }) async =>
      sent.add((lane: 'dc', peer: peerId, type: signalType, payload: payload));

  @override
  Future<void> crateApiNetworkVoiceChannelSendSignal({
    required String serverId,
    required String channelId,
    required String peerId,
    required String signalType,
    required String payload,
  }) async =>
      sent.add((lane: 'vc', peer: peerId, type: signalType, payload: payload));

  @override
  Future<void> crateApiNetworkCallSendSignal({
    required String peerId,
    required String signalType,
    required String payload,
  }) async => sent.add((
    lane: 'call',
    peer: peerId,
    type: signalType,
    payload: payload,
  ));

  @override
  dynamic noSuchMethod(Invocation invocation) {
    final name = invocation.memberName.toString();
    return name.contains('crateApi')
        ? Future<void>.value()
        : super.noSuchMethod(invocation);
  }
}

// ---------------------------------------------------------------------------
// Data channels: a fake libwebrtc behind WebRtcService's seam.

class _Pc extends RTCPeerConnection {
  _Pc(this.config);
  final Map<String, dynamic> config;
  RTCDataChannel? channel;

  @override
  Future<RTCDataChannel> createDataChannel(
    String label,
    RTCDataChannelInit dataChannelDict,
  ) async => channel = _Dc();

  @override
  Future<RTCSessionDescription> createOffer([
    Map<String, dynamic>? constraints,
  ]) async => RTCSessionDescription(_sdp(), 'offer');

  @override
  Future<RTCSessionDescription> createAnswer([
    Map<String, dynamic>? constraints,
  ]) async => RTCSessionDescription(_sdp(), 'answer');

  @override
  Future<void> setLocalDescription(RTCSessionDescription description) async {}

  @override
  Future<void> setRemoteDescription(RTCSessionDescription description) async {}

  @override
  Future<void> addCandidate(RTCIceCandidate candidate) async {}

  @override
  RTCSignalingState? get signalingState =>
      RTCSignalingState.RTCSignalingStateStable;

  @override
  Future<void> close() async {}

  @override
  Future<void> dispose() async {}

  /// libwebrtc gathered all four kinds, whatever the policy asked for.
  void gatherEverything() {
    for (final c in [_host, _srflx, _mdns, _relay]) {
      onIceCandidate?.call(RTCIceCandidate(c, '0', 0));
    }
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Dc extends RTCDataChannel {
  @override
  RTCDataChannelState? get state =>
      RTCDataChannelState.RTCDataChannelConnecting;

  @override
  String? get label => 'fake';

  @override
  Future<void> send(RTCDataChannelMessage message) async {}

  @override
  Future<void> close() async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

// ---------------------------------------------------------------------------
// Voice channel and DM call legs: libwebrtc's method channel, faked.

Map<String, dynamic> _track(String id, String kind) => {
  'id': id,
  'label': id,
  'kind': kind,
  'enabled': true,
};

Map<String, dynamic> _params() => {
  'transactionId': '',
  'rtcp': {'cname': '', 'reducedSize': false},
  'headerExtensions': [],
  'encodings': [],
  'codecs': [],
};

class _Native {
  int _made = 0;
  final configs = <String, Map<dynamic, dynamic>>{};
  final sinks = <String, MockStreamHandlerEventSink>{};

  /// The leg [pc] trickles everything libwebrtc could gather.
  void gatherEverything(String pc) {
    for (final c in [_host, _srflx, _mdns, _relay]) {
      sinks[pc]!.success({
        'event': 'onCandidate',
        'candidate': {'candidate': c, 'sdpMid': '0', 'sdpMLineIndex': 0},
      });
    }
  }

  void install() {
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    for (var i = 0; i < 8; i++) {
      final id = 'pc$i';
      messenger.setMockStreamHandler(
        EventChannel('FlutterWebRTC/peerConnectionEvent$id'),
        MockStreamHandler.inline(onListen: (_, sink) => sinks[id] = sink),
      );
    }
    messenger.setMockMethodCallHandler(
      const MethodChannel('FlutterWebRTC.Method'),
      (call) async {
        final args = (call.arguments as Map?) ?? const {};
        switch (call.method) {
          case 'getUserMedia':
            return {
              'streamId': 'mic',
              'audioTracks': [_track('mic-track', 'audio')],
              'videoTracks': [],
            };
          case 'createPeerConnection':
            final id = 'pc${_made++}';
            configs[id] = args['configuration'] as Map;
            return {'peerConnectionId': id};
          case 'addTrack':
            return {
              'senderId': args['trackId'],
              'track': _track(args['trackId'] as String, 'audio'),
              'rtpParameters': _params(),
              'ownsTrack': false,
            };
          case 'createOffer':
            return {'sdp': _sdp(), 'type': 'offer'};
          case 'createAnswer':
            return {'sdp': _sdp(), 'type': 'answer'};
          case 'getTransceivers':
            return {'transceivers': []};
          case 'getCaptureLevel':
            return {'levelDb': -100.0};
          case 'frameCryptorFactoryCreateKeyProvider':
            return {'keyProviderId': 'kp'};
        }
        return null;
      },
    );
  }

  void uninstall() {
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(
      const MethodChannel('FlutterWebRTC.Method'),
      null,
    );
    for (var i = 0; i < 8; i++) {
      messenger.setMockStreamHandler(
        EventChannel('FlutterWebRTC/peerConnectionEventpc$i'),
        null,
      );
    }
  }
}

// ---------------------------------------------------------------------------
// Provider fakes for IceConfigNotifier.

class _Identity extends IdentityNotifier {
  @override
  IdentityState build() => const IdentityState(peerId: _me, isLoaded: true);
}

class _Relay extends RelayDomainNotifier {
  @override
  String build() => 'relay.test';
}

class _Flag extends AlwaysRelayCallsNotifier {
  _Flag(this.initial);
  final bool initial;
  @override
  bool build() => initial;
}

class _Direct extends DirectWithNonFriendsNotifier {
  _Direct(this.initial);
  final bool initial;
  @override
  bool build() => initial;
}

ProviderContainer _container({bool alwaysRelay = false, bool direct = false}) {
  final c = ProviderContainer(
    overrides: [
      identityProvider.overrideWith(_Identity.new),
      relayDomainProvider.overrideWith(_Relay.new),
      alwaysRelayCallsProvider.overrideWith(() => _Flag(alwaysRelay)),
      directWithNonFriendsProvider.overrideWith(() => _Direct(direct)),
    ],
  );
  c
      .read(iceConfigProvider.notifier)
      .setTurnCredentials(
        username: 'u',
        password: 'p',
        uris: ['turn:relay.test:3478'],
      );
  return c;
}

List<String> _urls(Map<String, dynamic> config) => [
  for (final s in (config['iceServers'] as List)) (s as Map)['urls'] as String,
];

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(api.clear);

  group('what may leave', () {
    test('a candidate is relay by its type token, never a substring', () {
      expect(isRelayCandidate(_relay), isTrue);
      expect(isRelayCandidate('a=$_relay'), isTrue);
      for (final c in [_host, _srflx, _mdns]) {
        expect(isRelayCandidate(c), isFalse, reason: c);
      }
      expect(
        isRelayCandidate('candidate:relay 1 udp 1 10.0.0.1 1 typ host'),
        isFalse,
      );
      expect(isRelayCandidate('candidate:1 1 udp 1 10.0.0.1 1 typ'), isFalse);
    });

    test('a relay-only leg trickles its relay candidate alone, cleaned', () {
      for (final c in [_host, _srflx, _mdns]) {
        expect(candidateForLeg(c, relayOnly: true), isNull, reason: c);
        expect(
          candidateForLeg(c, relayOnly: false),
          c,
          reason: 'a direct leg is untouched',
        );
      }
      expect(candidateForLeg(_relay, relayOnly: true), _relayClean);
      expect(candidateForLeg(_relay, relayOnly: false), _relay);
    });

    test('a scrubbed SDP names no address of ours and keeps the rest', () {
      final out = scrubSdpForRelayOnly(_sdp());
      expect(_leaks(out), isFalse, reason: out);
      expect('a=candidate:'.allMatches(out), hasLength(1));
      expect(out, contains('a=$_relayClean'));
      expect(out, contains('c=IN IP4 0.0.0.0'));
      expect(out, contains('c=IN IP6 ::'));
      expect(out, contains('a=rtcp:50001 IN IP4 0.0.0.0'));
      expect(out, contains('a=rtcp:9 IN IP6 ::'));
      expect(out, contains('a=rtpmap:111 opus/48000/2'));
      expect(out, contains('o=- 1 2 IN IP4 127.0.0.1'));
      expect(
        out.replaceAll('\r\n', ''),
        isNot(contains('\n')),
        reason: 'line endings kept',
      );
      expect(sdpForLeg(_sdp(), _directConfig), _sdp());
      expect(sdpForLeg(_sdp(), _relayConfig), out);
    });
  });

  group('IceConfigNotifier.forPeer', () {
    test("every leg follows Rust's verdict, asked as our own master", () {
      final c = _container();
      addTearDown(c.dispose);
      api.relayed.addAll([_stranger, _friendLaptop]);
      final n = c.read(iceConfigProvider.notifier);
      for (final p in [_friend, _me, _myPhone]) {
        final cfg = n.forPeer(p);
        expect(isRelayOnlyConfig(cfg), isFalse, reason: p);
        expect(_urls(cfg), contains('stun:relay.test:3478'), reason: p);
      }
      for (final p in [_stranger, _friendLaptop]) {
        final cfg = n.forPeer(p);
        expect(
          isRelayOnlyConfig(cfg),
          isTrue,
          reason: '$p: Rust relays it, so Dart may not build it direct',
        );
        expect(_urls(cfg), everyElement(startsWith('turn:')), reason: p);
      }
      expect(api.askedAs.toSet(), {_me});
    });

    test(
      'Dart never opens a leg Rust relays, whatever its own providers say',
      () {
        // The direct toggle on in Dart, a friend by Dart's idea of it: Rust's
        // verdict (a block, a bare master id, an unplaced device) still wins.
        final c = _container(direct: true);
        addTearDown(c.dispose);
        api.relayed.add(_friend);
        expect(
          isRelayOnlyConfig(
            c.read(iceConfigProvider.notifier).forPeer(_friend),
          ),
          isTrue,
        );
      },
    );

    test('an unreadable verdict fails closed', () {
      final c = _container();
      addTearDown(c.dispose);
      api.verdictThrows = true;
      expect(
        isRelayOnlyConfig(c.read(iceConfigProvider.notifier).forPeer(_friend)),
        isTrue,
      );
    });

    test('Always relay as Dart holds it only makes a leg stricter', () {
      final c = _container(alwaysRelay: true, direct: true);
      addTearDown(c.dispose);
      final n = c.read(iceConfigProvider.notifier);
      for (final p in [_friend, _myPhone, _stranger]) {
        expect(isRelayOnlyConfig(n.forPeer(p)), isTrue, reason: p);
      }
    });

    test("STUN is only the relay's own", () {
      final c = _container();
      addTearDown(c.dispose);
      final cfg = c.read(iceConfigProvider.notifier).forPeer(_friend);
      expect(_urls(cfg).where((u) => u.startsWith('stun:')), [
        'stun:relay.test:3478',
      ]);
      expect(_urls(c.read(shareIceConfigProvider)), ['stun:relay.test:3478']);
    });
  });

  group('a relay with no TURN server (item 16)', () {
    ProviderContainer bare({RelayStatus? status, bool direct = false}) {
      final c = ProviderContainer(
        overrides: [
          identityProvider.overrideWith(_Identity.new),
          relayDomainProvider.overrideWith(_Relay.new),
          alwaysRelayCallsProvider.overrideWith(() => _Flag(false)),
          directWithNonFriendsProvider.overrideWith(() => _Direct(direct)),
        ],
      );
      if (status != null) c.read(relayStatusProvider.notifier).set(status);
      return c;
    }

    void land(ProviderContainer c) => c
        .read(iceConfigProvider.notifier)
        .setTurnCredentials(
          username: 'u',
          password: 'p',
          uris: ['turn:relay.test:3478'],
        );

    test('only a relay that said so lacks TURN; unknown is not "no"', () {
      for (final (status, lacks) in [
        (null, false),
        (const RelayStatus(), false),
        (const RelayStatus(turn: true), false),
        (const RelayStatus(turn: false), true),
      ]) {
        final c = bare(status: status);
        addTearDown(c.dispose);
        expect(c.read(iceConfigProvider.notifier).relayLacksTurn, lacks,
            reason: '$status turn=${status?.turn}');
        expect(c.read(relayLacksTurnProvider), lacks);
      }
    });

    test('credentials outrank the status, and the read follows them',
        () async {
      final c = bare(status: const RelayStatus(turn: false));
      addTearDown(c.dispose);
      final seen = <bool>[];
      c.listen<bool>(relayLacksTurnProvider, (_, next) => seen.add(next),
          fireImmediately: true);
      land(c);
      await Future<void>.delayed(Duration.zero);
      expect(seen, [true, false], reason: 'listeners hear the flip');
      expect(c.read(iceConfigProvider.notifier).relayLacksTurn, isFalse);
    });

    test('a status arriving after start reaches the read', () {
      final c = bare();
      addTearDown(c.dispose);
      expect(c.read(relayLacksTurnProvider), isFalse);
      c.read(relayStatusProvider.notifier).set(const RelayStatus(turn: false));
      expect(c.read(relayLacksTurnProvider), isTrue);
    });

    test('the line asks Rust who is trusted, never the leg policy', () {
      // Our direct toggle is on, so our verdict lets the stranger go direct;
      // their own toggle can still keep the leg relayed, and nothing relays it.
      api.trusted.addAll({_friendLaptop, _myPhone});
      final c = bare(status: const RelayStatus(turn: false), direct: true);
      addTearDown(c.dispose);
      expect(
        c.read(noTurnLineProvider(noTurnPeersKey([_friendLaptop, _stranger]))),
        NoTurnLine.nonFriendsTheyAllow,
      );
      expect(
        c.read(noTurnLineProvider(noTurnPeersKey([_friendLaptop, _myPhone]))),
        isNull,
      );
      expect(api.trustAskedAs, isNotEmpty);
      expect(api.trustAskedAs, everyElement(_me), reason: 'asked as us');
      expect(api.askedAs, isEmpty, reason: 'the toggled verdict is not read');

      api.verdictThrows = true;
      expect(
        c.read(noTurnLineProvider(noTurnPeersKey([_myPhone, 'dev-new']))),
        NoTurnLine.nonFriendsTheyAllow,
        reason: 'a failed read is not trusted',
      );

      final turn = bare(status: const RelayStatus(turn: false));
      addTearDown(turn.dispose);
      land(turn);
      expect(turn.read(noTurnLineProvider(noTurnPeersKey([_stranger]))),
          isNull, reason: 'credentials came: the leg has a relay');
    });

    test('one set of people is one key, in any order', () {
      expect(noTurnPeersKey([_stranger, _friend]),
          noTurnPeersKey([_friend, _stranger]));
      expect(noTurnPeersKey(const []), isEmpty);
    });

    test('a block counts as landed only once Rust holds it', () async {
      final c = ProviderContainer();
      addTearDown(c.dispose);
      api.blockGate = Completer<void>();
      final pending = c.read(blockedUsersProvider.notifier).block(_friend);
      await Future<void>.delayed(Duration.zero);
      expect(c.read(blockedUsersProvider), contains(_friend),
          reason: 'the list moves first');
      expect(c.read(blockListLandedProvider), 0,
          reason: 'a trust read now would still see the friend');
      api.blockGate!.complete();
      await pending;
      expect(c.read(blockListLandedProvider), 1);
      await c.read(blockedUsersProvider.notifier).unblock(_friend);
      expect(c.read(blockListLandedProvider), 2);
    });

    test('reading it keeps the credentials and the Always relay listener',
        () async {
      final c = bare(status: const RelayStatus(turn: true));
      addTearDown(c.dispose);
      land(c);
      expect(c.read(relayLacksTurnProvider), isFalse);
      await c.read(alwaysRelayCallsProvider.notifier).setEnabled(true);
      final n = c.read(iceConfigProvider.notifier);
      expect(n.hasTurnCredentials, isTrue,
          reason: 'a rebuilt notifier would have dropped them');
      expect(c.read(iceConfigProvider)['iceTransportPolicy'], 'relay');
    });
  });

  group("a leg to the relay's forwarder", () {
    test('names no LAN address and keeps the public ones', () {
      final sdp = [
        'v=0',
        'm=video 50000 UDP/TLS/RTP/SAVPF 96',
        'c=IN IP4 192.168.77.20',
        'a=rtcp:50000 IN IP4 192.168.77.20',
        'a=$_host',
        'a=candidate:5 1 udp 2122260223 100.70.1.2 50003 typ host',
        'a=candidate:6 1 udp 2122260223 fd00::5 50004 typ host',
        'a=candidate:7 1 udp 2122260223 fe80::5 50005 typ host',
        'a=$_mdns',
        'a=candidate:8 1 udp 2122194687 2001:db8::9 50006 typ host',
        'a=$_srflx',
        'a=mid:0',
        '',
      ].join('\r\n');
      final out = stripPrivateHosts(sdp);
      for (final leak in [
        '192.168.77.20',
        '100.70.1.2',
        'fd00::5',
        'fe80::5',
        '.local',
      ]) {
        expect(out, isNot(contains(leak)), reason: leak);
      }
      expect(out, contains('2001:db8::9 50006 typ host'));
      expect(
        out,
        contains('203.0.113.77 50001 typ srflx raddr 0.0.0.0 rport 0'),
      );
      expect(out, contains('c=IN IP4 0.0.0.0'));
      expect(out, contains('a=rtcp:50000 IN IP4 0.0.0.0'));
      expect(out, contains('a=mid:0'));
      const publicC = 'c=IN IP4 203.0.113.7\r\na=rtcp:9 IN IP4 203.0.113.7';
      expect(stripPrivateHosts(publicC), publicC);
    });

    test("only the relay's forwarder gets the stripped SDP", () {
      final sdp = 'v=0\r\na=$_host\r\n';
      expect(
        sdpForForwarder(sdp, forwarder: 'fwd-vps', infraForwarder: 'fwd-vps'),
        isNot(contains('192.168.77.20')),
      );
      expect(
        sdpForForwarder(sdp, forwarder: _friend, infraForwarder: 'fwd-vps'),
        sdp,
        reason: "a friend's engine may be on our LAN",
      );
      expect(
        sdpForForwarder(sdp, forwarder: 'fwd-vps', infraForwarder: ''),
        sdp,
      );
    });

    test('only public unicast addresses count as public', () {
      for (final a in [
        '203.0.113.7',
        '8.8.8.8',
        '2001:db8::7',
        '[2606:4700::1]',
        '::ffff:8.8.8.8',
        '100.63.255.255',
        '100.128.0.0',
      ]) {
        expect(isPublicAddress(a), isTrue, reason: a);
      }
      for (final a in [
        '10.1.2.3',
        '172.16.0.1',
        '172.31.255.255',
        '192.168.1.20',
        '100.64.0.1',
        '100.127.255.254',
        '169.254.1.1',
        '127.0.0.1',
        '0.0.0.0',
        '224.0.0.1',
        'fd12:3456::1',
        'fc00::1',
        'fe80::1',
        '::1',
        '::',
        'ff02::1',
        '4b1e-ab.local',
        '::ffff:192.168.1.2',
        'garbage',
      ]) {
        expect(isPublicAddress(a), isFalse, reason: a);
      }
    });
  });

  group('data channels', () {
    late List<_Pc> pcs;
    late WebRtcService svc;

    setUp(() {
      pcs = [];
      svc = WebRtcService(
        localPeerId: 'a',
        iceServers: _directConfig,
        newPeerConnection: (config) async {
          final pc = _Pc(config);
          pcs.add(pc);
          return pc;
        },
      )..iceConfigFor = _configFor;
    });
    tearDown(() => svc.dispose());

    Future<void> settle() async {
      for (var i = 0; i < 20; i++) {
        await Future<void>.delayed(Duration.zero);
      }
    }

    test('our dial to a stranger is relay-only and leaks nothing', () async {
      await svc.connectToPeer(_stranger);
      pcs.single.gatherEverything();
      await settle();
      expect(isRelayOnlyConfig(pcs.single.config), isTrue);
      final offer = api.payloads('dc', 'offer').single;
      expect(_leaks(offer), isFalse, reason: offer);
      expect(api.payloads('dc', 'ice').map((p) => jsonDecode(p)['candidate']), [
        _relayClean,
      ]);
    });

    test(
      "a stranger's offer is answered relay-only and leaks nothing",
      () async {
        await svc.handleSignal(_stranger, 'offer', _sdp(), 'theirs');
        pcs.single.gatherEverything();
        await settle();
        expect(
          isRelayOnlyConfig(pcs.single.config),
          isTrue,
          reason: 'the answer side must apply the policy too',
        );
        final answer = api.payloads('dc', 'answer').single;
        expect(_leaks(answer), isFalse, reason: answer);
        expect(
          api.payloads('dc', 'ice').map((p) => jsonDecode(p)['candidate']),
          [_relayClean],
        );
      },
    );

    test('a friend leg is unchanged both ways', () async {
      await svc.handleSignal(_friend, 'offer', _sdp(), 'theirs');
      pcs.single.gatherEverything();
      await settle();
      expect(pcs.single.config, _directConfig);
      expect(api.payloads('dc', 'answer').single, _sdp());
      expect(api.payloads('dc', 'ice').map((p) => jsonDecode(p)['candidate']), [
        _host,
        _srflx,
        _mdns,
        _relay,
      ]);
    });
  });

  group('voice channel legs', () {
    late _Native native;
    late VoiceChannelService svc;

    setUp(() async {
      native = _Native()..install();
      debugOverlayMic = overlayMicOn(FakeMic([]));
      svc = VoiceChannelService(
        localPeerId: 'zzz-highest',
        iceServers: _directConfig,
        aloneMeter: AloneMeterKeeper<MediaStream, Object>(
          start: (_) async => Object(),
          stop: (_) async {},
        ),
      )..iceConfigFor = _configFor;
      await svc.startAudio('srv', 'vc');
      svc.frameCryptor = FrameCryptorService(
        factory: FakeFrameCryptorFactory(),
      );
      await svc.frameCryptor!.init(sharedKey: true);
      await svc.setSframeKey(1, Uint8List(32));
    });

    tearDown(() async {
      await svc.closeAll();
      native.uninstall();
    });

    Future<String> answer(String peer) async {
      await svc.handleSignal(
        peer,
        'sdp_offer',
        jsonEncode({'sdp': _sdp()}),
        'srv',
        'vc',
      );
      final pc = native.configs.keys.last;
      native.gatherEverything(pc);
      await pumpEventQueue();
      return pc;
    }

    List<String> ice(String peer) => [
      for (final s in api.sent)
        if (s.lane == 'vc' && s.type == 'ice' && s.peer == peer)
          jsonDecode(s.payload)['candidate'] as String,
    ];

    test("a stranger's leg in the room answers relay-only", () async {
      final pc = await answer(_stranger);
      expect(native.configs[pc]!['iceTransportPolicy'], 'relay');
      final sdp =
          jsonDecode(api.payloads('vc', 'sdp_answer').single)['sdp'] as String;
      expect(_leaks(sdp), isFalse, reason: sdp);
      expect(ice(_stranger), [_relayClean]);
    });

    test("a friend's leg in the same room stays direct", () async {
      final pc = await answer(_friend);
      expect(native.configs[pc]!['iceTransportPolicy'], isNull);
      final sdp =
          jsonDecode(api.payloads('vc', 'sdp_answer').single)['sdp'] as String;
      expect(sdp, contains('192.168.77.20'));
      expect(ice(_friend), [_host, _srflx, _mdns, _relay]);
    });
  });

  group('a DM call leg', () {
    late _Native native;

    setUp(() {
      native = _Native()..install();
      debugOverlayMic = overlayMicOn(FakeMic([]));
    });
    tearDown(() => native.uninstall());

    test('built relay-only, offers and trickles only the relay', () async {
      final svc = VoiceService(localPeerId: 'me', iceServers: _directConfig)
        ..iceConfigFor = _configFor;
      final offer = await svc.createOffer(_stranger, 'call-1');
      final pc = native.configs.keys.single;
      native.gatherEverything(pc);
      await pumpEventQueue();
      expect(native.configs[pc]!['iceTransportPolicy'], 'relay');
      expect(_leaks(offer), isFalse, reason: offer);
      expect(
        api.payloads('call', 'ice').map((p) => jsonDecode(p)['candidate']),
        [_relayClean],
      );
      await svc.endCall();
    });

    test('with a friend, untouched', () async {
      final svc = VoiceService(localPeerId: 'me', iceServers: _directConfig)
        ..iceConfigFor = _configFor;
      final offer = await svc.createOffer(_friend, 'call-2');
      native.gatherEverything(native.configs.keys.single);
      await pumpEventQueue();
      expect(offer, contains('192.168.77.20'));
      expect(api.payloads('call', 'ice'), hasLength(4));
      await svc.endCall();
    });
  });

  group('a screen-share leg', () {
    late _Native native;

    setUp(() => native = _Native()..install());
    tearDown(() => native.uninstall());

    Future<(String, List<String>)> watch(Map<String, dynamic> config) async {
      final sent = <String>[];
      final leg = ScreenShareService(localPeerId: 'me', iceServers: config)
        ..onIceCandidate = (c) => sent.add(c.candidate!);
      final answer = await leg.handleOffer(_sdp());
      native.gatherEverything(native.configs.keys.single);
      await pumpEventQueue();
      await leg.close();
      return (answer, sent);
    }

    test('built relay-only, answers and trickles only the relay', () async {
      final (answer, sent) = await watch(_relayConfig);
      expect(_leaks(answer), isFalse, reason: answer);
      expect(sent, [_relayClean]);
    });

    test('built direct, untouched', () async {
      final (answer, sent) = await watch(_directConfig);
      expect(answer, _sdp());
      expect(sent, [_host, _srflx, _mdns, _relay]);
    });
  });

  group('wiring', () {
    String src(String path) =>
        File(path).readAsStringSync().replaceAll('\r\n', '\n');

    test('no third-party STUN server anywhere in the app', () {
      final hits = <String>[];
      for (final f in Directory('lib').listSync(recursive: true)) {
        if (f is! File || !f.path.endsWith('.dart')) continue;
        final s = f.readAsStringSync();
        if (s.contains('stun.l.google') ||
            s.contains('stun.cloudflare') ||
            s.contains(':19302')) {
          hits.add(f.path);
        }
      }
      expect(hits, isEmpty);
    });

    test('every lane builds its legs from the per-peer config', () {
      final webrtc = src('lib/src/core/providers/webrtc_provider.dart');
      expect(webrtc, contains('..iceConfigFor =\n'));
      final call = src('lib/src/core/providers/call_provider.dart');
      expect(call, contains('..iceConfigFor =\n'));
      expect(RegExp(r'ScreenShareService\(').allMatches(call), hasLength(2));
      expect(
        RegExp(
          r"iceConfigProvider\.notifier\)\.forPeer\(peerId\)",
        ).allMatches(call),
        hasLength(3),
        reason: 'both DM screen-share legs and the call service',
      );
      final vc = src('lib/src/core/providers/voice_channel_provider.dart');
      expect(vc, contains('..iceConfigFor =\n'));
      expect(vc, contains('forPeer(delivererPeer)'));
      expect(
        vc,
        contains(
          "final iceConfig = ref.read(iceConfigProvider.notifier).forPeer(peerId);",
        ),
      );
      // The only global reads left are the service fallbacks and the listener.
      expect(
        RegExp(r'ref\.read\(iceConfigProvider\)[^.]').allMatches(vc).length,
        1,
      );
    });

    test('peer forwarders follow the same policy', () {
      final vc = src('lib/src/core/providers/voice_channel_provider.dart');
      final watch = vc.indexOf(
        "'relay_private': ref.read(alwaysRelayCallsProvider),",
      );
      expect(
        watch,
        greaterThan(0),
        reason: 'relay_private is Always relay alone: friends forward',
      );
      expect(
        vc.substring(watch, watch + 300),
        contains("'relay_with': _relayWithHint(sharerPeer),"),
      );
      expect(
        vc,
        contains(
          'final canFwd = _canForwardShares() &&\n'
          '        !ref.read(iceConfigProvider.notifier).relayOnlyWith(sharerPeer);',
        ),
      );
      expect(
        '_peerForwarderAllowed('.allMatches(vc).length,
        8,
        reason:
            'the pick (branches and promotion), the spread (branches '
            'and promotion), the rebalance and its migration, the branch '
            'gate and the definition',
      );
      final assign = vc.indexOf('Privacy hard gate: a PEER forwarder leg');
      expect(
        vc.substring(assign, assign + 900),
        contains('relayOnlyWith(forwarder)'),
      );
      expect(
        "_sdpForForwarder(".allMatches(vc).length,
        3,
        reason: 'the ingest offer, the egress answer and the definition',
      );
    });
  });
}
