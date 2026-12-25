import 'dart:async';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/remote_audio_guard.dart';
import 'package:hollow/src/core/services/remote_track_volume.dart';
import 'package:hollow/src/core/services/sdp_sections.dart';

/// One audio section as the engine plays it: sound under the id the peer's
/// description names has its own volume and decryptor, sound under any other
/// id plays at the connection's default (`WebRtcVoiceReceiveChannel`,
/// `AudioRtpReceiver`).
class _EngineAudio {
  _EngineAudio(this.mid, this.n);
  String mid;
  final int n;
  double cached = 1.0;
  double unnamedDefault = 1.0;
  int? named;
  double namedVolume = 1.0;

  /// Fires once per time the section starts receiving.
  bool fired = false;

  void setVolume(double v) {
    cached = v;
    if (named == null) {
      unnamedDefault = v;
    } else {
      namedVolume = v;
    }
  }

  void restart(int? ssrc) {
    named = ssrc;
    setVolume(cached);
  }

  /// How loud sound under [ssrc] plays, and whether it passes the decryptor.
  double heard(int ssrc) => ssrc == named ? namedVolume : unnamedDefault;
}

class _Receiver implements RTCRtpReceiver {
  _Receiver(this.receiverId);
  @override
  final String receiverId;
  @override
  MediaStreamTrack get track => _Track('t-$receiverId');
  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

class _Track implements MediaStreamTrack {
  _Track(this.id);
  @override
  final String id;
  @override
  String get kind => 'audio';
  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

class _Transceiver implements RTCRtpTransceiver {
  _Transceiver(this.section) : receiver = _Receiver('r${section.n}');
  final _EngineAudio section;
  @override
  String get mid => section.mid;
  @override
  final RTCRtpReceiver receiver;
  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

/// A decryptor on every receiver, but for those in [shut].
class _Cryptors implements FrameCryptorService {
  final shut = <String>{};
  SealedPlayback? player;

  @override
  bool isEnabled = true;

  @override
  bool opens(String peerId, String receiverId, {String kind = 'audio'}) =>
      isEnabled && !shut.contains(receiverId);

  @override
  void playsFor(String peerId, SealedPlayback p) => player = p;

  @override
  void stopsPlaying(String peerId, SealedPlayback p) => player = null;

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

/// A connection that keeps [_EngineAudio] per audio section.
class _Engine implements RTCPeerConnection {
  final log = <String>[];
  final sections = <_Transceiver>[];
  Set<String> _before = {};
  int _n = 0;
  late RemoteAudioGuard guard;

  @override
  RTCPeerConnectionState? connectionState;
  final tracked = <String>[];

  /// Fails the next remote description whose number this is (1 = first).
  int? failRemoteAt;
  int remotes = 0;
  bool failSilence = false;
  Completer<void>? holdLocal, holdRemote, holdSilence;

  /// What was applied last, as the engine got it.
  String applied = '';

  _EngineAudio? at(String mid) =>
      sections.where((t) => t.mid == mid).firstOrNull?.section;

  Future<void> silence(List<String> mids) async {
    log.add('silence ${mids.join(',')}');
    await holdSilence?.future;
    if (failSilence) throw PlatformException(code: 'silenceReceivers');
    for (final mid in mids) {
      at(mid)!.setVolume(0);
    }
  }

  void volume(String receiverId, double v) {
    log.add('volume $receiverId $v');
    sections
        .firstWhere((t) => t.receiver.receiverId == receiverId)
        .section
        .setVolume(v);
  }

  void _drop(Set<String> keep) =>
      sections.removeWhere((t) => !keep.contains(t.mid));

  @override
  Future<void> setLocalDescription(RTCSessionDescription d) async {
    log.add('local ${d.type}');
    await holdLocal?.future;
    if (d.type == 'rollback') return _drop(_before);
    final s = GuardedSdp.read(d.sdp!);
    if (d.type == 'offer') _before = {for (final t in sections) t.mid};
    for (final mid in s.liveAudio) {
      if (at(mid) == null) sections.add(_Transceiver(_EngineAudio(mid, _n++)));
    }
    if (d.type == 'answer') _drop(s.liveAudio);
  }

  @override
  Future<void> setRemoteDescription(RTCSessionDescription d) async {
    log.add('remote ${d.type}');
    await holdRemote?.future;
    if (d.type == 'rollback') return _drop(_before);
    if (++remotes == failRemoteAt) throw 'bad description';
    applied = d.sdp!;
    final s = GuardedSdp.read(d.sdp!);
    if (d.type == 'offer' && remotes == 1) _before = {};
    for (final mid in s.liveAudio) {
      var t = at(mid);
      if (t == null) {
        sections.add(_Transceiver(_EngineAudio(mid, _n++)));
        t = at(mid);
      }
      if (!s.sendingAudio.contains(mid)) {
        t!.fired = false;
        continue;
      }
      t!.restart(_named(d.sdp!, mid));
      if (!t.fired) {
        t.fired = true;
        guard.track(() => tracked.add('$mid named=${at(mid)?.named}'));
      }
    }
    if (d.type == 'answer') _drop(s.liveAudio);
  }

  @override
  Future<List<RTCRtpTransceiver>> getTransceivers() async {
    await null;
    return List.of(sections);
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

int? _named(String sdp, String mid) {
  for (final section in sdp.split('\r\nm=').skip(1)) {
    if (!'$section\r\n'.contains('a=mid:$mid\r\n')) continue;
    final m = RegExp(r'a=ssrc:(\d+)').firstMatch(section);
    return m == null ? null : int.parse(m.group(1)!);
  }
  return null;
}

String _audio(String mid,
        {String dir = 'sendrecv', List<int> ids = const [], int port = 9,
        List<String> extra = const []}) =>
    'm=audio $port UDP/TLS/RTP/SAVPF 111\r\n'
    'a=mid:$mid\r\n'
    'a=$dir\r\n'
    '${extra.map((l) => '$l\r\n').join()}'
    '${ids.map((i) => 'a=ssrc:$i cname:x\r\n').join()}';

String _sdp(List<String> sections) =>
    'v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n${sections.join()}';

RTCSessionDescription _offer(List<String> s) =>
    RTCSessionDescription(_sdp(s), 'offer');
RTCSessionDescription _answer(List<String> s) =>
    RTCSessionDescription(_sdp(s), 'answer');

const _real = 1111, _other = 2222;

String _source(String path) =>
    File(path).readAsStringSync().replaceAll('\r\n', '\n');

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  late _Engine pc;
  late double wanted;
  late _Cryptors fc;

  setUp(() {
    wanted = 1.0;
    fc = _Cryptors();
    pc = _Engine();
    pc.guard = RemoteAudioGuard(pc,
        volumeOf: (_) => wanted, name: 'p', cryptors: () => fc, log: (_) {});
    RemoteAudioGuard.debugSilence = (_, mids) => pc.silence(mids);
    debugSetReceiverVolume = (v, r) async => pc.volume(r.receiverId, v);
  });
  tearDown(() {
    RemoteAudioGuard.debugSilence = null;
    debugSetReceiverVolume = null;
  });

  Future<void> weAnswered(List<String> theirs, [List<String>? ours]) async {
    await pc.guard.setRemote(_offer(theirs));
    await pc.guard.setLocal(_answer(ours ?? theirs));
    await pumpEventQueue();
  }

  Future<void> weOffered(List<String> theirs, [List<String>? ours]) async {
    await pc.guard.setLocal(_offer(ours ?? theirs));
    await pc.guard.setRemote(_answer(theirs));
    await pumpEventQueue();
  }

  group('a voice under an id the peer did not name', () {
    for (final (name, connect) in [
      ('they offered', weAnswered),
      ('we offered', weOffered),
    ]) {
      test('is silent, $name', () async {
        await connect([_audio('0', ids: [_real])]);
        final s = pc.at('0')!;
        expect(s.heard(_real), 1.0);
        expect(s.heard(_other), 0.0);
        wanted = 0.0;
        await pc.guard.refreshVolumes();
        expect((s.heard(_real), s.heard(_other)), (0.0, 0.0));
        wanted = 1.0;
        await pc.guard.refreshVolumes();
        expect((s.heard(_real), s.heard(_other)), (1.0, 0.0),
            reason: 'undeafen opened the default for unnamed senders');
      });

      test('is silent when they name none, $name', () async {
        await connect([_audio('0')]);
        expect(pc.at('0')!.heard(_real), 0.0);
        expect(pc.at('0')!.named, isNotNull,
            reason: 'our reading and the engine\'s differ');
      });

      test('is silent when they claim to send nothing, $name', () async {
        await connect([_audio('0', dir: 'recvonly', ids: [_real])]);
        expect(pc.at('0')!.heard(_real), 0.0);
        await pc.guard.refreshVolumes();
        expect(pc.at('0')!.heard(_real), 0.0);
      });

      test('stays silent through later descriptions, $name', () async {
        await connect([_audio('0', ids: [_real])]);
        await weAnswered([_audio('0')]);
        expect(pc.at('0')!.heard(_other), 0.0);
        await weAnswered([_audio('0', ids: [_other])]);
        expect(pc.at('0')!.heard(_real), 0.0);
        expect(pc.at('0')!.heard(_other), 1.0);
        await weOffered([_audio('0', dir: 'inactive')]);
        await pc.guard.refreshVolumes();
        await weOffered([_audio('0', ids: [_real])]);
        expect(pc.at('0')!.heard(_other), 0.0);
      });

      test('is silent on a second section, $name', () async {
        await weAnswered([_audio('0', ids: [_real])]);
        await connect([
          _audio('0', ids: [_real]),
          _audio('1', ids: [3333]),
        ]);
        expect(pc.at('0')!.heard(_real), 1.0);
        expect(pc.at('1')!.heard(3333), 1.0);
        expect(pc.at('1')!.heard(_other), 0.0);
      });
    }

    test('is silent on a stopped section whose mid comes back', () async {
      await weAnswered([_audio('0', ids: [_real])]);
      await weAnswered([_audio('0', port: 0)]);
      expect(pc.at('0'), isNull);
      await weAnswered([_audio('0', ids: [_real])]);
      expect(pc.at('0')!.heard(_other), 0.0);
    });

    // Each time only ONE description says so: every other one still lists the
    // section as live.
    for (final (who, stop) in <(String, Future<void> Function())>[
      ('their answer', () => weOffered([_audio('0', port: 0)], [_audio('0')])),
      ('our answer', () => weAnswered([_audio('0')], [_audio('0', port: 0)])),
      ('our offer', () => weOffered([_audio('0', port: 0)])),
    ]) {
      test('is silent on a mid that $who stopped and that comes back',
          () async {
        await weAnswered([_audio('0', ids: [_real])]);
        await stop();
        expect(pc.at('0'), isNull);
        await weAnswered([_audio('0', ids: [_real])]);
        expect(pc.at('0')!.heard(_other), 0.0);
      });
    }

    test('is silent on a section a rollback took and an offer reopened',
        () async {
      await weAnswered([_audio('0', ids: [_real])]);
      await pc.guard.setLocal(
          _offer([_audio('0', ids: [_real]), _audio('1', ids: [_real])]));
      await pc.guard.setLocal(RTCSessionDescription(null, 'rollback'));
      await weAnswered([
        _audio('0', ids: [_real]),
        _audio('1', ids: [3333]),
      ]);
      expect(pc.at('1')!.heard(_other), 0.0);
      expect(pc.at('1')!.heard(3333), 1.0);
      expect(pc.at('0')!.heard(_real), 1.0);
    });
  });

  group('order', () {
    test('the zero is in the engine before the sender is named', () async {
      await pc.guard.setRemote(_offer([_audio('0', ids: [_real])]));
      await pumpEventQueue();
      expect(pc.log,
          ['remote offer', 'silence 0', 'remote offer', 'volume r0 1.0']);
    });

    test('a section already silenced goes in once', () async {
      await weAnswered([_audio('0', ids: [_real])]);
      pc.log.clear();
      await weAnswered([_audio('0', ids: [_real])]);
      expect(pc.log, ['remote offer', 'local answer', 'volume r0 1.0'],
          reason: 'the volume held up the answer');
      pc.log.clear();
      await weOffered([_audio('0', ids: [_real])]);
      expect(pc.log, ['local offer', 'remote answer', 'volume r0 1.0']);
    });

    test('a track event waits until its sender is named', () async {
      await pc.guard.setRemote(_offer([_audio('0', ids: [_real])]));
      expect(pc.tracked, ['0 named=$_real'],
          reason: 'the decryptor would be bound to no sender');
      pc.guard.track(() => pc.tracked.add('late'));
      expect(pc.tracked.last, 'late');
    });

    test('one description at a time', () async {
      pc.holdRemote = Completer();
      final first = pc.guard.setRemote(_offer([_audio('0', ids: [_real])]));
      final second = pc.guard.setLocal(_answer([_audio('0')]));
      await pumpEventQueue();
      expect(pc.log, ['remote offer']);
      pc.holdRemote!.complete();
      await Future.wait([first, second]);
      expect(pc.log.where((l) => l.startsWith('remote') || l.startsWith('local')),
          ['remote offer', 'remote offer', 'local answer']);
    });

    test('a failed description holds up none after it', () async {
      pc.failRemoteAt = 1;
      await expectLater(
          pc.guard.setRemote(_offer([_audio('0', ids: [_real])])),
          throwsA(anything));
      await weAnswered([_audio('0', ids: [_real])]);
      expect(pc.at('0')!.heard(_real), 1.0);
    });

    test('our candidates never overtake the offer they belong to', () async {
      pc.holdSilence = Completer();
      final sent = <String>[];
      final offer = pc.guard
          .setLocal(_offer([_audio('0')]))
          .then((_) => sent.add('offer'));
      await pumpEventQueue();
      pc.guard.candidate(() => sent.add('candidate 1'));
      pc.holdSilence!.complete();
      await offer;
      pc.guard.candidate(() => sent.add('candidate 2'));
      await pumpEventQueue();
      expect(sent, ['offer', 'candidate 1', 'candidate 2']);
      pc.guard.candidate(() => sent.add('candidate 3'));
      expect(sent.last, 'candidate 3');
    });
  });

  group('volume', () {
    test('the last wish wins', () async {
      await weAnswered([_audio('0', ids: [_real])]);
      final gate = Completer<void>();
      debugSetReceiverVolume = (v, r) async {
        await gate.future;
        pc.volume(r.receiverId, v);
      };
      wanted = 0.5;
      final slider = pc.guard.refreshVolumes();
      await pumpEventQueue();
      wanted = 0.0;
      final deafen = pc.guard.refreshVolumes();
      gate.complete();
      await Future.wait([slider, deafen]);
      expect(pc.at('0')!.heard(_real), 0.0);
      wanted = 1.0;
      await pc.guard.refreshVolumes();
      expect(pc.at('0')!.heard(_real), 1.0, reason: 'the pass never ran again');
    });

    test('deafen does not wait for a stuck description, a raise does',
        () async {
      await weAnswered([_audio('0', ids: [_real])]);
      wanted = 0.5;
      await pc.guard.refreshVolumes();
      pc.holdRemote = Completer();
      final stuck = pc.guard.setRemote(_offer([_audio('0', dir: 'inactive')]));
      await pumpEventQueue();
      wanted = 1.0;
      await pc.guard.refreshVolumes();
      expect(pc.at('0')!.heard(_real), 0.5);
      wanted = 0.0;
      await pc.guard.refreshVolumes();
      expect(pc.at('0')!.heard(_real), 0.0);
      wanted = 1.0;
      pc.holdRemote!.complete();
      await stuck;
      expect(pc.at('0')!.heard(_real), 0.0,
          reason: 'a section the peer does not send on was raised');
    });

    test('a raise asked for during a description that fails still lands',
        () async {
      await weAnswered([_audio('0', ids: [_real])]);
      wanted = 0.0;
      await pc.guard.refreshVolumes();
      pc.holdRemote = Completer();
      pc.failRemoteAt = pc.remotes + 1;
      final bad = pc.guard.setRemote(_offer([_audio('0', ids: [_real])]));
      final failed = expectLater(bad, throwsA(anything));
      await pumpEventQueue();
      wanted = 1.0;
      await pc.guard.refreshVolumes();
      pc.holdRemote!.complete();
      await failed;
      await pumpEventQueue();
      expect(pc.at('0')!.heard(_real), 1.0);
    });

    test('a leg nobody opened yet stays silent, then plays', () async {
      wanted = 0.0;
      await weAnswered([_audio('0', ids: [_real])]);
      expect(pc.at('0')!.heard(_real), 0.0);
      expect(pc.at('0')!.heard(_other), 0.0);
      wanted = 1.0;
      expect(await pc.guard.refreshVolumes(), isTrue);
      expect(pc.at('0')!.heard(_real), 1.0);
      expect(pc.at('0')!.heard(_other), 0.0);
    });

    test('a voice with no named sender is worth 0 to the share redirect',
        () async {
      await weAnswered([
        _audio('0', ids: [_real]),
        _audio('1', dir: 'recvonly'),
      ]);
      final voices = await pc.guard.voices();
      expect([for (final r in voices) pc.guard.volumeNow(r)], [1.0, 0.0]);
    });

    test('a voice that refuses its volume is reported', () async {
      await weAnswered([_audio('0', ids: [_real])]);
      debugSetReceiverVolume = (_, _) async => throw 'gone';
      expect(await pc.guard.refreshVolumes(), isFalse);
    });
  });

  test('a voice that opened without a word is not asked for', () async {
    // Long enough that a busy machine opens the voice before it runs out.
    RemoteAudioGuard.unopenedGrace = const Duration(milliseconds: 500);
    addTearDown(
        () => RemoteAudioGuard.unopenedGrace = const Duration(seconds: 3));
    final asked = <bool>[];
    pc.connectionState = RTCPeerConnectionState.RTCPeerConnectionStateConnected;
    pc.guard = RemoteAudioGuard(pc,
        volumeOf: (_) => 1,
        name: 'p',
        cryptors: () => fc,
        onUnopened: asked.add,
        log: (_) {});
    fc.shut.add('r0');
    await weAnswered([_audio('0', ids: [_real])]);
    fc.shut.clear();
    for (var i = 0; i < 500 && pc.at('0')!.heard(_real) != 1.0; i++) {
      await Future<void>.delayed(const Duration(milliseconds: 10));
    }
    expect(asked, isEmpty);
    expect(pc.at('0')!.heard(_real), 1.0, reason: 'nothing looked again');
    pc.guard.close();
  });

  group('any failure fails the description', () {
    test('a section that cannot be silenced, theirs', () async {
      pc.failSilence = true;
      await expectLater(pc.guard.setRemote(_offer([_audio('0', ids: [_real])])),
          throwsA(isA<PlatformException>()));
      expect(pc.log, ['remote offer', 'silence 0', 'remote rollback']);
      expect(pc.tracked, isEmpty);
      pc.failSilence = false;
      await weAnswered([_audio('0', ids: [_real])]);
      expect(pc.at('0')!.heard(_other), 0.0);
    });

    test('a section that cannot be silenced, claimed not to send', () async {
      pc.failSilence = true;
      await expectLater(pc.guard.setRemote(_offer([_audio('0', dir: 'inactive')])),
          throwsA(isA<PlatformException>()));
      expect(pc.log.last, 'remote rollback');
    });

    test('a section that cannot be silenced, ours', () async {
      pc.failSilence = true;
      await expectLater(pc.guard.setLocal(_offer([_audio('0')])),
          throwsA(isA<PlatformException>()));
      expect(pc.log, ['local offer', 'silence 0', 'local rollback'],
          reason: 'a pending offer nobody sent wins every glare');
      pc.failSilence = false;
      await weOffered([_audio('0', ids: [_real])]);
      expect(pc.at('0')!.heard(_other), 0.0);
    });

    test('the naming pass', () async {
      pc.failRemoteAt = 2;
      await expectLater(pc.guard.setRemote(_offer([_audio('0', ids: [_real])])),
          throwsA('bad description'));
      expect(pc.log.last, 'remote rollback');
    });

    test('a refused offer never takes back the one we have pending', () async {
      await pc.guard.setLocal(_offer([_audio('0')]));
      pc.failRemoteAt = 1;
      await expectLater(
          pc.guard.setRemote(
              _offer([_audio('0', ids: [_real]), _audio('1', ids: [3])])),
          throwsA('bad description'));
      expect(pc.log, isNot(contains('remote rollback')));
    });

    test('an answer that opens a section we never offered', () async {
      await pc.guard.setLocal(_offer([_audio('0')]));
      await expectLater(
          pc.guard.setRemote(
              _answer([_audio('0', ids: [_real]), _audio('1', ids: [3])])),
          throwsStateError);
      expect(pc.log, isNot(contains('remote answer')));
    });

    test('an offer rolled back while it was silenced is never sent', () async {
      pc.holdSilence = Completer();
      final offer = pc.guard.setLocal(_offer([_audio('0')]));
      final refused = expectLater(offer, throwsStateError);
      await pumpEventQueue();
      final back = pc.guard.setLocal(RTCSessionDescription(null, 'rollback'));
      pc.holdSilence!.complete();
      await refused;
      await back;
      expect(pc.log.where((l) => l == 'local rollback'), hasLength(1));
    });

    test('a description of an unknown type', () async {
      await expectLater(
          pc.guard.setRemote(RTCSessionDescription(_sdp([]), 'pranswer')),
          throwsFormatException);
      expect(pc.log, isEmpty);
    });
  });

  group('a hostile description', () {
    String write(List<String> sections, {Set<String> unnamed = const {}}) =>
        GuardedSdp.read(_sdp(sections)).write(unnamed: unnamed);
    List<String> ids(String sdp) => [
          for (final m in RegExp(r'^a=ssrc.*', multiLine: true).allMatches(sdp))
            m[0]!.trim(),
        ];

    test('names one sender per audio section: its first valid one', () {
      expect(
          ids(write([
            _audio('0', extra: [
              'a=ssrc-group:FID 7 8',
              'a=ssrc-group:SIM 7 8',
              'a=ssrc:0 cname:x',
              'a=ssrc:4294967296 cname:x',
              'a=ssrc:99999999999999999999 cname:x',
              'a=ssrc:-5 cname:x',
              'a=ssrc:7 cname:x',
              'a=ssrc:7 msid:s t',
              'a=ssrc:8 cname:x',
            ]),
          ])),
          ['a=ssrc:7 cname:hollow']);
    });

    test('names none where it does not send, is rejected or is unnamed', () {
      expect(
          ids(write([
            _audio('0', dir: 'recvonly', ids: [1]),
            _audio('1', dir: 'inactive', ids: [2]),
            _audio('2', port: 0, ids: [3]),
            _audio('3', ids: [4]),
          ], unnamed: {
            '3'
          })),
          isEmpty);
    });

    test('keeps the id it made up', () {
      final a = GuardedSdp.read(_sdp([_audio('0')]));
      final b = GuardedSdp.read(_sdp([_audio('0')]), madeUp: a.madeUp);
      expect(ids(a.write()), hasLength(1));
      expect(ids(a.write()), ids(b.write()));
    });

    test('drops sender layers from an audio section', () {
      final sdp = write([
        _audio('0', extra: ['a=rid:h send', 'a=simulcast:send h']),
      ]);
      expect(sdp, isNot(contains('rid')));
      expect(sdp, isNot(contains('simulcast')));
    });

    test('a section with port 0 and bundle-only is live', () {
      final s = GuardedSdp.read(_sdp([
        _audio('0', port: 0, extra: ['a=bundle-only'], ids: [5]),
        _audio('1', port: 0, extra: ['a=bundle-onlyx'], ids: [6]),
      ]));
      expect(s.liveAudio, {'0'});
      expect(ids(s.write()), ['a=ssrc:5 cname:hollow']);
    });

    test('is written with the one direction we read', () {
      final s = GuardedSdp.read(_sdp([
        'm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:0\r\na=inactive\r\n'
            'a=sendonly:x\r\n',
        'm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:1\r\n',
      ]).replaceFirst('t=0 0\r\n', 't=0 0\r\na=inactive\r\n'));
      expect(s.sendingAudio, {'0', '1'});
      final out = s.write();
      expect(RegExp('a=sendonly\r\n').allMatches(out), hasLength(1));
      expect(RegExp('a=sendrecv\r\n').allMatches(out), hasLength(1));
      expect(out, isNot(contains('inactive')));
      expect(out, isNot(contains('sendonly:x')));
    });

    test('a camera that names no id gets one, an honest one is untouched', () {
      String video(List<String> extra) =>
          'm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:v\r\na=sendrecv\r\n'
          '${extra.map((l) => '$l\r\n').join()}';
      final honest = video([
        'a=ssrc-group:FID 7 8',
        'a=ssrc:7 cname:x',
        'a=ssrc:8 cname:x',
      ]);
      expect(write([honest]), _sdp([honest]));
      for (final lie in [
        <String>[],
        ['a=ssrc-group:FID 7 8'],
        ['a=rid:h send', 'a=simulcast:send h'],
        ['a=ssrc:0 cname:x'],
        ['a=ssrc:7 cname:x', 'a=ssrc:0 cname:x'],
      ]) {
        final out = write([video(lie)]);
        expect(ids(out), hasLength(1), reason: '$lie');
        expect(ids(out).single, matches(r'^a=ssrc:[1-9]\d* cname:hollow$'));
        expect(out, isNot(contains('rid')));
      }
      final idle = 'm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:v\r\na=recvonly\r\n';
      expect(write([idle]), _sdp([idle]));
    });

    test('an honest description says the same, line for line', () {
      const honest = 'v=0\r\no=- 46117 2 IN IP4 127.0.0.1\r\ns=hollow-cam-sframe1\r\n'
          't=0 0\r\na=group:BUNDLE 0 1\r\na=extmap-allow-mixed\r\n'
          'a=msid-semantic: WMS s\r\n'
          'm=audio 9 UDP/TLS/RTP/SAVPF 111 63\r\nc=IN IP4 0.0.0.0\r\n'
          'a=rtcp:9 IN IP4 0.0.0.0\r\na=ice-ufrag:abcd\r\na=mid:0\r\n'
          'a=sendrecv\r\na=msid:s t\r\na=rtcp-mux\r\n'
          'a=fmtp:111 minptime=10;stereo=1\r\n';
      expect(
          GuardedSdp.read('${honest}a=ssrc:12 cname:q\r\na=ssrc:12 msid:s t\r\n')
              .write(),
          '${honest}a=ssrc:12 cname:hollow\r\n');
    });

    test('each audio section states a track id of its own', () {
      String track(String mid) => 'a=msid:s tag-$mid\r\n';
      final out = GuardedSdp.read(
              _sdp([
                _audio('0', extra: ['a=msid:s t']),
                _audio('1', extra: ['a=msid:- t extra']),
                _audio('2', extra: ['a=msid:s']),
                _audio('3'),
                'm=video 9 X 96\r\na=mid:v\r\na=msid:s t\r\n'
                    'a=ssrc:7 msid:s t\r\n',
              ]),
              trackTag: 'tag')
          .write();
      expect(out, contains(track('0')));
      expect(out, contains('a=msid:- tag-1\r\n'));
      expect(out, contains(track('2')));
      expect(RegExp('msid').allMatches(out), hasLength(5));
      expect(out, contains('a=msid:s t\r\n'), reason: 'a camera keeps its own');
      expect(out, contains('a=ssrc:7 msid:s t\r\n'));
    });

    test('a track id is the same at every description, and no other leg has it',
        () async {
      String track() => RegExp(r'a=msid:s (\S+)').firstMatch(pc.applied)![1]!;
      await weAnswered([_audio('0', ids: [_real], extra: ['a=msid:s t'])]);
      final first = track();
      expect(first, matches(RegExp(r'^[0-9a-f]{16}-0$')));
      await weAnswered([_audio('0', ids: [_real], extra: ['a=msid:s u'])]);
      expect(track(), first);
      expect(
          RemoteAudioGuard(pc,
                  volumeOf: (_) => 1, name: 'q', cryptors: () => fc, log: (_) {})
              .withOurTrackIds(_sdp([_audio('0', extra: ['a=msid:s t'])])),
          isNot(contains(first)));
      expect(
          pc.guard.withOurTrackIds(
              _sdp([_audio('0', ids: [_real], extra: ['a=msid:s t'])])),
          contains('a=msid:s $first\r\n'));
    });

    for (final (name, sdp) in [
      ('a track id stated without a stream',
          _sdp([_audio('0', extra: ['a=msid:'])])),
      ('an msid the engine reads otherwise',
          _sdp([_audio('0', extra: ['a=msid x'])])),
      ('a port that is 0 by value only', _sdp(['m=audio 00 X 1\r\na=mid:0\r\n'])),
      ('two sections share a mid', _sdp([_audio('0'), _audio('0')])),
      ('a rejected one shares a mid', _sdp([_audio('0'), _audio('0', port: 0)])),
      ('a section names two mids', _sdp([_audio('0', extra: ['a=mid:1'])])),
      ('an audio section without a mid', _sdp(['m=audio 9 X 1\r\n'])),
      ('an empty mid', _sdp([_audio('')])),
      ('a mid with a space', _sdp([_audio('0 1')])),
      ('a bare mid', _sdp(['m=audio 9 X 1\r\na=mid\r\n'])),
      ('a lone carriage return', _sdp([_audio('0\ra=ssrc:5')])),
      ('two carriage returns', _sdp([_audio('0\r')])),
      ('a null character', _sdp([_audio('0', extra: ['a=x\u0000y'])])),
      ('an empty line', _sdp([_audio('0'), '\r\n', _audio('1')])),
      ('a media line the engine may read otherwise',
          _sdp(['m=audio:x 9 X 1\r\na=mid:0\r\n'])),
      ('an unknown medium', _sdp(['m=text 9 X 1\r\na=mid:0\r\n'])),
      ('a description over a megabyte', _sdp(['a=${'x' * (1 << 20)}\r\n'])),
    ]) {
      test('is refused with $name', () async {
        await expectLater(pc.guard.setRemote(RTCSessionDescription(sdp, 'offer')),
            throwsFormatException);
        expect(pc.log, isEmpty, reason: 'it reached the engine');
      });
    }

    test('past the section cap is refused', () async {
      await expectLater(
          pc.guard.setRemote(_offer([
            for (var i = 0; i <= maxSdpLiveSections; i++) _audio('$i'),
          ])),
          throwsA(isA<SdpSectionCapExceeded>()));
      expect(pc.log, isEmpty);
    });
  });

  group('source', () {
    test('both services go through the guard for everything', () {
      for (final name in ['voice_service', 'voice_channel_service']) {
        final src = _source('lib/src/core/services/$name.dart');
        for (final banned in [
          '.setRemoteDescription(',
          '.setLocalDescription(',
          'setRemoteReceiverVolume(',
          'setReceiverVolume(',
        ]) {
          expect(src, isNot(contains(banned)),
              reason: '$name reaches $banned past the guard');
        }
        for (final m in RegExp(r'pc\.onTrack\s*=[^;]*;').allMatches(src)) {
          expect(m[0], contains('.track('), reason: 'a decryptor bound early');
        }
        for (final m in RegExp(r'pc\.onIceCandidate\s*=[^;]*;').allMatches(src)) {
          expect(m[0], contains('.candidate('),
              reason: 'a candidate can overtake its offer');
        }
        for (final m in RegExp(r'voiceRedirectStart\(\s*\[[^;]*;').allMatches(src)) {
          expect(m[0], isNot(anyOf(contains('_remoteVolume'),
              contains('_receiverVolume('), contains('_wantedVolume('))),
              reason: 'the redirect gives this volume back to a voice whose '
                  'sender is not named');
        }
      }
    });

    test('native answers a silence only once it landed, on all ports', () {
      const fork = 'packages/flutter_webrtc';
      String after(String path, String at, int length) {
        final src = _source('$fork/$path');
        final i = src.indexOf(at);
        expect(i, isNot(-1), reason: '$at is gone; update this guard');
        return src.substring(i, i + length);
      }

      final cpp = after('common/cpp/src/flutter_webrtc.cc',
          'void FlutterWebRTC::SilenceReceivers(', 2200);
      expect(cpp.indexOf('SetVolume(0.0)'), isNot(-1));
      expect(cpp.indexOf('reply->Success()'),
          greaterThan(cpp.indexOf('SetVolume(0.0)')));
      final darwin = after('common/darwin/Classes/FlutterWebRTCPlugin.m',
          '- (void)silenceReceivers:', 1600);
      expect(darwin, contains('tracks.count != mids.count'));
      expect(darwin.indexOf('result(nil)'),
          greaterThan(darwin.indexOf('source.volume = 0')));
      final java = after(
          'android/src/main/java/com/cloudwebrtc/webrtc/PeerConnectionObserver.java',
          'boolean silenceReceivers(', 1100);
      expect(java, contains('peerConnection.getTransceivers()'),
          reason: 'a section that never fired onTrack is known only there');
      expect(java, contains('tracks.size() != mids.size()'));
      expect(java, isNot(contains('runAudioTrackOp')),
          reason: 'queued, it would answer before the volume landed');
      final arm = after(
          'android/src/main/java/com/cloudwebrtc/webrtc/MethodCallHandlerImpl.java',
          'case "silenceReceivers": {', 1300);
      expect(arm.indexOf('runAudioTrackOp("silenceReceivers"'), isNot(-1),
          reason: 'a raise still queued would land after the silence');
      expect(arm.indexOf('pco.silenceReceivers(mids)'),
          greaterThan(arm.indexOf('getMainLooper()')));
    });
  });
}
