/// #202: a watched share leg that is connected and fed but shows nothing (every
/// packet failing SRTP authentication, or frames arriving that never decode)
/// must be noticed, while a still share, padding and a healthy leg never are.
library;

import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/share_blind_leg.dart';

StatsReport _pair(int bytes) =>
    StatsReport('P', 'candidate-pair', 0, {'bytesReceived': bytes});

StatsReport _video({int packets = 0, int frames = 0, int decoded = 0}) =>
    StatsReport('V', 'inbound-rtp', 0, {
      'kind': 'video',
      'packetsReceived': packets,
      'framesReceived': frames,
      'framesDecoded': decoded,
    });

StatsReport _audio(int bytes) =>
    StatsReport('A', 'inbound-rtp', 0, {'kind': 'audio', 'bytesReceived': bytes});

/// Feeds [reading] once a second for [seconds]; the seconds at which the
/// detector spoke, with what it said.
List<(int, String)> _run(List<StatsReport> Function(int s) reading,
    {int seconds = 60}) {
  final blind = ShareBlindLeg();
  final start = DateTime(2026, 12, 14);
  return [
    for (var s = 0; s <= seconds; s++)
      if (blind.note(reading(s), start.add(Duration(seconds: s))) case final w?)
        (s, w),
  ];
}

void main() {
  test('the #202 leg: 400 KB/s reach the pairs and no video packet is ever '
      'read, so it is called blind once, about 8 s in', () {
    final said = _run((s) => [_pair(5000 + 400000 * s)]);
    expect(said, hasLength(1));
    expect(said.single.$1, 8);
    expect(said.single.$2, contains('no video packet read'));
  });

  test('a leg that worked and then stopped authenticating is called blind',
      () {
    final said = _run((s) => [
          _pair(5000 + 400000 * s),
          _video(
              packets: 350 * (s < 20 ? s : 20),
              frames: 30 * (s < 20 ? s : 20),
              decoded: 30 * (s < 20 ? s : 20)),
        ]);
    expect(said, hasLength(1));
    expect(said.single.$1, 28);
  });

  test('frames that arrive and never decode are called blind', () {
    final said = _run((s) => [
          _pair(5000 + 200000 * s),
          _video(packets: 200 * s, frames: 20 * s),
        ]);
    expect(said, hasLength(1));
    expect(said.single.$1, 8);
    expect(said.single.$2, contains('none decoded'));
  });

  test('a healthy leg is never called blind', () {
    expect(
        _run((s) => [
              _pair(5000 + 400000 * s),
              _video(packets: 350 * s, frames: 30 * s, decoded: 30 * s),
            ]),
        isEmpty);
  });

  test('a still share, quiet or padded, is never called blind', () {
    // Consent and RTCP only.
    expect(_run((s) => [_pair(5000 + 300 * s)]), isEmpty);
    // Padding authenticates: packets rise, no frame arrives.
    expect(
        _run((s) => [
              _pair(5000 + 50000 * s),
              _video(packets: 40 * s, frames: 3, decoded: 3),
            ]),
        isEmpty);
  });

  test('the share sound on a DM leg beside a still picture is no sign of '
      'blindness', () {
    expect(
        _run((s) => [
              _pair(5000 + 17000 * s),
              _audio(16000 * s),
              _video(packets: 30, frames: 3, decoded: 3),
            ]),
        isEmpty);
  });

  test('a receiver re-made with fresh counters is movement, never blindness',
      () {
    expect(
        _run((s) => [
              _pair(5000 + 400000 * s),
              s < 30
                  ? _video(packets: 100000 + 350 * s, frames: 30 * s, decoded: 30 * s)
                  : _video(packets: 350 * (s - 30), frames: 30 * (s - 30), decoded: 30 * (s - 30)),
            ]),
        isEmpty);
  });

  test('a leg waiting a few seconds for its first keyframe is not blind', () {
    expect(
        _run((s) => [
              _pair(5000 + 400000 * s),
              _video(
                  packets: 350 * s,
                  frames: 30 * s,
                  decoded: s < 5 ? 0 : 30 * (s - 5)),
            ]),
        isEmpty);
  });

  test('a still share, quiet for 20 minutes (RTCP only), is never called '
      'blind', () {
    expect(_run((s) => [_pair(5000 + 300 * s)], seconds: 1200), isEmpty);
  });

  test('a still share that showed a picture, then sent no video for 20 '
      'minutes (a phone screen that does not change), is never called blind',
      () {
    expect(
        _run((s) => [
              _pair(5000 + 300 * s),
              _video(packets: 900, frames: 30, decoded: 30),
            ], seconds: 1200),
        isEmpty);
  });

  test('the same, in the stats shape that names its kind `mediaType` (older '
      'and mobile builds), with frames trickling in over 20 minutes', () {
    StatsReport media(int packets, int frames) =>
        StatsReport('V', 'inbound-rtp', 0, {
          'mediaType': 'video',
          'packetsReceived': packets,
          'framesReceived': frames,
          'framesDecoded': frames,
        });
    expect(
        _run((s) => [_pair(5000 + 500 * s), media(900 + s ~/ 60, 30 + s ~/ 60)],
            seconds: 1200),
        isEmpty);
    // And a mobile leg that goes blind is still caught.
    final said =
        _run((s) => [_pair(5000 + 300000 * s), media(s < 10 ? 300 * s : 3000, 0)]);
    expect(said, hasLength(1));
    expect(said.single.$2, contains('no video packet read'));
  });

  test('a trickle of undecoded frames slower than the window\'s count is no '
      'sign of blindness', () {
    expect(
        _run((s) => [
              _pair(5000 + 300 * s),
              _video(packets: 900 + 3 * s, frames: 30 + s ~/ 2, decoded: 30),
            ], seconds: 1200),
        isEmpty);
  });
}
