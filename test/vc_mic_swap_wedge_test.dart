import 'dart:async';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:flutter_webrtc/src/native/rtc_rtp_transceiver_impl.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/vc_pair.dart';

/// The #176 Windows AFTER soak: the first build that stopped retired mic
/// sections froze the toggling peer. Desktop native named a stopped section
/// "stoped", so every transceiver list on that leg threw a null check (the
/// codec narrowing before each re-offer failed), the stop itself was the
/// legacy immediate one that tears the send channel down under its frame
/// cryptor, and the re-offer after it never answered, which held the swap
/// lock: no re-capture, engine change or slider ran again.

late WireApi wire;

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  wire = WireApi();
  setUpAll(() => RustLib.initMock(api: wire));

  test('a stopped section parses as stopped, whichever spelling native sends',
      () {
    final params = {
      'encodings': [],
      'headerExtensions': [],
      'codecs': [],
      'rtcp': {'cname': '', 'reducedSize': false},
      'transactionId': '',
    };
    Map<String, dynamic> transceiver(String dir) => {
          'transceiverId': 't',
          'mid': '1',
          'direction': dir,
          'sender': {
            'senderId': 's',
            'track': <String, dynamic>{},
            'rtpParameters': params,
            'ownsTrack': true,
          },
          'receiver': {
            'receiverId': 'r',
            'track': {'id': 'r', 'kind': 'audio', 'label': '', 'enabled': true},
            'rtpParameters': params,
          },
        };
    for (final dir in ['stoped', 'stopped']) {
      final t = RTCRtpTransceiverNative.fromMap(transceiver(dir),
          peerConnectionId: 'pc');
      expect(t.sender.track, isNull);
      expect(transceiverDirectionOf(dir), TransceiverDirection.Stopped);
      expect(t.stoped, isTrue,
          reason: 'a listed transceiver native reports stopped is stopped; '
              'codec narrowing skips it');
    }
    expect(
        RTCRtpTransceiverNative.fromMap(transceiver('sendonly'),
                peerConnectionId: 'pc')
            .stoped,
        isFalse);
    expect(transceiverDirectionOf('bogus'), isNull,
        reason: 'an unknown direction is no throw');
  });

  test('desktop native names a stopped section stopped and stops it the standard way',
      () {
    final src = File('packages/flutter_webrtc/common/cpp/src/flutter_peerconnection.cc')
        .readAsStringSync()
        .replaceAll('\r\n', '\n');
    expect(src, contains('case RTCRtpTransceiverDirection::kStopped:\n'
        '      // Dart parses "stopped"'));
    expect(src, isNot(contains('return "stoped";')));
    final stop = src.substring(src.indexOf('void FlutterPeerConnection::RtpTransceiverStop('));
    final body = stop.substring(0, stop.indexOf('\n}\n'));
    expect(body, contains('StopStandard()'));
    expect(body, isNot(contains('StopInternal()')),
        reason: 'the legacy stop tears the send channel down at once');
  });

  group('a native step that never answers', () {
    late VoiceChannelService a, b;
    late Map<String, VoiceChannelService> members;
    final built = <FakeJsepPc>[];

    setUp(() async {
      VoiceChannelService.nativeStepBound = const Duration(milliseconds: 150);
      VoiceChannelService.micSwapBound = const Duration(milliseconds: 600);
      mockNativeMic();
      wire.queue.clear();
      wire.sent.clear();
      built.clear();
      wire.fromOf = (to) => to == 'a' ? 'b' : 'a';
      a = newMember('a', built);
      b = newMember('b', built);
      members = {'a': a, 'b': b};
      await a.startAudio('srv', 'vc');
      await b.startAudio('srv', 'vc');
      await a.connectToPeer('b');
      await pump(wire, members);
    });

    tearDown(() async {
      VoiceChannelService.nativeStepBound = const Duration(seconds: 10);
      VoiceChannelService.micSwapBound = const Duration(seconds: 20);
      await a.closeAll();
      await b.closeAll();
    });

    FakeJsepPc legOf(String n) =>
        built.lastWhere((p) => p.name.startsWith('$n#'));

    String micOn(FakeJsepPc leg) =>
        leg.live.map((t) => t.sender.track?.id).whereType<String>().single;

    test('a re-offer that never answers fails instead of hanging the re-capture',
        () async {
      legOf('a').createOfferHangs = true;
      await a.updateNoiseSuppression(false).timeout(const Duration(seconds: 3),
          onTimeout: () => fail('the re-capture waited on the re-offer forever'));
    });

    test('a re-capture stuck in a native step never holds later ones back',
        () async {
      final leg = legOf('a');
      final mic = micOn(leg);
      beforeCapture = () => Completer<void>().future; // the OS never answers
      unawaited(a.updateNoiseSuppression(false));
      await Future<void>.delayed(const Duration(milliseconds: 50));
      beforeCapture = null;
      await a.updateNoiseSuppression(true).timeout(const Duration(seconds: 3),
          onTimeout: () => fail('the second re-capture waited on the first'));
      expect(micOn(leg), isNot(mic), reason: 'the second re-capture ran');
    });

    test('a transceiver list that throws leaves the re-capture whole', () async {
      final leg = legOf('a');
      leg.listThrowsWhileStopping = true;
      for (final on in [false, true, false, true]) {
        await a.updateNoiseSuppression(on).timeout(const Duration(seconds: 3));
        await pump(wire, members);
      }
      final pb = legOf('b');
      final mine = leg.live.map((t) => t.sender.track?.id).whereType<String>().single;
      expect(leg.deliversTo(pb, mine), isTrue);
    });
  });

  test('the 1:1 call frees its swap lock too', () async {
    VoiceService.nativeStepBound = const Duration(milliseconds: 150);
    VoiceService.micSwapBound = const Duration(milliseconds: 600);
    addTearDown(() {
      VoiceService.nativeStepBound = const Duration(seconds: 10);
      VoiceService.micSwapBound = const Duration(seconds: 20);
    });
    mockNativeMic();
    final svc = VoiceService(localPeerId: 'a', iceServers: const {})
      ..debugCryptorFactory = FakeFrameCryptorFactory();
    final pc = FakeJsepPc('a');
    final stream =
        await navigator.mediaDevices.getUserMedia({'audio': true, 'video': false});
    await pc.addTrack(stream.getAudioTracks().first, stream);
    svc.debugAdoptPeerConnection(pc, callId: 'c', localStream: stream);
    pc.createOfferHangs = true;
    await svc.updateNoiseSuppression(false);
    await expectLater(svc.createRenegotiationOffer(), throwsA(anything));
    pc.createOfferHangs = false;
    expect(
        await svc
            .updateNoiseSuppression(true)
            .timeout(const Duration(seconds: 3), onTimeout: () => false),
        isTrue);
    // A capture the OS never answers holds the next re-capture only so long.
    beforeCapture = () => Completer<void>().future;
    unawaited(svc.updateNoiseSuppression(false));
    await Future<void>.delayed(const Duration(milliseconds: 50));
    beforeCapture = null;
    expect(
        await svc
            .updateNoiseSuppression(true)
            .timeout(const Duration(seconds: 3), onTimeout: () => false),
        isTrue,
        reason: 'the second re-capture waited on the first');
  });
}
