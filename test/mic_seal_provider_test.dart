import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/mic_seal.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/test_app.dart';
import 'helpers/vc_pair.dart';

/// What the person sees when their microphone could not be sealed and was given
/// up on (HOL-SEC-332): they read as muted, to themselves and to the others,
/// and an unmute tries again.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  const beat = Duration(milliseconds: 30);
  setUpAll(() {
    RustLib.initMock(api: api);
    SoundService.enabled = false;
  });
  setUp(() {
    api.signals.clear();
    mockNativeMic();
    MicSealTries.spacing = const [beat, beat];
    MicSealTries.rebuildWait = beat * 4;
  });
  tearDown(() => MicSealTries.rebuildWait = const Duration(seconds: 20));

  Future<void> until(bool Function() done) async {
    for (var i = 0; i < 250 && !done(); i++) {
      await Future<void>.delayed(const Duration(milliseconds: 20));
    }
    await Future<void>.delayed(const Duration(milliseconds: 60));
  }

  List<Map<String, dynamic>> heard(String type) => [
    for (final s in api.signals)
      if (s.$1 == type) s.$2,
  ];

  group('in a call', () {
    late ProviderContainer c;
    late CallNotifier call;
    late FakeJsepPc pc, far;
    late VoiceService farEnd;
    late FakeFrameCryptorFactory native;

    Iterable<FakeJsepTransceiver> mics() =>
        pc.live.where((t) => t.kind == 'audio' && t.sender.track != null);

    setUp(() async {
      FakeJsepPc.modelReceivers = true;
      c = ProviderContainer(
        overrides: hollowTestOverrides(
          extra: [callProvider.overrideWith(_Call.new)],
        ),
      );
      call = c.read(callProvider.notifier);
      native = FakeFrameCryptorFactory();
      final s = call.debugVoiceService
        ..debugCryptorFactory = native
        ..pcFactory = (_) async => pc = FakeJsepPc('me');
      final offer = await s.createOffer('peer', 'c1');
      farEnd = VoiceService(localPeerId: 'peer', iceServers: const {})
        ..debugCryptorFactory = FakeFrameCryptorFactory()
        ..pcFactory = (_) async => far = FakeJsepPc('peer');
      await s.setSframeKey('peer', Uint8List(32));
      await s.handleAnswer(await farEnd.handleOffer('me', 'c1', offer));
      native.failSenders = true;
      expect(await s.setAudioInputDevice('dev'), isTrue);
      expect(mics(), isEmpty);
    });
    tearDown(() async {
      await call.endCall();
      await farEnd.endCall();
      c.dispose();
      FakeJsepPc.modelReceivers = false;
    });

    bool muted() => c.read(callProvider).isMuted;

    test('given up on, we read as muted on both ends', () async {
      await until(muted);
      expect(muted(), isTrue);
      expect(heard('audio_state').last['muted'], isTrue);
      expect(heard('audio_state'), hasLength(1));
    });

    test(
      'back by itself, it is offered to the far side and nobody is muted',
      () async {
        native.failSenders = false;
        await until(() => heard('sdp_offer').isNotEmpty);
        final answer = await farEnd.handleRenegotiationOffer(
          heard('sdp_offer').single['sdp'] as String,
        );
        await call.handleCallSignal(
          'peer',
          'sdp_answer',
          jsonEncode({'call_id': 'c1', 'sdp': answer}),
        );
        expect(pc.deliversTo(far, mics().single.sender.track!.id!), isTrue);
        expect(native.seals(mics().single.sender), isTrue);
        expect(muted(), isFalse);
      },
    );

    test('an unmute tries again and is heard', () async {
      await until(muted);
      native.failSenders = false;
      call.toggleMute();
      expect(muted(), isFalse);
      await until(() => mics().isNotEmpty);
      expect(native.seals(mics().single.sender), isTrue);
      expect(mics().single.sender.track!.enabled, isTrue);
    });

    test('a push-to-talk press is no such unmute', () async {
      call.setVoiceInputMode(true);
      await until(muted);
      final made = native.made.length;
      native.failSenders = false;
      call.setPttTransmit(true);
      await Future<void>.delayed(beat * 3);
      expect(native.made, hasLength(made));
      expect(muted(), isTrue);
    });

    test('a deafened person is not undeafened by it', () async {
      call.toggleDeafen();
      await Future<void>.delayed(beat * 14);
      expect(c.read(callProvider).isDeafened, isTrue);
      expect(muted(), isTrue);
    });
  });

  test('in a room, given up on toward everyone, we read as muted', () async {
    final c = ProviderContainer(
      overrides: hollowTestOverrides(
        extra: [voiceChannelProvider.overrideWith(VoiceChannelNotifier.new)],
      ),
    );
    final vc = c.read(voiceChannelProvider.notifier);
    await vc.onLocalJoined('srv', 'vc');
    final svc = vc.service!;
    expect(c.read(voiceChannelProvider).isMuted, isFalse);
    svc.onMicUnsealed!();
    expect(c.read(voiceChannelProvider).isMuted, isTrue);
    // Again, or deafened: nothing toggles back.
    svc.onMicUnsealed!();
    expect(c.read(voiceChannelProvider).isMuted, isTrue);
    vc.toggleDeafen();
    svc.onMicUnsealed!();
    expect(c.read(voiceChannelProvider).isDeafened, isTrue);
    await vc.leaveChannel();
    vc.onLocalLeft();
    c.dispose();
  });
}

class _Call extends CallNotifier {
  @override
  CallState build() => const CallState(
    status: CallStatus.active,
    peerId: 'peer',
    callId: 'c1',
    direction: CallDirection.outgoing,
  );

  @override
  VoiceService createVoiceService() =>
      VoiceService(localPeerId: 'me', iceServers: const {});
}

class _Api implements RustLibApi {
  final signals = <(String, Map<String, dynamic>)>[];

  @override
  Future<String?> crateApiNetworkGetLocalDevicePeerId() async => 'me';

  @override
  dynamic noSuchMethod(Invocation invocation) {
    final name = invocation.memberName.toString();
    if (name.contains('crateApiNetworkCallSendSignal')) {
      final payload = '${invocation.namedArguments[#payload]}';
      signals.add((
        '${invocation.namedArguments[#signalType]}',
        payload.startsWith('{')
            ? jsonDecode(payload) as Map<String, dynamic>
            : {'raw': payload},
      ));
    }
    return name.contains('crateApi')
        ? Future<Null>.value()
        : super.noSuchMethod(invocation);
  }
}
