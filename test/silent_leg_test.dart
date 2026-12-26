// A screen share we send takes no media back, one we watch no sound, and a
// general data leg takes none either way: libwebrtc plays anything a connection receives
// with no Dart involved, past deafen and every volume slider.

import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/sdp_sections.dart';
import 'package:hollow/src/core/services/silent_leg.dart';
import 'package:hollow/src/core/services/webrtc_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_jsep.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  setUpAll(() {
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    for (final name in ['FlutterWebRTC.Method', 'FlutterWebRTC.Event']) {
      messenger.setMockMethodCallHandler(
          MethodChannel(name), (_) async => null);
    }
    RustLib.initMock(api: api);
  });
  setUp(() {
    FakeJsepPc.modelOfferToReceive = true;
    api.sent.clear();
  });
  tearDown(() => FakeJsepPc.modelOfferToReceive = false);

  ScreenShareService leg(FakeJsepPc pc) =>
      ScreenShareService(localPeerId: 'me', iceServers: const {})
        ..debugPeerConnectionFactory = ((_) async => pc)
        ..debugRendererFactory = _Renderer.new;

  RTCSessionDescription answer(String sdp) =>
      RTCSessionDescription(sdp, 'answer');

  group('our share', () {
    test('of a screen offers no audio section', () async {
      final pc = _Pc('sharer');
      final sdp = await leg(pc).createOfferFromStream(_Capture());
      expect(_sections(sdp), ['video sendonly']);
    });

    test('hears nothing from a viewer that answers with sound', () async {
      final pc = _Pc('sharer'), viewer = _Pc('viewer');
      final s = leg(pc);
      final offer = await s.createOfferFromStream(_Capture());
      await viewer.setRemoteDescription(RTCSessionDescription(offer, 'offer'));
      await viewer.addTrack(FakeJsepTrack('tone'));
      await s.handleAnswer((await viewer.createAnswer()).sdp!);
      expect(pc.hearsPeer, isFalse);
      expect(_sections(offer).single, startsWith('video'));
    });

    test('never offers a sound its capture brings along', () async {
      final pc = _Pc('sharer');
      final offer =
          await leg(pc).createOfferFromStream(_Capture(audio: true));
      expect(_sections(offer), ['video sendonly']);
    });

    test('with its sound track only sends on it', () async {
      final pc = _Pc('sharer'), viewer = _Pc('viewer');
      final s = leg(pc);
      final offer = await s.createOfferFromStream(_Capture(),
          sound: FakeJsepTrack('sound'));
      expect(_sections(offer), ['video sendonly', 'audio sendonly']);
      await viewer.setRemoteDescription(RTCSessionDescription(offer, 'offer'));
      await viewer.addTrack(FakeJsepTrack('tone'));
      await s.handleAnswer((await viewer.createAnswer()).sdp!);
      expect(pc.hearsPeer, isFalse);
    });

    test('takes no picture its viewer adds', () async {
      final pc = _Pc('sharer'), viewer = _Pc('viewer');
      final s = leg(pc);
      final offer = await s.createOfferFromStream(_Capture());
      await viewer.setRemoteDescription(RTCSessionDescription(offer, 'offer'));
      await viewer.addTrack(FakeJsepTrack('junk', kind: 'video'));
      await s.handleAnswer((await viewer.createAnswer()).sdp!);
      expect(pc.live.single.current, TransceiverDirection.SendOnly);
    });

    test('is not offered when its offer would still take sound', () async {
      final pc = _Pc('sharer')..ignoresConstraints = true;
      final s = leg(pc);
      await expectLater(s.createOfferFromStream(_Capture()),
          throwsA(isA<LegHearsPeer>()));
      expect(pc.localApplied, 0);
      expect(pc.closed, isTrue);
    });
  });

  group('a share we watch', () {
    Future<(String, _Pc)> watch(_Pc viewer, {required bool sound}) async {
      final sharer = _Pc('sharer');
      await sharer.addTrack(FakeJsepTrack('screen', kind: 'video'));
      if (sound) await sharer.addTrack(FakeJsepTrack('tone'));
      final offer = await sharer.createOffer();
      await sharer.setLocalDescription(offer);
      final sdp = await leg(viewer).handleOffer(offer.sdp!);
      await sharer.setRemoteDescription(answer(sdp));
      return (sdp, sharer);
    }

    test('is answered without its sound, picture kept', () async {
      final viewer = _Pc('viewer');
      final (sdp, sharer) = await watch(viewer, sound: true);
      expect(_sections(sdp), ['video recvonly', 'audio inactive']);
      expect(viewer.hearsPeer, isFalse);
      expect(sharer.deliversTo(viewer, 'screen'), isTrue);
    });

    test('from an older build, with an empty audio section, still plays',
        () async {
      final viewer = _Pc('viewer');
      final (sdp, sharer) = await watch(viewer, sound: false);
      expect(_sections(sdp), ['video recvonly', 'audio inactive']);
      expect(sharer.deliversTo(viewer, 'screen'), isTrue);
    });

    test('is not answered when its sound cannot be turned off', () async {
      final viewer = _Pc('viewer')..keepsDirections = true;
      await expectLater(
          watch(viewer, sound: true), throwsA(isA<LegHearsPeer>()));
      expect(viewer.localApplied, 0);
      expect(viewer.closed, isTrue);
    });
  });

  group('a general data leg', () {
    late List<_Pc> made;
    WebRtcService service() {
      made = [];
      final s = WebRtcService(
          localPeerId: 'a',
          iceServers: const {'iceServers': <Object>[]},
          newPeerConnection: (_) async {
            final pc = _Pc('me${made.length}');
            made.add(pc);
            return pc;
          });
      return s;
    }

    /// An offer as builds up to 0.15.2 make it: receive-only audio and video
    /// sections beside the data channel, plus [sound] for a modified one.
    Future<(_Pc, String)> theirOffer({bool sound = false}) async {
      final pc = _Pc('peer');
      if (sound) await pc.addTrack(FakeJsepTrack('tone'));
      final offer = await pc.createOffer();
      await pc.setLocalDescription(offer);
      return (pc, offer.sdp!);
    }

    test('offers no media', () async {
      final s = service();
      await s.connectToPeer('b');
      final (type, sdp) = api.sent.single;
      expect(type, 'offer');
      expect(_sections(sdp), isEmpty);
      await s.dispose();
    });

    test('drops an answer that lists media before applying it', () async {
      final s = service();
      await s.connectToPeer('b');
      final far = _Pc('peer');
      await far
          .setRemoteDescription(RTCSessionDescription(api.sent.single.$2, 'offer'));
      final honest = (await far.createAnswer()).sdp!;
      final conn = api.connId!;
      await s.handleSignal('b', 'answer',
          '${honest}m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:x\r\na=sendonly\r\n', conn);
      expect(made.single.remoteApplied, 0);
      await s.handleSignal('b', 'answer', honest, conn);
      expect(made.single.remoteApplied, 1);
      await s.dispose();
    });

    test('answers an older build, its empty sections turned off', () async {
      final s = service();
      final (far, offer) = await theirOffer();
      expect(_sections(offer), ['audio recvonly', 'video recvonly']);
      await s.handleSignal('b', 'offer', offer, 'c1');
      final (type, sdp) = api.sent.single;
      expect(type, 'answer');
      expect(_sections(sdp), ['audio inactive', 'video inactive']);
      await far.setRemoteDescription(answer(sdp));
      expect(made.single.hearsPeer, isFalse);
      await s.dispose();
    });

    test('drops an offer that would send media', () async {
      final s = service();
      final (_, offer) = await theirOffer(sound: true);
      await s.handleSignal('b', 'offer', offer, 'c1');
      expect(made, isEmpty);
      expect(api.sent, isEmpty);
      await s.dispose();
    });

    test('takes no media from a later offer on the same connection', () async {
      final s = service();
      final (far, offer) = await theirOffer();
      await s.handleSignal('b', 'offer', offer, 'c1');
      await far.setRemoteDescription(answer(api.sent.single.$2));
      final applied = made.single.remoteApplied;

      await far.addTrack(FakeJsepTrack('tone'));
      final again = await far.createOffer();
      await s.handleSignal('b', 'offer', again.sdp!, 'c1');
      expect(made.single.remoteApplied, applied);
      expect(api.sent, hasLength(1), reason: 'the offer is not answered');
      expect(made.single.hearsPeer, isFalse);
      await s.dispose();
    });

    test('answers a later offer without media', () async {
      final s = service();
      final (far, offer) = await theirOffer();
      await s.handleSignal('b', 'offer', offer, 'c1');
      await far.setRemoteDescription(answer(api.sent.single.$2));
      final again = await far.createOffer();
      await s.handleSignal('b', 'offer', again.sdp!, 'c1');
      expect(api.sent, hasLength(2));
      expect(_sections(api.sent.last.$2), ['audio inactive', 'video inactive']);
      await s.dispose();
    });

    test('that could only be answered with sound is closed', () async {
      final s = service();
      final (_, offer) = await theirOffer();
      _Pc.nextHearsWhatever = true;
      await s.handleSignal('b', 'offer', offer, 'c1');
      expect(api.sent, isEmpty);
      expect(made.single.localApplied, 0);
      expect(made.single.closed, isTrue);
      await s.dispose();
    });
  });

  for (final kind in ['audio', 'video']) {
    test('no leg is offered while its offer would take $kind', () async {
      for (final leg in SilentLeg.values) {
        final pc = _Pc('me')
          ..offers = 'v=0\r\nm=$kind 9 X 96\r\na=mid:0\r\na=sendrecv\r\n';
        await expectLater(leg.createOffer(pc), throwsA(isA<LegHearsPeer>()));
      }
    });

    test('a data leg turns off $kind it is offered, or is not answered',
        () async {
      final far = _Pc('far');
      await far.addTrack(FakeJsepTrack('t', kind: kind));
      final offer = RTCSessionDescription((await far.createOffer()).sdp, 'offer');
      final me = _Pc('me');
      await me.setRemoteDescription(offer);
      expect(_sections((await SilentLeg.data.createAnswer(me)).sdp!),
          everyElement(endsWith('inactive')));

      final stuck = _Pc('stuck')..keepsDirections = true;
      await stuck.setRemoteDescription(offer);
      await expectLater(SilentLeg.data.createAnswer(stuck),
          throwsA(isA<LegHearsPeer>()));
    });
  }

  group('a description', () {
    String media(String lines, {String kind = 'audio', int port = 9}) =>
        'v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n'
        'm=$kind $port UDP/TLS/RTP/SAVPF 111\r\n$lines';
    const audio = {'audio'};

    test('receives only on a live section that says so', () {
      expect(sdpReceives(media('a=sendrecv\r\n'), audio), isTrue);
      expect(sdpReceives(media('a=recvonly\r\n'), audio), isTrue);
      expect(sdpReceives(media('a=mid:1\r\n'), audio), isTrue,
          reason: 'no direction means sendrecv');
      expect(sdpReceives(media('a=sendonly\r\n'), audio), isFalse);
      expect(sdpReceives(media('a=inactive\r\n'), audio), isFalse);
      expect(sdpReceives(media('a=recvonly\r\n', port: 0), audio), isFalse);
      expect(
          sdpReceives(
              media('a=recvonly\r\na=bundle-only\r\n', port: 0), audio),
          isTrue);
      expect(sdpReceives(media('a=recvonly\r\n', kind: 'video'), audio), isFalse);
      expect(
          sdpReceives(
              '${media('a=recvonly\r\n')}m=video 9 X 96\r\na=inactive\r\n',
              audio),
          isTrue,
          reason: 'not only the last section');
      expect(
          sdpReceives(
              media('a=recvonly\r\n').replaceAll('\r\n', '\n'), audio),
          isTrue);
    });

    test('sends media unless it says it only receives', () {
      for (final kind in ['audio', 'video']) {
        expect(sdpSendsMedia(media('a=sendrecv\r\n', kind: kind)), isTrue);
        expect(sdpSendsMedia(media('a=sendonly\r\n', kind: kind)), isTrue);
        expect(sdpSendsMedia(media('', kind: kind)), isTrue);
        expect(sdpSendsMedia(media('a=recvonly\r\n', kind: kind)), isFalse);
      }
      expect(sdpSendsMedia('v=0\r\nm=application 9 X webrtc\r\n'), isFalse);
    });

    test('lists media whatever its state', () {
      expect(sdpListsMedia(media('a=inactive\r\n', port: 0)), isTrue);
      expect(sdpListsMedia('v=0\r\nm=application 9 X webrtc\r\n'), isFalse);
    });
  });

  test('share and data legs make every description through SilentLeg', () {
    for (final (file, leg, offers, answers) in [
      ('screen_share_service', 'share', 2, 1),
      ('webrtc_service', 'data', 1, 2),
    ]) {
      final src = File('lib/src/core/services/$file.dart').readAsStringSync();
      int count(String re) => RegExp(re).allMatches(src).length;
      expect(count(r'await [^;=]*\.createOffer\('), offers, reason: file);
      expect(count('await SilentLeg\\.$leg\\.createOffer\\('), offers, reason: file);
      expect(count(r'await [^;=]*\.createAnswer\('), answers, reason: file);
      expect(count('await SilentLeg\\.$leg\\.createAnswer\\('), answers,
          reason: file);
    }
  });
}

List<String> _sections(String sdp) => [
      for (final part in sdp.split('m=').skip(1))
        '${part.split(' ').first} ${part.split(' ')[1] == '0' ? 'rejected' : RegExp(r'a=(sendrecv|sendonly|recvonly|inactive)').firstMatch(part)![1]}',
    ];

class _Pc extends FakeJsepPc {
  _Pc(super.name) : hearsWhatever = nextHearsWhatever {
    nextHearsWhatever = false;
  }

  /// The next connection built has [hearsWhatever].
  static bool nextHearsWhatever = false;

  /// A native side whose answers take sound no matter what.
  final bool hearsWhatever;

  /// A native side that asks for sound whatever the constraints say.
  bool ignoresConstraints = false;

  /// A native side that offers this whatever it holds.
  String? offers;

  /// A native side whose transceivers refuse a new direction.
  bool keepsDirections = false;
  int localApplied = 0;

  @override
  Future<RTCSessionDescription> createOffer(
          [Map<String, dynamic>? constraints]) =>
      offers != null
          ? Future.value(RTCSessionDescription(offers, 'offer'))
          : super.createOffer(ignoresConstraints ? null : constraints);

  @override
  Future<RTCSessionDescription> createAnswer(
          [Map<String, dynamic>? constraints]) async =>
      hearsWhatever
          ? RTCSessionDescription(
              'v=0\r\nm=audio 9 X 111\r\na=mid:0\r\na=recvonly\r\n', 'answer')
          : await super.createAnswer(constraints);

  @override
  Future<List<RTCRtpTransceiver>> getTransceivers() async =>
      keepsDirections ? const [] : await super.getTransceivers();

  @override
  Future<void> setLocalDescription(RTCSessionDescription d) {
    localApplied++;
    return super.setLocalDescription(d);
  }

  @override
  Future<RTCDataChannel> createDataChannel(
          String label, RTCDataChannelInit dataChannelDict) async =>
      _Dc();

  @override
  RTCPeerConnectionState? get connectionState => null;

  // No sender parameters to cap: the cap math is not under test here.
  @override
  Future<List<RTCRtpSender>> getSenders() async => const [];
}

class _Capture implements MediaStream {
  _Capture({bool audio = false})
      : _audio = [if (audio) FakeJsepTrack('tap-1')];
  final _video = FakeJsepTrack('screen-1', kind: 'video');
  final List<MediaStreamTrack> _audio;

  @override
  String get id => 'capture';
  @override
  String get ownerTag => 'local';
  @override
  List<MediaStreamTrack> getTracks() => [_video, ..._audio];
  @override
  List<MediaStreamTrack> getVideoTracks() => [_video];
  @override
  List<MediaStreamTrack> getAudioTracks() => _audio;
  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

class _Renderer extends RTCVideoRenderer {
  @override
  Future<void> initialize() async {}
  @override
  set srcObject(MediaStream? stream) {}
  @override
  // ignore: must_call_super
  Future<void> dispose() async {}
}

class _Dc extends RTCDataChannel {
  @override
  dynamic noSuchMethod(Invocation invocation) => null;
  @override
  Future<void> close() async {}
}

class _Api implements RustLibApi {
  /// (signal type, SDP) of every offer and answer sent.
  final sent = <(String, String)>[];
  String? connId;

  @override
  Future<void> crateApiNetworkWebrtcSendSignal(
      {required String peerId,
      required String signalType,
      required String payload,
      required String connId}) async {
    this.connId = connId;
    if (signalType != 'ice') sent.add((signalType, payload));
  }

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}
  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}
