import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/local_meter_loopback.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/services/voice_chain_native.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/core/voice/voice_chain_settings.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_mic.dart';

/// The call services drive the native voice chain with ONE settings JSON
/// (setVoiceChain, sent at every capture start and on every change), and
/// WebRTC's own noise suppression is on exactly while the chain's is off or
/// cannot run here: a call never sits with none, and never with two.

class _Api implements RustLibApi {
  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _FakeSender implements RTCRtpSender {
  _FakeSender(this.track);

  @override
  final MediaStreamTrack? track;

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

class _FakePc implements RTCPeerConnection {
  final live = <_FakeSender>[];

  @override
  RTCSignalingState? get signalingState =>
      RTCSignalingState.RTCSignalingStateStable;

  @override
  RTCPeerConnectionState? get connectionState =>
      RTCPeerConnectionState.RTCPeerConnectionStateConnected;

  @override
  Future<List<RTCRtpSender>> getSenders() async => List.of(live);

  @override
  Future<bool> removeTrack(RTCRtpSender sender) async => live.remove(sender);

  @override
  Future<RTCRtpSender> addTrack(MediaStreamTrack track,
      [MediaStream? stream]) async {
    final s = _FakeSender(track);
    live.add(s);
    return s;
  }

  @override
  Future<void> close() async {}

  @override
  Future<void> dispose() async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

/// The plugin as the services see it: records every settings JSON and every
/// capture's noise suppression constraint, and answers getCaptureLevel with
/// [voice] as the chain's state.
class _Plugin {
  final sent = <String>[];
  final gumNs = <bool>[];
  final order = <String>[];
  Map<String, dynamic> voice = {'state': 'ready', 'engine': 'dpdfnet', 'frames': 10};
  /// getCaptureLevel answers `loading` this many times before [voice].
  int loadingPolls = 0;

  void install() {
    const webrtc = MethodChannel('FlutterWebRTC.Method');
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(webrtc, (call) async {
      switch (call.method) {
        case 'setVoiceChain':
          sent.add((call.arguments as Map)['json'] as String);
          order.add('setVoiceChain');
          return true;
        case 'getUserMedia':
          final audio = (call.arguments as Map)['constraints']['audio'] as Map;
          gumNs.add(audio['noiseSuppression'] as bool);
          order.add('getUserMedia');
          final n = gumNs.length - 1;
          return {
            'streamId': 'mic-$n',
            'audioTracks': [
              {'id': 'mic-$n', 'label': 'mic', 'kind': 'audio', 'enabled': true},
            ],
            'videoTracks': [],
          };
        case 'frameCryptorFactoryCreateKeyProvider':
          return {'keyProviderId': 'kp'};
        case 'getCaptureLevel':
          order.add('getCaptureLevel');
          if (loadingPolls > 0) {
            loadingPolls--;
            return {
              'levelDb': -100.0,
              'voice': {'state': 'loading', 'engine': 'off', 'frames': 0},
            };
          }
          return {'levelDb': -100.0, 'voice': voice};
      }
      return null;
    });
  }
}

VoiceChannelService _vc() => VoiceChannelService(
      localPeerId: 'me',
      iceServers: const {},
      aloneMeter: AloneMeterKeeper<MediaStream, Object>(
        start: (_) async => Object(),
        stop: (_) async {},
      ),
    );

VoiceChainSettings _nsOff() => VoiceChainSettings.defaults
    .edit((s) => s.copyWith(ns: s.ns.copyWith(on: false)));

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => RustLib.initMock(api: _Api()));
  setUp(() => debugOverlayMic = overlayMicOn(FakeMic([])));

  group('noiseSuppressionDown', () {
    Map<String, dynamic> level(Map<String, dynamic>? voice) =>
        {'levelDb': -40.0, 'voice': ?voice};

    test('a chain that cannot run is down; one loading or running is not', () {
      expect(VoiceChainNative.noiseSuppressionDown(level(null)), isTrue,
          reason: 'a plugin with no chain readout runs no chain');
      for (final s in ['failed', 'unavailable', 'bypassed']) {
        expect(VoiceChainNative.noiseSuppressionDown(level({'state': s})), isTrue,
            reason: s);
      }
      expect(VoiceChainNative.noiseSuppressionDown(level({'state': 'loading'})),
          isFalse);
      expect(
          VoiceChainNative.noiseSuppressionDown(
              level({'state': 'ready', 'engine': 'rnnoise'})),
          isFalse);
      expect(
          VoiceChainNative.noiseSuppressionDown(
              level({'state': 'ready', 'engine': 'off'})),
          isTrue,
          reason: 'a running chain with no engine suppresses nothing');
    });

    test('a chain that reads ready but never ran a frame is down', () {
      Map<String, dynamic> ready(Map<String, dynamic> extra) => level(
          {'state': 'ready', 'engine': 'dpdfnet', 'rc': 0, ...extra});
      for (final rc in [3, 4]) {
        expect(
            VoiceChainNative.noiseSuppressionDown(
                ready({'rc': rc, 'frames': 900, 'seen': 900})),
            isTrue,
            reason: 'rc $rc: the last frame never ran through the chain');
      }
      expect(
          VoiceChainNative.noiseSuppressionDown(
              ready({'frames': 0, 'seen': 400})),
          isTrue,
          reason: 'capture flows yet Rust counted no frame');
      expect(
          VoiceChainNative.noiseSuppressionDown(
              ready({'frames': 0, 'seen': 3})),
          isFalse,
          reason: 'the first frames of a fresh handle are not judged');
      expect(
          VoiceChainNative.noiseSuppressionDown(
              ready({'frames': 400, 'seen': 400})),
          isFalse);
      expect(
          VoiceChainNative.noiseSuppressionDown(
              ready({'rc': 2, 'frames': 400, 'seen': 400})),
          isFalse,
          reason: 'rc 2: Rust fell back by itself and keeps running');
    });
  });

  group('VoiceChainWatch', () {
    test('judges at 4 s, every 2 s while loading, every 15 s after, until '
        'told to stop', () async {
      final waits = <Duration>[];
      final states = ['loading', 'loading', 'ready', 'ready', 'ready'];
      var judged = 0;
      await VoiceChainWatch.run(
        judge: () async => states[judged++],
        keepGoing: () => judged < states.length,
        wait: (d) async => waits.add(d),
      );
      expect(judged, states.length);
      expect(waits, const [
        Duration(seconds: 4),
        Duration(seconds: 2),
        Duration(seconds: 2),
        Duration(seconds: 15),
        Duration(seconds: 15),
      ]);
    });

    test('a late failure flips WebRTC NS back on mid-session', () async {
      final plugin = _Plugin()..install();
      final svc = _vc();
      await svc.startAudio('srv', 'vc');
      svc.debugAdoptPeer('peer', _FakePc());
      var ticks = 0;
      final sequence = <Map<String, dynamic>>[
        {'state': 'loading', 'engine': 'off'},
        {'state': 'ready', 'engine': 'dpdfnet', 'rc': 0, 'frames': 400, 'seen': 400},
        {'state': 'bypassed', 'engine': 'dpdfnet', 'rc': 3, 'frames': 900, 'seen': 900},
      ];
      await VoiceChainWatch.run(
        judge: () async {
          plugin.voice = sequence[ticks++];
          await svc.reconcileVoiceChain();
          return svc.lastVoiceChainState;
        },
        keepGoing: () => ticks < sequence.length && !svc.voiceChainFallbackOn,
        wait: (_) async {},
      );
      expect(plugin.gumNs, [false, true],
          reason: 'the panic 30 s into the session re-arms WebRTC NS');
      expect(svc.voiceChainFallbackOn, isTrue);
      await svc.closeAll();
    });
  });

  group('voice channel', () {
    test('a capture sends the settings first and drops WebRTC NS', () async {
      final plugin = _Plugin()..install();
      final svc = _vc();
      await svc.startAudio('srv', 'vc');
      expect(
          plugin.order.where((m) => m != 'getCaptureLevel').take(2),
          ['setVoiceChain', 'getUserMedia'],
          reason: 'the chain gets its settings before the mic opens');
      expect(plugin.sent.first, VoiceChainSettings.defaults.toNativeJson());
      expect(plugin.gumNs, [false]);
      await svc.closeAll();
    });

    test('a capture waits for a chain still loading, then opens without '
        'WebRTC NS', () async {
      final plugin = _Plugin()..loadingPolls = 3;
      plugin.install();
      final svc = _vc();
      await svc.startAudio('srv', 'vc');
      final gum = plugin.order.indexOf('getUserMedia');
      expect(plugin.order.take(gum).where((m) => m == 'getCaptureLevel').length,
          4, reason: 'three loading readings and the ready one, all before '
              'the mic opens');
      expect(plugin.gumNs, [false]);
      expect(svc.voiceChainFallbackOn, isFalse);
      await svc.closeAll();
    });

    test('a chain still loading past the bound opens the mic with WebRTC NS, '
        'never raw', () async {
      final plugin = _Plugin()
        ..voice = {'state': 'loading', 'engine': 'off', 'frames': 0};
      plugin.install();
      VoiceChainNative.debugReadyBound = const Duration(milliseconds: 60);
      addTearDown(() => VoiceChainNative.debugReadyBound = null);
      final svc = _vc();
      await svc.startAudio('srv', 'vc');
      expect(plugin.gumNs, [true]);
      expect(svc.voiceChainFallbackOn, isTrue);
      await svc.closeAll();
    });

    test('a chain that already failed keeps WebRTC NS from the first frame',
        () async {
      final plugin = _Plugin()..voice = {'state': 'failed', 'engine': 'off'};
      plugin.install();
      final svc = _vc();
      await svc.startAudio('srv', 'vc');
      expect(plugin.gumNs, [true]);
      await svc.closeAll();
    });

    test('only a noise suppression flip re-captures the mic', () async {
      final plugin = _Plugin()..install();
      final svc = _vc();
      await svc.startAudio('srv', 'vc');
      svc.debugAdoptPeer('peer', _FakePc());
      final edited = VoiceChainSettings.defaults.edit(
          (s) => s.copyWith(limiter: s.limiter.copyWith(ceilingDb: -2.0)));
      await svc.updateVoiceChain(edited);
      expect(plugin.sent.last, edited.toNativeJson());
      expect(plugin.gumNs, [false], reason: 'a limiter edit is live, no re-capture');
      await svc.updateVoiceChain(_nsOff());
      expect(plugin.gumNs, [false, true],
          reason: 'noise suppression off: WebRTC NS takes over');
      await svc.updateVoiceChain(VoiceChainSettings.defaults);
      expect(plugin.gumNs, [false, true, false]);
      await svc.closeAll();
    });

    test('reconcile falls back to WebRTC NS when the chain cannot run',
        () async {
      final plugin = _Plugin();
      plugin.install();
      final svc = _vc();
      await svc.startAudio('srv', 'vc');
      svc.debugAdoptPeer('peer', _FakePc());
      expect(plugin.gumNs, [false]);
      plugin.voice = {'state': 'loading', 'engine': 'off'};
      await svc.reconcileVoiceChain();
      expect(plugin.gumNs, [false], reason: 'a mid-call re-create loading is '
          'judged again, not a failure');
      plugin.voice = {'state': 'ready', 'engine': 'dpdfnet', 'frames': 400};
      await svc.reconcileVoiceChain();
      expect(plugin.gumNs, [false], reason: 'a running chain needs no fallback');
      plugin.voice = {'state': 'ready', 'engine': 'off', 'frames': 800};
      await svc.reconcileVoiceChain();
      expect(plugin.gumNs, [false, true]);
      await svc.reconcileVoiceChain();
      expect(plugin.gumNs, [false, true], reason: 'the fallback holds');
      await svc.closeAll();
    });
  });

  group('DM call', () {
    test('updateVoiceChain reports a re-capture only when WebRTC NS flips',
        () async {
      final plugin = _Plugin()..install();
      final svc = VoiceService(localPeerId: 'me');
      expect(await svc.updateVoiceChain(_nsOff()), isFalse,
          reason: 'no call: nothing to re-capture');
      expect(plugin.sent.single, _nsOff().toNativeJson(),
          reason: 'settings reach the chain even outside a call');
    });
  });
}
