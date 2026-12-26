import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';

import '../../rust/api/network.dart' as network_api;
import 'frame_cryptor_service.dart';
import 'screen_audio_capturer.dart';
import 'sdp_sections.dart';

void _log(String msg) => network_api.logFromDart(message: msg);

/// The cryptor kind of a share's sound, at both ends of a leg.
const kShareSoundKind = 'screen_audio';

/// Where a share's sound can be a sealed media track beside its picture. The
/// other platforms send and take it over the data channel (`0x03`), and every
/// sharer still sends it that way to a viewer without the track.
class ShareSoundSupport {
  @visibleForTesting
  static bool? debugOverride;

  static bool get _here =>
      debugOverride ?? (Platform.isWindows || Platform.isLinux);

  /// Our own share can carry its sound as a track.
  static bool get canSend => _here;

  /// A share we watch can: said to its sharer in every watch.
  static bool get canPlay => _here;
}

/// The one section of a sharer's [offer] that sends sound; null without one,
/// and with several, for then it is not said which is the share's.
String? shareSoundSection(String offer) {
  final sending = [
    for (final s in sdpMediaSections(offer))
      if (s.kind == 'audio' && s.live && s.sends) s.mid,
  ];
  return sending.length == 1 ? sending.single : null;
}

/// Our own share description [sdp] with its sound as music: Opus in stereo at
/// 128 kbps, no silence suppression. The far encoder follows OUR line, so both
/// ends write it. The per-packet loudness goes, which TURN could read.
String shareSoundSdp(String sdp) {
  const opus = 'minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1;'
      'maxaveragebitrate=128000;maxplaybackrate=48000;usedtx=0;cbr=0';
  final out = <String>[];
  var audio = false;
  String? pt;
  for (final line in sdp.split('\r\n')) {
    if (line.startsWith('m=')) {
      audio = line.startsWith('m=audio ');
      pt = null;
    }
    if (!audio) {
      out.add(line);
      continue;
    }
    if (line.startsWith('a=extmap:') &&
        (line.contains('ssrc-audio-level') ||
            line.contains('csrc-audio-level'))) {
      continue;
    }
    final named = _opusMap.firstMatch(line)?.group(1);
    if (named != null) {
      pt = named;
      out
        ..add(line)
        ..add('a=fmtp:$pt $opus');
      continue;
    }
    if (pt != null && line.startsWith('a=fmtp:$pt ')) continue;
    out.add(line);
  }
  return out.join('\r\n');
}

final _opusMap = RegExp(r'^a=rtpmap:(\d{1,3}) opus/48000', caseSensitive: false);

/// What a leg needs to play the sound of a share we watch. Handed to a leg
/// only when its sharer was told we take the track and says it sealed it.
class ShareSoundHearing {
  const ShareSoundHearing(
      {required this.name, required this.cryptors, required this.watched});

  /// The leg's decryptor name.
  final String name;
  final FrameCryptorService? Function() cryptors;

  /// Whether this leg is still the one of a share we watch.
  final bool Function() watched;
}

/// The sound of a share of OURS as one local track, and the capture helper
/// behind it. Give [track] to each leg whose viewer takes it, change the source
/// with [stop] then [play], [dispose] once the legs are closed.
abstract class ShareSound {
  /// Test seam: stands in for the native track.
  @visibleForTesting
  static Future<ShareSound?> Function(ShareSoundCapture capture)? debugOpen;

  /// The track, its helper started on [capture]; null when either cannot be had.
  static Future<ShareSound?> open(ShareSoundCapture capture) {
    final seam = debugOpen;
    if (seam != null) return seam(capture);
    return NativeShareSound.open(capture);
  }

  MediaStreamTrack get track;

  /// Whether sound can come out of it now.
  bool get live;

  /// What it captures, or tried to: null once stopped.
  ShareSoundCapture? get capture;

  /// The helper is gone and does not come back: every leg that carries the
  /// track is silent until it is offered again without it.
  void Function()? onLost;

  /// Silent from here: nothing the helper still captures leaves any more.
  Future<void> stop();

  /// Captures [capture] from now on. False: it did not start.
  Future<bool> play(ShareSoundCapture capture);

  Future<void> dispose();
}

/// Which sound a share carries, as the capture helper is told
/// ([ScreenAudioCapturer.sourceArgs]).
@immutable
class ShareSoundCapture {
  const ShareSoundCapture({this.pid = 0, this.windowHwnd = 0, this.excludePid = 0});
  final int pid;
  final int windowHwnd;
  final int excludePid;

  /// Everything the computer plays, but for [excludePid].
  bool get wholeComputer => pid == 0 && windowHwnd == 0;

  @override
  bool operator ==(Object other) =>
      other is ShareSoundCapture &&
      other.pid == pid &&
      other.windowHwnd == windowHwnd &&
      other.excludePid == excludePid;

  @override
  int get hashCode => Object.hash(pid, windowHwnd, excludePid);
}

class NativeShareSound extends ShareSound {
  NativeShareSound._(this._native, this._exe, this._capture) {
    _native.onEnded = _ended;
    _playing = _native.hasSource;
    _since.start();
  }

  final ShareAudioTrack _native;
  final String _exe;
  ShareSoundCapture? _capture;
  bool _playing = false;

  /// Bumped by every [play], [stop] and [dispose]: the newest one decides.
  int _gen = 0;
  Stopwatch _since = Stopwatch();

  /// A helper that ran at least this long is started once more when it ends; one
  /// that does not last is given up.
  @visibleForTesting
  static Duration steady = const Duration(seconds: 10);

  /// Test seam: the helper's path.
  @visibleForTesting
  static String? debugExe;

  /// Tracks a connection still held at their end.
  static final List<ShareAudioTrack> _held = [];

  static Future<ShareSound?> open(ShareSoundCapture capture) async {
    final exe = debugExe ?? ScreenAudioCapturer.exePath();
    if (exe == null) return null;
    ShareAudioTrack.onLog ??= (line) => _log('[SHARE-SOUND-EXE] $line');
    for (final track in _held.toList()) {
      try {
        if (await track.dispose()) _held.remove(track);
      } catch (_) {
        _held.remove(track);
      }
    }
    try {
      final native = await ShareAudioTrack.create(_source(exe, capture));
      if (native.hasSource) return NativeShareSound._(native, exe, capture);
      _log('[SHARE-SOUND] The capture helper did not start');
      await native.dispose();
    } catch (e) {
      _log('[SHARE-SOUND] No sound track for this share: $e');
    }
    return null;
  }

  static ShareAudioSource _source(String exe, ShareSoundCapture c) =>
      ShareAudioSource(exe, [
        ...ScreenAudioCapturer.sourceArgs(
            pid: c.pid, windowHwnd: c.windowHwnd, excludePid: c.excludePid),
        '--out',
        'pcm',
      ]);

  @override
  MediaStreamTrack get track => _native.track;

  @override
  bool get live => _playing;

  @override
  ShareSoundCapture? get capture => _capture;

  @override
  Future<bool> play(ShareSoundCapture capture) async {
    final gen = ++_gen;
    _capture = capture;
    _playing = false;
    var started = false;
    try {
      started = await _native.setSource(_source(_exe, capture));
    } catch (e) {
      _log('[SHARE-SOUND] The new source did not start: $e');
    }
    if (gen != _gen) return false;
    _since = Stopwatch()..start();
    return _playing = started;
  }

  @override
  Future<void> stop() async {
    _gen++;
    _capture = null;
    _playing = false;
    try {
      await _native.setSource(null);
    } catch (e) {
      _log('[SHARE-SOUND] Stop failed: $e');
    }
  }

  Future<void> _ended() async {
    final gen = _gen;
    final capture = _capture;
    _playing = false;
    _log('[SHARE-SOUND] The capture helper ended by itself after '
        '${_since.elapsed.inMilliseconds} ms');
    if (capture == null) return;
    if (_since.elapsed >= steady) {
      if (await play(capture)) return;
      // A stop or a new source that came meanwhile is the newer word.
      if (_gen != gen + 1) return;
    }
    onLost?.call();
  }

  @override
  Future<void> dispose() async {
    _gen++;
    _capture = null;
    _playing = false;
    onLost = null;
    try {
      if (await _native.dispose()) return;
      _log('[SHARE-SOUND] A connection still sends the ended share\'s track');
      _held.add(_native);
    } catch (e) {
      _log('[SHARE-SOUND] Dispose failed: $e');
    }
  }
}
