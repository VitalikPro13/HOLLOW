import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:fake_async/fake_async.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart'
    show MediaStream, MediaStreamTrack;
import 'package:hollow/src/core/providers/forwarder_info_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';

/// Who supplies the forwarders of a voice room share: the sharer, always
/// (HOL-SEC-322). Up to 0.15.2 it asked its first viewer to feed the relay's
/// forwarder in its place, and whoever watched through it was black whenever
/// that feed was not there.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  setUpAll(() {
    RustLib.initMock(api: api);
    SoundService.enabled = false;
  });
  setUp(() {
    api.log.clear();
    api.watches.clear();
    api.registers.clear();
    api.feedStates.clear();
  });

  ProviderContainer container(VoiceChannelNotifier Function() room) =>
      ProviderContainer(
        overrides: [
          voiceChannelProvider.overrideWith(room),
          forwarderInfoProvider.overrideWith(_Vps.new),
          peerForwardingProvider.overrideWith(_ForwardingOn.new),
        ],
      );

  /// [viewer] is named `w`, refuses it and lands on the relay's forwarder.
  void strangerJoins(FakeAsync async, VoiceChannelNotifier vc, String viewer) {
    _watch(vc, viewer, route: 'relay');
    async.flushMicrotasks();
    _watch(vc, viewer, route: 'direct_failed', refused: 'w');
    async.flushMicrotasks();
  }

  void leaves(FakeAsync async, VoiceChannelNotifier vc, String viewer) {
    vc.handleSignal(
        viewer, 'screen_watch', jsonEncode({'want': false}), 'srv', 'vc');
    async.flushMicrotasks();
  }

  /// `w` watches us directly and offers to forward and, being 0.15.2, to feed;
  /// `y` refuses `w` and lands on the relay's forwarder.
  void mixedRoom(void Function(FakeAsync, VoiceChannelNotifier) body) {
    fakeAsync((async) {
      final c = container(_SharingRoom.new);
      final vc = c.read(voiceChannelProvider.notifier);
      vc.debugDirectLegFactory = () => _Leg('direct', api.log);
      vc.debugIngestLegFactory = () => _Leg('ingest', api.log);
      late VoiceChannelService mesh;
      _keyedMesh().then((m) => mesh = m);
      async.flushMicrotasks();
      vc.debugAdoptCall(
        mesh,
        captureStream: _Capture(),
        audioConnected: {'w', 'y', 'z'},
      );
      vc.debugAdoptShare(originPeer: 'me-device');
      _watch(vc, 'w', route: 'direct', fwd: true);
      async.flushMicrotasks();
      strangerJoins(async, vc, 'y');
      body(async, vc);
      vc.stopScreenShare();
      async.flushMicrotasks();
      async.elapse(const Duration(minutes: 2));
      c.dispose();
      async.flushMicrotasks();
    });
  }

  const supply = 'fwd_ingest_offer>fwd-vps';
  bool asksToFeed(String e) => e.contains(' feed=');

  group('the sharer', () {
    test('supplies every forwarder itself, whatever its viewers offer', () {
      mixedRoom((async, vc) {
        async.elapse(const Duration(seconds: 20));
        expect(api.count('fwd_ingest_offer>w'), 1, reason: 'the peer one');
        expect(api.count(supply), 1, reason: "the relay's");
        async.elapse(const Duration(minutes: 5));
        strangerJoins(async, vc, 'z');
        async.elapse(const Duration(minutes: 5));

        expect(api.log.where(asksToFeed), isEmpty);
        expect(api.registers.where((r) => r.containsKey('feeder')), isEmpty,
            reason: 'nobody else may supply our stream');
        expect(api.registers.expand((r) => r['allowed_viewers'] as List),
            isNot(contains('fwd-vps')),
            reason: 'a forwarder on the list could take the share from another');
        expect(api.count(supply), 1);
      });
    });

    test('keeps supplying whatever an older viewer says of a feed', () {
      mixedRoom((async, vc) {
        for (final up in [true, false, true]) {
          vc.handleSignal(
              'w',
              'screen_feed_state',
              jsonEncode({
                'origin': {'peer': 'me-device'},
                'forwarder': 'fwd-vps',
                'up': up,
              }),
              'srv',
              'vc');
          async.elapse(const Duration(seconds: 1));
        }
        expect(api.log, isNot(contains('close ingest')));
        expect(api.count(supply), 1);
      });
    });

    test('a viewer behind the forwarder keeps its picture as others come and '
        'go', () {
      mixedRoom((async, vc) {
        // The first viewer closes the share and opens it again, then a third
        // one joins and leaves: y's supply is one leg throughout.
        leaves(async, vc, 'w');
        async.elapse(const Duration(seconds: 5));
        _watch(vc, 'w', route: 'direct', fwd: true);
        async.elapse(const Duration(seconds: 5));
        final ingests = api.count('close ingest');
        strangerJoins(async, vc, 'z');
        async.elapse(const Duration(seconds: 40));
        leaves(async, vc, 'z');
        async.elapse(const Duration(seconds: 40));

        expect(api.count(supply), 1, reason: 'a second ingest breaks y');
        expect(api.log, isNot(contains('assign>y fwd=')));
        expect(ingests, 1, reason: "w's own branch went, y's did not");
      });
    });

    test('a viewer turning Always relay on and off costs no new ingest', () {
      mixedRoom((async, vc) {
        for (var i = 0; i < 10; i++) {
          _watch(vc, 'z', route: 'relay', relayPrivate: true);
          async.elapse(const Duration(milliseconds: 500));
          leaves(async, vc, 'z');
          async.elapse(const Duration(milliseconds: 100));
          strangerJoins(async, vc, 'z');
          async.elapse(const Duration(milliseconds: 100));
        }
        expect(api.count(supply), 1, reason: 'y sees a break at each one');
        expect(api.log.where(asksToFeed), isEmpty);
      });
    });
  });

  group('a forwarder the sharer cannot supply', () {
    /// We share to friends `w` and `v` and to `y` and `z`, all connected; each
    /// leg made is the next of [ingests] or [directs], then a working one.
    void room(
      void Function(FakeAsync, VoiceChannelNotifier, List<_Leg> made) body, {
      List<bool> ingestFails = const [],
      bool allIngestsFail = false,
      List<bool> directFails = const [],
    }) {
      fakeAsync((async) {
        final c = container(_SharingRoom.new);
        final vc = c.read(voiceChannelProvider.notifier);
        final made = <_Leg>[];
        var directs = 0;
        vc.debugIngestLegFactory = () {
          final n = made.length;
          made.add(_Leg('ingest', api.log,
              fails: allIngestsFail || (n < ingestFails.length && ingestFails[n])));
          return made.last;
        };
        vc.debugDirectLegFactory = () {
          final n = directs++;
          return _Leg('direct', api.log,
              fails: n < directFails.length && directFails[n]);
        };
        late VoiceChannelService mesh;
        _keyedMesh().then((m) => mesh = m);
        async.flushMicrotasks();
        vc.debugAdoptCall(mesh,
            captureStream: _Capture(), audioConnected: {'v', 'w', 'y', 'z'});
        vc.debugAdoptShare(originPeer: 'me-device');
        body(async, vc, made);
        vc.stopScreenShare();
        async.elapse(const Duration(minutes: 2));
        c.dispose();
        async.flushMicrotasks();
      });
    }

    void refuses(FakeAsync async, VoiceChannelNotifier vc, String forwarder) {
      vc.handleForwarderSignal(
          forwarder,
          'fwd_error',
          jsonEncode({
            'origin': {'peer': 'me-device'},
            'code': 'shutting_down',
          }));
      async.flushMicrotasks();
    }

    test('hands its viewer a direct leg, and is not tried again for it', () {
      room(allIngestsFail: true, (async, vc, made) {
        _watch(vc, 'y', route: 'relay');
        async.flushMicrotasks();
        expect(api.log, contains('assign>y fwd='));
        expect(api.count('offer>y'), 1);
        expect(api.log, isNot(contains('assign>y fwd=fwd-vps')),
            reason: 'its leg there would connect and stay dry');
        for (var i = 0; i < 10; i++) {
          _watch(vc, 'y', route: i.isEven ? 'direct_failed' : 'relay');
          async.elapse(const Duration(minutes: 1));
        }
        expect(made, hasLength(1), reason: 'a build that keeps failing loops');
      });
    });

    test('promoting a friend that fails leaves everyone the legs they had', () {
      room(ingestFails: [false, true], (async, vc, made) {
        for (final viewer in ['y', 'z']) {
          _watch(vc, viewer, route: 'relay');
          async.flushMicrotasks();
        }
        expect(api.count(supply), 1);
        api.log.clear();
        _watch(vc, 'w', route: 'direct', fwd: true);
        async.flushMicrotasks();
        expect(made, hasLength(2), reason: 'one try, not one a viewer');
        expect(api.count('offer>w'), 1);
        expect(api.log, isNot(contains('assign>w fwd=w')));
        async.elapse(const Duration(minutes: 5));
        expect(api.log.where((e) => e.contains('>y') || e.contains('>z')),
            isEmpty, reason: 'they keep the relay forwarder\'s copy');
        expect(made.first.closing, isNull);
        expect(api.log, isNot(contains('fwd_stream_unregister>fwd-vps')));
      });
    });

    test('costs the friend it was built for no direct leg it has', () {
      room(allIngestsFail: true, (async, vc, made) {
        _watch(vc, 'w', route: 'direct', fwd: true);
        async.flushMicrotasks();
        expect(api.count('offer>w'), 1);
        _watch(vc, 'y', route: 'relay');
        async.elapse(const Duration(minutes: 5));
        expect(api.log, isNot(contains('assign>w fwd=w')));
        expect(api.log, isNot(contains('close direct')));
        expect(api.count('offer>y'), 1);
      });
    });

    test('a direct leg that fails too costs no other viewer its own', () {
      room(directFails: [true], (async, vc, made) {
        for (final viewer in ['y', 'z']) {
          _watch(vc, viewer, route: 'relay');
          async.flushMicrotasks();
        }
        refuses(async, vc, 'fwd-vps');
        expect(api.log, isNot(contains('offer>y')));
        expect(api.count('offer>z'), 1);
      });
    });

    test('nor does the direct leg of the friend whose branch ended', () {
      room(directFails: [false, true], (async, vc, made) {
        _watch(vc, 'w', route: 'direct', fwd: true);
        async.flushMicrotasks();
        _watch(vc, 'y', route: 'relay');
        async.flushMicrotasks();
        expect(api.count('fwd_ingest_offer>w'), 1);
        refuses(async, vc, 'w');
        expect(api.count('offer>w'), 1);
        expect(api.count('offer>y'), 1);
      });
    });

    test('a viewer that moved on while its old branch closed keeps the new one',
        () {
      room((async, vc, made) {
        _watch(vc, 'y', route: 'relay');
        async.flushMicrotasks();
        final closing = made.single.closing = Completer<void>();
        refuses(async, vc, 'fwd-vps');
        _watch(vc, 'w', route: 'direct', fwd: true);
        async.flushMicrotasks();
        _watch(vc, 'y', route: 'relay');
        async.flushMicrotasks();
        expect(api.log.last, 'assign>y fwd=w');
        closing.complete();
        async.flushMicrotasks();
        expect(api.log.last, 'assign>y fwd=w');
        expect(api.log, isNot(contains('offer>y')));
      });
    });

    test('is not picked again by a viewer asking while it closes', () {
      room((async, vc, made) {
        _watch(vc, 'y', route: 'relay');
        async.flushMicrotasks();
        final closing = made.single.closing = Completer<void>();
        refuses(async, vc, 'fwd-vps');
        _watch(vc, 'y', route: 'relay');
        async.flushMicrotasks();
        closing.complete();
        async.flushMicrotasks();
        expect(made, hasLength(1));
        expect(api.count('offer>y'), 1);
      });
    });

    test('its late cleanup leaves the stream of a viewer who came meanwhile',
        () {
      room((async, vc, made) {
        _watch(vc, 'y', route: 'relay');
        async.flushMicrotasks();
        leaves(async, vc, 'y');
        final closing = made.single.closing = Completer<void>();
        async.elapse(const Duration(seconds: 30));
        expect(api.log.last, 'close ingest', reason: 'the idle branch closes');
        api.log.clear();
        _watch(vc, 'z', route: 'relay');
        async.flushMicrotasks();
        expect(api.count(supply), 1);
        closing.complete();
        async.elapse(const Duration(seconds: 5));
        expect(api.log, isNot(contains('fwd_stream_unregister>fwd-vps')),
            reason: 'it ends the new stream: ${api.log}');
      });
    });

    test('nor takes a friend promoted again off its own engine', () {
      room((async, vc, made) {
        _watch(vc, 'w', route: 'direct', fwd: true);
        async.flushMicrotasks();
        _watch(vc, 'y', route: 'relay');
        async.flushMicrotasks();
        leaves(async, vc, 'y');
        final closing = made.single.closing = Completer<void>();
        async.elapse(const Duration(seconds: 30));
        api.log.clear();
        _watch(vc, 'z', route: 'relay');
        async.flushMicrotasks();
        expect(api.log, contains('assign>w fwd=w'));
        closing.complete();
        async.elapse(const Duration(seconds: 5));
        expect(api.log, isNot(contains('fwd_stream_unregister>w')));
        expect(api.log, isNot(contains('assign>w fwd=')));
        expect(api.log, isNot(contains('offer>w')));
      });
    });
  });

  group('a viewer', () {
    late _Leg ours;
    /// We watch bob's share on our own engine: his first viewer, a forwarder.
    void forwardingFor(
      void Function(FakeAsync, VoiceChannelNotifier,
              void Function(String target, {String forwarder, String stream}))
          body, {
      bool sharing = false,
    }) {
      fakeAsync((async) {
        final c = container(() => _WatchingRoom(sharing: sharing));
        final vc = c.read(voiceChannelProvider.notifier);
        late VoiceChannelService mesh;
        _keyedMesh().then((m) => mesh = m);
        async.flushMicrotasks();
        vc.debugIngestLegFactory = () => ours = _Leg('ingest', api.log);
        vc.debugDirectLegFactory = () => _Leg('direct', api.log);
        vc.debugAdoptCall(mesh,
            captureStream: sharing ? _Capture() : null,
            audioConnected: {'bob', 'c'});
        if (sharing) vc.debugAdoptShare(originPeer: 'me-device');
        // Byte for byte what 0.15.2's node hands its app.
        void assign(String target,
                {String forwarder = 'me-device', String stream = 's'}) =>
            vc.handleSignal(
                'bob',
                'screen_assign',
                jsonEncode({
                  'origin': {'peer': 'bob', 'kind': 'screen', 'stream': stream},
                  'forwarder': forwarder,
                  'feed_target': target,
                }),
                'srv',
                'vc');
        assign('');
        async.flushMicrotasks();
        expect(api.log, contains('fwd_attach>me-device'));
        api.log.clear();
        body(async, vc, assign);
        if (sharing) vc.stopScreenShare();
        async.elapse(const Duration(minutes: 1));
        c.dispose();
        async.flushMicrotasks();
      });
    }

    test('offers to forward and never to feed', () {
      fakeAsync((async) {
        final c = container(_ViewingRoom.new);
        final vc = c.read(voiceChannelProvider.notifier);
        vc.watchScreenShare('bob');
        async.flushMicrotasks();
        expect(api.watches.last['fwd_capable'], isTrue);
        expect(api.watches.last.keys.where((k) => k.contains('feed')), isEmpty,
            reason: 'a 0.15.2 sharer elects whoever says fwd_feed');
        vc.stopWatchingScreenShare('bob');
        async.elapse(const Duration(minutes: 1));
        c.dispose();
        async.flushMicrotasks();
      });
    });

    test('a 0.15.2 sharer that asks it to feed hears "down" once', () {
      forwardingFor((async, vc, assign) {
        assign('fwd-vps');
        async.flushMicrotasks();
        expect(api.log, ['feed_state>bob up=false'],
            reason: 'nothing else moves, our own picture least of all');
        expect(api.feedStates.single, {
          'origin': {'peer': 'bob', 'kind': 'screen', 'stream': 's'},
          'forwarder': 'fwd-vps',
          'up': false,
          'to': 'bob',
        });
        // Its answer to that is a stop, which names our own forwarder.
        assign('');
        async.flushMicrotasks();
        expect(api.log, hasLength(1), reason: 'the stop re-attached us');

        for (var i = 0; i < 5; i++) {
          assign('fwd-vps');
          assign('');
          async.flushMicrotasks();
        }
        expect(api.log, hasLength(1), reason: 'one answer a share');

        // Named again with no feed in between, we do attach again.
        assign('');
        async.flushMicrotasks();
        expect(api.log, contains('fwd_attach>me-device'));
      });
    });

    test('a feed asked together with a new forwarder still moves it', () {
      forwardingFor((async, vc, assign) {
        assign('fwd-other', forwarder: 'fwd-vps');
        async.flushMicrotasks();
        expect(api.log, contains('fwd_attach>fwd-vps'));
        expect(api.count('feed_state>bob up=false'), 1);
      });
    });

    test('answers no feed for a share it does not watch', () {
      forwardingFor((async, vc, assign) {
        vc.handleSignal(
            'mallory',
            'screen_assign',
            jsonEncode({
              'origin': {'peer': 'mallory', 'kind': 'screen', 'stream': 'm'},
              'forwarder': 'me-device',
              'feed_target': 'fwd-vps',
            }),
            'srv',
            'vc');
        async.flushMicrotasks();
        expect(api.log, isEmpty);
      });
    });

    test('its own share reaches a stranger through the forwarder a 0.15.2 '
        'sharer wanted fed', () {
      forwardingFor(sharing: true, (async, vc, assign) {
        assign('fwd-vps');
        async.flushMicrotasks();
        // The stranger watches our share too, through the same forwarder.
        _watch(vc, 'c', route: 'relay');
        async.flushMicrotasks();
        expect(api.count(supply), 1);
        vc.handleForwarderSignal(
            'fwd-vps',
            'fwd_ingest_answer',
            jsonEncode({
              'origin': {'peer': 'me-device'},
              'sdp': 'v=0 answer',
            }));
        async.flushMicrotasks();
        expect(ours.answers, ['v=0 answer']);
        // Nor does the forwarder's refusal of our stream get lost as a feed's.
        vc.handleForwarderSignal(
            'fwd-vps',
            'fwd_error',
            jsonEncode({
              'origin': {'peer': 'me-device'},
              'code': 'full',
            }));
        async.flushMicrotasks();
        expect(api.log, contains('assign>c fwd='));
      });
    });
  });
}

void _watch(
  VoiceChannelNotifier vc,
  String viewer, {
  required String route,
  bool fwd = false,
  bool relayPrivate = false,
  String? refused,
}) => vc.handleSignal(
  viewer,
  'screen_watch',
  jsonEncode({
    'want': true,
    'route': route,
    'fwd_capable': fwd,
    'fwd_simulcast': fwd,
    'fwd_feed': fwd,
    'relay_private': relayPrivate,
    'refused': ?refused,
  }),
  'srv',
  'vc',
);

class _Api implements RustLibApi {
  final log = <String>[];
  final watches = <Map<String, dynamic>>[];
  final registers = <Map<String, dynamic>>[];
  final feedStates = <Map<String, dynamic>>[];

  int count(String entry) => log.where((e) => e == entry).length;

  @override
  bool crateApiNetworkPeerLegRelayOnly({
    required String localMaster,
    required String peerId,
  }) => false;

  @override
  Future<String?> crateApiNetworkGetLocalDevicePeerId() async => 'me-device';

  @override
  Future<void> crateApiNetworkForwarderSendSignal({
    required String forwarderPeerId,
    required String signalType,
    required String payload,
  }) async {
    final v = (jsonDecode(payload) as Map).cast<String, dynamic>();
    if (signalType == 'fwd_stream_register') registers.add(v);
    log.add('$signalType>$forwarderPeerId');
  }

  @override
  Future<void> crateApiNetworkVoiceChannelSendSignal({
    required String serverId,
    required String channelId,
    required String peerId,
    required String signalType,
    required String payload,
  }) async {
    final v = (jsonDecode(payload) as Map).cast<String, dynamic>();
    if (signalType == 'screen_watch') watches.add(v);
    if (signalType == 'screen_feed_state') {
      feedStates.add({...v, 'to': peerId});
      log.add('feed_state>$peerId up=${v['up']}');
    }
    if (signalType == 'screen_offer') log.add('offer>$peerId');
    if (signalType != 'screen_assign') return;
    log.add(v.containsKey('feed_target')
        ? 'assign>$peerId feed=${v['feed_target']}'
        : 'assign>$peerId fwd=${v['forwarder']}');
  }

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
      ? Future<void>.value()
      : super.noSuchMethod(invocation);
}

Future<VoiceChannelService> _keyedMesh([FakeFrameCryptorFactory? f]) async {
  final mesh = _Mesh();
  final sframe = FrameCryptorService(factory: f ?? FakeFrameCryptorFactory());
  await sframe.init();
  await sframe.rotateKey(1, Uint8List(32));
  mesh.frameCryptor = sframe;
  return mesh;
}

class _ForwardingOn extends PeerForwardingNotifier {
  @override
  bool build() => true;
}

class _SharingRoom extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState(
    currentServerId: 'srv',
    currentChannelId: 'vc',
    currentChannelName: 'room',
    isScreenSharing: true,
  );
}

/// We watch bob's share, and share too when [sharing].
class _WatchingRoom extends VoiceChannelNotifier {
  _WatchingRoom({this.sharing = false});
  final bool sharing;

  @override
  VoiceChannelState build() => VoiceChannelState(
    currentServerId: 'srv',
    currentChannelId: 'vc',
    currentChannelName: 'room',
    isScreenSharing: sharing,
    peerScreenSharing: const {'bob': true},
    watchingScreenShares: const {'bob'},
  );
}

class _ViewingRoom extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState(
    currentServerId: 'srv',
    currentChannelId: 'vc',
    currentChannelName: 'room',
    peerScreenSharing: {'bob': true},
  );
}

class _Vps extends ForwarderInfoNotifier {
  @override
  ForwarderInfo build() => const ForwarderInfo(peerId: 'fwd-vps', online: true);
}

class _Mesh extends VoiceChannelService {
  _Mesh() : super(localPeerId: 'me', iceServers: const {});

  @override
  Future<void> onPeerLeftMyChannel(String peerId) async {}

  @override
  Future<void> closeAll() async {}
}

class _Leg extends ScreenShareService {
  _Leg(this.what, this.log, {this.fails = false})
      : super(localPeerId: 'me', iceServers: const {});
  final String what;
  final List<String> log;

  /// The native side cannot make this leg.
  final bool fails;

  /// Holds a close until completed.
  Completer<void>? closing;
  final answers = <String>[];

  @override
  Future<void> handleAnswer(String sdp) async => answers.add(sdp);

  @override
  Future<bool> updateResolutionCap(int maxWidth, int maxHeight) async => true;

  @override
  Future<String> createOfferFromStream(
    MediaStream stream, {
    int maxWidth = 1920,
    int maxHeight = 1080,
    int fps = 60,
    ScreenContentProfile profile = ScreenContentProfile.motion,
    bool simulcast = false,
    MediaStreamTrack? sound,
  }) async => fails ? throw StateError('native: no leg') : 'v=0';

  @override
  Future<String?> gatheredLocalSdp({
    Duration timeout = const Duration(seconds: 10),
  }) async => 'v=0';

  @override
  bool lowLayerSettled(bool wanted) => true;

  @override
  Future<void> setLowLayerWanted(bool wanted) async {}

  @override
  Future<void> close() async {
    log.add('close $what');
    await closing?.future;
  }
}

class _Capture extends MediaStream {
  _Capture() : super('capture', 'local');

  @override
  Future<void> dispose() async {}

  @override
  bool? get active => true;

  @override
  List<MediaStreamTrack> getTracks() => const [];

  @override
  List<MediaStreamTrack> getAudioTracks() => const [];

  @override
  List<MediaStreamTrack> getVideoTracks() => const [];

  @override
  Future<void> addTrack(MediaStreamTrack track, {bool addToNative = true}) =>
      throw UnimplementedError();

  @override
  Future<void> removeTrack(
    MediaStreamTrack track, {
    bool removeFromNative = true,
  }) => throw UnimplementedError();

  @override
  // ignore: deprecated_member_use
  Future<void> getMediaTracks() => throw UnimplementedError();
}
