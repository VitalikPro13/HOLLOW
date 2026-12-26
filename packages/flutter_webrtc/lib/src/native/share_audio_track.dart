import 'dart:async';

import 'package:webrtc_interface/webrtc_interface.dart';

import 'event_channel.dart';
import 'media_stream_track_impl.dart';
import 'utils.dart';

/// The program a share's sound comes from: the capture helper beside the app,
/// run with `--mode pipe --out pcm`.
class ShareAudioSource {
  const ShareAudioSource(this.exe, this.args);

  final String exe;
  final List<String> args;

  Map<String, dynamic> toMap() => {'exe': exe, 'args': args};
}

/// A screen share's sound as a local audio track (Windows and Linux).
///
/// One track serves the whole share: give it to each viewer's connection with
/// `addTransceiver(track: ..., init: SendOnly)`, change what it carries with
/// [setSource], and [dispose] it after the last connection closed. It is never
/// part of a capture stream, so no source switch or stream dispose ends it.
class ShareAudioTrack {
  ShareAudioTrack._(this._id)
      : track = MediaStreamTrackNative(_id, _id, 'audio', true, 'local');

  /// Before [create] has its answer the track's id is not known here, and its
  /// helper can be gone by then, so every track's ends are kept.
  static final Map<String, int> _endedRuns = {};
  static final Map<String, ShareAudioTrack> _open = {};
  // One for the life of the process: a helper can end after its track is gone.
  // ignore: cancel_subscriptions
  static StreamSubscription<Map<String, dynamic>>? _events;

  /// Receives what the helpers write about themselves, line by line.
  static void Function(String line)? onLog;

  static void _listen() {
    _events ??= FlutterWebRTCEventChannel.instance.handleEvents.stream
        .listen((data) {
      final ended = data['shareAudioEnded'];
      if (ended is Map) _onEnded(ended['trackId'], ended['run']);
      final said = data['shareAudioLog'];
      if (said is Map) onLog?.call('${said['line']}');
    });
  }

  static void _onEnded(Object? id, Object? run) {
    if (id is! String || run is! int) return;
    _endedRuns[id] = run;
    final track = _open[id];
    // Of an earlier helper, or ahead of the answer that this one started.
    if (track == null || track._run != run || !track._started) return;
    track._started = false;
    track.onEnded?.call();
  }

  final String _id;

  /// Which of this track's helpers runs; null while one is being changed.
  int? _run;

  /// The helper ended although nobody stopped it: the track is silent until
  /// [setSource] gives it another. Not called for one that ended before
  /// [create] or [setSource] answered, which then say false.
  void Function()? onEnded;

  /// For `addTransceiver`. Never `stop()` it: [dispose] is its end.
  final MediaStreamTrack track;

  bool _started = false;

  /// Whether the last source given to it still runs. False = silence.
  bool get hasSource => _started;

  static Future<ShareAudioTrack> create(ShareAudioSource source) async {
    _listen();
    final made = await WebRTC.invokeMethod<Map<dynamic, dynamic>, dynamic>(
        'createShareAudioTrack', source.toMap());
    final track = ShareAudioTrack._(made!['trackId'] as String);
    _open[track._id] = track;
    track._answered(made);
    return track;
  }

  bool _answered(Map<dynamic, dynamic> answer) {
    _run = answer['run'] as int;
    return _started =
        answer['started'] as bool && _endedRuns[_id] != _run;
  }

  /// Ends the current helper, then starts [source]'s; null leaves silence.
  /// Nothing of the old source follows once this completes. False when [source]
  /// did not start.
  Future<bool> setSource(ShareAudioSource? source) async {
    _run = null;
    final answer = await WebRTC.invokeMethod<Map<dynamic, dynamic>, dynamic>(
        'setShareAudioSource',
        <String, dynamic>{'trackId': _id, 'source': source?.toMap()});
    return _answered(answer!);
  }

  /// Ends the helper and frees the track. False when an open connection still
  /// sends it: it is silent then, and stays until a later call.
  Future<bool> dispose() async {
    final answer = await WebRTC.invokeMethod<Map<dynamic, dynamic>, dynamic>(
        'disposeShareAudioTrack', <String, dynamic>{'trackId': _id});
    _started = false;
    final gone = answer!['disposed'] as bool;
    if (gone) {
      _open.remove(_id);
      _endedRuns.remove(_id);
    }
    return gone;
  }
}
