/// Reviewer proof: DM share legs after the first carry no SFrame.
library;
// ignore_for_file: subtype_of_sealed_class

import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart'
    show MediaStream, MediaStreamTrack, RTCVideoRenderer;
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/core/services/desktop_capture_support.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart' show RTCPeerConnection, RTCRtpSender;
import 'helpers/fake_frame_cryptor.dart';
import 'package:hollow/src/core/services/screen_audio_capturer.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/core/services/webrtc_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() {
    RustLib.initMock(api: _Api());
    SoundService.enabled = false;
  });
  setUp(() => ShareCapture.debugRenderer = _Preview.new);
  tearDown(() {
    ShareCapture.debugOpen = null;
    ShareCapture.debugRenderer = null;
    ShareCapture.ownShares.debugReset();
  });

  String watch(bool want) => jsonEncode({
        'call_id': 'c1',
        'want': want,
        'viewer_width': 1920,
        'viewer_height': 1080,
      });

  test('a DM share leg offered again after an unwatch is SFrame-sealed',
      () async {
    final rig = _Rig([]);
    final factory = FakeFrameCryptorFactory()..nativeTrackRule = true;
    final fc = FrameCryptorService(factory: factory);
    await fc.init();
    await fc.rotateKey(0, Uint8List(32));
    rig.voice.fc = fc;
    final c = ProviderContainer(overrides: [
      callProvider.overrideWith(() => rig.call),
      deviceLinkProvider.overrideWith(_Links.new),
      webRtcProvider.overrideWith(() => rig.dc),
      audioInputDeviceProvider.overrideWith(_NoInput.new),
      audioOutputDeviceProvider.overrideWith(_NoOutput.new),
    ]);
    addTearDown(c.dispose);
    final call = c.read(callProvider.notifier)
      ..debugDmShareLegFactory = rig.newLeg;
    ShareCapture.debugOpen = () async => _Capture('screen-1');
    await call.startScreenShare(
        sourceId: 'screen:0', width: 1920, height: 1080, fps: 30,
        shareAudio: false);

    await call.handleCallSignal('alice', 'screen_watch', watch(true));
    await pumpEventQueue();
    final first = rig.legs.single;
    expect(factory.seals(first.sender), isTrue, reason: 'first leg sealed');

    await call.handleCallSignal('alice', 'screen_watch', watch(false));
    await pumpEventQueue();
    await call.handleCallSignal('alice', 'screen_watch', watch(true));
    await pumpEventQueue();
    final second = rig.legs.last;
    expect(second, isNot(same(first)));
    expect(factory.seals(second.sender), isTrue,
        reason: 'the re-watched leg leaves with no SFrame (DTLS only)');
    await call.stopScreenShare();
  });
}

class _Rig {
  _Rig(this.events)
      : audio = _Audio(events),
        voice = _Voice(events) {
    call = _InCall(voice);
  }
  final List<String> events;
  final _Audio audio;
  final _Voice voice;
  final dc = _Dc();
  late final _InCall call;
  final legs = <_DmLeg>[];

  ScreenShareService newLeg() {
    final leg = _DmLeg(audio);
    legs.add(leg);
    return leg;
  }
}

class _InCall extends CallNotifier {
  _InCall(this.voice);
  final _Voice voice;
  @override
  CallState build() => const CallState(
        status: CallStatus.active,
        peerId: 'alice',
        callId: 'c1',
        direction: CallDirection.outgoing,
        sframeKey: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
      );
  @override
  VoiceService createVoiceService() => voice;
}

class _Voice extends VoiceService {
  _Voice(this.events) : super(localPeerId: 'me');
  final List<String> events;
  FrameCryptorService? fc;
  @override
  FrameCryptorService? get frameCryptor => fc;
  Completer<void>? armGate;
  int arms = 0;
  int disarms = 0;

  @override
  Future<int> startVoiceRedirect() async {
    arms++;
    events.add('redirect arm');
    await armGate?.future;
    return 4242;
  }

  @override
  Future<void> stopVoiceRedirect() async {
    disarms++;
    events.add('redirect disarm');
  }

  // No native media here.
  @override
  Future<void> endCall() async {}
  @override
  Future<void> updateMicGain(double gain) async {}
  @override
  Future<void> updateVoiceEnhance(bool enabled) async {}
  @override
  Future<void> updateVoiceEnhanceStrength(double makeupDb) async {}
  @override
  Future<void> updateVoiceEnhanceDynamic(bool enabled) async {}
  @override
  Future<void> setAudioOutputDevice(String? deviceId) async {}
}

class _Audio {
  _Audio(this.events);
  final List<String> events;
  final all = <_Capt>[];
  Completer<void>? gate;
  int get started => all.length;
  _Capt get current => all.last;
  Iterable<_Capt> get running => all.where((c) => !c.stopped);

  Future<ShareAudioCapture?> start(void Function(Uint8List) onPacket) async {
    final capture = _Capt(this, all.length + 1, onPacket);
    all.add(capture);
    events.add('audio start ${capture.n}');
    await gate?.future;
    return capture;
  }
}

class _Capt implements ShareAudioCapture {
  _Capt(this.owner, this.n, this.onPacket);
  final _Audio owner;
  final int n;
  final void Function(Uint8List) onPacket;
  bool stopped = false;

  void emit() => onPacket(Uint8List(4));

  @override
  bool get isActive => !stopped;

  @override
  Future<void> stop() async {
    stopped = true;
    owner.events.add('audio stop $n');
  }
}

class _DmLeg extends ScreenShareService {
  _DmLeg(_Audio audio) : super(localPeerId: 'me', iceServers: const {}) {
    debugAudioStarter = audio.start;
  }
  final audioArgs = <String>[];
  final sender = _Sender();
  late final _Pc fakePc = _Pc(sender);
  @override
  RTCPeerConnection? get pc => fakePc;
  MediaStream? offeredFrom;
  Completer<void>? offerGate;
  Completer<void>? closeGate;
  Completer<void>? moveGate;
  bool Function()? moveFails;
  int closes = 0;

  @override
  Future<String> createOfferFromStream(
    MediaStream stream, {
    int maxWidth = 1920,
    int maxHeight = 1080,
    int fps = 60,
    ScreenContentProfile profile = ScreenContentProfile.motion,
    bool simulcast = false,
  }) async {
    offeredFrom = stream;
    await offerGate?.future;
    return 'v=0';
  }

  @override
  Future<bool> replaceCaptureStream(MediaStream stream) async {
    await moveGate?.future;
    final fail = moveFails;
    if (fail != null) return fail();
    return true;
  }

  @override
  Future<void> startScreenAudioCapture(
    String streamId, {
    String mode = 'system',
    int pid = 0,
    int windowHwnd = 0,
    int excludePid = 0,
    required void Function(Uint8List packet) onPacket,
  }) {
    audioArgs.add('hwnd=$windowHwnd');
    return super.startScreenAudioCapture(streamId,
        mode: mode,
        pid: pid,
        windowHwnd: windowHwnd,
        excludePid: excludePid,
        onPacket: onPacket);
  }

  @override
  /// Like the real leg, the audio stops first and the rest of the close
  /// (renderers, peer connection) takes its time after.
  @override
  Future<void> close() async {
    closes++;
    await super.close();
    await closeGate?.future;
  }
}

class _Track implements MediaStreamTrack {
  _Track(this.id);
  @override
  final String id;
  @override
  String get kind => 'video';
  @override
  bool? get muted => false;
  @override
  Future<void> stop() async {}
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Capture extends MediaStream {
  _Capture(String trackId) : super('capture-$trackId', 'local') {
    track = _Track(trackId);
  }
  late final _Track track;

  @override
  Future<void> dispose() async {}
  @override
  bool? get active => true;
  @override
  List<MediaStreamTrack> getTracks() => [track];
  @override
  List<MediaStreamTrack> getAudioTracks() => const [];
  @override
  List<MediaStreamTrack> getVideoTracks() => [track];
  @override
  Future<void> addTrack(MediaStreamTrack track, {bool addToNative = true}) =>
      throw UnimplementedError();
  @override
  Future<void> removeTrack(MediaStreamTrack track,
          {bool removeFromNative = true}) =>
      throw UnimplementedError();
  @override
  // ignore: deprecated_member_use
  Future<void> getMediaTracks() => throw UnimplementedError();
}

class _Preview extends RTCVideoRenderer {
  @override
  Future<void> initialize() async {}
  @override
  set srcObject(MediaStream? stream) {}
}

class _Links extends DeviceLinkNotifier {
  @override
  DeviceLinkState build() => const DeviceLinkState(links: {});
}

class _Dc extends WebRtcNotifier {
  final fake = _FakeWebRtc();
  @override
  WebRtcService get service => fake;
}

class _FakeWebRtc extends WebRtcService {
  _FakeWebRtc() : super(localPeerId: 'me-device', iceServers: const {});
  final sent = <String>[];
  bool channelOpen = true;
  Completer<void>? connectGate;

  @override
  bool hasPeerChannel(String peerId) => channelOpen;

  @override
  Future<void> connectToPeer(String peerId) async => connectGate?.future;

  @override
  void sendScreenAudio(String peerId, Uint8List payload) => sent.add(peerId);
}

class _NoInput extends AudioInputDeviceNotifier {
  @override
  Future<String?> build() async => null;
}

class _NoOutput extends AudioOutputDeviceNotifier {
  @override
  Future<String?> build() async => null;
}

class _Api implements RustLibApi {
  static final offers = <String>[];

  @override
  Future<void> crateApiNetworkCallSendSignal({
    required String peerId,
    required String signalType,
    required String payload,
  }) async {
    if (signalType == 'screen_offer') offers.add(peerId);
  }

  @override
  bool crateApiNetworkPeerLegRelayOnly({
    required String localMaster,
    required String peerId,
  }) =>
      false;

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}

class _Sender extends Fake implements RTCRtpSender {
  static int n = 0;
  @override
  final String senderId = 'share-tx-${n++}';
  @override
  final MediaStreamTrack? track = _Track('screen');
}

class _Pc extends Fake implements RTCPeerConnection {
  _Pc(this.s);
  final RTCRtpSender s;
  @override
  Future<List<RTCRtpSender>> getSenders() async => [s];
  @override
  Future<void> close() async {}
  @override
  Future<void> dispose() async {}
}
