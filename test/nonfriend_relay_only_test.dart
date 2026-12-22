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
import 'package:hollow/src/core/providers/call_provider.dart';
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
// A master above ours, and its device.
const _zed = '12D3KooWZedMasterDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD';
const _zedPhone = '12D3KooWZedPhoneDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD';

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
  'a=inactive',
  'a=rtpmap:111 opus/48000/2',
  'a=$_host',
  'a=$_srflx',
  'a=$_mdns',
  'a=$_relay',
  'm=video 9 UDP/TLS/RTP/SAVPF 96',
  'c=IN IP6 2001:db8::77',
  'a=rtcp:9 IN IP6 2001:db8::77',
  'a=mid:1',
  'a=inactive',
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
  final askedAbout = <String>[];
  bool verdictThrows = false;

  /// The devices Rust's trust read counts as a friend's or ours, and the
  /// master it was asked as.
  final trusted = <String>{};
  final trustAskedAs = <String>[];

  void clear() {
    sent.clear();
    relayed.clear();
    askedAs.clear();
    askedAbout.clear();
    verdictThrows = false;
    trusted.clear();
    trustAskedAs.clear();
    blockGate = null;
    saveGate = null;
  }

  /// Holds a block or unblock in Rust until completed.
  Completer<void>? blockGate;

  /// Holds a setting write in Rust until completed.
  Completer<void>? saveGate;

  @override
  Future<void> crateApiStorageSaveSetting({
    required String key,
    required String value,
  }) =>
      saveGate?.future ?? Future<void>.value();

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
    askedAbout.add(peerId);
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

  /// A candidate libwebrtc refuses, as mobile rejects a bad one.
  @override
  Future<void> addCandidate(RTCIceCandidate candidate) async {
    if (candidate.candidate == 'BAD') throw Exception('addCandidate failed');
  }

  @override
  RTCSignalingState? get signalingState =>
      RTCSignalingState.RTCSignalingStateStable;

  bool closed = false;

  @override
  Future<void> close() async => closed = true;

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
  final closed = <String>{};

  /// Holds the next createPeerConnection until completed.
  Completer<void>? createGate;

  /// Holds every peerConnectionClose until completed.
  Completer<void>? closeGate;

  /// libwebrtc reports [pc] connected.
  void connect(String pc) => sinks[pc]!.success(
      {'event': 'peerConnectionState', 'state': 'connected'});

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
            final wait = createGate;
            if (wait != null) {
              createGate = null;
              await wait.future;
            }
            return {'peerConnectionId': id};
          case 'peerConnectionClose':
            closed.add(args['peerConnectionId'] as String);
            await closeGate?.future;
            return null;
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

class _InCall extends CallNotifier {
  _InCall(this.initial);
  final CallState initial;
  @override
  CallState build() => initial;
}

/// [_InCall] with the notifier's own listeners wired.
class _ListeningCall extends CallNotifier {
  _ListeningCall(this.initial);
  final CallState initial;
  @override
  CallState build() {
    super.build();
    return initial;
  }
}

ProviderContainer _container({
  bool alwaysRelay = false,
  bool direct = false,
  CallState? call,
  bool listening = false,
}) {
  final c = ProviderContainer(
    overrides: [
      if (call != null)
        callProvider.overrideWith(
            () => listening ? _ListeningCall(call) : _InCall(call)),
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

    test('every leg names its policy, a trusted one too', () {
      // The desktop native layer once kept the previous connection's policy
      // for a config that named none: one relay-only leg relayed the rest.
      final c = _container();
      addTearDown(c.dispose);
      api.relayed.add(_stranger);
      final n = c.read(iceConfigProvider.notifier);
      expect(n.forPeer(_friend)['iceTransportPolicy'], 'all');
      expect(n.forPeer(_stranger)['iceTransportPolicy'], 'relay');
      expect(c.read(iceConfigProvider)['iceTransportPolicy'], 'all');
    });

    test("STUN is only the relay's own", () {
      final c = _container();
      addTearDown(c.dispose);
      final cfg = c.read(iceConfigProvider.notifier).forPeer(_friend);
      expect(_urls(cfg).where((u) => u.startsWith('stun:')), [
        'stun:relay.test:3478',
      ]);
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

    group('when who we trust moves (T7-DMLANE2)', () {
      final trusted = <String>{};
      Completer<void>? gate;
      // Builds that each land a trust move; the friend stops being trusted on
      // the last one.
      var churn = 0;
      setUp(() {
        trusted.clear();
        gate = null;
        churn = 0;
        svc = WebRtcService(
          localPeerId: 'a',
          iceServers: _directConfig,
          newPeerConnection: (config) async {
            final wait = gate;
            if (wait != null) {
              gate = null;
              await wait.future;
            }
            if (churn > 0) {
              if (--churn == 0) trusted.remove(_friend);
              unawaited(svc.rejudgeGeneralLegs());
            }
            final pc = _Pc(config);
            pcs.add(pc);
            return pc;
          },
        )..iceConfigFor =
            (p) => trusted.contains(p) ? _directConfig : _relayConfig;
      });

      test('a stranger who became a friend gets a direct leg', () async {
        await svc.connectToPeer(_stranger);
        await settle();
        expect(isRelayOnlyConfig(pcs.single.config), isTrue);
        trusted.add(_stranger);
        expect(await svc.rejudgeGeneralLegs(), [_stranger]);
        await settle();
        expect(pcs, hasLength(2));
        expect(pcs.first.closed, isTrue);
        expect(pcs.last.config, _directConfig);
        expect(api.payloads('dc', 'offer').last, _sdp());
      });

      test('a friend who is trusted no longer loses the direct leg now',
          () async {
        trusted.add(_friend);
        await svc.handleSignal(_friend, 'offer', _sdp(), 'theirs');
        await settle();
        expect(pcs.single.config, _directConfig);
        trusted.remove(_friend);
        expect(await svc.rejudgeGeneralLegs(), [_friend]);
        pcs.last.gatherEverything();
        await settle();
        expect(pcs.first.closed, isTrue,
            reason: 'a direct leg kept checking from our host sockets');
        expect(isRelayOnlyConfig(pcs.last.config), isTrue);
        final offer = api.payloads('dc', 'offer').last;
        expect(_leaks(offer), isFalse, reason: offer);
        expect(api.payloads('dc', 'ice').map((p) => jsonDecode(p)['candidate']),
            [_relayClean]);
      });

      test('a leg that still fits is left alone', () async {
        trusted.add(_friend);
        await svc.connectToPeer(_friend);
        await svc.connectToPeer(_stranger);
        await settle();
        expect(await svc.rejudgeGeneralLegs(), isEmpty);
        expect(pcs, hasLength(2));
        expect(pcs.where((p) => p.closed), isEmpty);
      });

      test('a dial built across the move is judged again', () async {
        gate = Completer<void>();
        final held = gate!;
        final dial = svc.connectToPeer(_stranger);
        await settle();
        trusted.add(_stranger);
        expect(await svc.rejudgeGeneralLegs(), isEmpty,
            reason: 'nothing built yet');
        held.complete();
        await dial;
        await settle();
        expect(pcs, hasLength(2));
        expect(pcs.first.closed, isTrue);
        expect(pcs.last.config, _directConfig);
      });

      test('an answer built across the move is judged again', () async {
        trusted.add(_friend);
        gate = Completer<void>();
        final held = gate!;
        final answer = svc.handleSignal(_friend, 'offer', _sdp(), 'theirs');
        await settle();
        trusted.remove(_friend);
        await svc.rejudgeGeneralLegs();
        held.complete();
        await answer;
        await settle();
        expect(pcs, hasLength(2));
        expect(pcs.first.closed, isTrue,
            reason: 'answered direct after the friendship ended');
        expect(isRelayOnlyConfig(pcs.last.config), isTrue);
      });

      test('an answer built across the move answers an ex-friend relay-only',
          () async {
        trusted.add(_friend);
        gate = Completer<void>();
        final held = gate!;
        final answer = svc.handleSignal(_friend, 'offer', _sdp(), 'theirs');
        await settle();
        trusted.remove(_friend);
        await svc.rejudgeGeneralLegs();
        held.complete();
        await answer;
        await settle();
        final answers = api.payloads('dc', 'answer');
        expect(answers, hasLength(1),
            reason: 'the leg built before the move must never answer');
        expect(_leaks(answers.single), isFalse, reason: answers.single);
      });

      test('a dial built across the move offers an ex-friend relay-only',
          () async {
        trusted.add(_friend);
        gate = Completer<void>();
        final held = gate!;
        final dial = svc.connectToPeer(_friend);
        await settle();
        trusted.remove(_friend);
        await svc.rejudgeGeneralLegs();
        held.complete();
        await dial;
        await settle();
        final offers = api.payloads('dc', 'offer');
        expect(offers, hasLength(1),
            reason: 'the leg built before the move must never offer');
        expect(_leaks(offers.single), isFalse, reason: offers.single);
        expect(pcs.first.closed, isTrue);
      });

      test('an answer built across the move whose queued ICE throws is '
          'judged again', () async {
        trusted.add(_friend);
        await svc.handleSignal(_friend, 'ice',
            jsonEncode({'candidate': 'BAD', 'sdpMid': '0', 'sdpMLineIndex': 0}),
            'theirs');
        gate = Completer<void>();
        final held = gate!;
        final answer = svc.handleSignal(_friend, 'offer', _sdp(), 'theirs');
        await settle();
        trusted.remove(_friend);
        await svc.rejudgeGeneralLegs();
        held.complete();
        await answer;
        await settle();
        expect(pcs.first.closed, isTrue,
            reason: 'a direct answer to an ex-friend survived the move');
        expect(isRelayOnlyConfig(pcs.last.config), isTrue);
      });

      test('an answer whose moves outlast its rebuilds is judged once stored',
          () async {
        trusted.add(_friend);
        churn = 4;
        await svc.handleSignal(_friend, 'offer', _sdp(), 'theirs');
        await settle();
        expect(pcs.where((p) => !p.closed), hasLength(1));
        expect(isRelayOnlyConfig(pcs.where((p) => !p.closed).single.config),
            isTrue, reason: 'a direct leg to an ex-friend stayed open');
      });

      test('a dial whose moves outlast its rebuilds is judged once stored',
          () async {
        trusted.add(_friend);
        churn = 4;
        await svc.connectToPeer(_friend);
        await settle();
        expect(pcs.where((p) => !p.closed), hasLength(1));
        expect(isRelayOnlyConfig(pcs.where((p) => !p.closed).single.config),
            isTrue, reason: 'a direct leg to an ex-friend stayed open');
      });
    });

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

  group('a DM call addressed by master (T7-DMLANE)', () {
    // The call UI keys on the friend's MASTER both ways (event_provider collapses
    // every call signal's sender), and Rust relays a bare master (G1), so each
    // leg must be judged as the device that rang us or answered.
    setUp(
      () => TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(
            const MethodChannel('FlutterWebRTC.Method'),
            (_) async => null,
          ),
    );
    tearDown(
      () => TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(
            const MethodChannel('FlutterWebRTC.Method'),
            null,
          ),
    );

    CallState ringingOut() => const CallState(
      status: CallStatus.ringing,
      peerId: _friend,
      callId: 'c1',
      direction: CallDirection.outgoing,
    );

    Future<CallNotifier> answered(ProviderContainer c, String device) async {
      final call = c.read(callProvider.notifier);
      unawaited(
        call.handleCallSignal(
          _friend,
          'accept',
          '{"call_id":"c1"}',
          fromDevice: device,
        ),
      );
      await pumpEventQueue();
      return call;
    }

    test('the answering device is the leg, never the master', () async {
      final c = _container(call: ringingOut());
      addTearDown(c.dispose);
      api.relayed.add(_friend);
      final call = c.read(callProvider.notifier);
      expect(
        isRelayOnlyConfig(call.legIceConfig(_friend)),
        isTrue,
        reason: 'before an answer only the master is known: fail closed',
      );
      await answered(c, _friendLaptop);
      expect(c.read(callProvider).answeredBy, _friend, reason: 'UI keys on the master');
      expect(call.legPeer(_friend), _friendLaptop);
      expect(isRelayOnlyConfig(call.legIceConfig(_friend)), isFalse);
      expect(call.legRelayOnly(_friend), isFalse);
      expect(api.askedAbout.last, _friendLaptop);
    });

    test('the device that rang us is the leg of an incoming call', () async {
      final c = _container();
      addTearDown(c.dispose);
      api.relayed.add(_friend);
      final call = c.read(callProvider.notifier);
      await call.handleCallSignal(
        _friend,
        'invite',
        '{"call_id":"c2","video":false,"sframe_key":""}',
        fromDevice: _friendLaptop,
      );
      expect(c.read(callProvider).peerId, _friend);
      expect(call.legPeer(_friend), _friendLaptop);
      expect(isRelayOnlyConfig(call.legIceConfig(_friend)), isFalse);
    });

    test("the device's own verdict still decides", () async {
      final c = _container(call: ringingOut());
      addTearDown(c.dispose);
      api.relayed.addAll([_friend, _friendLaptop]);
      final call = await answered(c, _friendLaptop);
      expect(isRelayOnlyConfig(call.legIceConfig(_friend)), isTrue);
      expect(call.legRelayOnly(_friend), isTrue);
    });

    test('another peer is judged as itself', () async {
      final c = _container(call: ringingOut());
      addTearDown(c.dispose);
      api.relayed.add(_stranger);
      final call = await answered(c, _friendLaptop);
      expect(call.legPeer(_stranger), _stranger);
      expect(isRelayOnlyConfig(call.legIceConfig(_stranger)), isTrue);
    });

    test('the call intake hands over the device it heard', () {
      final events = File(
        'lib/src/core/providers/event_provider.dart',
      ).readAsStringSync().replaceAll('\r\n', '\n');
      expect(
        events,
        contains(
          'handleCallSignal(\n'
          '              callMaster, signalType, payload,\n'
          '              fromDevice: peerId);',
        ),
      );
    });
  });

  group('voice channel legs when who we trust moves (T7-DMLANE3)', () {
    // Legs are addressed to DEVICES (device != master on a fresh install).
    late _Native native;
    final services = <VoiceChannelService>[];

    setUp(() {
      native = _Native()..install();
      debugOverlayMic = overlayMicOn(FakeMic([]));
    });

    tearDown(() async {
      for (final s in services) {
        await s.closeAll();
      }
      services.clear();
      native.uninstall();
    });

    Future<VoiceChannelService> room(String me) async {
      final svc = VoiceChannelService(
        localPeerId: me,
        iceServers: _directConfig,
        aloneMeter: AloneMeterKeeper<MediaStream, Object>(
          start: (_) async => Object(),
          stop: (_) async {},
        ),
      )..iceConfigFor =
          (p) => api.relayed.contains(p) ? _relayConfig : _directConfig;
      services.add(svc);
      await svc.startAudio('srv', 'vc');
      svc.frameCryptor = FrameCryptorService(
        factory: FakeFrameCryptorFactory(),
      );
      await svc.frameCryptor!.init(sharedKey: true);
      await svc.setSframeKey(1, Uint8List(32));
      return svc;
    }

    Future<void> offerFrom(VoiceChannelService svc, String peer) =>
        svc.handleSignal(
            peer, 'sdp_offer', jsonEncode({'sdp': _sdp()}), 'srv', 'vc');

    test('an ex-friend\'s direct leg is dropped now and asked for again',
        () async {
      final svc = await room('zzz-highest');
      await offerFrom(svc, _friendLaptop);
      final pc = native.configs.keys.single;
      expect(native.configs[pc]!['iceTransportPolicy'], isNull);
      api.relayed.add(_friendLaptop);
      expect(await svc.rejudgeLegs(), [_friendLaptop]);
      expect(native.closed, contains(pc),
          reason: 'a direct leg kept checking from our host sockets');
      expect(svc.pcFor(_friendLaptop), isNull);
      expect(api.payloads('vc', 'leg_restart'), hasLength(1),
          reason: 'the dialing side is asked for a fresh leg');
      await offerFrom(svc, _friendLaptop);
      expect(native.configs[native.configs.keys.last]!['iceTransportPolicy'],
          'relay');
    });

    test('the dialing side redials an ex-friend relay-only', () async {
      final svc = await room('000-lowest');
      await svc.connectToPeer(_friendLaptop);
      final pc = native.configs.keys.single;
      api.relayed.add(_friendLaptop);
      expect(await svc.rejudgeLegs(), [_friendLaptop]);
      expect(native.closed, contains(pc));
      expect(native.configs, hasLength(2));
      expect(native.configs[native.configs.keys.last]!['iceTransportPolicy'],
          'relay');
      final offer = jsonDecode(api.payloads('vc', 'sdp_offer').last)['sdp']
          as String;
      expect(_leaks(offer), isFalse, reason: offer);
    });

    test('a loosened leg and a leg that still fits are left alone', () async {
      final svc = await room('zzz-highest');
      api.relayed.addAll([_stranger, _zedPhone]);
      await offerFrom(svc, _stranger);
      await offerFrom(svc, _zedPhone);
      await offerFrom(svc, _friendLaptop);
      api.relayed.remove(_stranger);
      expect(await svc.rejudgeLegs(), isEmpty,
          reason: 'a loosening waits for the next natural rebuild');
      expect(native.closed, isEmpty);
      expect(api.payloads('vc', 'leg_restart'), isEmpty);
    });

    test('a leg built across the move is built again before use', () async {
      final svc = await room('zzz-highest');
      native.createGate = Completer<void>();
      final held = native.createGate!;
      final answering = offerFrom(svc, _friendLaptop);
      await pumpEventQueue();
      api.relayed.add(_friendLaptop);
      expect(await svc.rejudgeLegs(), isEmpty, reason: 'nothing stored yet');
      held.complete();
      await answering;
      expect(native.configs, hasLength(2));
      expect(native.closed, contains(native.configs.keys.first));
      expect(native.configs[native.configs.keys.last]!['iceTransportPolicy'],
          'relay');
      final sdp =
          jsonDecode(api.payloads('vc', 'sdp_answer').single)['sdp'] as String;
      expect(_leaks(sdp), isFalse, reason: sdp);
    });
  });

  group('a DM call when who we trust moves (T7-DMLANE3)', () {
    // Production ids: the call keys on the friend's MASTER (a bare id Rust
    // relays), every leg on the device that answered.
    late _Native native;
    final saved = CallNotifier.trustRebuildDelay;

    setUp(() {
      native = _Native()..install();
      debugOverlayMic = overlayMicOn(FakeMic([]));
      CallNotifier.trustRebuildDelay = Duration.zero;
    });
    tearDown(() {
      CallNotifier.trustRebuildDelay = saved;
      native.uninstall();
    });

    Future<void> settle() async {
      for (var i = 0; i < 20; i++) {
        await Future<void>.delayed(Duration.zero);
      }
    }

    /// An outgoing call to [master], answered by [device]: the leg is pc0.
    Future<(ProviderContainer, CallNotifier)> answered(
        String master, String device,
        {bool connect = true}) async {
      final c = _container(
        listening: true,
        call: CallState(
          status: CallStatus.ringing,
          peerId: master,
          callId: 'c1',
          direction: CallDirection.outgoing,
        ),
      );
      addTearDown(c.dispose);
      api.relayed.add(master);
      api.trusted.add(device);
      final call = c.read(callProvider.notifier);
      unawaited(call.handleCallSignal(master, 'accept', '{"call_id":"c1"}',
          fromDevice: device));
      await settle();
      expect(native.configs.keys, ['pc0']);
      if (connect) {
        native.connect('pc0');
        await settle();
        expect(c.read(callProvider).status, CallStatus.active);
      }
      return (c, call);
    }

    void trustMoved(ProviderContainer c) =>
        c.read(blockListLandedProvider.notifier).state++;

    Future<void> hangUp(CallNotifier call) async {
      await call.endCall().catchError((Object _) {});
      await settle();
    }

    test('an unfriend mid-call ends the call', () async {
      final (c, call) = await answered(_friend, _friendLaptop);
      api.relayed.add(_friendLaptop);
      api.trusted.remove(_friendLaptop);
      // One unfriend moves several trust inputs at once.
      native.closeGate = Completer<void>();
      trustMoved(c);
      await settle();
      trustMoved(c);
      await settle();
      native.closeGate!.complete();
      await settle();
      expect(api.payloads('call', 'end'), hasLength(1),
          reason: 'the call was hung up twice');
      expect(c.read(callProvider).status, CallStatus.idle,
          reason: 'no node carries its signals any more: it cannot be rebuilt');
      expect(native.closed, contains('pc0'));
      expect(api.payloads('call', 'media_restart'), isEmpty);
    });

    test('a trust read that fails keeps the call and relays it', () async {
      final (c, call) = await answered(_friend, _friendLaptop);
      api.verdictThrows = true;
      trustMoved(c);
      await settle();
      expect(c.read(callProvider).status, CallStatus.active,
          reason: 'an unreadable store is no proof the friendship ended');
      expect(native.configs['pc1']!['iceTransportPolicy'], 'relay');
      api.verdictThrows = false;
      await hangUp(call);
    });

    test('Always relay mid-call rebuilds the call relay-only', () async {
      final (c, call) = await answered(_friend, _friendLaptop);
      expect(native.configs['pc0']!['iceTransportPolicy'], 'all');
      api.relayed.add(_friendLaptop);
      trustMoved(c);
      await settle();
      expect(api.payloads('call', 'media_restart'), hasLength(1));
      expect(native.closed, contains('pc0'),
          reason: 'the direct call leg kept checking from our host sockets');
      expect(native.configs['pc1']!['iceTransportPolicy'], 'relay');
      await hangUp(call);
    });

    test('a rebuild that began before the move is rebuilt again', () async {
      final (c, call) = await answered(_friend, _friendLaptop);
      await call.debugRebuildMediaSession();
      native.connect('pc1');
      await settle();
      expect(native.configs['pc1']!['iceTransportPolicy'], 'all');
      api.relayed.add(_friendLaptop);
      trustMoved(c);
      await settle();
      expect(api.payloads('call', 'media_restart'), hasLength(2),
          reason: 'the rebuild window kept a direct leg to an ex-friend');
      expect(native.configs['pc2']!['iceTransportPolicy'], 'relay');
      await hangUp(call);
    });

    test('a move about someone else, or about the master, changes nothing',
        () async {
      final (c, call) = await answered(_friend, _friendLaptop);
      api.relayed.add(_stranger);
      trustMoved(c);
      await settle();
      expect(api.payloads('call', 'media_restart'), isEmpty,
          reason: 'judged as the master (a bare id), every move rebuilt it');
      expect(native.configs, hasLength(1));
      await hangUp(call);
    });

    test('a loosening never rebuilds the call', () async {
      api.relayed.add(_friendLaptop);
      final (c, call) = await answered(_friend, _friendLaptop);
      expect(native.configs['pc0']!['iceTransportPolicy'], 'relay');
      api.relayed.remove(_friendLaptop);
      trustMoved(c);
      await settle();
      expect(api.payloads('call', 'media_restart'), isEmpty);
      await hangUp(call);
    });

    test('a move while the call connects is judged once it is up', () async {
      final (c, call) =
          await answered(_friend, _friendLaptop, connect: false);
      api.relayed.add(_friendLaptop);
      trustMoved(c);
      await settle();
      expect(api.payloads('call', 'media_restart'), isEmpty,
          reason: 'nothing to rebuild before the call is up');
      native.connect('pc0');
      await settle();
      expect(api.payloads('call', 'media_restart'), hasLength(1));
      expect(native.configs['pc1']!['iceTransportPolicy'], 'relay');
      await hangUp(call);
    });

    test('a share we watch is watched again once its leg must be relayed',
        () async {
      final (c, call) = await answered(_friend, _friendLaptop);
      await call.handleCallSignal(_friend, 'screen_state',
          jsonEncode({'call_id': 'c1', 'enabled': true}),
          fromDevice: _friendLaptop);
      await call.watchRemoteScreenShare();
      await call.handleCallSignal(_friend, 'screen_offer',
          jsonEncode({'call_id': 'c1', 'sdp': _sdp()}),
          fromDevice: _friendLaptop);
      await settle();
      final share = native.configs.keys.last;
      expect(native.configs[share]!['iceTransportPolicy'], 'all');
      api.relayed.add(_stranger);
      trustMoved(c);
      await settle();
      expect(native.closed, isNot(contains(share)),
          reason: 'a move about someone else re-watched the share');
      api.relayed.add(_friendLaptop);
      trustMoved(c);
      await settle();
      expect(native.closed, contains(share),
          reason: 'the direct share leg kept checking from our host sockets');
      expect(
          api.payloads('call', 'screen_watch').map((p) => jsonDecode(p)['want']),
          [true, false, true],
          reason: 'the sharer offers the share again, judged anew');
      await hangUp(call);
    });

    test("the other side keeps the owner's rebuild", () async {
      CallNotifier.trustRebuildDelay = const Duration(milliseconds: 50);
      final (c, call) = await answered(_friend, _friendLaptop);
      api.relayed.add(_friendLaptop);
      trustMoved(c);
      await call.handleCallSignal(_friend, 'media_restart', 'c1',
          fromDevice: _friendLaptop);
      await call.handleCallSignal(_friend, 'sdp_offer',
          jsonEncode({'call_id': 'c1', 'sdp': _sdp()}),
          fromDevice: _friendLaptop);
      await settle();
      expect(native.configs['pc1']!['iceTransportPolicy'], 'relay');
      await Future<void>.delayed(const Duration(milliseconds: 150));
      await settle();
      expect(api.payloads('call', 'media_restart'), isEmpty,
          reason: 'a second rebuild crossed the one that already fixed it');
      await hangUp(call);
    });

    test('the rebuild owner rebuilds at once', () async {
      CallNotifier.trustRebuildDelay = const Duration(hours: 1);
      // Our master is below _zed's, so the rebuild is ours.
      final (c, call) = await answered(_zed, _zedPhone);
      api.relayed.add(_zedPhone);
      trustMoved(c);
      await settle();
      expect(api.payloads('call', 'media_restart'), hasLength(1));
      await hangUp(call);
    });

    test('the other side waits for the owner\'s rebuild', () async {
      CallNotifier.trustRebuildDelay = const Duration(hours: 1);
      final (c, call) = await answered(_friend, _friendLaptop);
      api.relayed.add(_friendLaptop);
      trustMoved(c);
      await settle();
      expect(api.payloads('call', 'media_restart'), isEmpty,
          reason: 'two crossing rebuilds tear each other down');
      await hangUp(call);
    });
  });

  group('the trust revision', () {
    test('follows Always relay at once, and each toggle once Rust holds it',
        () async {
      final c = _container();
      addTearDown(c.dispose);
      var moves = 0;
      c.listen(legTrustRevisionProvider, (_, _) => moves++);
      api.saveGate = Completer<void>();
      final gate = api.saveGate!;
      final always = c.read(alwaysRelayCallsProvider.notifier).setEnabled(true);
      await pumpEventQueue();
      expect(moves, 1, reason: 'the verdict reads Always relay from Dart');
      gate.complete();
      await always;
      await pumpEventQueue();
      expect(moves, 2);
      api.saveGate = Completer<void>();
      final gate2 = api.saveGate!;
      final direct =
          c.read(directWithNonFriendsProvider.notifier).setEnabled(true);
      await pumpEventQueue();
      expect(moves, 2,
          reason: 'Rust still holds the old toggle: judged now, nothing moves');
      gate2.complete();
      await direct;
      await pumpEventQueue();
      expect(moves, 3, reason: 'the open legs never heard the toggle');
    });
  });

  group('wiring', () {
    String src(String path) =>
        File(path).readAsStringSync().replaceAll('\r\n', '\n');

    test('a trust move in Rust re-judges the open data channels', () {
      final webrtc = src('lib/src/core/providers/webrtc_provider.dart');
      final listen = webrtc.indexOf('ref.listen(legTrustRevisionProvider');
      expect(listen, isNot(-1));
      expect(webrtc.indexOf('rejudgeGeneralLegs()', listen), greaterThan(listen));
    });

    test('a trust move reaches the open call and room legs too', () {
      final call = src('lib/src/core/providers/call_provider.dart');
      expect(
          call,
          contains(
              'ref.listen(legTrustRevisionProvider, (_, _) => _rejudgeCallLegs());'));
      final room = src('lib/src/core/providers/voice_channel_provider.dart');
      expect(
          room,
          contains(
              'ref.listen(legTrustRevisionProvider, (_, _) => _rejudgeLegs());'));
      final rejudge = room.indexOf('void _rejudgeLegs() {');
      expect(room.indexOf('_service?.rejudgeLegs()', rejudge),
          greaterThan(rejudge), reason: 'the voice legs are judged too');
    });

    test('desktop native: each connection starts from a fresh config', () {
      // Windows and Linux share one RTCConfiguration across connections and
      // the parser writes only the keys a map names.
      const fork = 'packages/flutter_webrtc/common/cpp/src';
      final pc = src('$fork/flutter_peerconnection.cc');
      final create = pc.indexOf('void FlutterPeerConnection::CreateRTCPeerConnection(');
      expect(create, isNot(-1));
      final reset =
          pc.indexOf('base_->configuration_ = RTCConfiguration();', create);
      final parse = pc.indexOf('base_->ParseRTCConfiguration(', create);
      final make = pc.indexOf('base_->factory_->Create(', create);
      expect(reset, greaterThan(create), reason: 'the config is never reset');
      expect(reset, lessThan(parse));
      expect(parse, lessThan(make));
      expect('ParseRTCConfiguration('.allMatches(pc), hasLength(1));
    });

    test('desktop native: ICE servers never run past the native array', () {
      const fork = 'packages/flutter_webrtc/common/cpp/src';
      final base = src('$fork/flutter_webrtc_base.cc');
      final at = base.indexOf('bool FlutterWebRTCBase::CreateIceServers(');
      expect(at, isNot(-1));
      final body = base.substring(at, base.indexOf('\n}\n', at));
      final cap = body.indexOf('size = kMaxIceServerSize;');
      expect(cap, isNot(-1), reason: 'relay-sent TURN URIs overflow the array');
      expect(cap, lessThan(body.indexOf('for (size_t i = 0; i < size; i++)')));
    });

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
      expect(call, contains('..iceConfigFor = legIceConfig;'));
      expect(RegExp(r'ScreenShareService\(').allMatches(call), hasLength(2));
      expect(
        'final iceConfig = legIceConfig(peerId);'.allMatches(call),
        hasLength(2),
        reason: 'both DM screen-share legs',
      );
      // The call lane asks the verdict only through legPeer: a master-addressed
      // leg is judged as the device in the call (G1 keeps the master a stranger).
      expect(RegExp(r'\.forPeer\(').allMatches(call), hasLength(1));
      expect(call, contains('.forPeer(legPeer(peerId));'));
      expect(RegExp(r'\.relayOnlyWith\(').allMatches(call), hasLength(1));
      expect(call, contains('.relayOnlyWith(legPeer(peerId));'));
      expect(call, contains('if (legRelayOnly(peerId)) return;'));
      expect(call, contains('await webrtc.connectToPeer(audioPeer);'));
      expect(call, contains('webrtc.sendScreenAudio(audioPeer, packet);'));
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
      // Option A (Dec 20): the list of members we keep relayed never leaves
      // the device (it would show the sharer our blocks); a refusal names
      // only the one forwarder the sharer picked.
      expect(vc, isNot(contains("'relay_with'")));
      expect(vc, isNot(contains('relayWith')));
      expect(
        "'refused': forwarder,".allMatches(vc).length,
        1,
        reason: 'one refusal site, naming only that forwarder',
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
