import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/local_speaking_detector.dart';

/// Feeds the detector one scripted native reading per poll.
LocalSpeakingDetector _detector(List<Map<String, dynamic>> readings,
    {bool gateOn = false}) {
  var i = 0;
  return LocalSpeakingDetector(
      read: () async => readings[i < readings.length ? i++ : readings.length - 1],
      gateOn: () => gateOn);
}

Map<String, dynamic> _g(double db, {required bool open, double vad = -1.0}) =>
    {'levelDb': db, 'vad': vad, 'gateOpen': open};

Map<String, dynamic> _r(double db, [double vad = -1.0]) =>
    {'levelDb': db, 'vad': vad};

void main() {
  test('a live meter above the floor is speech, below it is not', () async {
    final d = _detector([_r(-70), _r(-30), _r(-31), _r(-60)]);
    expect(await d.poll(muted: false), isFalse); // first reading proves nothing
    expect(await d.poll(muted: false), isTrue);
    expect(d.levelDb, -30);
    expect(await d.poll(muted: false), isTrue);
    expect(await d.poll(muted: false), isFalse);
    expect(d.hasMeter, isTrue);
  });

  test('the denoiser VAD decides when it runs', () async {
    final d = _detector([_r(-50, 0.1), _r(-30, 0.2), _r(-29, 0.9)]);
    await d.poll(muted: false);
    expect(await d.poll(muted: false), isFalse);
    expect(await d.poll(muted: false), isTrue);
  });

  test('a frozen meter is not a voice: the capture stopped mid-word', () async {
    // The native peak-hold decays every 10 ms frame it processes, so a live
    // meter never repeats a reading across polls. An unchanged value means
    // nothing is being captured (alone in a room, the last peer just left),
    // and holding "talking" there kept the self ring lit for good.
    final d = _detector([_r(-30), _r(-28), _r(-28), _r(-28)]);
    await d.poll(muted: false);
    expect(await d.poll(muted: false), isTrue);
    expect(await d.poll(muted: false), isFalse);
    expect(d.levelDb, isNull);
    expect(await d.poll(muted: false), isFalse);
  });

  test('a stale reading left by an earlier session never lights at join',
      () async {
    final d = _detector([_r(-25), _r(-25), _r(-25)]);
    for (var i = 0; i < 3; i++) {
      expect(await d.poll(muted: false), isFalse);
    }
    expect(d.hasMeter, isFalse);
    expect(d.levelDb, isNull);
  });

  test('no meter at all (-100) holds the last state and reports no level',
      () async {
    final d = _detector([_r(-70), _r(-30), _r(-100), _r(-100)]);
    await d.poll(muted: false);
    expect(await d.poll(muted: false), isTrue);
    expect(await d.poll(muted: false), isTrue);
    expect(d.levelDb, isNull);
  });

  test('muted is silent whatever the meter says', () async {
    final d = _detector([_r(-70), _r(-20), _r(-19)]);
    await d.poll(muted: false);
    expect(await d.poll(muted: false), isTrue);
    expect(d.levelDb, -20);
    expect(await d.poll(muted: true), isFalse);
    expect(d.levelDb, isNull);
  });

  test('a failing read keeps the last state', () async {
    var n = 0;
    final d = LocalSpeakingDetector(read: () async {
      n++;
      if (n == 3) throw StateError('channel gone');
      return _r(n == 1 ? -70 : -30);
    });
    await d.poll(muted: false);
    expect(await d.poll(muted: false), isTrue);
    expect(await d.poll(muted: false), isTrue);
  });

  // #160: with the input threshold on, the glow is what the others hear.
  test('the input threshold decides while it is on', () async {
    // Loud by the old rule, but under the line: the gate is shut.
    final d = _detector([_g(-70, open: false), _g(-30, open: false, vad: 0.9),
        _g(-60, open: true), _g(-61, open: false)], gateOn: true);
    await d.poll(muted: false);
    expect(await d.poll(muted: false), isFalse);
    // Quiet by the old rule (under -45), but the gate is open (a low line).
    expect(await d.poll(muted: false), isTrue);
    expect(await d.poll(muted: false), isFalse);
  });

  test('the old rule holds while the threshold is off', () async {
    final d = _detector([_g(-70, open: true), _g(-30, open: false),
        _g(-60, open: true)]);
    await d.poll(muted: false);
    expect(await d.poll(muted: false), isTrue);
    expect(await d.poll(muted: false), isFalse);
  });

  test('a frozen meter stays dark even with an open gate', () async {
    final d = _detector([_g(-30, open: true), _g(-28, open: true),
        _g(-28, open: true)], gateOn: true);
    await d.poll(muted: false);
    expect(await d.poll(muted: false), isTrue);
    expect(await d.poll(muted: false), isFalse);
  });
}
