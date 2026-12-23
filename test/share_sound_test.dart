/// The sound of a screen share as a sealed track (R-ME-19): a leg opens the one
/// section its caller judged and nothing else, plays it only once our decryptor
/// sits on it, and is silent before that decryptor goes. What the answer leaves
/// off goes over the data channel, and a capture helper that quits is not kept.
library;

import 'dart:async';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
// ignore: implementation_imports
import 'package:flutter_webrtc/src/native/event_channel.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/remote_audio_guard.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/core/services/share_audio_level.dart';
import 'package:hollow/src/core/services/share_sound.dart';
import 'package:hollow/src/core/services/silent_leg.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/share_pair.dart';

const _name = 'screen:alice';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => RustLib.initMock(api: _Api()));
  final log = <String>[];
  useSharePair(log);

  group('an offer', () {
    String media(String kind, String mid, String dir, {int port = 9}) =>
        'm=$kind $port UDP/TLS/RTP/SAVPF 111\r\na=mid:$mid\r\na=$dir\r\n';
    const head = 'v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n';

    test('names a share\'s sound only when exactly one section sends it', () {
      final video = media('video', '0', 'sendonly');
      for (final (sections, mid) in [
        ([media('audio', '1', 'sendonly')], '1'),
        ([media('audio', '1', 'sendrecv')], '1'),
        ([media('audio', 'x', 'recvonly'), media('audio', '1', 'sendonly')], '1'),
        ([media('audio', '1', 'recvonly')], null),
        ([media('audio', '1', 'inactive')], null),
        ([media('audio', '1', 'sendonly', port: 0)], null),
        (
          [media('audio', '1', 'sendonly'), media('audio', '2', 'sendonly')],
          null
        ),
        (['m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=sendonly\r\n'], null),
        (<String>[], null),
      ]) {
        expect(shareSoundSection('$head$video${sections.join()}'), mid,
            reason: sections.join());
      }
    });

    test('asks for music and says nothing of its loudness', () {
      const sdp = '${head}m=audio 9 UDP/TLS/RTP/SAVPF 111 63\r\n'
          'a=mid:1\r\n'
          'a=extmap:1 urn:ietf:params:rtp-hdrext:ssrc-audio-level\r\n'
          'a=extmap:2 http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time\r\n'
          'a=extmap:5/recvonly urn:ietf:params:rtp-hdrext:csrc-audio-level\r\n'
          'a=sendonly\r\n'
          'a=rtpmap:111 opus/48000/2\r\n'
          'a=rtcp-fb:111 transport-cc\r\n'
          'a=fmtp:111 minptime=10;useinbandfec=1\r\n'
          'a=rtpmap:63 red/48000/2\r\n'
          'a=fmtp:63 111/111\r\n'
          'm=video 9 UDP/TLS/RTP/SAVPF 96\r\n'
          'a=extmap:1 urn:ietf:params:rtp-hdrext:ssrc-audio-level\r\n'
          'a=fmtp:111 kept=1\r\n';
      final out = shareSoundSdp(sdp);
      final audio = out.substring(0, out.indexOf('m=video'));
      final opus = RegExp(r'a=fmtp:111 (.*)\r\n').allMatches(audio);
      expect(opus, hasLength(1));
      expect(
          opus.single.group(1)!.split(';'),
          containsAll([
            'stereo=1',
            'sprop-stereo=1',
            'maxaveragebitrate=128000',
            'useinbandfec=1',
            'usedtx=0',
          ]));
      expect(audio, isNot(contains('audio-level')));
      expect(audio, contains('abs-send-time'));
      expect(audio, contains('a=fmtp:63 111/111'));
      expect(out.substring(out.indexOf('m=video')),
          sdp.substring(sdp.indexOf('m=video')),
          reason: 'the picture\'s section is not ours to write');
      // A section whose Opus states nothing gets the line as well.
      expect(shareSoundSdp(sdp.replaceFirst('a=fmtp:111 minptime=10;useinbandfec=1\r\n', '')),
          out);
    });
  });

  group('a leg we watch', () {
    test('plays its one sealed section at the share\'s level', () async {
      final p = await _Pair.connect(log);
      expect(p.sharer.carriesSound, isTrue);
      expect(p.viewer.hearsSound, isTrue);
      expect(p.viewerPc.loudest, 0, reason: 'no decryptor sits on it yet');
      await p.open();
      expect(p.viewerPc.loudest, 0.5, reason: '100 % is 6 dB down');
      ShareAudioLevel.setDeafened(true);
      await settleSound();
      expect(p.viewerPc.loudest, 0);
      ShareAudioLevel.setDeafened(false);
      await settleSound();
      expect(p.viewerPc.loudest, 0.5);
      await p.close();
    });

    test('says which receiver it came on, and that one alone', () async {
      final p = await _Pair.connect(log, extraAudio: TransceiverDirection.RecvOnly);
      expect(p.sounds, hasLength(1));
      expect(p.viewerPc.playing.keys, [p.soundMid]);
      await p.close();
    });

    test('without leave takes none, and its sharer knows from the answer',
        () async {
      final p = await _Pair.connect(log, hears: false);
      expect(p.viewerPc.playing, isEmpty);
      expect(p.viewer.hearsSound, isFalse);
      expect(p.sharer.carriesSound, isFalse);
      expect(p.refusals, 1);
      await p.close();
    });

    test('takes none of two sections that both send', () async {
      final p = await _Pair.connect(log, extraAudio: TransceiverDirection.SendOnly);
      expect(p.viewerPc.playing, isEmpty);
      expect(p.sharer.carriesSound, isFalse);
      await p.close();
    });

    test('is not answered when more than its own section would be heard',
        () async {
      final far = SharePc('sharer', log), me = _Stuck('viewer', log);
      final willing = SharePc('viewer2', log);
      for (final d in [
        TransceiverDirection.SendRecv,
        TransceiverDirection.SendOnly
      ]) {
        await far.addTransceiver(
            track: FakeJsepTrack('t'),
            init: RTCRtpTransceiverInit(direction: d));
      }
      final offer = await far.createOffer(SilentLeg.offerConstraints);
      await me.setRemoteDescription(offer);
      await expectLater(
          SilentLeg.share.createAnswer(me, hears: far.live.last.mid),
          throwsA(isA<LegHearsPeer>()));

      await willing.setRemoteDescription(offer);
      await willing.setLocalDescription(await SilentLeg.share
          .createAnswer(willing, hears: far.live.last.mid));
      expect(willing.playing.keys, [far.live.last.mid],
          reason: 'the other section is turned off');
    });

    test('stays silent once it is no longer the leg of a watched share',
        () async {
      final p = await _Pair.connect(log);
      p.watched = false;
      await p.open();
      expect(p.viewerPc.loudest, 0);
      await p.close();
    });

    test('is silent before its decryptor goes and before it closes', () async {
      final p = await _Pair.connect(log);
      await p.open();
      expect(p.viewerPc.loudest, greaterThan(0));
      log.clear();
      final landed = Completer<void>();
      p.viewerPc.silenceGate = () => landed.future;
      // As a room lets go of a watch: the drop is queued beside the close.
      final dropped = p.cryptors.disableReceiversFor(_name);
      final closed = p.viewer.close();
      await pumpEventQueue();
      expect(log, isEmpty, reason: 'nothing goes before the silence landed');
      landed.complete();
      await dropped;
      await closed;
      expect(log.first, 'viewer silence');
      expect(log.indexWhere((l) => l.endsWith('dispose')), greaterThan(0));
      expect(log.indexOf('viewer close'), greaterThan(0));
      expect(log.where((l) => l.contains('volume')), isEmpty);
    });

    test('a level that moves as it ends never raises it again', () async {
      final p = await _Pair.connect(log);
      await p.open();
      final ending = p.viewer.hushSound();
      ShareAudioLevel.setVolumePercent(200);
      await p.viewer.debugRefreshSound();
      await ending;
      await settleSound();
      expect(p.viewerPc.loudest, 0);
      await p.close();
    });

    test('leaves its name to the leg that replaces it', () async {
      final old = await _Pair.connect(log);
      await old.open();
      final gate = Completer<void>();
      old.viewerPc.silenceGate = () => gate.future;
      final dropped = old.cryptors.disableReceiversFor(_name);
      final closing = old.viewer.close();
      final next = await _Pair.connect(log, cryptors: old.cryptors);
      gate.complete();
      await dropped;
      await closing;
      ShareAudioLevel.refreshLegs();
      await next.open();
      expect(next.viewerPc.loudest, 0.5,
          reason: 'the old leg took the word that a decryptor sits');
      await next.close();
    });

    test('says so when nothing opens its sound', () async {
      final grace = RemoteAudioGuard.unopenedGrace;
      RemoteAudioGuard.unopenedGrace = const Duration(milliseconds: 5);
      addTearDown(() => RemoteAudioGuard.unopenedGrace = grace);
      final p = await _Pair.connect(log);
      await settleSound();
      expect(p.unopened, isPositive);
      await p.close();
    });
  });

  group('our own leg', () {
    test('names picture and sound after one stream', () async {
      final pc = SharePc('sharer', log);
      final capture = FakeCapture('screen');
      await _leg(pc).createOfferFromStream(capture, sound: FakeJsepTrack('s'));
      final streams = [for (final t in pc.all) t.streams];
      expect(streams, [
        [capture],
        [capture],
      ]);
      expect(pc.all.last.direction, TransceiverDirection.SendOnly);
    });

    test('counts as carrying it from the start of its build', () async {
      final s = _leg(SharePc('sharer', log));
      final build =
          s.createOfferFromStream(FakeCapture('one'), sound: FakeJsepTrack('s'));
      expect(s.carriesSound, isTrue,
          reason: 'the data channel would play on under the track');
      await build;
      await s.close();
    });

    test('keeps its sound when the picture changes source', () async {
      final pc = SharePc('sharer', log);
      final s = _leg(pc);
      await s.createOfferFromStream(FakeCapture('one'), sound: FakeJsepTrack('s'));
      await s.replaceCaptureStream(FakeCapture('two', audio: true));
      expect([for (final t in pc.all) t.sender.track?.id], ['two', 's']);
      expect(s.carriesSound, isTrue);
      await s.close();
      expect(s.carriesSound, isFalse);
    });

    test('every share connection asks native to start its sound muted', () {
      final src = File('lib/src/core/services/screen_share_service.dart')
          .readAsStringSync();
      expect(RegExp(r'(?<!Function )\bcreatePeerConnection\(').allMatches(src),
          hasLength(1));
      expect(src, contains("'hollowShare': true"));
    });
  });

  group('the level of a sound track', () {
    test('moves in steps, and to silence at once', () async {
      final seen = <double>[];
      final leg = Object();
      ShareAudioLevel.attachLeg(leg, () => seen.add(ShareAudioLevel.legGain));
      expect(seen, [0.5]);
      seen.clear();
      ShareAudioLevel.setVolumePercent(200);
      await Future<void>.delayed(const Duration(milliseconds: 200));
      expect(seen, hasLength(5));
      expect(seen.last, 1.0);
      for (var i = 1; i < seen.length; i++) {
        expect(seen[i] - seen[i - 1], closeTo(0.1, 0.001));
      }
      seen.clear();
      ShareAudioLevel.setDeafened(true);
      expect(seen, [0.0]);
      ShareAudioLevel.detachLeg(leg);
      ShareAudioLevel.setDeafened(false);
      await Future<void>.delayed(const Duration(milliseconds: 100));
      expect(seen, [0.0], reason: 'a leg that left hears of nothing');
    });
  });

  group('the capture helper', () {
    late List<MethodCall> calls;
    late int run;
    var starts = true;
    setUp(() {
      calls = [];
      run = 0;
      starts = true;
      ShareSound.debugOpen = null;
      NativeShareSound.debugExe = '/app/helper';
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(const MethodChannel('FlutterWebRTC.Method'),
              (call) async {
        if (call.method == 'initialize') return null;
        calls.add(call);
        final args = call.arguments as Map;
        final source =
            call.method == 'createShareAudioTrack' ? args : args['source'];
        if (call.method == 'disposeShareAudioTrack') return {'disposed': true};
        if (source != null) run++;
        return {
          'trackId': 't1',
          'started': source != null && starts,
          'run': run,
        };
      });
    });
    tearDown(() {
      NativeShareSound.debugExe = null;
      NativeShareSound.steady = const Duration(seconds: 10);
    });
    Future<void> quits() async {
      FlutterWebRTCEventChannel.instance.eventListener(
          {'event': 'shareAudioEnded', 'trackId': 't1', 'run': run});
      await pumpEventQueue();
    }

    int plays() => calls
        .where((c) =>
            c.method == 'setShareAudioSource' &&
            (c.arguments as Map)['source'] != null)
        .length;

    test('captures what the data channel would, as pcm', () async {
      final s = await ShareSound.open(const ShareSoundCapture(windowHwnd: 7));
      expect(s!.live, isTrue);
      final args = ((calls.single.arguments as Map)['args'] as List).cast<String>();
      expect(args.take(2), ['--mode', 'pipe']);
      expect(args, contains('7'));
      expect(args.sublist(args.length - 2), ['--out', 'pcm']);
      await s.dispose();
      expect(calls.last.method, 'disposeShareAudioTrack');
    });

    test('that quits after a while is started once more, unheard', () async {
      NativeShareSound.steady = Duration.zero;
      final s = await ShareSound.open(const ShareSoundCapture(windowHwnd: 7));
      var lost = 0;
      s!.onLost = () => lost++;
      await quits();
      expect(plays(), 1);
      expect(s.live, isTrue);
      expect(lost, 0);
      starts = false;
      await quits();
      expect(lost, 1, reason: 'the second start failed');
      expect(s.live, isFalse);
      await s.dispose();
    });

    test('that does not last is given up at once', () async {
      final s = await ShareSound.open(const ShareSoundCapture());
      var lost = 0;
      s!.onLost = () => lost++;
      await quits();
      expect(plays(), 0);
      expect(lost, 1);
      expect(s.live, isFalse);
      await s.dispose();
    });

    test('that we stop is no loss, nor is a late word of it', () async {
      final s = await ShareSound.open(const ShareSoundCapture());
      var lost = 0;
      s!.onLost = () => lost++;
      await s.stop();
      expect(s.live, isFalse);
      await quits();
      expect(await s.play(const ShareSoundCapture(windowHwnd: 9)), isTrue);
      expect(s.live, isTrue);
      expect(lost, 0);
      await s.dispose();
    });

    test('that never starts leaves no track behind', () async {
      starts = false;
      expect(await ShareSound.open(const ShareSoundCapture()), isNull);
      expect(calls.last.method, 'disposeShareAudioTrack');
    });
  });
}

ScreenShareService _leg(SharePc pc) =>
    ScreenShareService(localPeerId: 'me', iceServers: const {})
      ..debugPeerConnectionFactory = ((_) async => pc)
      ..debugRendererFactory = _Renderer.new;

/// One leg between two real services: alice shares, bob watches.
class _Pair {
  _Pair(this.sharer, this.viewer, this.sharerPc, this.viewerPc, this.cryptors);
  final ScreenShareService sharer, viewer;
  final SharePc sharerPc, viewerPc;
  final FrameCryptorService cryptors;
  bool watched = true;
  int refusals = 0, unopened = 0;
  final sounds = <RTCRtpReceiver>[];
  late String soundMid;

  static Future<_Pair> connect(List<String> log,
      {bool hears = true,
      TransceiverDirection? extraAudio,
      FrameCryptorService? cryptors}) async {
    final sharerPc = SharePc('sharer', log), viewerPc = SharePc('viewer', log);
    if (cryptors == null) {
      final factory = FakeFrameCryptorFactory(calls: log);
      cryptors = FrameCryptorService(factory: factory);
      await cryptors.init();
      await cryptors.rotateKey(1, Uint8List(32));
    }
    final p = _Pair(
        _leg(sharerPc), _leg(viewerPc), sharerPc, viewerPc, cryptors);
    p.sharer.onSoundRefused = () => p.refusals++;
    p.viewer
      ..onSound = p.sounds.add
      ..onSoundUnopened = () => p.unopened++;
    var offer = await p.sharer.createOfferFromStream(FakeCapture('screen'),
        sound: FakeJsepTrack('sound'));
    p.soundMid = sharerPc.live.last.mid;
    if (extraAudio != null) {
      final dir = extraAudio == TransceiverDirection.SendOnly
          ? 'sendonly'
          : 'recvonly';
      offer = '${offer}m=audio 9 UDP/TLS/RTP/SAVPF 0\r\na=mid:extra\r\n'
          'a=$dir\r\n';
    }
    final answer = await p.viewer.handleOffer(offer,
        sound: hears
            ? ShareSoundHearing(
                name: _name,
                cryptors: () => p.cryptors,
                watched: () => p.watched)
            : null);
    await p.sharer.handleAnswer(answer);
    await pumpEventQueue();
    return p;
  }

  /// A decryptor of ours lands on the sound, and its buffer plays out.
  Future<void> open() async {
    final t = viewerPc.live.firstWhere((t) => t.mid == soundMid);
    await cryptors.enableForReceiver(_name, t.receiver, kind: kShareSoundKind);
    await settleSound();
  }

  Future<void> close() async {
    await viewer.close();
    await cryptors.disableReceiversFor(_name);
    await sharer.close();
  }
}

/// A native side whose transceivers refuse a new direction.
class _Stuck extends SharePc {
  _Stuck(super.name, super.log);
  @override
  Future<List<RTCRtpTransceiver>> getTransceivers() async => const [];
}

class _Renderer extends RTCVideoRenderer {
  @override
  Future<void> initialize() async {}
  @override
  set srcObject(MediaStream? stream) {}
  @override
  // ignore: must_call_super
  Future<void> dispose() async {}
}

class _Api implements RustLibApi {
  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}
  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}
