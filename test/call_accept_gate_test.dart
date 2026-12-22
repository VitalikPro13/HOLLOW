import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/recording_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/test_app.dart';

/// No signal opens the microphone of a call the person called has not
/// accepted, or of one that has ended. An offer names only its call id, so one
/// sent behind the invite was answered while the phone still rang.
///
/// Drives the real `CallNotifier`.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() {
    RustLib.initMock(api: _Api());
    SoundService.enabled = false;
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    for (final name in ['FlutterWebRTC.Method', 'FlutterWebRTC.Event']) {
      messenger.setMockMethodCallHandler(MethodChannel(name), (_) async => null);
    }
  });
  setUp(() {
    _Api.signals.clear();
    _Api.records = 0;
    _Api.log.clear();
  });

  /// [prefs] holds the wait for the device settings, before the microphone.
  ({ProviderContainer c, _Call call, _Voice voice}) rig(
      [CallState? live, Completer<void>? prefs]) {
    final voice = _Voice();
    final c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      voiceChannelProvider.overrideWith(_NotInRoom.new),
      audioInputDeviceProvider.overrideWith(() => _Input(prefs)),
      callProvider.overrideWith(() => _Call(voice, live)),
    ]));
    addTearDown(c.dispose);
    return (c: c, call: c.read(callProvider.notifier) as _Call, voice: voice);
  }

  Future<void> settle() => Future<void>.delayed(const Duration(milliseconds: 20));

  CallState ringing(CallDirection d) => CallState(
      status: CallStatus.ringing, peerId: 'peer', callId: 'c1', direction: d);

  const live = CallState(
      status: CallStatus.active,
      peerId: 'peer',
      callId: 'c1',
      direction: CallDirection.incoming);

  String offer([String id = 'c1']) => '{"call_id":"$id","sdp":"v=0"}';

  final media = <String, String>{
    'sdp_offer': offer(),
    'sdp_answer': offer(),
    'ice': '{"call_id":"c1","candidate":"x","sdpMid":"0","sdpMLineIndex":0}',
    'media_restart': 'c1',
    'sdp_over_cap': '{"call_id":"c1","of":"sdp_offer"}',
    'video_state': '{"call_id":"c1","enabled":true}',
    'screen_state': '{"call_id":"c1","enabled":true}',
    'screen_offer': offer(),
    'screen_answer': offer(),
    'screen_ice': '{"call_id":"c1","candidate":"x","role":"offerer"}',
    'screen_watch': '{"call_id":"c1","want":true}',
    'recording_start': 'c1',
    'recording_stop': 'c1',
  };

  for (final direction in CallDirection.values) {
    group('while it rings (${direction.name})', () {
      for (final e in media.entries) {
        test('${e.key} does nothing', () async {
          final before = ringing(direction);
          final r = rig(before);
          final recording = r.c.read(recordingProvider);
          await r.call.handleCallSignal('peer', e.key, e.value);
          await settle();
          expect(r.voice.calls, isEmpty);
          expect(r.c.read(callProvider), same(before));
          expect(r.c.read(recordingProvider), same(recording));
          expect(_Api.signals, isEmpty);
          expect('${_Api.log}', contains('Dropped ${e.key} from peer'),
              reason: 'refused at the door, not by its handler');
        });
      }

      test('a media restart does not open the way for an offer', () async {
        final r = rig(ringing(direction));
        await r.call.handleCallSignal('peer', 'media_restart', 'c1');
        await r.call.handleCallSignal('peer', 'sdp_offer', offer());
        await settle();
        expect(r.voice.calls, isEmpty);
      });

      test('the peer can still mute and end', () async {
        final r = rig(ringing(direction));
        await r.call.handleCallSignal(
            'peer', 'audio_state', '{"call_id":"c1","muted":true}');
        expect(r.c.read(callProvider).remoteMuted, isTrue);
        await r.call.handleCallSignal('peer', 'end', 'c1');
        expect(r.c.read(callProvider).status, CallStatus.idle);
      });
    });
  }

  for (final end in ['end', 'reject', 'busy', 'answered_elsewhere']) {
    test('a $end stops the ringing', () async {
      final r = rig(ringing(CallDirection.incoming));
      await r.call.handleCallSignal('peer', end, 'c1');
      await settle();
      expect(r.c.read(callProvider).status, CallStatus.idle);
    });
  }

  test('a call another device of ours was too busy for is still logged',
      () async {
    final r = rig();
    await r.call.handleCallSignal('peer', 'invite_busy', '{"call_id":"c1"}');
    await settle();
    expect(_Api.records, 1);
  });

  group('once accepted', () {
    test('an offer right behind our accept is answered', () async {
      final r = rig();
      await r.call.handleCallSignal('peer', 'invite', '{"call_id":"c1"}');
      final accepting = r.call.acceptCall();
      await r.call.handleCallSignal('peer', 'sdp_offer', offer());
      await accepting;
      expect(r.voice.calls, ['handleOffer c1']);
      expect(_Api.signals, containsAll(['accept', 'sdp_answer']));
    });

    test('their accept makes us offer', () async {
      final r = rig();
      await r.call.startCall('peer');
      final id = r.c.read(callProvider).callId!;
      await r.call.handleCallSignal('peer', 'accept', '{"call_id":"$id"}');
      expect(r.voice.calls, ['createOffer $id']);
      expect(_Api.signals, containsAllInOrder(['invite', 'sdp_offer']));
    });

    test('both dialled at once: theirs opens nothing until we accept it',
        () async {
      final r = rig();
      await r.call.startCall('zzz-peer');
      expect(r.c.read(callProvider).direction, CallDirection.outgoing);
      await r.call.handleCallSignal('zzz-peer', 'invite', '{"call_id":"c9"}');
      expect(r.c.read(callProvider).direction, CallDirection.incoming,
          reason: 'the polite side takes their call');
      await r.call.handleCallSignal('zzz-peer', 'sdp_offer', offer('c9'));
      expect(r.voice.calls, isEmpty);
      await r.call.acceptCall();
      await r.call.handleCallSignal('zzz-peer', 'sdp_offer', offer('c9'));
      expect(r.voice.calls, ['handleOffer c9']);
    });

    test('a call another device of ours took opens nothing here', () async {
      final r = rig(ringing(CallDirection.incoming));
      await r.call.handleCallSignal('peer', 'answered_elsewhere', 'c1');
      await r.call.handleCallSignal('peer', 'sdp_offer', offer());
      expect(r.voice.calls.where((c) => c != 'endCall'), isEmpty);
    });

    test('a media rebuild the peer asks for still goes through', () async {
      final r = rig(live);
      await r.call.handleCallSignal('peer', 'media_restart', 'c1');
      await r.call.handleCallSignal('peer', 'sdp_offer', offer());
      expect(r.voice.calls, ['endCall', 'handleOffer c1']);
      expect(_Api.signals, ['sdp_answer']);
    });
  });

  group('a call that ends on the way', () {
    const accepted = CallState(
        status: CallStatus.connecting,
        peerId: 'peer',
        callId: 'c1',
        direction: CallDirection.incoming);

    test('before the microphone never opens it', () async {
      final r = rig(accepted);
      final answering = r.call.handleCallSignal('peer', 'sdp_offer', offer());
      final ending = r.call.handleCallSignal('peer', 'end', 'c1');
      await answering;
      await ending;
      expect(r.voice.calls, ['endCall']);
      expect(_Api.signals, isEmpty);
    });

    test('while the peer rebuild is closing never opens it', () async {
      final r = rig(live);
      final gate = r.voice.endGate = Completer<void>();
      final restarting =
          r.call.handleCallSignal('peer', 'media_restart', 'c1');
      final answering = r.call.handleCallSignal('peer', 'sdp_offer', offer());
      final ending = r.call.handleCallSignal('peer', 'end', 'c1');
      gate.complete();
      await Future.wait([restarting, answering, ending]);
      expect(r.voice.calls.where((c) => c != 'endCall'), isEmpty);
    });

    test('takes no offer while it is being ended', () async {
      final r = rig(live);
      final gate = r.voice.endGate = Completer<void>();
      final ending = r.call.endCall();
      await settle();
      await r.call.handleCallSignal('peer', 'sdp_offer', offer());
      gate.complete();
      await ending;
      expect(r.voice.calls, ['endCall']);
    });

    test('takes no retried re-offer while it is being ended', () async {
      final r = rig(live);
      r.voice.active = true;
      await r.call.handleCallSignal('peer', 'sdp_offer', offer());
      expect(r.voice.calls, ['reoffer']);
      final gate = r.voice.endGate = Completer<void>();
      final ending = r.call.endCall();
      await Future<void>.delayed(const Duration(milliseconds: 1400));
      gate.complete();
      await ending;
      expect(r.voice.calls, ['reoffer', 'endCall']);
    });

    test('and rings again under a new id never opens it', () async {
      final prefs = Completer<void>();
      final r = rig(accepted, prefs);
      final answering = r.call.handleCallSignal('peer', 'sdp_offer', offer());
      await r.call.handleCallSignal('peer', 'end', 'c1');
      await r.call.handleCallSignal('peer', 'invite', '{"call_id":"c2"}');
      expect(r.c.read(callProvider).status, CallStatus.ringing);
      prefs.complete();
      await answering;
      expect(r.voice.calls, ['endCall']);
      expect(r.voice.micOpen, isFalse);
    });

    test('before our own offer never opens it', () async {
      final prefs = Completer<void>();
      final r = rig(null, prefs);
      await r.call.startCall('peer');
      final id = r.c.read(callProvider).callId!;
      final offering =
          r.call.handleCallSignal('peer', 'accept', '{"call_id":"$id"}');
      await r.call.handleCallSignal('peer', 'end', id);
      prefs.complete();
      await offering;
      expect(r.voice.calls, ['endCall']);
    });

    // The microphone opens inside these calls, after the teardown looked.
    for (final (name, start) in <(String, Future<void> Function(_Call))>[
      ('answered', (c) => c.handleCallSignal('peer', 'sdp_offer', offer())),
      ('rebuilt', (c) => c.debugRebuildMediaSession()),
    ]) {
      test('while its media is $name closes the microphone', () async {
        final r = rig(live);
        final gate = r.voice.buildGate = Completer<void>();
        final building = start(r.call);
        await settle();
        _Api.signals.clear();
        await r.call.handleCallSignal('peer', 'end', 'c1');
        gate.complete();
        await building;
        await settle();
        expect(r.voice.micOpen, isFalse);
        expect(_Api.signals, isEmpty, reason: 'nothing lets the peer connect');
      });
    }

    test('while our first offer is made closes the microphone', () async {
      final r = rig();
      await r.call.startCall('peer');
      final id = r.c.read(callProvider).callId!;
      final gate = r.voice.buildGate = Completer<void>();
      final offering =
          r.call.handleCallSignal('peer', 'accept', '{"call_id":"$id"}');
      await settle();
      await r.call.handleCallSignal('peer', 'end', id);
      gate.complete();
      await offering;
      expect(r.voice.micOpen, isFalse);
      expect(_Api.signals, isNot(contains('sdp_offer')));
    });

    // Neither word ends a call that was picked up, but a peer may send it.
    for (final word in ['reject', 'busy']) {
      test('by a $word closes the microphone', () async {
        final r = rig(live);
        r.voice.micOpen = true;
        await r.call.handleCallSignal('peer', word, 'c1');
        await settle();
        expect(r.c.read(callProvider).status, CallStatus.idle);
        expect(r.voice.micOpen, isFalse);
      });
    }

    test('as a newer one was accepted leaves that one a clean service',
        () async {
      final r = rig(accepted);
      r.voice.tracksOwner = true;
      final gate = r.voice.buildGate = Completer<void>();
      final late = r.call.handleCallSignal('peer', 'sdp_offer', offer());
      await settle();
      await r.call.handleCallSignal('peer', 'end', 'c1');
      await r.call.handleCallSignal('peer', 'invite', '{"call_id":"c2"}');
      await r.call.acceptCall();
      gate.complete();
      await late;
      r.voice.buildGate = null;
      _Api.signals.clear();
      await r.call.handleCallSignal('peer', 'sdp_offer', offer('c2'));
      expect(r.voice.calls.last, 'handleOffer c2');
      expect(_Api.signals, ['sdp_answer']);
    });

    test('takes the mark of a peer that recorded it with it', () async {
      final r = rig(live);
      final recorders = r.c.read(recordingProvider.notifier);
      recorders.onRemoteRecordingStart('someone-else');
      await r.call.handleCallSignal('peer', 'recording_start', 'c1');
      expect(r.c.read(recordingProvider).remoteRecorders,
          {'peer', 'someone-else'});
      final gate = r.voice.endGate = Completer<void>();
      final ending = r.call.handleCallSignal('peer', 'end', 'c1');
      await settle();
      await r.call.handleCallSignal('peer', 'recording_stop', 'c1');
      gate.complete();
      await ending;
      expect(r.c.read(recordingProvider).remoteRecorders, {'someone-else'});
    });

    test('never closes the media of the call that followed it', () async {
      final r = rig(accepted);
      final gate = r.voice.buildGate = Completer<void>();
      final late = r.call.handleCallSignal('peer', 'sdp_offer', offer());
      await settle();
      await r.call.handleCallSignal('peer', 'end', 'c1');
      await r.call.handleCallSignal('peer', 'invite', '{"call_id":"c2"}');
      await r.call.acceptCall();
      final ends = r.voice.calls.where((c) => c == 'endCall').length;
      gate.complete();
      await late;
      expect(r.voice.calls.where((c) => c == 'endCall'), hasLength(ends));
      expect(_Api.signals, isNot(contains('sdp_answer')));
    });
  });
}

class _Call extends CallNotifier {
  _Call(this.voice, this.live);
  final _Voice voice;
  final CallState? live;

  @override
  CallState build() => live ?? super.build();

  @override
  VoiceService createVoiceService() => voice;
}

/// Records what reaches the media, and whether the microphone is open.
class _Voice extends VoiceService {
  _Voice() : super(localPeerId: 'me');
  final calls = <String>[];
  bool micOpen = false;
  bool active = false;

  /// Holds media the way the real service does, named by its call.
  bool tracksOwner = false;
  String? owner;
  Completer<void>? buildGate;

  @override
  bool get hasActiveCall => active || owner != null;

  @override
  String? get activeCallId => owner;

  @override
  Future<String?> handleRenegotiationOffer(String sdp) async {
    calls.add('reoffer');
    throw StateError('glare');
  }

  Completer<void>? endGate;

  Future<String> _build(String what, String callId) async {
    calls.add('$what $callId');
    await buildGate?.future;
    micOpen = true;
    if (tracksOwner) owner = callId;
    return 'v=0';
  }

  @override
  Future<String> handleOffer(String peerId, String callId, String sdp,
          {bool withVideo = false}) =>
      _build('handleOffer', callId);

  @override
  Future<String> createOffer(String peerId, String callId,
          {bool withVideo = false}) =>
      _build('createOffer', callId);

  @override
  Future<void> handleAnswer(String sdp) async => calls.add('handleAnswer');

  @override
  Future<void> handleIceCandidate(String callId, String candidate,
          String? sdpMid, int? sdpMLineIndex) async =>
      calls.add('ice');

  @override
  Future<void> setSframeKey(String peerId, Uint8List key) async {}

  @override
  Future<void> endCall() async {
    calls.add('endCall');
    await endGate?.future;
    micOpen = false;
    owner = null;
  }
}

class _Input extends AudioInputDeviceNotifier {
  _Input(this.gate);
  final Completer<void>? gate;
  @override
  Future<String?> build() async {
    await gate?.future;
    return null;
  }
}

class _NotInRoom extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState();
}

class _Api implements RustLibApi {
  static final signals = <String>[];
  static int records = 0;
  static final log = StringBuffer();

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async =>
      log.writeln(message);

  @override
  dynamic noSuchMethod(Invocation invocation) {
    final name = invocation.memberName.toString();
    if (name.contains('crateApiNetworkCallSendSignal')) {
      signals.add('${invocation.namedArguments[#signalType]}');
    }
    if (name.contains('crateApiStorageRecordDmCall')) records++;
    return name.contains('crateApi')
        ? Future<void>.value()
        : super.noSuchMethod(invocation);
  }
}
