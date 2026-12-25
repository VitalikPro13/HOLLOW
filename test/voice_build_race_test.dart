import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/test_app.dart';

/// A capture, connection or renderer that lands after its call was replaced or
/// ended is freed, and never touches what the newer call built.
///
/// The real `VoiceService` over a fake plugin that counts what stays open.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final plugin = _Plugin();
  setUpAll(() {
    RustLib.initMock(api: _Api());
    SoundService.enabled = false;
    plugin.install();
  });
  setUp(plugin.reset);

  Future<void> settle([int ms = 60]) =>
      Future<void>.delayed(Duration(milliseconds: ms));
  // A busy machine reaches the result late, so the wait is for the result.
  Future<void> until(bool Function() done) async {
    for (var i = 0; i < 500 && !done(); i++) {
      await settle(10);
    }
  }
  String offer(String id) => '{"call_id":"$id","sdp":"v=0\\r\\n"}';

  CallNotifier calls() {
    final c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      voiceChannelProvider.overrideWith(_NotInRoom.new),
      audioInputDeviceProvider.overrideWith(_Input.new),
      callProvider.overrideWith(_Call.new),
    ]));
    addTearDown(c.dispose);
    return c.read(callProvider.notifier);
  }

  group('calls', () {
    Future<void> accept(CallNotifier call, String id) async {
      await call.handleCallSignal('peer', 'invite', '{"call_id":"$id"}');
      await call.acceptCall();
    }

    test('one call frees its microphone', () async {
      final call = calls();
      await accept(call, 'c0');
      await call.handleCallSignal('peer', 'sdp_offer', offer('c0'));
      await settle();
      expect(plugin.open, ['stream', 'pc'], reason: 'control');
      await call.endCall();
      await settle();
      expect(plugin.open, isEmpty);
    });

    test('a redial answered while the first mic prompt is up leaves no mic open',
        () async {
      final call = calls();
      final prompt = plugin.hold('getUserMedia');
      await accept(call, 'c1');
      final one = call.handleCallSignal('peer', 'sdp_offer', offer('c1'));
      await settle();
      await call.handleCallSignal('peer', 'end', 'c1');
      await accept(call, 'c2');
      final two = call.handleCallSignal('peer', 'sdp_offer', offer('c2'));
      await settle();
      prompt.complete();
      await one;
      await two;
      await settle();
      expect(plugin.open, ['stream', 'pc'], reason: 'the second call only');
      expect(call.debugVoiceService.activeCallId, 'c2');
      await call.endCall();
      await settle();
      expect(plugin.open, isEmpty);
    });

    // The far side of a rebuild sends its candidates right behind the request,
    // before its offer, and each of them once.
    for (final step in ['streamDispose', 'peerConnectionClose']) {
      test('a rebuild asked of us keeps the candidates that come during $step',
          () async {
        final call = calls();
        await accept(call, 'c1');
        await call.handleCallSignal('peer', 'sdp_offer', offer('c1'));
        await settle();
        final old = plugin.newestPc;
        final gate = plugin.hold(step);
        final restart = call.handleCallSignal('peer', 'media_restart', 'c1');
        await settle();
        expect(plugin.held, [step]);
        await call.handleCallSignal('peer', 'ice',
            '{"call_id":"c1","candidate":"x","sdpMid":"0","sdpMLineIndex":0}');
        final built = call.handleCallSignal('peer', 'sdp_offer', offer('c1'));
        gate.complete();
        await restart;
        await built;
        await settle();
        expect(plugin.newestPc, isNot(old));
        expect(plugin.callsOn(plugin.newestPc), contains('addCandidate'));
        await call.endCall();
        await settle();
        expect(plugin.open, isEmpty);
      });
    }

    for (final step in ['getUserMedia', 'createPeerConnection', 'createAnswer']) {
      test('a first call stuck in $step never answers the redial', () async {
        final call = calls();
        final gate = plugin.hold(step);
        await accept(call, 'c1');
        final one = call.handleCallSignal('peer', 'sdp_offer', offer('c1'));
        await settle();
        await call.handleCallSignal('peer', 'end', 'c1');
        await accept(call, 'c2');
        gate.complete();
        await one;
        expect(plugin.open, isEmpty);
        _Api.signals.clear();
        await call.handleCallSignal('peer', 'sdp_offer', offer('c2'));
        await settle();
        expect(call.debugVoiceService.activeCallId, 'c2');
        expect(plugin.open, ['stream', 'pc']);
        expect(_Api.signals, contains('sdp_answer'));
      });
    }
  });

  group('the service', () {
    late VoiceService s;
    setUp(() => s = VoiceService(localPeerId: 'me')
      ..debugCryptorFactory = FakeFrameCryptorFactory());

    Future<Object?> outcome(Future<Object?> f) =>
        f.then<Object?>((_) => null, onError: (Object e) => e);

    final builds = <String, Future<String> Function(VoiceService, String)>{
      'createOffer': (s, id) => s.createOffer('peer', id),
      'handleOffer': (s, id) async {
        await s.handleIceCandidate(id, 'candidate', '0', 0);
        return s.handleOffer('peer', id, 'v=0\r\n');
      },
    };
    for (final MapEntry(key: name, value: build) in builds.entries) {
      final steps = [
        'setVoiceChain',
        'getUserMedia',
        'setInputGate',
        'createPeerConnection',
        'addTrack',
        if (name == 'createOffer') 'createOffer' else 'createAnswer',
        'setLocalDescription',
        if (name == 'handleOffer') ...['setRemoteDescription', 'addCandidate'],
      ];
      for (final step in steps) {
        test('$name ended during $step keeps nothing', () async {
          final gate = plugin.hold(step);
          final built = outcome(build(s, 'c1'));
          await settle();
          expect(plugin.held, hasLength(1), reason: 'the step was reached');
          await s.endCall();
          plugin.seen.clear();
          gate.complete();
          expect(await built, isA<MediaSuperseded>());
          await settle();
          expect(plugin.open, isEmpty);
          expect(
              plugin.seen.where((c) =>
                  c.startsWith('getUserMedia') || c == 'createPeerConnection'),
              isEmpty,
              reason: 'nothing opens for a call that is gone');
          expect(s.localRenderer, isNull);
          expect(s.isVideoEnabled, isFalse);
        });

        test('$name replaced during $step leaves the newer call whole',
            () async {
          final gate = plugin.hold(step);
          final built = outcome(build(s, 'c1'));
          await settle();
          await build(s, 'c2');
          await settle();
          final pc = plugin.newestPc;
          final theirs = plugin.callsOn(pc);
          gate.complete();
          expect(await built, isA<MediaSuperseded>());
          await settle();
          expect(plugin.callsOn(pc), theirs,
              reason: 'the older build touches nothing of the newer one');
          expect(s.activeCallId, 'c2');
          expect(plugin.open,
              unorderedEquals(['stream', 'pc']));
          await s.endCall();
          expect(plugin.open, isEmpty);
        });
      }
    }

    test('a build whose clearing of the last call was overtaken stops there',
        () async {
      for (final MapEntry(key: name, value: build) in builds.entries) {
        await build(s, 'c0');
        final gate = plugin.hold('streamDispose');
        final built = outcome(build(s, 'c1'));
        await settle();
        await s.endCall();
        plugin.seen.clear();
        gate.complete();
        expect(await built, isA<MediaSuperseded>());
        expect(s.activeCallId, isNull, reason: name);
        expect(plugin.seen, isNot(contains('setVoiceChain')));
        expect(plugin.open, isEmpty);
      }
    });

    test('an older answer never says the newer connection has its description',
        () async {
      final answer = builds['handleOffer']!;
      final old = plugin.hold('setRemoteDescription');
      final built = outcome(answer(s, 'c1'));
      await settle();
      final young = plugin.hold('addTrack');
      final next = answer(s, 'c2');
      await settle();
      expect(plugin.held, ['setRemoteDescription', 'addTrack']);
      old.complete();
      expect(await built, isA<MediaSuperseded>());
      expect(plugin.callsOn(plugin.newestPc), isNot(contains('addCandidate')),
          reason: 'libwebrtc loses a candidate given to it before that');
      young.complete();
      await next;
      expect(plugin.callsOn(plugin.newestPc), contains('addCandidate'));
    });

    test('a mic is not opened for a call that ended before its turn', () async {
      final gate = plugin.hold('setVoiceChain');
      final built = outcome(s.createOffer('peer', 'c1'));
      await settle();
      expect(plugin.held, contains('setVoiceChain'));
      await s.endCall();
      gate.complete();
      expect(await built, isA<MediaSuperseded>());
      expect(plugin.seen, isNot(contains('getUserMedia')));
    });

    test('a teardown still running spares the call that began meanwhile',
        () async {
      await s.createOffer('peer', 'c1');
      final gate = plugin.hold('streamDispose');
      final ending = s.endCall();
      await settle();
      final next = s.createOffer('peer', 'c2');
      await settle();
      gate.complete();
      await ending;
      await next;
      expect(s.activeCallId, 'c2');
      expect(s.hasActiveCall, isTrue);
      expect(plugin.open, ['stream', 'pc']);
      await s.endCall();
      expect(plugin.open, isEmpty);
    });

    for (final step in ['getUserMedia video', 'addTrack', 'createVideoRenderer']) {
      test('a camera still opening ($step) as the call ends is closed',
          () async {
        await s.createOffer('peer', 'c1');
        await s.setSframeKey('peer', Uint8List(32));
        final gate = plugin.hold(step);
        final toggled = s.toggleVideo();
        await settle();
        expect(plugin.held, contains(step));
        await s.endCall();
        gate.complete();
        expect(await toggled, isFalse);
        await settle();
        expect(plugin.open, isEmpty);
        expect(s.localRenderer, isNull);
        expect(s.isVideoEnabled, isFalse);
      });
    }

    for (final step in ['getUserMedia video', 'addTrack', 'createVideoRenderer']) {
      test('a camera still being switched ($step) as the call ends is closed',
          () async {
        await s.createOffer('peer', 'c1');
        await s.setSframeKey('peer', Uint8List(32));
        expect(await s.toggleVideo(), isTrue);
        final gate = plugin.hold(step);
        final switched = s.setCameraDevice('another');
        await settle();
        expect(plugin.held, contains(step));
        await s.endCall();
        gate.complete();
        expect(await switched, isFalse);
        await settle();
        expect(plugin.open, isEmpty);
        expect(s.localRenderer, isNull);
      }, skip: Platform.isLinux ? 'Linux never switches a live camera' : null);
    }

    for (final found in ['announced', 'found by the safety net']) {
      test('a peer picture ($found) still opening as the call ends is closed',
          () async {
        FakeJsepPc.modelReceivers = true;
        addTearDown(() => FakeJsepPc.modelReceivers = false);
        var shown = 0;
        s.onRemoteVideoTrack = (_) => shown++;
        final me = FakeJsepPc('me'), far = FakeJsepPc('far');
        s.debugAdoptPeerConnection(me, callId: 'c1', peerId: 'peer');
        if (found != 'announced') me.onTrack = null;
        final gate = plugin.hold('createVideoRenderer');
        await far.addTrack(FakeJsepTrack('cam', kind: 'video'));
        await s.handleRenegotiationOffer((await far.createOffer()).sdp!);
        await until(() => plugin.held.length == 1);
        expect(plugin.held, hasLength(1));
        await s.endCall();
        gate.complete();
        await until(() => plugin.open.isEmpty);
        await settle();
        expect(plugin.open, isEmpty);
        expect(s.remoteRenderer, isNull);
        expect(shown, 0);
      });
    }

    test('a build that fails on its own still frees everything', () async {
      plugin.fail = 'createOffer';
      expect(await outcome(s.createOffer('peer', 'c1')),
          isNot(isA<MediaSuperseded>()));
      expect(plugin.open, isEmpty);
      expect(s.hasActiveCall, isFalse);
    });

    test('an older build that fails late does not end the newer call',
        () async {
      final gate = plugin.hold('createOffer');
      final built = outcome(s.createOffer('peer', 'c1'));
      await settle();
      await s.createOffer('peer', 'c2');
      gate.completeError(PlatformException(code: 'closed'));
      expect(await built, isA<MediaSuperseded>());
      expect(s.activeCallId, 'c2');
      expect(plugin.open, ['stream', 'pc']);
    });
  });
}

/// The plugin's native side, by what it still holds.
class _Plugin {
  final _open = <String, String>{};
  final seen = <String>[];

  /// Steps that waited on their gate.
  final held = <String>[];
  final _gates = <String, Completer<void>>{};
  var _n = 0;

  /// A step that throws.
  String? fail;

  final _onPc = <String, List<String>>{};
  String newestPc = '';

  /// The calls connection [pc] has had.
  List<String> callsOn(String pc) => [...?_onPc[pc]];

  List<String> get open => _open.values.toList();

  void reset() {
    _open.clear();
    seen.clear();
    _onPc.clear();
    held.clear();
    _gates.clear();
    fail = null;
    _Api.signals.clear();
  }

  /// The next [step] waits for the returned gate, later ones pass; "x 2" is
  /// the second x from here on.
  Completer<void> hold(String step) => _gates[step] = Completer<void>();

  void install() {
    final m = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    m.setMockMethodCallHandler(
        const MethodChannel('FlutterWebRTC.Event'), (_) async => null);
    m.setMockMethodCallHandler(const MethodChannel('FlutterWebRTC.Method'),
        (c) async {
      final a = c.arguments is Map ? c.arguments as Map : const {};
      final video = c.method == 'getUserMedia' &&
          (a['constraints'] as Map)['video'] != false;
      final step = video ? 'getUserMedia video' : c.method;
      seen.add(step);
      final second = _gates.remove('$step 2');
      if (second != null) _gates[step] = second;
      if (a['peerConnectionId'] case final String pc) {
        (_onPc[pc] ??= []).add(step);
      }
      final gate = second == null ? _gates.remove(step) : null;
      if (gate != null) {
        held.add(step);
        await gate.future;
      }
      if (step == fail) throw PlatformException(code: 'failed');
      switch (c.method) {
        case 'getUserMedia':
          final id = 's${++_n}', kind = video ? 'video' : 'audio';
          _open[id] = 'stream';
          final track = {'id': 't$id', 'label': 'x', 'kind': kind, 'enabled': true};
          return {
            'streamId': id,
            'videoTracks': [if (video) track],
            'audioTracks': [if (!video) track],
          };
        case 'createLocalMediaStream':
          final id = 's${++_n}';
          _open[id] = 'stream';
          return {'streamId': id};
        case 'streamDispose':
          _open.remove('${a['streamId']}');
        case 'createPeerConnection':
          final id = 'pc${++_n}';
          m.setMockMethodCallHandler(
              MethodChannel('FlutterWebRTC/peerConnectionEvent$id'),
              (_) async => null);
          _open[id] = 'pc';
          newestPc = id;
          return {'peerConnectionId': id};
        case 'peerConnectionDispose':
          _open.remove('${a['peerConnectionId']}');
        case 'createVideoRenderer':
          final id = ++_n;
          m.setMockMethodCallHandler(
              MethodChannel('FlutterWebRTC/Texture$id'), (_) async => null);
          _open['r$id'] = 'renderer';
          return {'textureId': id};
        case 'videoRendererDispose':
          _open.remove('r${a['textureId']}');
        case 'createOffer' || 'createAnswer':
          return {
            'sdp': 'v=0\r\n',
            'type': c.method == 'createOffer' ? 'offer' : 'answer',
          };
        case 'addTrack':
          return {
            'senderId': 'x',
            'ownsTrack': true,
            'track': {'id': 't', 'label': '', 'kind': 'audio', 'enabled': true},
            'dtmfSender': <String, dynamic>{},
            'rtpParameters': {
              'transactionId': '',
              'rtcp': {'cname': '', 'reducedSize': false},
              'headerExtensions': [],
              'encodings': [],
              'codecs': [],
            },
          };
        case 'getSenders':
          return {'senders': []};
        case 'getReceivers':
          return {'receivers': []};
        case 'getTransceivers':
          return {'transceivers': []};
      }
      return null;
    });
  }
}

class _Call extends CallNotifier {
  @override
  VoiceService createVoiceService() => VoiceService(localPeerId: 'me');
}

class _Input extends AudioInputDeviceNotifier {
  @override
  Future<String?> build() async => null;
}

class _NotInRoom extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState();
}

class _Api implements RustLibApi {
  static final signals = <String>[];

  @override
  dynamic noSuchMethod(Invocation invocation) {
    final name = invocation.memberName.toString();
    if (name.contains('crateApiNetworkCallSendSignal')) {
      signals.add('${invocation.namedArguments[#signalType]}');
    }
    return name.contains('crateApi')
        ? Future<void>.value()
        : super.noSuchMethod(invocation);
  }
}
