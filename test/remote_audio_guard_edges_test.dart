import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/remote_audio_guard.dart';
import 'package:hollow/src/core/services/remote_track_volume.dart';
import 'package:hollow/src/core/services/sdp_sections.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/vc_pair.dart';

/// Six ways a voice could play, stay silent or hold up a call at the edges of
/// the audio guard, found in review.
class _Pc implements RTCPeerConnection {
  final log = <String>[];

  /// Lists a receiver per audio section of a remote description, named after
  /// the track id it states, as the engine does.
  bool fromSdp = false;
  List<RTCRtpTransceiver> list = [];
  int hop = 0;
  @override
  RTCPeerConnectionState? connectionState =
      RTCPeerConnectionState.RTCPeerConnectionStateConnected;
  @override
  Future<void> setRemoteDescription(RTCSessionDescription d) async {
    log.add('remote');
    if (!fromSdp) return;
    for (final m in RegExp(r'a=mid:(\S+)\r\n(?:(?!m=)[^\r]*\r\n)*?a=msid:\S+ (\S+)')
        .allMatches(d.sdp!)) {
      if (list.any((t) => t.mid == m[1])) continue;
      list.add(_t(m[1]!, m[2]!));
    }
  }
  @override
  Future<void> setLocalDescription(RTCSessionDescription d) async =>
      log.add('local ${d.type}');
  @override
  Future<List<RTCRtpTransceiver>> getTransceivers() async {
    if (hop > 0) await Future<void>.delayed(Duration(milliseconds: hop));
    return list;
  }

  @override
  Future<List<StatsReport>> getStats([MediaStreamTrack? track]) async => [];
  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

FakeJsepTransceiver _t(String mid, String receiverId) =>
    FakeJsepTransceiver(FakeJsepSender('s$mid'), TransceiverDirection.RecvOnly,
        receiver: FakeJsepReceiver(receiverId, 'audio'))
      ..mid = mid;

String _s(String mid, {String port = '9', String extra = ''}) =>
    'm=audio $port X 1\r\na=mid:$mid\r\na=sendonly\r\n${extra}a=ssrc:1$mid cname:x\r\n';
RTCSessionDescription _d(String body, String type) =>
    RTCSessionDescription('v=0\r\n$body', type);

class _SlowPc extends FakeJsepPc {
  _SlowPc() : super('slow');
  @override
  Future<void> close() =>
      Future<void>.delayed(const Duration(milliseconds: 300));
}

/// A cryptor whose key index call fails after native made it.
class _HalfMade extends FakeFrameCryptorFactory {
  @override
  Future<FrameCryptor> createFrameCryptorForRtpReceiver({
    required String participantId,
    required RTCRtpReceiver receiver,
    required Algorithm algorithm,
    required KeyProvider keyProvider,
  }) async {
    final c = await super.createFrameCryptorForRtpReceiver(
        participantId: participantId,
        receiver: receiver,
        algorithm: algorithm,
        keyProvider: keyProvider);
    final h = _Half(c as FakeFrameCryptor, calls);
    made[made.indexOf(c)] = h;
    return h;
  }
}

class _Half extends FakeFrameCryptor {
  _Half(FakeFrameCryptor i, List<String> calls)
      : super(i.name, i.participantId, calls) {
    receiver = i.receiver;
  }
  @override
  Future<bool> setKeyIndex(int index) async =>
      throw PlatformException(code: 'setKeyIndex');
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final wire = WireApi();
  setUpAll(() => RustLib.initMock(api: wire));
  Future<void> ms(int n) => Future<void>.delayed(Duration(milliseconds: n));

  late FrameCryptorService fc;
  late FakeFrameCryptorFactory factory;
  setUp(() async {
    RemoteAudioGuard.settle = const Duration(milliseconds: 20);
    RemoteAudioGuard.settleBeat = const Duration(milliseconds: 5);
    RemoteAudioGuard.unopenedGrace = const Duration(milliseconds: 40);
    RemoteAudioGuard.unopenedBeat = const Duration(milliseconds: 40);
    factory = FakeFrameCryptorFactory();
    fc = FrameCryptorService(factory: factory);
    await fc.init(sharedKey: true);
    await fc.rotateKey(0, Uint8List(32));
  });
  tearDown(() {
    RemoteAudioGuard.debugSilence = null;
    debugSetReceiverVolume = null;
  });

  test('a port only the engine reads as live never reaches it', () async {
    for (final port in ['00', '000', '09', '0x9']) {
      final pc = _Pc();
      final g = RemoteAudioGuard(pc,
          volumeOf: (_) => 0, name: 'p', cryptors: () => fc, log: (_) {});
      final sdp = 'v=0\r\n${_s('0', port: port)}';
      expect(sdpSectionCounts(sdp).live, 1, reason: 'the node counts it live');
      await expectLater(g.setRemote(RTCSessionDescription(sdp, 'offer')),
          throwsFormatException);
      g.close();
      expect(pc.log, isEmpty, reason: port);
    }
  });

  test('two sections under one track id never share a decryptor or a level', () async {
    final levels = <RTCRtpReceiver, double>{};
    final pc = _Pc()..fromSdp = true;
    RemoteAudioGuard.debugSilence = (_, mids) async {
      for (final t in pc.list) {
        if (mids.contains(t.mid)) levels[t.receiver] = 0;
      }
    };
    // Native sets every receiver of the connection with that id.
    debugSetReceiverVolume = (v, r) async {
      for (final t in pc.list) {
        if (t.receiver.receiverId == r.receiverId) levels[t.receiver] = v;
      }
    };
    final g = RemoteAudioGuard(pc,
        volumeOf: (_) => 1, name: 'p', cryptors: () => fc, log: (_) {});
    await g.setRemote(_d(
        '${_s('1', extra: 'a=msid:s x\r\n')}'
        '${_s('2', extra: 'a=msid:other x\r\n')}',
        'offer'));
    expect(pc.list, hasLength(2));
    await fc.rebindReceiver('p', pc.list.first.receiver, kind: 'audio', fresh: true);
    await ms(100);
    final open = [
      for (final t in pc.list)
        if (levels[t.receiver]! > 0) t.mid,
    ];
    expect(open, ['1'], reason: 'only section 1 has a decryptor');
    // A section added later states the id of one that is there.
    await g.setRemote(_d(
        '${_s('1')}${_s('2')}${_s('3', extra: 'a=msid:s x\r\n')}', 'offer'));
    g.close();
    expect({for (final t in pc.list) t.receiver.receiverId}, hasLength(3));
  });

  test('a volume slider in motion does not hold up an answer', () async {
    final pc = _Pc()
      ..list = [_t('0', 'r0')]
      ..hop = 20;
    RemoteAudioGuard.debugSilence = (_, _) async {};
    debugSetReceiverVolume = (_, _) async {};
    final g = RemoteAudioGuard(pc,
        volumeOf: (_) => 1, name: 'p', cryptors: () => fc, log: (_) {});
    await g.setRemote(_d(_s('0'), 'offer'));
    final drag = Timer.periodic(
        const Duration(milliseconds: 8), (_) => unawaited(g.refreshVolumes()));
    var applied = false;
    unawaited(g.setRemote(_d(_s('0'), 'offer')).then((_) => applied = true));
    await ms(1500);
    final whileDragging = applied;
    drag.cancel();
    await ms(200);
    expect(applied, isTrue);
    g.close();
    expect(whileDragging, isTrue, reason: 'no answer for as long as the drag');
  });

  test('a decryptor that fails halfway is not left on the receiver', () async {
    final half = _HalfMade();
    final f = FrameCryptorService(factory: half);
    await f.init(sharedKey: true);
    await f.rotateKey(0, Uint8List(32));
    final pc = _Pc()..list = [_t('0', 'r0')];
    RemoteAudioGuard.debugSilence = (_, _) async {};
    debugSetReceiverVolume = (_, _) async {};
    late RemoteAudioGuard g;
    g = RemoteAudioGuard(pc, volumeOf: (_) => 1, name: 'p', cryptors: () => f,
        onUnopened: (_) => unawaited(f.rebindReceiver('p', pc.list.first.receiver,
            kind: 'audio', fresh: true)),
        log: (_) {});
    await g.setRemote(_d(_s('0'), 'offer'));
    await ms(600);
    g.close();
    expect(half.made.where((c) => !c.disposed).length, lessThanOrEqualTo(1),
        reason: 'one more per beat, for as long as the call lasts');
  });

  test('a raise that fails once is tried again', () async {
    final pc = _Pc()..list = [_t('0', 'r0')];
    var native = 0.0, fails = 1;
    RemoteAudioGuard.debugSilence = (_, _) async => native = 0;
    debugSetReceiverVolume = (v, _) async {
      if (v > 0 && fails-- > 0) throw PlatformException(code: 'setVolume');
      native = v;
    };
    final g = RemoteAudioGuard(pc,
        volumeOf: (_) => 1, name: 'p', cryptors: () => fc, log: (_) {});
    await g.setRemote(_d(_s('0'), 'offer'));
    await fc.rebindReceiver('p', pc.list.first.receiver, kind: 'audio');
    await ms(1500);
    g.close();
    expect(native, 1.0, reason: 'silent until something else asks');
  });

  test('a level that will not go down is asked for again', () async {
    final pc = _Pc()..list = [_t('0', 'r0')];
    var native = 0.0, wanted = 1.0, fails = 0;
    RemoteAudioGuard.debugSilence = (_, _) async => native = 0;
    debugSetReceiverVolume = (v, _) async {
      if (v == 0 && fails-- > 0) throw PlatformException(code: 'setVolume');
      native = v;
    };
    final g = RemoteAudioGuard(pc,
        volumeOf: (_) => wanted, name: 'p', cryptors: () => fc, log: (_) {});
    await g.setRemote(_d(_s('0'), 'offer'));
    await fc.rebindReceiver('p', pc.list.first.receiver, kind: 'audio');
    await ms(100);
    expect(native, 1.0);
    wanted = 0;
    fails = 2;
    expect(await g.refreshVolumes(), isFalse);
    await ms(200);
    g.close();
    expect(native, 0.0, reason: 'deafened, and still heard');
  });

  test('a closed leg asks no more for a level it did not take', () async {
    final pc = _Pc()..list = [_t('0', 'r0')];
    var calls = 0;
    RemoteAudioGuard.debugSilence = (_, _) async {};
    debugSetReceiverVolume = (_, _) async {
      calls++;
      throw PlatformException(code: 'setVolume');
    };
    final g = RemoteAudioGuard(pc,
        volumeOf: (_) => 1, name: 'p', cryptors: () => fc, log: (_) {});
    await g.setRemote(_d(_s('0'), 'offer'));
    await fc.rebindReceiver('p', pc.list.first.receiver, kind: 'audio');
    await ms(100);
    g.close();
    final before = calls;
    expect(before, greaterThan(0));
    await ms(150);
    expect(calls, before);
  });

  test('a raise on its way lands before the next description', () async {
    final pc = _Pc()..list = [_t('0', 'r0')];
    Completer<void>? hold;
    RemoteAudioGuard.debugSilence = (_, _) async {};
    debugSetReceiverVolume = (v, _) async {
      await hold?.future;
      pc.log.add('volume $v');
    };
    final g = RemoteAudioGuard(pc,
        volumeOf: (_) => 1, name: 'p', cryptors: () => fc, log: (_) {});
    await g.setRemote(_d(_s('0'), 'offer'));
    await fc.rebindReceiver('p', pc.list.first.receiver, kind: 'audio');
    await ms(100);
    pc.log.clear();
    hold = Completer();
    unawaited(g.refreshVolumes());
    await pumpEventQueue();
    // It takes the sender's name away: a raise after it opens the default.
    final next = g.setRemote(
        RTCSessionDescription(_d(_s('0'), 'offer').sdp!.replaceFirst('sendonly', 'inactive'), 'offer'));
    await pumpEventQueue();
    hold.complete();
    await next;
    await ms(20);
    g.close();
    expect(pc.log.take(2), ['volume 1.0', 'remote']);
  });

  test('a decryptor that sits before its section is listed settles too',
      () async {
    RemoteAudioGuard.settle = const Duration(milliseconds: 200);
    final pc = _Pc()
      ..list = [_t('0', 'r0')]
      ..hop = 30;
    var native = 0.0;
    RemoteAudioGuard.debugSilence = (_, _) async => native = 0;
    debugSetReceiverVolume = (v, _) async => native = v;
    final g = RemoteAudioGuard(pc,
        volumeOf: (_) => 1, name: 'p', cryptors: () => fc, log: (_) {});
    await g.setRemote(_d(_s('0'), 'offer'));
    await fc.rebindReceiver('p', pc.list.first.receiver, kind: 'audio');
    await ms(120);
    expect(native, 0.0, reason: 'what the jitter buffer held plays');
    await ms(300);
    g.close();
    expect(native, 1.0);
  });

  test('leaving a room deafened stays silent to the end', () async {
    mockNativeMic();
    FakeJsepPc.modelReceivers = true;
    addTearDown(() => FakeJsepPc.modelReceivers = false);
    wire.fromOf = (to) => to == 'a' ? 'b' : 'a';
    final levels = <String, double>{};
    RemoteAudioGuard.debugSilence = (pc, mids) async {
      for (final t in (pc as FakeJsepPc).live) {
        if (mids.contains(t.mid)) levels[t.receiver.receiverId] = 0;
      }
    };
    debugSetReceiverVolume = (v, r) async => levels[r.receiverId] = v;
    final built = <FakeJsepPc>[];
    final a = newMember('a', built), b = newMember('b', built);
    for (final m in [a, b]) {
      await m.startAudio('srv', 'vc');
      m.frameCryptor = FrameCryptorService(factory: FakeFrameCryptorFactory());
      await m.frameCryptor!.init(sharedKey: true);
      await m.setSframeKey(1, Uint8List(32));
    }
    a.debugAdoptPeer('b2', _SlowPc());
    await a.connectToPeer('b');
    await pump(wire, {'a': a, 'b': b});
    await ms(100);
    await a.setDeafened(true);
    final loud = <double>[];
    debugSetReceiverVolume = (v, r) async {
      if (v > 0) loud.add(v);
      levels[r.receiverId] = v;
    };
    // A heal is under way as we leave, and another leg is slow to close.
    await a.rebindReceiversFor('b');
    await a.closeAll();
    await b.closeAll();
    expect(loud, isEmpty, reason: 'heard at $loud on the way out');
  });

  test('a pass under way as the call ends raises nothing', () async {
    final pc = _Pc()..list = [_t('0', 'r0'), _t('1', 'r1')];
    final loud = <double>[];
    var wanted = 0.0;
    RemoteAudioGuard.debugSilence = (_, _) async {};
    final f = OpensEveryVoice();
    debugSetReceiverVolume = (v, _) async {
      if (v > 0) loud.add(v);
      await ms(20);
    };
    final g = RemoteAudioGuard(pc,
        volumeOf: (_) => wanted, name: 'p', cryptors: () => f, log: (_) {});
    wanted = 0.5;
    await g.setRemote(_d('${_s('0')}${_s('1')}', 'offer'));
    await ms(100);
    loud.clear();
    wanted = 0;
    unawaited(g.refreshVolumes());
    await ms(5);
    g.close();
    // The next session starts at full volume.
    wanted = 1;
    await ms(100);
    expect(loud, isEmpty);
  });

  test('a newer offer keeps its leg when the one it replaced fails', () async {
    mockNativeMic();
    final built = <FakeJsepPc>[];
    wire.fromOf = (to) => to == 'a' ? 'b' : 'a';
    final a = newMember('a', built), b = newMember('b', built);
    for (final m in [a, b]) {
      await m.startAudio('srv', 'vc');
    }
    wire.queue.clear();
    await b.connectToPeer('a');
    final offer = wire.queue.lastWhere((m) => m.type == 'sdp_offer').payload;
    built.clear();
    // Native holds the first silence until the second offer took the leg.
    final hold = Completer<void>();
    var held = false;
    RemoteAudioGuard.debugSilence = (_, _) async {
      if (held) return;
      held = true;
      await hold.future;
      throw PlatformException(code: 'closed');
    };
    final first = a.handleSignal('b', 'sdp_offer', offer, 'srv', 'vc');
    final failed = expectLater(first, throwsA(anything));
    await ms(100);
    expect(held, isTrue);
    await a.handleSignal('b', 'sdp_offer', offer, 'srv', 'vc');
    hold.complete();
    await failed;
    expect(built, hasLength(2));
    expect([for (final p in built) p.closed], [true, false],
        reason: 'the failed offer closed the leg that replaced it');
    await a.closeAll();
    await b.closeAll();
  });
}
