import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/local_meter_loopback.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

/// The speaking poll walks every leg and awaits each one's stats. A member
/// leaving mid-poll (#176's log: "Concurrent modification during iteration")
/// must not throw it out, and a poll slower than its beat must not stack a
/// second walk on top of the first.

class _Api implements RustLibApi {
  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _FakePc implements RTCPeerConnection {
  _FakePc(this.name);

  final String name;
  int statsCalls = 0;
  Completer<void>? statsGate;

  @override
  RTCPeerConnectionState? get connectionState =>
      RTCPeerConnectionState.RTCPeerConnectionStateConnected;

  @override
  Future<List<StatsReport>> getStats([MediaStreamTrack? track]) async {
    statsCalls++;
    final gate = statsGate;
    if (gate != null) await gate.future;
    return const [];
  }

  @override
  Future<void> close() async {}

  @override
  Future<void> dispose() async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => RustLib.initMock(api: _Api()));

  const webrtc = MethodChannel('FlutterWebRTC.Method');
  late VoiceChannelService svc;

  setUp(() {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(webrtc, (call) async {
      if (call.method == 'getCaptureLevel') return {'levelDb': -100.0};
      return null;
    });
    svc = VoiceChannelService(
      localPeerId: 'me',
      iceServers: const {},
      aloneMeter: AloneMeterKeeper<MediaStream, Object>(
        start: (_) async => Object(),
        stop: (_) async {},
      ),
    );
  });

  tearDown(() {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(webrtc, null);
  });

  test('a member leaving while the poll awaits a leg does not break the poll',
      () async {
    final a = _FakePc('a')..statsGate = Completer<void>();
    final b = _FakePc('b');
    final c = _FakePc('c');
    svc.debugAdoptPeer('a', a);
    svc.debugAdoptPeer('b', b);
    svc.debugAdoptPeer('c', c);

    final poll = svc.debugPollAudioLevels();
    await pumpEventQueue();
    expect(a.statsCalls, 1, reason: 'the poll is parked on the first leg');

    await svc.closePeer('b');
    a.statsGate!.complete();
    await poll;

    expect(b.statsCalls, 0, reason: 'a leg closed mid-poll is not asked');
    expect(c.statsCalls, 1, reason: 'the legs after it are still polled');
  });

  test('a poll slower than its beat never runs twice at once', () async {
    final a = _FakePc('a')..statsGate = Completer<void>();
    svc.debugAdoptPeer('a', a);

    final first = svc.debugPollAudioLevels();
    await pumpEventQueue();
    final second = svc.debugPollAudioLevels();
    await pumpEventQueue();
    expect(a.statsCalls, 1,
        reason: 'the beat that lands mid-poll is skipped, not queued');

    a.statsGate!.complete();
    await first;
    await second;
    await svc.debugPollAudioLevels();
    expect(a.statsCalls, 2, reason: 'the next beat after it polls again');
  });
}
