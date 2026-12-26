/// An Android phone shares its screen at 60 fps only where it has a hardware
/// VP8 encoder for it, and a share found in software drops to 30 for good:
/// software asked for 60 delivers fewer frames than when asked for 30.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';

// fake_async ships with flutter_test (a transitive dependency).
// ignore: depend_on_referenced_packages
import 'package:fake_async/fake_async.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/core/services/desktop_capture_support.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/share_frame_rate.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/core/services/webrtc_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';

const _hw = 'c2.exynos.vp8.encoder';

StatsReport _out(int frames,
        {String? enc,
        bool? efficient,
        String? rid,
        bool? active,
        String kind = 'video'}) =>
    StatsReport('out-${rid ?? kind}', 'outbound-rtp', 0, {
      'kind': kind,
      'framesEncoded': frames,
      'encoderImplementation': ?enc,
      'powerEfficientEncoder': ?efficient,
      'rid': ?rid,
      'active': ?active,
    });

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  Object? platformAnswer;
  MethodCall? asked;
  setUpAll(() {
    RustLib.initMock(api: api);
    SoundService.enabled = false;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(const MethodChannel('FlutterWebRTC.Method'),
            (call) async {
      if (call.method != 'hollowHardwareVp8Encodes') return null;
      asked = call;
      final answer = platformAnswer;
      if (answer is Exception) throw answer;
      return answer;
    });
  });
  setUp(() {
    api.sent.clear();
    platformAnswer = null;
    asked = null;
  });
  tearDown(() {
    PhoneShareRate.debugOnAndroid = null;
    PhoneShareRate.debugHardware = null;
    ScreenShareService.debugCaptureRotates = null;
    ShareCapture.debugOpen = null;
    ShareCapture.debugRenderer = null;
    ShareCapture.ownShares.debugReset();
  });

  group('the starting rate', () {
    test('60 when the phone encodes VP8 1080x1920 at 60 in hardware', () async {
      PhoneShareRate.debugOnAndroid = true;
      platformAnswer = true;
      expect(await PhoneShareRate.pick(), 60);
      expect(asked!.arguments, {'width': 1080, 'height': 1920, 'fps': 60});
    });

    test('30 when it does not, or says nothing', () async {
      PhoneShareRate.debugOnAndroid = true;
      platformAnswer = false;
      expect(await PhoneShareRate.pick(), 30);
      platformAnswer = null;
      expect(await PhoneShareRate.pick(), 30);
    });

    test('30 when the question fails', () async {
      PhoneShareRate.debugOnAndroid = true;
      platformAnswer = PlatformException(code: 'boom');
      expect(await PhoneShareRate.pick(), 30);
    });

    test('30 when no answer ever comes', () {
      PhoneShareRate.debugOnAndroid = true;
      PhoneShareRate.debugHardware = () => Completer<bool>().future;
      int? fps;
      fakeAsync((async) {
        PhoneShareRate.pick().then((v) => fps = v);
        async.elapse(const Duration(seconds: 3));
      });
      expect(fps, 30);
    });

    test('an iPhone stays at 30 and is never asked', () async {
      PhoneShareRate.debugOnAndroid = false;
      platformAnswer = true;
      expect(await PhoneShareRate.pick(), 30);
      expect(asked, isNull);
    });
  });

  test('the quality label is named by the short side', () {
    expect(shareQualityLabel(1080, 1920, 60), '1080p60');
    expect(shareQualityLabel(1920, 1080, 30), '1080p30');
    expect(shareQualityLabel(3840, 2160, 30), '4K30');
    expect(shareQualityLabel(900, 1600, 30), '900p30');
  });

  group('the software encoder watch', () {
    /// The reading (counted from 1) that names a software encoder, else null.
    int? firedAt(List<List<StatsReport>> readings) {
      final watch = SoftwareEncoderWatch();
      int? at;
      for (final (i, r) in readings.indexed) {
        if (watch.note(r) == null) continue;
        expect(at, isNull, reason: 'told twice');
        at = i + 1;
      }
      return at;
    }

    List<List<StatsReport>> steady(int n, StatsReport Function(int) of) =>
        [for (var i = 1; i <= n; i++) [of(i * 20)]];

    test('names libvpx after three readings that encoded', () {
      expect(
          firedAt(steady(
              10, (f) => _out(f, enc: 'libvpx', efficient: false))),
          4,
          reason: 'the first reading has nothing to compare with');
    });

    test('a hardware encoder never trips it', () {
      expect(firedAt(steady(60, (f) => _out(f, enc: _hw, efficient: true))),
          isNull);
      expect(firedAt(steady(60, (f) => _out(f, enc: _hw))), isNull);
    });

    test('the first seconds, before an encoder is named, never trip it', () {
      expect(firedAt(steady(60, _out)), isNull);
      expect(firedAt(steady(60, (f) => _out(f, enc: 'unknown'))), isNull);
      expect(firedAt([for (var i = 0; i < 60; i++) const []]), isNull);
    });

    test('a leg that encodes nothing is paused, not slow', () {
      expect(
          firedAt([
            for (var i = 0; i < 60; i++)
              [_out(40, enc: 'libvpx', efficient: false)],
          ]),
          isNull);
    });

    test('one software reading between hardware ones is no verdict', () {
      expect(
          firedAt([
            for (var i = 1; i <= 60; i++)
              [
                i % 3 == 0
                    ? _out(i * 20, enc: _hw, efficient: true)
                    : _out(i * 20, enc: 'libvpx', efficient: false),
              ],
          ]),
          isNull);
    });

    test('an encoder it does not know is judged by the platform\'s word', () {
      expect(firedAt(steady(9, (f) => _out(f, enc: 'x', efficient: false))), 4);
    });

    test('simulcast: a low layer that is off does not count', () {
      expect(
          firedAt([
            for (var i = 1; i <= 20; i++)
              [
                _out(i, rid: 'q', active: false, enc: 'libvpx', efficient: false),
                _out(i * 60, rid: 'f', active: true, enc: _hw, efficient: true),
              ],
          ]),
          isNull);
    });

    // libwebrtc names every active layer's encoder on both layers, and calls
    // the pair efficient when one of them is.
    test('simulcast: one active layer in software is enough', () {
      const both = 'SimulcastEncoderAdapter ($_hw, libvpx)';
      expect(
          firedAt([
            for (var i = 1; i <= 20; i++)
              [
                _out(i * 60, rid: 'q', active: true, enc: both, efficient: true),
                _out(i * 60, rid: 'f', active: true, enc: both, efficient: true),
              ],
          ]),
          4);
    });

    test('audio is never judged', () {
      expect(
          firedAt(steady(
              9, (f) => _out(f, kind: 'audio', enc: 'libopus', efficient: false))),
          isNull);
    });
  });

  group('a leg', () {
    ({ScreenShareService leg, _Sender video, _Pc pc}) outgoing(
        {int fps = 60, bool simulcast = false}) {
      ScreenShareService.debugCaptureRotates = true;
      final video = _Sender(simulcast: simulcast);
      final pc = _Pc([video]);
      final leg = ScreenShareService(localPeerId: 'me', iceServers: const {})
        ..debugAdoptOutgoingPc(pc,
            maxWidth: 1080,
            maxHeight: 1920,
            fps: fps,
            connected: true,
            simulcast: simulcast,
            answered: true);
      return (leg: leg, video: video, pc: pc);
    }

    /// Runs a connected leg for 20 s on libvpx; how often it told its owner.
    List<String> told(
        {int fps = 60, String enc = 'libvpx', bool limited = false}) {
      final names = <String>[];
      fakeAsync((async) {
        final r = outgoing(fps: fps);
        r.pc.stats = () => [
              StatsReport('P', 'candidate-pair', 0,
                  {'responsesReceived': async.elapsed.inSeconds}),
              _out(async.elapsed.inSeconds * 18, enc: enc),
            ];
        r.leg.onSoftwareEncoder = names.add;
        if (limited) unawaited(r.leg.limitFps(30));
        r.leg.debugConnectionState(
            RTCPeerConnectionState.RTCPeerConnectionStateConnected);
        async.elapse(const Duration(seconds: 20));
        r.leg.debugConnectionState(
            RTCPeerConnectionState.RTCPeerConnectionStateClosed);
        async.flushTimers();
      });
      return names;
    }

    test('a phone\'s 60 fps leg in software tells its owner once', () {
      PhoneShareRate.debugOnAndroid = true;
      expect(told(), ['libvpx']);
      expect(told(enc: _hw), isEmpty);
    });

    test('at 30 there is nothing to lower', () {
      PhoneShareRate.debugOnAndroid = true;
      expect(told(fps: 30), isEmpty);
      expect(told(limited: true), isEmpty,
          reason: 'another leg already lowered the share');
    });

    test('a computer encodes 60 in software and keeps it', () {
      PhoneShareRate.debugOnAndroid = false;
      expect(told(), isEmpty);
    });

    test('limited to 30 it takes that rate and its bitrate cap', () async {
      final r = outgoing();
      expect(await r.leg.limitFps(30), isTrue);
      expect(r.video.only.maxFramerate, 30);
      expect(r.video.only.maxBitrate, 6000 * 1000);
    });

    test('a limited simulcast leg lowers both layers', () async {
      final r = outgoing(simulcast: true);
      await r.leg.limitFps(30);
      expect([for (final e in r.video.encodings) e.maxFramerate], [30, 30]);
      expect(r.video.encodings.last.maxBitrate, 6000 * 1000);
    });

    test('the limit survives a cap change and a new source', () async {
      final r = outgoing();
      await r.leg.limitFps(30);
      await r.leg.updateResolutionCap(720, 1280);
      expect(r.video.only.maxFramerate, 30);
      expect(r.video.only.maxBitrate, 3000 * 1000);
      await r.leg.replaceCaptureStream(_Capture());
      expect(r.video.only.maxFramerate, 30);
    });

    test('a cap change under way when the limit comes does not undo it',
        () async {
      final r = outgoing();
      final gate = r.pc.sendersGate = Completer<void>();
      final change = r.leg.updateResolutionCap(720, 1280);
      await pumpEventQueue();
      final limit = r.leg.limitFps(30);
      gate.complete();
      await Future.wait([change, limit]);
      expect(r.video.rates, everyElement(30),
          reason: 'the running change was asked for 60');
    });

    test('limited before it is built, it is built at 30', () async {
      final video = _Sender(simulcast: false);
      final pc = _Pc([video]);
      final leg = ScreenShareService(localPeerId: 'me', iceServers: const {})
        ..debugPeerConnectionFactory = ((_) async => pc)
        ..debugRendererFactory = _Preview.new;
      final gate = pc.transceiverGate = Completer<void>();
      final build = leg.createOfferFromStream(_Capture(),
          maxWidth: 1080, maxHeight: 1920, fps: 60);
      await pumpEventQueue();
      expect(await leg.limitFps(30), isTrue);
      gate.complete();
      await build;
      expect(video.only.maxFramerate, 30);
      expect(video.only.maxBitrate, 6000 * 1000);
    });
  });

  group('a voice room share', () {
    Future<({ProviderContainer c, VoiceChannelNotifier vc})> room({
      Map<String, ScreenShareService> direct = const {},
      Map<String, ScreenShareService> ingests = const {},
    }) async {
      final c = ProviderContainer(overrides: [
        voiceChannelProvider.overrideWith(_SharingRoom.new),
        webRtcProvider.overrideWith(_Dc.new),
      ]);
      addTearDown(c.dispose);
      final vc = c.read(voiceChannelProvider.notifier);
      final mesh = _Mesh();
      final sframe = FrameCryptorService(factory: FakeFrameCryptorFactory());
      await sframe.init();
      await sframe.rotateKey(1, Uint8List(32));
      mesh.frameCryptor = sframe;
      vc.debugAdoptCall(mesh,
          captureStream: _Capture(), forwarderIngests: ingests);
      vc.debugAdoptShare(originPeer: 'me', outgoingShares: direct);
      return (c: c, vc: vc);
    }

    test('one leg in software lowers every leg, and every later one', () async {
      final other = _Leg(), ingest = _Leg();
      final r = await room(direct: {'v2': other}, ingests: {'fwd-vps': ingest});
      final legs = <_Leg>[];
      r.vc.debugDirectLegFactory = () {
        legs.add(_Leg());
        return legs.last;
      };
      await r.vc.debugSendScreenShareTo('v1');
      expect(legs.single.askedFps, 60);

      legs.single.onSoftwareEncoder!('libvpx');
      expect(legs.single.limits, [30]);
      expect(other.limits, [30]);
      expect(ingest.limits, [30]);
      expect(r.vc.state.screenShareLabel, '1080p30');
      expect(api.states, [
        ('v1', '{"enabled":true,"quality":"1080p30"}'),
      ]);

      // A second leg says the same: nothing more to do.
      legs.single.onSoftwareEncoder!('libvpx');
      expect(legs.single.limits, [30]);
      expect(api.states, hasLength(1));

      await r.vc.debugSendScreenShareTo('v1');
      expect(legs.last.askedFps, 30, reason: 'a re-offer keeps the lower rate');
      await r.vc.stopScreenShare();
    });

    test('a forwarder ingest in software lowers the share', () async {
      final old = _Leg(), direct = _Leg(), fresh = _Leg();
      final r = await room(direct: {'v1': direct}, ingests: {'fwd-vps': old});
      r.vc.debugIngestLegFactory = () => fresh;
      old.capRefused = true;
      await r.vc.debugReofferIngest('fwd-vps');
      expect(fresh.askedFps, 60);
      fresh.onSoftwareEncoder!('libvpx');
      expect(fresh.limits, [30]);
      expect(direct.limits, [30]);
      await r.vc.stopScreenShare();
    });

    test('a leg already replaced says nothing about the share', () async {
      final r = await room();
      final legs = <_Leg>[];
      r.vc.debugDirectLegFactory = () {
        legs.add(_Leg());
        return legs.last;
      };
      await r.vc.debugSendScreenShareTo('v1');
      await r.vc.debugSendScreenShareTo('v1');
      legs.first.onSoftwareEncoder!('libvpx');
      expect(legs.last.limits, isEmpty);
      await r.vc.stopScreenShare();
    });

    test('a share that is stopping is not announced again', () async {
      final r = await room();
      final leg = _Leg()..closeGate = Completer<void>();
      r.vc.debugDirectLegFactory = () => leg;
      await r.vc.debugSendScreenShareTo('v1');
      final stop = r.vc.stopScreenShare();
      leg.onSoftwareEncoder!('libvpx');
      leg.closeGate!.complete();
      await stop;
      expect(api.states, [('v1', '{"enabled":false}')],
          reason: 'peers would show a share that is gone');
    });
  });

  group('a DM share', () {
    test('in software drops to 30, and stays there for a re-watch', () async {
      final legs = <_Leg>[];
      final call = _InCall();
      final c = ProviderContainer(overrides: [
        callProvider.overrideWith(() => call),
        deviceLinkProvider.overrideWith(_Links.new),
        webRtcProvider.overrideWith(_Dc.new),
        audioInputDeviceProvider.overrideWith(_NoInput.new),
        audioOutputDeviceProvider.overrideWith(_NoOutput.new),
      ]);
      addTearDown(c.dispose);
      c.read(callProvider.notifier).debugDmShareLegFactory = () {
        legs.add(_Leg());
        return legs.last;
      };
      ShareCapture.debugRenderer = _Preview.new;
      ShareCapture.debugOpen = () async => _Capture();
      await call.startScreenShare(
          sourceId: 'screen', width: 1080, height: 1920, fps: 60);
      expect(c.read(callProvider).screenShareLabel, '1080p60');
      Future<void> watch(bool want) => call.handleCallSignal('alice',
          'screen_watch', jsonEncode({'call_id': 'c1', 'want': want}));
      await watch(true);
      expect(legs.single.askedFps, 60);
      await watch(false);
      legs.single.onSoftwareEncoder!('libvpx');
      expect(c.read(callProvider).screenShareLabel, '1080p60',
          reason: 'a leg already gone says nothing about the share');
      legs.clear();
      await watch(true);
      expect(legs.single.askedFps, 60);
      api.sent.clear();

      legs.single.onSoftwareEncoder!('libvpx');
      expect(legs.single.limits, [30]);
      expect(c.read(callProvider).screenShareLabel, '1080p30');
      expect(api.states, [
        ('alice', '{"call_id":"c1","enabled":true,"quality":"1080p30"}'),
      ]);
      legs.single.onSoftwareEncoder!('libvpx');
      expect(legs.single.limits, [30], reason: 'once');

      await watch(false);
      await watch(true);
      expect(legs, hasLength(2));
      expect(legs.last.askedFps, 30);
      await call.stopScreenShare();
    });
  });

  group('the Android plugin (source)', () {
    String java(String name) => File(
            'packages/flutter_webrtc/android/src/main/java/$name.java')
        .readAsStringSync()
        .replaceAll('\r\n', '\n');

    test('a share\'s capture thread is kept for its teardown to end', () {
      final media = java('com/cloudwebrtc/webrtc/GetUserMediaImpl');
      final share = media.substring(
          media.indexOf('private void getDisplayMediaInner('),
          media.indexOf('private void getUserMedia('));
      expect(share,
          contains('mSurfaceTextureHelpers.put(trackId, surfaceTextureHelper);'),
          reason: 'nobody else disposes the SurfaceTextureHelper');
    });

    test('the delayed resize never waits on a capture thread that ended', () {
      final capturer = java('com/cloudwebrtc/webrtc/OrientationAwareScreenCapturer');
      final delayed = capturer.substring(capturer.indexOf('handler.postDelayed('));
      final guard = delayed.indexOf('if (stopping || isDisposed) {');
      expect(guard, isNonNegative);
      expect(guard, lessThan(delayed.indexOf('invokeAtFrontUninterruptibly')),
          reason: 'a rotation just before Stop would freeze the app');
    });

    test('the encoder asked about is libwebrtc\'s own pick', () {
      final factory = java('org/webrtc/video/CustomVideoEncoderFactory');
      final body = factory.substring(factory.indexOf('hardwareVp8Encodes('),
          factory.indexOf('public VideoEncoder createEncoder('));
      expect(body, contains('new HardwareVideoEncoderFactory('));
      expect(body, contains('Build.VERSION.SDK_INT < Build.VERSION_CODES.Q'));
      expect(body, contains('areSizeAndRateSupported(width, height, fps)'));
      expect(body, isNot(contains('MediaCodecList')));
    });
  });
}

/// A room leg that records the rate it was asked for and every limit set.
class _Leg extends ScreenShareService {
  _Leg() : super(localPeerId: 'me', iceServers: const {});
  int? askedFps;
  final limits = <int>[];
  bool capRefused = false;
  Completer<void>? closeGate;

  @override
  Future<String> createOfferFromStream(
    MediaStream stream, {
    int maxWidth = 1920,
    int maxHeight = 1080,
    int fps = 60,
    ScreenContentProfile profile = ScreenContentProfile.motion,
    bool simulcast = false,
    MediaStreamTrack? sound,
  }) async {
    askedFps = fps;
    return 'v=0';
  }

  @override
  Future<bool> limitFps(int fps) async {
    limits.add(fps);
    return true;
  }

  @override
  Future<bool> updateResolutionCap(int maxWidth, int maxHeight) async =>
      !capRefused;

  @override
  Future<String?> gatheredLocalSdp(
          {Duration timeout = const Duration(seconds: 10)}) async =>
      'v=0';

  @override
  Future<void> close() async => closeGate?.future;
}

class _Sender implements RTCRtpSender {
  _Sender({required bool simulcast})
      : _params = RTCRtpParameters(
          encodings: simulcast
              ? [
                  RTCRtpEncoding(rid: 'q', active: true),
                  RTCRtpEncoding(rid: 'f', active: true),
                ]
              : [RTCRtpEncoding(active: true)],
        );
  RTCRtpParameters _params;

  /// The rate of every change the platform was given.
  final rates = <int?>[];
  List<RTCRtpEncoding> get encodings => _params.encodings!;
  RTCRtpEncoding get only => encodings.single;

  @override
  MediaStreamTrack? get track => _Track();
  @override
  RTCRtpParameters get parameters => _params;
  @override
  Future<bool> setParameters(RTCRtpParameters parameters) async {
    _params = parameters;
    rates.add(parameters.encodings!.last.maxFramerate);
    return true;
  }

  @override
  Future<void> replaceTrack(MediaStreamTrack? track) async {}
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Pc implements RTCPeerConnection {
  _Pc(this._senders);
  final List<_Sender> _senders;
  List<StatsReport> Function() stats = () => const [];
  Completer<void>? sendersGate;
  Completer<void>? transceiverGate;

  @override
  void Function(RTCIceCandidate)? onIceCandidate;
  @override
  void Function(RTCPeerConnectionState)? onConnectionState;

  @override
  Future<List<RTCRtpSender>> getSenders() async {
    await sendersGate?.future;
    return _senders;
  }

  @override
  Future<RTCRtpTransceiver> addTransceiver(
      {MediaStreamTrack? track,
      RTCRtpMediaType? kind,
      RTCRtpTransceiverInit? init}) async {
    await transceiverGate?.future;
    return _Transceiver();
  }

  @override
  Future<RTCSessionDescription> createOffer(
          [Map<String, dynamic>? constraints]) async =>
      RTCSessionDescription('v=0', 'offer');
  @override
  Future<void> setLocalDescription(RTCSessionDescription description) async {}
  @override
  Future<List<StatsReport>> getStats([MediaStreamTrack? track]) async =>
      stats();
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Transceiver implements RTCRtpTransceiver {
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Track implements MediaStreamTrack {
  @override
  String get id => 'screen-1';
  @override
  String get kind => 'video';
  @override
  bool? get muted => false;
  @override
  Map<String, dynamic> getSettings() => {'width': 1080, 'height': 1920};
  @override
  Future<void> stop() async {}
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Capture extends MediaStream {
  _Capture() : super('capture', 'local');
  final _track = _Track();
  @override
  Future<void> dispose() async {}
  @override
  bool? get active => true;
  @override
  List<MediaStreamTrack> getTracks() => [_track];
  @override
  List<MediaStreamTrack> getAudioTracks() => const [];
  @override
  List<MediaStreamTrack> getVideoTracks() => [_track];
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

class _Mesh extends VoiceChannelService {
  _Mesh() : super(localPeerId: 'me', iceServers: const {});
  @override
  Future<void> onPeerLeftMyChannel(String peerId) async {}
  @override
  Future<void> closeAll() async {}
}

class _SharingRoom extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState(
        currentServerId: 'srv',
        currentChannelId: 'vc',
        currentChannelName: 'room',
        participants: {
          'srv': {
            'vc': {'me', 'v1'}
          }
        },
        isScreenSharing: true,
      );
}

class _InCall extends CallNotifier {
  @override
  CallState build() => const CallState(
        status: CallStatus.active,
        peerId: 'alice',
        callId: 'c1',
        direction: CallDirection.outgoing,
      );
  @override
  VoiceService createVoiceService() => _Voice();
}

class _Voice extends VoiceService {
  _Voice() : super(localPeerId: 'me');
  @override
  Future<void> endCall() async {}
}

class _Links extends DeviceLinkNotifier {
  @override
  DeviceLinkState build() => const DeviceLinkState(links: {});
}

class _Dc extends WebRtcNotifier {
  final _fake = _FakeWebRtc();
  @override
  WebRtcService get service => _fake;
}

class _FakeWebRtc extends WebRtcService {
  _FakeWebRtc() : super(localPeerId: 'me', iceServers: const {});
  @override
  bool hasPeerChannel(String peerId) => false;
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
  /// Every call signal: peer, type, payload.
  final sent = <(String, String, String)>[];

  /// The share announcements among them.
  List<(String, String)> get states => [
        for (final (peer, type, payload) in sent)
          if (type == 'screen_state') (peer, payload),
      ];

  @override
  dynamic noSuchMethod(Invocation invocation) {
    final name = invocation.memberName.toString();
    final args = invocation.namedArguments;
    if (args[#signalType] case final String type) {
      sent.add((
        '${args[#peerId] ?? args[#forwarderPeerId]}',
        type,
        args[#payload] as String,
      ));
    }
    if (name.contains('RelayOnly') || name.contains('Trusted')) return false;
    return Future<void>.value();
  }
}
