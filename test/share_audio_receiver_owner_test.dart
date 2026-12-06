import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/core/services/audio_route.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/webrtc_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/test_app.dart';

/// The voice channel and a DM call share ONE share-audio slot on the data
/// channel service (`onScreenAudioReceived`). Each lets go only of its own
/// receiver: a DM ring that ends while we sit in a room (declined, missed,
/// answered elsewhere) cleared the room's, and every share's audio in that
/// room went silent until a rejoin (#185 side finding).
///
/// Drives the real `CallNotifier` and `VoiceChannelNotifier`.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const webrtcMethod = MethodChannel('FlutterWebRTC.Method');

  setUpAll(() {
    RustLib.initMock(api: _Api());
    SoundService.enabled = false;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
          const MethodChannel('FlutterWebRTC.Event'),
          (_) async => null,
        );
  });

  setUp(() {
    CallNotifier.debugMobileOverride = true;
    VoiceChannelNotifier.debugMobileOverride = true;
    AudioRoutes.debugSupportedOverride = true;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(webrtcMethod, (call) async {
          if (call.method == 'getSources') return {'sources': const []};
          return null;
        });
  });

  tearDown(() {
    CallNotifier.debugMobileOverride = null;
    VoiceChannelNotifier.debugMobileOverride = null;
    AudioRoutes.debugSupportedOverride = null;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(webrtcMethod, null);
  });

  ({CallNotifier call, VoiceChannelNotifier vc, WebRtcService rtc}) rig() {
    final dc = _Dc();
    final c = ProviderContainer(
      overrides: hollowTestOverrides(
        extra: [
          voiceChannelProvider.overrideWith(_Room.new),
          webRtcProvider.overrideWith(() => dc),
        ],
      ),
    );
    addTearDown(c.dispose);
    return (
      call: c.read(callProvider.notifier),
      vc: c.read(voiceChannelProvider.notifier),
      rtc: dc.service,
    );
  }

  test('a DM ring that ends keeps the room\'s share audio', () async {
    final r = rig();
    r.vc
      ..debugAdoptCall(_Mesh())
      ..debugListenForShareAudio();
    final roomRx = r.vc.debugShareAudioRx;
    expect(roomRx, isNotNull);
    expect(identical(r.rtc.onScreenAudioReceived, roomRx), isTrue);

    await r.call.handleCallSignal('caller', 'invite', '{"call_id":"ring1"}');
    expect(r.call.state.status, CallStatus.ringing);
    await r.call.handleCallSignal('caller', 'end', 'ring1');
    await pumpEventQueue(times: 20);
    expect(r.call.state.status, CallStatus.idle);

    expect(
      identical(r.rtc.onScreenAudioReceived, roomRx),
      isTrue,
      reason: 'the ring\'s teardown took the room\'s share audio',
    );
  });

  test('leaving the room keeps a DM call\'s share audio', () async {
    final r = rig();
    r.vc.debugAdoptCall(_Mesh());
    r.vc.debugListenForShareAudio();
    r.call.debugListenForShareAudio();
    final callRx = r.call.debugShareAudioRx;
    expect(identical(r.rtc.onScreenAudioReceived, callRx), isTrue);

    await r.vc.leaveChannel();
    await pumpEventQueue(times: 50);

    expect(
      identical(r.rtc.onScreenAudioReceived, callRx),
      isTrue,
      reason: 'the room\'s teardown took the call\'s share audio',
    );
  });

  test('each one still lets go of its own', () async {
    final r = rig();
    r.vc
      ..debugAdoptCall(_Mesh())
      ..debugListenForShareAudio();
    await r.vc.leaveChannel();
    await pumpEventQueue(times: 50);
    expect(
      r.rtc.onScreenAudioReceived,
      isNull,
      reason: 'a room left keeps no receiver',
    );

    r.call.debugListenForShareAudio();
    await r.call.handleCallSignal('caller', 'invite', '{"call_id":"ring2"}');
    await r.call.handleCallSignal('caller', 'end', 'ring2');
    await pumpEventQueue(times: 20);
    expect(
      r.rtc.onScreenAudioReceived,
      isNull,
      reason: 'a call over keeps no receiver',
    );
  });
}

class _Room extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState(
    currentServerId: 'srv',
    currentChannelId: 'vc',
    currentChannelName: 'room',
  );
}

class _Dc extends WebRtcNotifier {
  final _rtc = WebRtcService(localPeerId: 'me-device', iceServers: const {});
  @override
  WebRtcService get service => _rtc;
}

class _Mesh extends VoiceChannelService {
  _Mesh() : super(localPeerId: 'me', iceServers: const {});

  @override
  Future<void> closeAll() async {}
}

class _Api implements RustLibApi {
  @override
  Future<String?> crateApiNetworkGetLocalDevicePeerId() async => 'me-device';

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
      ? Future<void>.value()
      : super.noSuchMethod(invocation);
}
