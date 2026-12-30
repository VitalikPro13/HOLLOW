import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/camera_quality.dart';
import 'package:hollow/src/core/services/video_quality_ladder.dart';

/// The governor on a camera ladder: a slow start, a climb that has to prove
/// itself, and a ladder that changes while the camera runs. What it does
/// without [VideoLadderGovernor.startBps] is video_quality_ladder_test.dart.

const _p1080 = CameraMode(CameraResolution.p1080);
const _p720 = CameraMode(CameraResolution.p720);
const _p1080at60 = CameraMode(CameraResolution.p1080, CameraFrameRate.fps60);

VideoLadderGovernor _gov([List<VideoRung>? ladder]) => VideoLadderGovernor(
    ladder: ladder ?? cameraLadder(_p1080), startBps: kCameraStartBps);

/// An application-limited sender: the engine's estimate stays near what is
/// sent, whatever the link could carry.
VideoSendSample _clean(VideoLadderGovernor g) => VideoSendSample(
    fractionLost: 0,
    availableOutgoingBps: (g.rung.maxBitrateBps * 1.2).round());

const _roomy = VideoSendSample(fractionLost: 0, availableOutgoingBps: 9000000);
const _bad = VideoSendSample(fractionLost: 0.12);
const _grey = VideoSendSample(fractionLost: 0.05);
const _severe = VideoSendSample(fractionLost: 0.30);

int _kbps(VideoLadderGovernor g) => g.rung.maxBitrateBps ~/ 1000;

/// Clean samples until the rung moves; the number it took.
int _untilMove(VideoLadderGovernor g, {int limit = 400}) {
  for (var i = 1; i <= limit; i++) {
    if (g.observe(_clean(g))) return i;
  }
  return -1;
}

/// Feeds [sample] until [done], and gives up on a governor that never gets there.
void _until(
    VideoLadderGovernor g, VideoSendSample sample, bool Function() done) {
  for (var i = 0; !done(); i++) {
    if (i == 400) fail('never got there, at ${_kbps(g)} kbps');
    g.observe(sample);
  }
}

void _hold(VideoLadderGovernor g, int n) {
  for (var i = 0; i < n; i++) {
    g.observe(_clean(g));
  }
}

void main() {
  group('the start', () {
    test('a fresh sender starts at 700 kbps, whatever the ladder', () {
      for (final l in [
        kCameraLadder,
        cameraLadder(_p720),
        cameraLadder(_p1080),
        cameraLadder(_p1080at60),
      ]) {
        final g = _gov(l);
        expect(_kbps(g), 700);
        expect(g.isDegraded, isFalse, reason: 'a slow start is no bad link');
      }
    });

    test('a rebuilt connection starts there again', () {
      final g = _gov();
      _until(g, _roomy, () => _kbps(g) == 2500);
      expect(g.restore(), isTrue);
      expect(_kbps(g), 700);
      expect(g.isDegraded, isFalse);
    });

    test('without a start rate it is the governor of today', () {
      final g = VideoLadderGovernor(ladder: cameraLadder(_p1080));
      expect(g.index, 0);
      g
        ..observe(_severe)
        ..restore();
      expect(g.index, 0);
      // And no trial climb: clean samples without headroom never move it.
      g
        ..observe(_severe)
        ..observe(_clean(g));
      final at = g.index;
      _hold(g, 300);
      expect(g.index, at);
    });
  });

  group('the climb', () {
    test('proven headroom climbs at the usual pace, never lighting the flair',
        () {
      final g = _gov();
      var n = 0;
      while (_kbps(g) < 2500) {
        g.observe(_roomy);
        n++;
        expect(g.isDegraded, isFalse);
        expect(n, lessThan(20));
      }
      expect(n, 12);
    });

    test('a climb starts the run for the next one over', () {
      final g = _gov();
      _until(g, _roomy, () => _kbps(g) == 1500);
      expect(_untilMove(g), 6);
    });

    test('a climb with headroom is proven at once', () {
      final g = _gov();
      _until(g, _roomy, () => g.index == 0);
      g.observe(_bad);
      expect(g.observe(_bad), isTrue);
      expect(_kbps(g), 1500);
      expect(g.isDegraded, isTrue, reason: 'this link did carry more');
    });

    test('an estimate that never rises above what we send still reaches the '
        'top on clean samples', () {
      final g = _gov();
      expect(_untilMove(g), 6);
      expect(_kbps(g), 1500);
      expect(_untilMove(g), 6);
      expect(_kbps(g), 2500);
      expect(_untilMove(g, limit: 100), -1, reason: 'nothing above the top');
      expect(g.isDegraded, isFalse);
    });

    test('so does a platform that reports no estimate', () {
      final g = _gov();
      for (var i = 0; i < 12; i++) {
        g.observe(const VideoSendSample(fractionLost: 0));
      }
      expect(_kbps(g), 2500);
    });

    test('one bad sample ends an unproven step, and it was never a promise',
        () {
      final g = _gov();
      _untilMove(g);
      expect(g.observe(_bad), isTrue);
      expect(_kbps(g), 700);
      expect(g.isDegraded, isFalse,
          reason: 'the link carries all it ever proved it could');
    });

    test('without an estimate too: loss alone is no proof', () {
      final g = _gov();
      for (var i = 0; i < 6; i++) {
        g.observe(const VideoSendSample(fractionLost: 0));
      }
      expect(_kbps(g), 1500);
      expect(g.observe(_bad), isTrue);
      expect(_kbps(g), 700);
    });

    test('severe loss on an unproven step falls below where it came from', () {
      final g = _gov();
      _untilMove(g);
      expect(g.observe(_severe), isTrue);
      expect(_kbps(g), 380);
      expect(g.isDegraded, isTrue);
      expect(g.observe(_bad), isFalse, reason: 'that step is over');
      expect(_kbps(g), 380);
    });

    test('a step held clean is proven: a blip no longer ends it', () {
      final g = _gov(cameraLadder(_p720));
      _untilMove(g);
      _hold(g, 5);
      expect(g.observe(_bad), isFalse);
      expect(_kbps(g), 1500);
      expect(g.observe(_bad), isTrue);
      expect(_kbps(g), 700);
      expect(g.isDegraded, isTrue, reason: 'this link did carry more');
    });

    test('four clean samples are not five', () {
      final g = _gov(cameraLadder(_p720));
      _untilMove(g);
      _hold(g, 4);
      expect(g.observe(_bad), isTrue);
    });

    test('grey samples do not count towards the proof', () {
      final g = _gov(cameraLadder(_p720));
      _untilMove(g);
      for (var i = 0; i < 8; i++) {
        g.observe(_grey);
      }
      expect(_kbps(g), 1500);
      expect(g.observe(_bad), isTrue);
      expect(_kbps(g), 700);
    });

    test('grey samples start the wait over', () {
      final g = _gov();
      _hold(g, 5);
      g.observe(_grey);
      expect(_untilMove(g), 6);
    });

    test('the estimate gets a moment to follow the step', () {
      VideoSendSample old() =>
          const VideoSendSample(fractionLost: 0, availableOutgoingBps: 850000);
      final g = _gov(cameraLadder(_p720));
      _untilMove(g);
      expect(g.observe(old()), isFalse);
      expect(g.observe(old()), isFalse);
      expect(_kbps(g), 1500);
      expect(g.observe(old()), isTrue,
          reason: 'by now the estimate says the link did not follow');
      expect(_kbps(g), 700);
    });

    test('each failed step waits twice as long for the next, up to a cap', () {
      final g = _gov(cameraLadder(_p720));
      final waits = <int>[];
      for (var i = 0; i < 7; i++) {
        waits.add(_untilMove(g));
        g.observe(_bad);
      }
      expect(waits, [6, 12, 24, 48, 96, 96, 96]);
    });

    test('a proven step that falls also makes the next one wait', () {
      final g = _gov(cameraLadder(_p720));
      _untilMove(g);
      _hold(g, 20);
      g
        ..observe(_bad)
        ..observe(_bad);
      expect(_kbps(g), 700);
      expect(_untilMove(g), 12);
    });

    test('a new connection forgets the waits', () {
      final g = _gov(cameraLadder(_p720));
      _untilMove(g);
      g
        ..observe(_bad)
        ..restore();
      expect(_untilMove(g), 6);
    });

    test('a new connection forgets an open step', () {
      final g = _gov();
      _untilMove(g);
      g
        ..restore()
        ..observe(_bad);
      expect(g.observe(_bad), isTrue, reason: 'two bad samples, as always');
      expect(_kbps(g), 380);
    });

    test('two lone bad samples with a clean run between cost nothing', () {
      final g = _gov();
      _until(g, _roomy, () => _kbps(g) == 1500);
      g.observe(_bad);
      _hold(g, 5);
      expect(g.observe(_bad), isTrue, reason: 'five clean are not a run');

      final h = _gov();
      _until(h, _roomy, () => _kbps(h) == 1500);
      // The failed steps make the wait longer than the clean run below.
      for (var i = 0; i < 2; i++) {
        _untilMove(h);
        h.observe(_bad);
      }
      expect(_kbps(h), 1500);
      h.observe(_bad);
      _hold(h, 6);
      expect(h.observe(_bad), isFalse);
      expect(_kbps(h), 1500);
    });

    test('below the start it is still headroom or nothing', () {
      final g = _gov();
      g
        ..observe(_bad)
        ..observe(_bad);
      expect(_kbps(g), 380);
      expect(g.isDegraded, isTrue);
      expect(_untilMove(g), -1,
          reason: 'the rungs of today climb by the rule of today');
      for (var i = 0; i < 6; i++) {
        g.observe(_roomy);
      }
      expect(_kbps(g), 700);
      expect(g.isDegraded, isFalse, reason: 'back to all it ever proved');
    });

    test('a room of four never leaves the ladder of today', () {
      final g = _gov(cameraLadder(_p1080, viewers: 4));
      expect(g.index, 0);
      expect(_untilMove(g), -1);
    });
  });

  group('the ladder changes while the camera runs', () {
    VideoLadderGovernor atTop([CameraMode mode = _p1080]) {
      final g = _gov(cameraLadder(mode));
      _until(g, _roomy, () => g.index == 0);
      return g;
    }

    test('people joining cap the top, and that is no bad link', () {
      final g = atTop();
      expect(g.setLadder(cameraLadder(_p1080, viewers: 3)), isTrue);
      expect(_kbps(g), 1500);
      expect(g.index, 0);
      expect(g.isDegraded, isFalse);
      expect(g.setLadder(cameraLadder(_p1080, viewers: 4)), isTrue);
      expect(_kbps(g), 700);
      expect(g.isDegraded, isFalse);
    });

    test('people leaving keep the bitrate and earn the rest', () {
      final g = atTop();
      g.setLadder(cameraLadder(_p1080, viewers: 4));
      g.setLadder(cameraLadder(_p1080));
      expect(_kbps(g), 700);
      expect(g.isDegraded, isFalse,
          reason: 'the cap was the room, not the link');
      expect(_untilMove(g), 6);
      expect(_kbps(g), 1500);
    });

    test('the place is the bitrate, not the index', () {
      final g = _gov(cameraLadder(_p1080));
      expect(g.index, 2);
      expect(g.setLadder(cameraLadder(_p720)), isTrue,
          reason: 'the same rate, scaled from other lines');
      expect(_kbps(g), 700);
      expect(g.index, 1);
    });

    test('between two rungs it takes the lower', () {
      final g = atTop(const CameraMode(
          CameraResolution.p720, CameraFrameRate.fps60));
      expect(_kbps(g), 2250);
      g.setLadder(cameraLadder(_p1080));
      expect(_kbps(g), 1500);
      expect(g.isDegraded, isFalse);
    });

    test('a link measured down stays down and stays flagged', () {
      final g = atTop();
      _until(g, _bad, () => _kbps(g) <= 380);
      g.setLadder(cameraLadder(_p1080, viewers: 4));
      expect(_kbps(g), 380);
      expect(g.isDegraded, isTrue);
      g.setLadder(cameraLadder(_p1080));
      expect(_kbps(g), 380);
      expect(g.isDegraded, isTrue);
    });

    test('a paused camera stays paused', () {
      final g = atTop();
      _until(g, _severe, () => g.isPaused);
      expect(g.setLadder(cameraLadder(_p720)), isFalse);
      expect(g.isPaused, isTrue);
      expect(g.isCollapsed, isFalse);
    });

    test('the same ladder again changes nothing, streaks included', () {
      final g = _gov();
      _hold(g, 5);
      expect(g.setLadder(cameraLadder(_p1080)), isFalse);
      expect(_untilMove(g), 1);
    });

    test('a new ladder starts the clean run over', () {
      final g = _gov();
      _hold(g, 5);
      g.setLadder(cameraLadder(_p720));
      expect(_untilMove(g), 6);
    });

    test('bad samples about a bigger picture do not count against a smaller',
        () {
      final g = atTop();
      g.observe(_bad);
      g.setLadder(cameraLadder(_p1080, viewers: 3));
      expect(g.observe(_bad), isFalse);
      expect(g.observe(_bad), isTrue);
    });

    test('at the same rate they do', () {
      final g = _gov();
      g.observe(_bad);
      g.setLadder(cameraLadder(_p720));
      expect(g.observe(_bad), isTrue);
      expect(_kbps(g), 380);
    });

    test('an unproven step ends when the room takes it back', () {
      final g = _gov();
      _untilMove(g);
      expect(_kbps(g), 1500);
      g.setLadder(cameraLadder(_p1080, viewers: 4));
      expect(_kbps(g), 700);
      expect(g.observe(_bad), isFalse, reason: 'one blip is a blip again');
      expect(g.index, 0);
      expect(g.observe(_bad), isTrue);
      expect(_kbps(g), 380);
    });

    test('an unproven step the new ladder still holds stays unproven', () {
      final g = _gov();
      _untilMove(g);
      g.setLadder(cameraLadder(_p720));
      expect(_kbps(g), 1500);
      expect(g.observe(_bad), isTrue);
      expect(_kbps(g), 700);
    });
  });

  group('a collapse', () {
    test('stays a collapse through a ladder change, and comes back to the '
        'same bitrate', () {
      final g = _gov();
      _until(g, _roomy, () => g.index == 0);
      g.collapse();
      expect(g.setLadder(cameraLadder(_p1080, viewers: 3)), isFalse,
          reason: 'still paused, nothing to apply');
      expect(g.isPaused, isTrue);
      expect(g.isCollapsed, isTrue);
      expect(g.releaseCollapse(), isTrue);
      expect(_kbps(g), 1500);
      expect(g.isDegraded, isFalse);
    });

    test('a ladder that shrank and grew meanwhile gives back no more than '
        'the smallest', () {
      final g = _gov();
      _until(g, _roomy, () => g.index == 0);
      g
        ..collapse()
        ..setLadder(cameraLadder(_p1080, viewers: 4))
        ..setLadder(cameraLadder(_p1080))
        ..releaseCollapse();
      expect(_kbps(g), 700);
      expect(g.isDegraded, isFalse);
    });

    test('during an unproven step comes back to the rung it came from', () {
      final g = _gov();
      _untilMove(g);
      expect(_kbps(g), 1500);
      g
        ..collapse()
        ..releaseCollapse();
      expect(_kbps(g), 700);
      expect(g.observe(_bad), isFalse, reason: 'no step is open any more');
      expect(g.observe(_bad), isTrue);
      expect(_kbps(g), 380);
    });

    test('the clean run before it is forgotten', () {
      final g = _gov();
      _hold(g, 5);
      g
        ..collapse()
        ..releaseCollapse();
      expect(_untilMove(g), 6);
    });
  });
}
