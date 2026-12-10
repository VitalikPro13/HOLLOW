/// The DM share's audio (R-ME-02): our system or app audio leaves only while
/// the peer watches the share it was captured for. Every await of the
/// share-audio start can lose the leg (an unwatch, Stop sharing, a hang-up, a
/// source switch); from then on nothing more is opened, a capture that was
/// opening is stopped, the entire-screen voice redirect armed for nobody is
/// disarmed, and no packet of a lost start leaves.
library;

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
  late List<String> events;
  setUp(() {
    events = [];
    ShareCapture.debugRenderer = _Preview.new;
  });
  tearDown(() {
    ShareCapture.debugOpen = null;
    ShareCapture.debugRenderer = null;
    ShareCapture.ownShares.debugReset();
  });

  Future<_Rig> sharing({int windowHwnd = 0}) async {
    final rig = _Rig(events);
    final c = ProviderContainer(overrides: [
      callProvider.overrideWith(() => rig.call),
      deviceLinkProvider.overrideWith(_Links.new),
      webRtcProvider.overrideWith(() => rig.dc),
      audioInputDeviceProvider.overrideWith(_NoInput.new),
      audioOutputDeviceProvider.overrideWith(_NoOutput.new),
    ]);
    addTearDown(c.dispose);
    final call = c.read(callProvider.notifier)
      ..debugArmEveryShare = true
      ..debugDmShareLegFactory = rig.newLeg;
    ShareCapture.debugOpen = () async => _Capture('screen-1');
    await call.startScreenShare(
      sourceId: windowHwnd == 0 ? 'screen:0' : 'window:$windowHwnd',
      width: 1920,
      height: 1080,
      fps: 30,
      shareAudio: true,
      windowHwnd: windowHwnd,
    );
    expect(c.read(callProvider).isScreenSharing, isTrue);
    return rig;
  }

  String watch(bool want, {int width = 1920}) => jsonEncode({
        'call_id': 'c1',
        'want': want,
        'viewer_width': width,
        'viewer_height': 1080,
      });

  test('an unwatch while the voice redirect arms opens no capture and '
      'disarms the redirect', () async {
    final r = await sharing();
    r.voice.armGate = Completer<void>();
    unawaited(r.call.handleCallSignal('alice', 'screen_watch', watch(true)));
    await pumpEventQueue();
    expect(r.voice.arms, 1);
    await r.call.handleCallSignal('alice', 'screen_watch', watch(false));
    r.voice.armGate!.complete();
    await pumpEventQueue(times: 20);

    expect(r.audio.started, 0, reason: 'a capture opened for nobody');
    expect(r.voice.disarms, 1, reason: 'the redirect stayed armed for nobody');
    await r.call.stopScreenShare();
  });

  test('a Stop sharing whose leg is still closing opens no capture',
      () async {
    final r = await sharing();
    r.voice.armGate = Completer<void>();
    unawaited(r.call.handleCallSignal('alice', 'screen_watch', watch(true)));
    await pumpEventQueue();
    final leg = r.legs.single..closeGate = Completer<void>();
    final stopping = r.call.stopScreenShare();
    await pumpEventQueue();
    r.voice.armGate!.complete();
    await pumpEventQueue(times: 20);
    leg.closeGate!.complete();
    await stopping;
    await pumpEventQueue(times: 20);

    expect(r.audio.started, 0, reason: 'a capture started on a closing leg');
    expect(r.voice.disarms, r.voice.arms);
  });

  test('an unwatch while the offer is built sends no offer and closes the leg',
      () async {
    final r = await sharing(windowHwnd: 5);
    _Api.offers.clear();
    final gate = Completer<void>();
    r.call.debugDmShareLegFactory = () {
      final leg = r.newLeg() as _DmLeg..offerGate = gate;
      return leg;
    };
    unawaited(r.call.handleCallSignal('alice', 'screen_watch', watch(true)));
    await pumpEventQueue();
    await r.call.handleCallSignal('alice', 'screen_watch', watch(false));
    gate.complete();
    await pumpEventQueue(times: 20);

    expect(_Api.offers, isEmpty, reason: 'an offer for a share nobody watches');
    expect(r.legs.single.closes, greaterThan(0));
    expect(r.audio.started, 0);
  });

  test('a stop while the data channel opens opens no capture', () async {
    final r = await sharing(windowHwnd: 5);
    r.dc.fake.channelOpen = false;
    r.dc.fake.connectGate = Completer<void>();
    unawaited(r.call.handleCallSignal('alice', 'screen_watch', watch(true)));
    await pumpEventQueue();
    await r.call.stopScreenShare();
    r.dc.fake.connectGate!.complete();
    await pumpEventQueue(times: 20);

    expect(r.audio.started, 0);
  });

  test('a hang-up while the capture starts leaves nothing running', () async {
    final r = await sharing(windowHwnd: 5);
    r.audio.gate = Completer<void>();
    unawaited(r.call.handleCallSignal('alice', 'screen_watch', watch(true)));
    await pumpEventQueue();
    expect(r.audio.started, 1);
    await r.call.handleCallSignal('alice', 'end', 'c1');
    await pumpEventQueue(times: 20);
    r.audio.gate!.complete();
    await pumpEventQueue(times: 20);

    expect(r.audio.running, isEmpty, reason: 'the capture outlived its call');
  });

  test('a packet after an unwatch never leaves', () async {
    final r = await sharing(windowHwnd: 5);
    await r.call.handleCallSignal('alice', 'screen_watch', watch(true));
    expect(r.audio.started, 1);
    final capture = r.audio.current;
    capture.emit();
    expect(r.dc.fake.sent, ['alice']);

    await r.call.handleCallSignal('alice', 'screen_watch', watch(false));
    capture.emit();
    expect(r.dc.fake.sent, ['alice'], reason: 'audio sent with no watcher');
    await r.call.stopScreenShare();
  });

  test("a re-watch during a switch captures the new source's audio",
      () async {
    final r = await sharing(windowHwnd: 5);
    await r.call.handleCallSignal('alice', 'screen_watch', watch(true));
    final first = r.legs.single;
    expect(first.audioArgs, ['hwnd=5']);

    first.moveGate = Completer<void>();
    ShareCapture.debugOpen = () async => _Capture('window-9');
    final switching = r.call.switchScreenShareSource('9', windowHwnd: 9);
    await pumpEventQueue();
    // The viewer's window changed size: the leg is offered again mid-switch.
    await r.call
        .handleCallSignal('alice', 'screen_watch', watch(true, width: 1280));
    first.moveGate!.complete();
    expect(await switching, isTrue);
    await pumpEventQueue();

    final second = r.legs.last;
    expect(second, isNot(same(first)));
    expect(second.audioArgs, ['hwnd=9'],
        reason: 'the window we left kept sending its audio');
    expect(r.audio.running.length, 1);
    await r.call.stopScreenShare();
  });

  group('a leg that cannot take the new source', () {
    for (final (name, fail) in [
      ('refuses its cap at the new size', () => false),
      ('throws', () => throw StateError('replaceTrack failed')),
    ]) {
      test('$name: it is offered again from the new source', () async {
        final r = await sharing(windowHwnd: 5);
        await r.call.handleCallSignal('alice', 'screen_watch', watch(true));
        final first = r.legs.single..moveFails = fail;
        final next = _Capture('window-9');
        ShareCapture.debugOpen = () async => next;

        expect(await r.call.switchScreenShareSource('9', windowHwnd: 9),
            isTrue);
        expect(r.legs.length, 2);
        expect(first.closes, greaterThan(0));
        expect(r.legs.last.offeredFrom, same(next),
            reason: 'never left on the capture that stopped');
        expect(r.audio.running.length, 1);
        await r.call.stopScreenShare();
      });
    }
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
      );
  @override
  VoiceService createVoiceService() => voice;
}

class _Voice extends VoiceService {
  _Voice(this.events) : super(localPeerId: 'me');
  final List<String> events;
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
