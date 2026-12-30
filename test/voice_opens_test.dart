import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/remote_audio_guard.dart';
import 'package:hollow/src/core/services/remote_track_volume.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/vc_pair.dart';

/// One voice on a connected leg: what its section plays at, natively.
class _Leg implements RTCPeerConnection {
  final receiver = FakeJsepReceiver('r0', 'audio');
  double native = 1.0;
  bool up = true, gone = false;

  /// How long what plays now waited in the jitter buffer; null = no figures.
  Duration? Function()? waited;
  bool statsHang = false, statsThrow = false;
  double _delay = 0, _emitted = 0;

  @override
  Future<List<StatsReport>> getStats([MediaStreamTrack? track]) async {
    if (statsHang) return Completer<List<StatsReport>>().future;
    if (statsThrow) throw PlatformException(code: 'gone');
    final w = waited?.call();
    if (w == null) return [];
    _emitted += 480;
    _delay += 480 * w.inMicroseconds / 1e6;
    return [
      StatsReport('other', 'inbound-rtp', 0, {
        'kind': 'audio', 'mid': '7',
        'jitterBufferDelay': 0, 'jitterBufferEmittedCount': _emitted,
      }),
      StatsReport('in', 'inbound-rtp', 0, {
        'kind': 'audio', 'mid': '0',
        'jitterBufferDelay': _delay, 'jitterBufferEmittedCount': _emitted,
      }),
    ];
  }

  @override
  RTCPeerConnectionState? get connectionState => up
      ? RTCPeerConnectionState.RTCPeerConnectionStateConnected
      : RTCPeerConnectionState.RTCPeerConnectionStateConnecting;

  @override
  Future<void> setRemoteDescription(RTCSessionDescription d) async {}

  @override
  Future<List<RTCRtpTransceiver>> getTransceivers() async {
    if (gone) throw StateError('closed');
    return [
      FakeJsepTransceiver(FakeJsepSender('s0'), TransceiverDirection.RecvOnly,
          receiver: receiver)
        ..mid = '0',
    ];
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

/// A decryptor whose going and coming can fail or hang.
class _Factory extends FakeFrameCryptorFactory {
  /// The level the section plays at when a decryptor goes or is made.
  double Function()? level;
  final levelsWithoutDecryptor = <double>[];
  bool dropThrows = false;
  Completer<void>? holdMake;

  @override
  Future<FrameCryptor> createFrameCryptorForRtpReceiver({
    required String participantId,
    required RTCRtpReceiver receiver,
    required Algorithm algorithm,
    required KeyProvider keyProvider,
  }) async {
    levelsWithoutDecryptor.add(level?.call() ?? 0);
    await holdMake?.future;
    final c = await super.createFrameCryptorForRtpReceiver(
        participantId: participantId,
        receiver: receiver,
        algorithm: algorithm,
        keyProvider: keyProvider);
    return _Cryptor(c as FakeFrameCryptor, this);
  }
}

class _Cryptor extends FakeFrameCryptor {
  _Cryptor(this.inner, this.f) : super(inner.name, inner.participantId, f.calls) {
    receiver = inner.receiver;
    f.made[f.made.indexOf(inner)] = this;
  }
  final FakeFrameCryptor inner;
  final _Factory f;

  @override
  Future<bool> setEnabled(bool enabled) async {
    if (!enabled) {
      f.levelsWithoutDecryptor.add(f.level?.call() ?? 0);
      if (f.dropThrows) throw PlatformException(code: 'gone');
    }
    return super.setEnabled(enabled);
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final wire = WireApi();
  setUpAll(() => RustLib.initMock(api: wire));

  late _Leg leg;
  late _Factory factory;
  late FrameCryptorService fc;
  late RemoteAudioGuard guard;
  late double wanted;
  late List<String> log;
  late List<bool> asked;
  Object? silenceFails;
  Completer<void>? holdSilence;

  setUp(() async {
    // Windows a busy machine still looks into while they run.
    RemoteAudioGuard.unopenedGrace = const Duration(milliseconds: 150);
    RemoteAudioGuard.unopenedBeat = const Duration(milliseconds: 60);
    RemoteAudioGuard.settle = const Duration(milliseconds: 150);
    RemoteAudioGuard.settleBeat = const Duration(milliseconds: 10);
    RemoteAudioGuard.settleAtMost = const Duration(milliseconds: 600);
    wanted = 1.0;
    log = [];
    asked = [];
    silenceFails = holdSilence = null;
    leg = _Leg();
    factory = _Factory()..level = () => leg.native;
    fc = FrameCryptorService(factory: factory);
    await fc.init(sharedKey: true);
    RemoteAudioGuard.debugSilence = (_, _) async {
      await holdSilence?.future;
      if (silenceFails != null) throw silenceFails!;
      leg.native = 0;
    };
    debugSetReceiverVolume = (v, _) async => leg.native = v;
    guard = RemoteAudioGuard(leg,
        volumeOf: (_) => wanted,
        name: 'p',
        cryptors: () => fc,
        onUnopened: asked.add,
        log: log.add);
  });
  tearDown(() {
    guard.close();
    RemoteAudioGuard.debugSilence = null;
    debugSetReceiverVolume = null;
    RemoteAudioGuard.unopenedGrace = const Duration(seconds: 3);
    RemoteAudioGuard.unopenedBeat = const Duration(seconds: 6);
    RemoteAudioGuard.settle = const Duration(milliseconds: 200);
    RemoteAudioGuard.settleBeat = const Duration(milliseconds: 100);
    RemoteAudioGuard.settleAtMost = const Duration(seconds: 2);
  });

  Future<void> theyOffer() => guard.setRemote(RTCSessionDescription(
      'v=0\r\nm=audio 9 X 1\r\na=mid:0\r\na=sendonly\r\na=ssrc:7 cname:x\r\n',
      'offer'));
  Future<void> key() => fc.rotateKey(0, Uint8List(32));
  Future<SframeBind> bind() =>
      fc.rebindReceiver('p', leg.receiver, kind: 'audio', fresh: true);
  Future<void> ms(int n) => Future<void>.delayed(Duration(milliseconds: n));

  /// A busy machine reaches the result late, so the wait is for the result.
  Future<void> until(bool Function() done) async {
    for (var i = 0; i < 500 && !done(); i++) {
      await ms(10);
    }
  }

  Future<void> plays({double at = 1.0, String? reason}) async {
    await until(() => leg.native == at);
    expect(leg.native, at, reason: reason);
  }

  test('a voice plays once its decryptor sits, not before', () async {
    await key();
    await theyOffer();
    await ms(20);
    expect(leg.native, 0);
    await bind();
    await plays();
  });

  test('sound that came in without a decryptor is over before it plays',
      () async {
    await key();
    await theyOffer();
    await bind();
    await guard.refreshVolumes();
    expect(leg.native, 0, reason: 'the jitter buffer still holds noise');
    await plays();
  });

  group('a deep jitter buffer', () {
    test('keeps the voice silent until it has played out', () async {
      await key();
      await theyOffer();
      // After an ICE restart the engine holds 300 ms: what plays now came in
      // that long ago, before the decryptor sat.
      leg.waited = () => const Duration(milliseconds: 300);
      await bind();
      await ms(200);
      expect(leg.native, 0, reason: 'sound from before the decryptor plays');
      await plays();
    });

    test('a remake during the wait starts it over', () async {
      await key();
      await theyOffer();
      leg.waited = () => const Duration(milliseconds: 300);
      await bind();
      await ms(200);
      await bind();
      await ms(200);
      expect(leg.native, 0, reason: 'the first wait ended the second one');
      await plays();
    });

    test('never keeps it silent past the limit', () async {
      await key();
      await theyOffer();
      leg.waited = () => const Duration(seconds: 30);
      await bind();
      await ms(400);
      expect(leg.native, 0);
      await plays();
    });

    test('is not waited for when the engine gives no figures', () async {
      await key();
      await theyOffer();
      RemoteAudioGuard.settle = const Duration(milliseconds: 500);
      for (final stats in ['empty', 'throws', 'never answers']) {
        leg.statsThrow = stats == 'throws';
        leg.statsHang = stats == 'never answers';
        await bind();
        await ms(100);
        expect(leg.native, 0, reason: stats);
        await plays(reason: stats);
      }
    });
  });

  test('a decryptor on another receiver opens nothing here', () async {
    await key();
    await theyOffer();
    await fc.rebindReceiver('p', FakeJsepReceiver('r9', 'audio'), kind: 'audio');
    await ms(400);
    expect(leg.native, 0);
  });

  test('a leg still connecting does not wait for that', () async {
    leg.up = false;
    await key();
    await theyOffer();
    await bind();
    await pumpEventQueue();
    expect(leg.native, 1.0);
  });

  test('it is silent in the engine while a decryptor is remade', () async {
    await key();
    await theyOffer();
    await bind();
    await plays();
    factory.levelsWithoutDecryptor.clear();
    for (final remake in [
      bind,
      () async {
        await fc.disableReceiver('p');
        await fc.enableForReceiver('p', leg.receiver);
      },
    ]) {
      await remake();
      expect(factory.levelsWithoutDecryptor, everyElement(0.0));
      await plays();
    }
    expect(factory.made.where((c) => !c.disposed), hasLength(1));
  });

  group('never left silent', () {
    setUp(() async {
      await key();
      await theyOffer();
      await bind();
      await plays();
    });

    test('a decryptor that cannot be made, then can', () async {
      factory.failReceivers = true;
      expect(await bind(), SframeBind.failed);
      await until(() => asked.length > 1);
      expect(leg.native, 0);
      expect(asked.length, greaterThan(1), reason: 'nobody was asked again');
      expect(asked, everyElement(isTrue));
      expect(log.where((l) => l.contains('could not be made')), hasLength(1));
      factory.failReceivers = false;
      await bind();
      await plays();
      final n = asked.length;
      await ms(200);
      expect(asked, hasLength(n), reason: 'asked on after it opened');
    });

    test('a remake whose drop throws', () async {
      factory.dropThrows = true;
      await bind();
      await plays();
    });

    test('a remake whose silence fails', () async {
      silenceFails = PlatformException(code: 'silenceReceivers');
      await bind();
      await plays();
    });

    test('a remake whose silence never answers', () async {
      holdSilence = Completer();
      await bind();
      await plays();
      holdSilence!.complete();
    });

    test('a heal during a heal', () async {
      factory.holdMake = Completer();
      final both = Future.wait([bind(), bind()]);
      await ms(20);
      expect(leg.native, 0);
      factory.holdMake!.complete();
      await both;
      await plays();
      expect(factory.made.where((c) => !c.disposed), hasLength(1));
    });

    test('deafen turned on and off during a remake', () async {
      factory.holdMake = Completer();
      final remake = bind();
      await ms(10);
      wanted = 0;
      await guard.refreshVolumes();
      wanted = 0.5;
      await guard.refreshVolumes();
      expect(leg.native, 0);
      factory.holdMake!.complete();
      await remake;
      await plays(at: 0.5);
    });

    test('deafen turned on during a remake holds after it', () async {
      factory.holdMake = Completer();
      final remake = bind();
      await ms(10);
      wanted = 0;
      await guard.refreshVolumes();
      factory.holdMake!.complete();
      await remake;
      await ms(400);
      expect(leg.native, 0);
      wanted = 1;
      await guard.refreshVolumes();
      expect(leg.native, 1.0);
    });

    test('a decryptor dropped while the last one settles', () async {
      await bind();
      await ms(10);
      await bind();
      await plays();
    });

    test('a leg closed during a remake asks and plays nothing more', () async {
      factory.failReceivers = true;
      await bind();
      guard.close();
      leg.gone = true;
      factory.failReceivers = false;
      await bind();
      await ms(400);
      expect(leg.native, 0);
      expect(asked, isEmpty);
      expect(log, isEmpty);
    });

    test('a closed leg is never raised again', () async {
      guard.close();
      leg.native = 0;
      guard.onOpened('r0');
      await guard.refreshVolumes();
      await ms(400);
      expect(leg.native, 0);
    });

    test('a newer leg under the same name keeps its place', () async {
      // The watch for a silent voice would take the name again.
      RemoteAudioGuard.unopenedGrace = const Duration(seconds: 30);
      final leg2 = _Leg();
      final guard2 = RemoteAudioGuard(leg2,
          volumeOf: (_) => 1, name: 'p', cryptors: () => fc, log: (_) {});
      debugSetReceiverVolume = (v, r) async =>
          (identical(r, leg2.receiver) ? leg2 : leg).native = v;
      await guard2.setRemote(RTCSessionDescription(
          'v=0\r\nm=audio 9 X 1\r\na=mid:0\r\na=sendonly\r\n', 'offer'));
      leg2.native = 0;
      // The old one closes after the new one took the name.
      guard.close();
      await fc.rebindReceiver('p', leg2.receiver, kind: 'audio', fresh: true);
      await until(() => leg2.native == 1.0);
      expect(leg2.native, 1.0, reason: 'the new leg never heard it opened');
      guard2.close();
    });
  });

  test('no key yet: silent, asked for, said once, then heard', () async {
    fc = FrameCryptorService(factory: factory);
    await fc.init(sharedKey: true);
    await theyOffer();
    await until(() => asked.isNotEmpty);
    expect(leg.native, 0);
    expect(asked, isNotEmpty);
    expect(asked, everyElement(isFalse));
    expect(log.where((l) => l.contains('no key')), hasLength(1));
    await key();
    await bind();
    await plays();
  });

  test('a share leg gets it with its own name and nothing else', () async {
    var open = false;
    final share = RemoteAudioGuard(leg,
        volumeOf: (_) => open ? 0.8 : 0,
        name: 'screen:p',
        cryptors: () => fc,
        log: (_) {});
    await key();
    await share.setRemote(RTCSessionDescription(
        'v=0\r\nm=audio 9 X 1\r\na=mid:0\r\na=sendonly\r\na=ssrc:7 cname:x\r\n',
        'offer'));
    open = true;
    await share.refreshVolumes();
    expect(leg.native, 0, reason: 'no decryptor of the share\'s own');
    await fc.rebindReceiver('screen:p', leg.receiver, kind: 'audio');
    await plays(at: 0.8);
    open = false;
    await share.refreshVolumes();
    expect(leg.native, 0);
    share.close();
  });

  group('in the app', () {
    final volumes = <String, double>{};
    setUp(() {
      mockNativeMic();
      FakeJsepPc.modelReceivers = true;
      wire.queue.clear();
      wire.sent.clear();
      volumes.clear();
      wire.fromOf = (to) => to == 'a' ? 'b' : 'a';
      RemoteAudioGuard.debugSilence = (pc, mids) async {
        for (final t in (pc as FakeJsepPc).live) {
          if (mids.contains(t.mid)) volumes[t.receiver.receiverId] = 0;
        }
      };
      debugSetReceiverVolume =
          (v, r) async => volumes[r.receiverId] = v;
    });
    tearDown(() => FakeJsepPc.modelReceivers = false);

    double? heard(FakeJsepPc pc) => volumes[pc.live
        .firstWhere((t) =>
            t.current == TransceiverDirection.SendRecv ||
            t.current == TransceiverDirection.RecvOnly)
        .receiver
        .receiverId];

    test('a room joined before its key is silent, then heard', () async {
      final built = <FakeJsepPc>[];
      final members = <String, VoiceChannelService>{};
      final f = <String, FakeFrameCryptorFactory>{};
      var keyless = 0;
      for (final id in ['a', 'b']) {
        final svc = members[id] = newMember(id, built);
        await svc.startAudio('srv', 'vc');
        svc.onVoiceKeyless = () => keyless++;
        svc.frameCryptor = FrameCryptorService(
            factory: f[id] = FakeFrameCryptorFactory());
        await svc.frameCryptor!.init(sharedKey: true);
      }
      await members['a']!.connectToPeer('b');
      await pump(wire, members);
      final a = built.lastWhere((p) => p.name.startsWith('a#'));
      expect(heard(a), 0);
      await until(() => keyless > 0);
      expect(keyless, greaterThan(0), reason: 'nobody was told');
      await members['a']!.setSframeKey(1, Uint8List(32));
      await until(() => heard(a) == 1.0);
      expect(heard(a), 1.0);

      // A decryptor that cannot be made reaches the ladder, and is retried.
      final failing = <FrameCryptorState>[];
      members['a']!.frameCryptor!.onCryptorStateChanged =
          (_, _, rx, st) => rx ? failing.add(st) : null;
      f['a']!.failReceivers = true;
      await members['a']!.rebindReceiversFor('b');
      await until(() => failing.isNotEmpty);
      expect(heard(a), 0);
      expect(failing, isNotEmpty);
      expect(failing.every(FrameCryptorService.isFailureState), isTrue);
      f['a']!.failReceivers = false;
      await until(() => heard(a) == 1.0);
      expect(heard(a), 1.0, reason: 'the ladder gives up, the beat must not');
      for (final m in members.values) {
        await m.closeAll();
      }
    });

    test('a room whose key native refuses is heard once one goes on', () async {
      final built = <FakeJsepPc>[];
      final members = <String, VoiceChannelService>{};
      final f = <String, FakeFrameCryptorFactory>{};
      var keyless = 0;
      for (final id in ['a', 'b']) {
        final svc = members[id] = newMember(id, built);
        await svc.startAudio('srv', 'vc');
        svc.onVoiceKeyless = () => keyless++;
        svc.frameCryptor = FrameCryptorService(
            factory: f[id] = FakeFrameCryptorFactory());
        await svc.frameCryptor!.init(sharedKey: true);
      }
      await members['a']!.connectToPeer('b');
      await pump(wire, members);
      final a = built.lastWhere((p) => p.name.startsWith('a#'));
      Future<void> key(int epoch, {bool refused = false}) async {
        f['a']!.keys.fail = refused;
        final set = members['a']!.setSframeKey(epoch, Uint8List(32));
        refused ? await expectLater(set, throwsStateError) : await set;
        await ms(400);
      }

      await key(1, refused: true);
      expect(heard(a), 0, reason: 'nothing opens it');
      expect(keyless, greaterThan(0), reason: 'and it goes on asking');
      await key(1);
      expect(heard(a), 1.0);
      await key(2, refused: true);
      expect(heard(a), 1.0, reason: 'the key before still opens it');
      await key(2);
      expect(heard(a), 1.0);
      expect(members['a']!.frameCryptor!.currentKeyIndex, 2);
      for (final m in members.values) {
        await m.closeAll();
      }
    });

    test('a call whose decryptor cannot be made asks for its key and retries',
        () async {
      final f = FakeFrameCryptorFactory();
      final svc = VoiceService(localPeerId: 'a', iceServers: const {})
        ..debugCryptorFactory = f;
      final pc = FakeJsepPc('a'), far = FakeJsepPc('b');
      final stream = await navigator.mediaDevices
          .getUserMedia({'audio': true, 'video': false});
      await pc.addTrack(stream.getAudioTracks().first, stream);
      await far.addTrack(FakeJsepTrack('t'), FakeJsepStream('s'));
      svc.debugAdoptPeerConnection(pc,
          callId: 'c1', localStream: stream, peerId: 'peer');
      var asks = 0;
      svc.onSframeHealNeeded = () => asks++;
      final offer = await far.createOffer();
      await far.setLocalDescription(offer);
      await svc.handleRenegotiationOffer(offer.sdp!);
      f.failReceivers = true;
      await svc.setSframeKey('peer', Uint8List(32));
      await until(() => asks > 0);
      expect(heard(pc), 0);
      expect(asks, greaterThan(0));
      f.failReceivers = false;
      await until(() => heard(pc) == 1.0);
      expect(heard(pc), 1.0);
      await svc.endCall();
    });
  });
}
