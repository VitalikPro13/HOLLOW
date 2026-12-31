import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';

/// The 1:1 twin of vc_mic_swap_serial_test: two interleaved mic re-captures
/// (a quick noise suppression off/on) must leave the call one mic sender,
/// never two the peer hears at once (#176).

class _Api implements RustLibApi {
  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _FakeTrack implements MediaStreamTrack {
  _FakeTrack(this.id);

  @override
  final String id;

  @override
  String? get kind => 'audio';

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

class _FakeStream implements MediaStream {
  _FakeStream(this.track);

  final _FakeTrack track;

  @override
  List<MediaStreamTrack> getAudioTracks() => [track];

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

var _senderIds = 0;

class _FakeSender implements RTCRtpSender {
  _FakeSender(this.track) : senderId = 'sender-${_senderIds++}';

  @override
  final MediaStreamTrack? track;

  @override
  final String senderId;

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

class _FakeTransceiver implements RTCRtpTransceiver {
  _FakeTransceiver(this.sender, this.current);

  @override
  final RTCRtpSender sender;
  TransceiverDirection current;
  bool stopped = false;

  @override
  Future<TransceiverDirection?> getCurrentDirection() async => current;

  @override
  Future<void> stop() async => stopped = true;

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

class _FakePc implements RTCPeerConnection {
  _FakePc() {
    sections.add(_FakeTransceiver(live.first, TransceiverDirection.SendRecv));
  }

  final live = <_FakeSender>[_FakeSender(_FakeTrack('mic-0'))];
  final sections = <_FakeTransceiver>[];
  int statsCalls = 0;
  Completer<void>? statsGate;

  @override
  Future<List<StatsReport>> getStats([MediaStreamTrack? track]) async {
    statsCalls++;
    final gate = statsGate;
    if (gate != null) await gate.future;
    return const [];
  }

  @override
  Future<List<RTCRtpTransceiver>> getTransceivers() async {
    await _hop();
    return List.of(sections.where((t) => !t.stopped));
  }

  Future<void> _hop() => Future<void>.delayed(const Duration(milliseconds: 5));

  @override
  Future<List<RTCRtpSender>> getSenders() async {
    await _hop();
    return List.of(live);
  }

  @override
  Future<bool> removeTrack(RTCRtpSender sender) async {
    await _hop();
    return live.remove(sender);
  }

  @override
  Future<RTCRtpSender> addTrack(MediaStreamTrack track,
      [MediaStream? stream]) async {
    await _hop();
    final s = _FakeSender(track);
    live.add(s);
    sections.add(_FakeTransceiver(s, TransceiverDirection.SendOnly));
    return s;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => RustLib.initMock(api: _Api()));

  const webrtc = MethodChannel('FlutterWebRTC.Method');
  var captures = 0;
  Completer<void>? gumGate;
  final calls = <String>[];

  setUp(() {
    captures = 0;
    gumGate = null;
    calls.clear();
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(webrtc, (call) async {
      calls.add('${call.method} ${call.arguments}');
      switch (call.method) {
        case 'getUserMedia':
          final n = ++captures;
          final gate = gumGate;
          if (gate != null) await gate.future;
          return {
            'streamId': 'mic-$n',
            'audioTracks': [
              {'id': 'mic-$n', 'label': 'mic', 'kind': 'audio', 'enabled': true},
            ],
            'videoTracks': [],
          };
        case 'setVoiceChain':
          return true;
      }
      return null;
    });
  });

  tearDown(() {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(webrtc, null);
  });

  test('a quick off then on leaves the call exactly one mic sender', () async {
    final svc = VoiceService(localPeerId: 'me', iceServers: const {})
      ..debugCryptorFactory = FakeFrameCryptorFactory();
    final pc = _FakePc();
    svc.debugAdoptPeerConnection(pc,
        localStream: _FakeStream(_FakeTrack('mic-0')));

    final swapped = await Future.wait([
      svc.updateNoiseSuppression(false),
      svc.updateNoiseSuppression(true),
    ]);

    expect(swapped, [true, true]);
    expect(pc.live.length, 1,
        reason: 'two live mic senders = the peer hears us twice');
    expect(pc.live.single.track!.id, 'mic-$captures');
  });

  test('a speaking poll slower than its beat never runs twice at once',
      () async {
    final svc = VoiceService(localPeerId: 'me', iceServers: const {})
      ..debugCryptorFactory = FakeFrameCryptorFactory();
    final pc = _FakePc()..statsGate = Completer<void>();
    svc.debugAdoptPeerConnection(pc);

    final first = svc.debugPollVad();
    await pumpEventQueue();
    final second = svc.debugPollVad();
    await pumpEventQueue();
    expect(pc.statsCalls, 1, reason: 'the beat that lands mid-poll is skipped');

    pc.statsGate!.complete();
    await first;
    await second;
    await svc.debugPollVad();
    expect(pc.statsCalls, 2);
  });

  test('a re-capture whose call is replaced during the capture lets the new mic go',
      () async {
    final svc = VoiceService(localPeerId: 'me', iceServers: const {})
      ..debugCryptorFactory = FakeFrameCryptorFactory();
    svc.debugAdoptPeerConnection(_FakePc(),
        localStream: _FakeStream(_FakeTrack('mic-0')));
    gumGate = Completer<void>();
    final swap = svc.updateNoiseSuppression(false);
    while (captures < 1) {
      await Future<void>.delayed(const Duration(milliseconds: 1));
    }
    // The call ends and the next one is set up while the new mic opens.
    final next = _FakePc();
    final nextSender = next.live.single;
    svc.debugAdoptPeerConnection(next,
        localStream: _FakeStream(_FakeTrack('next-mic')));
    gumGate!.complete();
    expect(await swap, isFalse);
    expect(next.live.single, same(nextSender),
        reason: 'the old call\'s swap reached the next call');
    expect(
        calls.any((c) =>
            (c.startsWith('mediaStreamTrackStop') ||
                c.startsWith('streamDispose')) &&
            c.contains('mic-1')),
        isTrue,
        reason: 'the mic opened for the ended call must be released');
  });
}
