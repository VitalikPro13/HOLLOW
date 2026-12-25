import 'dart:async';

import 'package:flutter/material.dart' show MaterialApp;
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart' show SizedBox;
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/remote_audio_guard.dart';
import 'package:hollow/src/core/services/remote_track_volume.dart';
import 'package:hollow/src/core/services/share_audio_level.dart';
import 'package:hollow/src/core/services/share_sound.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;

import 'fake_jsep.dart';

/// A share connection with speakers: a received audio section plays at full
/// volume from the start, as the engine plays it, until something turns it down.
class SharePc extends FakeJsepPc {
  SharePc(super.name, this.log) {
    all_.add(this);
  }

  static final all_ = <SharePc>[];

  /// Shared with the cryptor factory: the order things reached native in.
  final List<String> log;
  final Map<String, double> _volume = {};

  /// Native silences land only once this opens.
  Future<void> Function()? silenceGate;

  /// The next connection of ours lists no sender for its sound, so none is sealed.
  static bool hideSoundSender = false;

  @override
  Future<List<RTCRtpSender>> getSenders() async => [
        for (final s in await super.getSenders())
          if (!hideSoundSender || s.track?.kind != 'audio') s,
      ];

  /// How many candidates a connection finds the moment its own description is
  /// set, as it does near its STUN and TURN servers.
  static int gathers = 0;

  /// What it holds of the other end's.
  final taken = <String>[];

  @override
  Future<void> addCandidate(RTCIceCandidate candidate) async =>
      taken.add(candidate.candidate!);

  @override
  Future<void> setLocalDescription(RTCSessionDescription d) async {
    await super.setLocalDescription(d);
    for (var i = 0; i < gathers; i++) {
      onIceCandidate?.call(RTCIceCandidate('$name-$i', '0', 0));
    }
  }

  /// How loud each received audio section plays, by mid.
  Map<String, double> get playing => {
        for (final t in live)
          if (t.kind == 'audio' &&
              t.current != null &&
              (t.current == TransceiverDirection.RecvOnly ||
                  t.current == TransceiverDirection.SendRecv))
            t.mid: closed ? 0 : _volume[t.mid] ?? 1.0,
      };

  /// Its close, or its next offer, lands only once these open.
  Completer<void>? closeGate, offerGate;

  @override
  Future<RTCSessionDescription> createOffer(
      [Map<String, dynamic>? constraints]) async {
    await offerGate?.future;
    return super.createOffer(constraints ?? const {});
  }

  double get loudest =>
      playing.values.fold(0, (a, b) => a > b ? a : b);

  Future<void> _silence(List<String> mids) async {
    await silenceGate?.call();
    for (final mid in mids) {
      _volume[mid] = 0;
    }
    log.add('$name silence');
  }

  @override
  Future<void> close() async {
    log.add('$name close');
    await closeGate?.future;
    await super.close();
  }

  @override
  List<MediaStream?> getLocalStreams() => const [];

  static void install() {
    RemoteAudioGuard.debugSilence =
        (pc, mids) => (pc as SharePc)._silence(mids);
    debugSetReceiverVolume = (volume, receiver) async {
      for (final pc in all_) {
        for (final t in pc.all.where((t) => identical(t.receiver, receiver))) {
          pc._volume[t.mid] = volume;
          pc.log.add('${pc.name} volume ${volume.toStringAsFixed(2)}');
        }
      }
    };
  }
}

/// A share's sound without native: what it was told, in [log].
class FakeShareSound extends ShareSound {
  FakeShareSound(this.log, this.capture, this.n) {
    log.add('sound open ${where(capture)}');
  }
  final List<String> log;
  final int n;
  @override
  ShareSoundCapture capture;
  bool playing = true, disposed = false;

  /// The next [play] fails.
  bool refuses = false;

  /// The next [stop] lands only once this opens.
  Completer<void>? stopGate;

  static String where(ShareSoundCapture c) => c.windowHwnd != 0
      ? 'window ${c.windowHwnd}'
      : 'screen${c.excludePid == 0 ? '' : ' without ${c.excludePid}'}';

  /// The helper quits for good.
  void quit() {
    playing = false;
    onLost?.call();
  }

  @override
  late final MediaStreamTrack track = FakeJsepTrack('sound-$n');

  @override
  bool get live => playing && !disposed;

  @override
  Future<bool> play(ShareSoundCapture capture) async {
    this.capture = capture;
    playing = !refuses;
    log.add('sound play ${where(capture)}');
    return playing;
  }

  @override
  Future<void> stop() async {
    playing = false;
    log.add('sound stop');
    final gate = stopGate;
    stopGate = null;
    await gate?.future;
    await Future<void>.delayed(const Duration(milliseconds: 2));
    log.add('sound stopped');
  }

  @override
  Future<void> dispose() async {
    disposed = true;
    log.add('sound dispose');
  }
}

/// Fails when [log] shows the whole computer captured without the voice
/// redirect: the call's voices would leave inside our share.
void expectVoicesKeptOut(List<String> log) {
  var armed = false, whole = false;
  for (final line in log) {
    if (line == 'redirect arm') armed = true;
    if (line == 'redirect disarm') armed = false;
    if (line == 'sound stopped') whole = false;
    if (line.startsWith('sound open screen') ||
        line.startsWith('sound play screen')) {
      whole = true;
    }
    expect(whole && !armed, isFalse, reason: 'at "$line" of $log');
  }
}

/// The capture of a share: one video track, and a sound of its own when asked.
class FakeCapture extends FakeJsepStream {
  FakeCapture(String track, {bool audio = false})
      : video = FakeJsepTrack(track, kind: 'video'),
        audio = [if (audio) FakeJsepTrack('tap')],
        super('capture-$track');
  final MediaStreamTrack video;
  final List<MediaStreamTrack> audio;
  bool stopped = false;
  @override
  List<MediaStreamTrack> getTracks() => [video, ...audio];
  @override
  List<MediaStreamTrack> getVideoTracks() => [video];
  @override
  List<MediaStreamTrack> getAudioTracks() => audio;
  @override
  Future<void> dispose() async => stopped = true;
}

/// Models receivers, speakers and the share's sound for the tests of a file.
/// [log] collects what reaches native; [sounds] every sound our shares opened.
void useSharePair(List<String> log, {List<FakeShareSound>? sounds}) {
  sounds ??= [];
  _use(log, sounds);
}

void _use(List<String> log, List<FakeShareSound> sounds) {
  setUp(() {
    log.clear();
    sounds.clear();
    SharePc.all_.clear();
    SharePc.hideSoundSender = false;
    SharePc.gathers = 0;
    SharePc.install();
    FakeJsepPc.modelReceivers = true;
    FakeJsepPc.modelOfferToReceive = true;
    ShareSoundSupport.debugOverride = true;
    ShareSound.debugOpen = (capture) async {
      final s = FakeShareSound(log, capture, sounds.length);
      sounds.add(s);
      return s;
    };
    RemoteAudioGuard.settle = const Duration(milliseconds: 4);
    RemoteAudioGuard.settleBeat = const Duration(milliseconds: 2);
    ShareAudioLevel.debugReset();
    ShareAudioLevel.setDeafened(false);
    ShareAudioLevel.setVolumePercent(100);
    for (final name in ['FlutterWebRTC.Method', 'FlutterWebRTC.Event']) {
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(MethodChannel(name), (call) async {
        if (call.method == 'createVideoRenderer') return {'textureId': 1};
        return null;
      });
    }
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            const MethodChannel('FlutterWebRTC/Texture1'), (_) async => null);
  });
  tearDown(() {
    FakeJsepPc.modelReceivers = false;
    FakeJsepPc.modelOfferToReceive = false;
    ShareSoundSupport.debugOverride = null;
    ShareSound.debugOpen = null;
    RemoteAudioGuard.debugSilence = null;
    debugSetReceiverVolume = null;
    RemoteAudioGuard.settle = const Duration(milliseconds: 200);
    RemoteAudioGuard.settleBeat = const Duration(milliseconds: 100);
    ShareAudioLevel.debugReset();
  });
}

/// The person's screen, for what a provider tells them.
Future<void> showApp(WidgetTester tester) => tester.pumpWidget(MaterialApp(
    theme: HollowThemeData.dark(),
    navigatorKey: hollowNavigatorKey,
    home: const SizedBox()));

/// Whether the person was told a share could not be shown.
Future<bool> toldOfFailedShare(WidgetTester tester) async {
  await tester.pump();
  final told =
      find.text("Couldn't connect to the screen share").evaluate().isNotEmpty;
  // The message takes itself away again.
  await tester.pump(const Duration(seconds: 10));
  await tester.pump(const Duration(seconds: 1));
  return told;
}

/// Lets timers of the guard (its settling) and queued work run.
Future<void> settleSound() async {
  await Future<void>.delayed(const Duration(milliseconds: 40));
  await pumpEventQueue();
}
