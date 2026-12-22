import 'package:webrtc_interface/webrtc_interface.dart';

import 'media_stream_track_impl.dart';
import 'utils.dart';

/// The program a share's sound comes from: the capture helper beside the app,
/// run with `--mode pipe --out pcm`, writing 10 ms frames of 16-bit 48 kHz
/// stereo to its standard output.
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
  ShareAudioTrack._(this._id, this._started)
      : track = MediaStreamTrackNative(_id, _id, 'audio', true, 'local');

  final String _id;

  /// For `addTransceiver`. Never `stop()` it: [dispose] is its end.
  final MediaStreamTrack track;

  bool _started;

  /// Whether the last source given to it started. False = silence.
  bool get hasSource => _started;

  static Future<ShareAudioTrack> create(ShareAudioSource source) async {
    final made = await WebRTC.invokeMethod<Map<dynamic, dynamic>, dynamic>(
        'createShareAudioTrack', source.toMap());
    return ShareAudioTrack._(
        made!['trackId'] as String, made['started'] as bool);
  }

  /// Ends the current helper, then starts [source]'s; null leaves silence.
  /// Completes once the old helper is gone, so nothing of the old source can
  /// follow. False when [source] did not start.
  Future<bool> setSource(ShareAudioSource? source) async {
    final answer = await WebRTC.invokeMethod<Map<dynamic, dynamic>, dynamic>(
        'setShareAudioSource',
        <String, dynamic>{'trackId': _id, 'source': source?.toMap()});
    return _started = answer!['started'] as bool;
  }

  /// Ends the helper and frees the track. False when an open connection still
  /// sends it: it is silent then, and stays until a later call.
  Future<bool> dispose() async {
    final answer = await WebRTC.invokeMethod<Map<dynamic, dynamic>, dynamic>(
        'disposeShareAudioTrack', <String, dynamic>{'trackId': _id});
    _started = false;
    return answer!['disposed'] as bool;
  }
}
