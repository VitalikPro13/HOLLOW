import 'dart:async';

import 'package:fake_async/fake_async.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/camera_blur.dart';
import 'package:hollow/src/core/services/camera_open.dart';
import 'package:hollow/src/core/services/camera_quality.dart';

import 'helpers/fake_blur.dart';
import 'helpers/vc_pair.dart';

/// The watch over a camera that blurs: a filter that lets nothing through ends
/// the camera, a camera that rests for its own reasons does not, and nothing
/// but the person's press ever turns blur off.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  late CameraBlur blur;
  late List<CameraBlurProblem> problems;
  late List<CameraBlurLive?> lives;
  late List<CameraBlurReading> readings;
  late int deaths;
  late bool helps;
  MediaStream? stream;

  setUp(() {
    mockNativeMic();
    problems = [];
    lives = [];
    readings = [];
    deaths = 0;
    helps = false;
    stream = null;
    CameraBlur.debugOffScreen = false;
    blur = CameraBlur(
      onLive: lives.add,
      onProblem: problems.add,
      onDead: (id) {
        deaths++;
        // As an owner tells it, once the camera is his to close.
        final failure = blur.failureOf(id);
        if (problems.isEmpty) problems.add(failure!);
      },
      onReading: (r) {
        readings.add(r);
        return helps;
      },
    );
  });
  tearDown(() {
    CameraBlur.debugNow = null;
    CameraBlur.debugOffScreen = null;
  });

  /// Runs [body] with a running camera opened with blur [on], in fake time.
  void run(void Function(FakeAsync async, FakeBlurCamera camera) body,
      {bool on = true}) {
    fakeAsync((async) {
      CameraBlur.debugNow = () => async.elapsed;
      unawaited(blur.choose(on));
      openCameraCapture(
        blur: blur,
        modes: const [CameraMode(CameraResolution.p720)],
        current: () => true,
      ).then((o) => stream = o.camera!.stream);
      async.elapse(const Duration(milliseconds: 10));
      blur.running = true;
      body(async, fakeBlur.only);
      blur.released(stream!);
      async.elapse(const Duration(seconds: 10));
      expect(async.periodicTimerCount, 0, reason: 'a watch without a camera');
    });
  }

  /// A second of pictures.
  void film(FakeAsync async, FakeBlurCamera c, int seconds,
      {int sent = 0, int held = 0, int? since}) {
    for (var i = 0; i < seconds; i++) {
      c
        ..sent += sent
        ..held += held
        ..msSinceSent = sent > 0
            ? 20
            : since ?? (c.sent == 0 ? -1 : c.msSinceSent + 960);
      async.elapse(const Duration(seconds: 1));
    }
  }

  const s1 = Duration(seconds: 1);

  test('a camera that sends goes on', () {
    run((async, c) {
      film(async, c, 30, sent: 30);
      expect(deaths, 0);
      expect(problems, isEmpty);
      expect(fakeBlur.readings, 30);
      expect(lives.last, const CameraBlurLive(on: true));
      expect(fakeBlur.switches, isEmpty);
    });
  });

  test('a filter that keeps every picture back ends the camera', () {
    run((async, c) {
      film(async, c, 5, sent: 30);
      film(async, c, 1, held: 30);
      expect(deaths, 0, reason: 'one second is a hiccup');
      expect(stream!.getVideoTracks().single.enabled, isTrue);
      film(async, c, 1, held: 30);
      expect(deaths, 1);
      expect(problems, [CameraBlurProblem.stopped]);
      expect(fakeBlur.clear, isEmpty);
      expect(stream!.getVideoTracks().single.enabled, isFalse,
          reason: 'black at once, before its owner gets to it');
    });
  });

  test('a filter dead from the first picture on ends the camera', () {
    run((async, c) {
      film(async, c, 2, held: 30);
      expect(deaths, 1);
    });
  });

  test('said again until the camera is off, told once', () {
    run((async, c) {
      film(async, c, 6, held: 30);
      expect(deaths, greaterThan(2));
      expect(problems, [CameraBlurProblem.stopped]);
    });
  });

  test('said again too when the filter comes back meanwhile', () {
    run((async, c) {
      film(async, c, 2, held: 30);
      expect(deaths, 1);
      film(async, c, 3, sent: 30);
      expect(deaths, 4, reason: 'its pictures are black by now');
    });
  });

  test('a hanging filter is found by asking it', () {
    run((async, c) {
      film(async, c, 5, sent: 30);
      fakeBlur.hung = true;
      // Asked at the second reading, refused a second later.
      film(async, c, 3);
      async.elapse(const Duration(milliseconds: 10));
      expect(fakeBlur.switches, ['on cam-0']);
      expect(deaths, 1);
      expect(fakeBlur.clear, isEmpty);
    });
  });

  test('a camera that gives nothing gets longer, then is off too', () {
    run((async, c) {
      film(async, c, 5, sent: 30);
      film(async, c, 5);
      expect(deaths, 0, reason: 'its filter still answers');
      film(async, c, 1);
      expect(deaths, 1);
      expect(problems, [CameraBlurProblem.quiet],
          reason: 'a webcam pulled out is no blur that failed');
    });
  });

  test('a camera slow to give its first picture is no failure', () {
    run((async, c) {
      film(async, c, 4);
      film(async, c, 5, sent: 30);
      expect(deaths, 0);
    });
  });

  test('five pictures a second in a dark room are no failure', () {
    run((async, c) {
      for (var i = 0; i < 20; i++) {
        c
          ..sent += 5
          ..msSinceSent = 190;
        async.elapse(s1);
      }
      expect(deaths, 0);
    });
  });

  test('off the screen a phone\'s camera rests, and gets its time back', () {
    run((async, c) {
      film(async, c, 5, sent: 30);
      CameraBlur.debugOffScreen = true;
      film(async, c, 60);
      expect(deaths, 0);
      CameraBlur.debugOffScreen = false;
      film(async, c, 4);
      expect(deaths, 0, reason: 'the camera starts again first');
      film(async, c, 3, sent: 30);
      expect(deaths, 0);
    });
  });

  test('a computer that slept is no failure', () {
    run((async, c) {
      film(async, c, 3, sent: 30);
      // The clocks went on while no reading was made.
      CameraBlur.debugNow = () => async.elapsed + const Duration(hours: 1);
      c
        ..msSinceSent = 3600000
        ..held += 2;
      async.elapse(s1);
      expect(deaths, 0);
      film(async, c, 5, sent: 30);
      expect(deaths, 0);
    });
  });

  test('a dead filter is one off the screen too', () {
    run((async, c) {
      film(async, c, 3, sent: 30);
      CameraBlur.debugOffScreen = true;
      film(async, c, 3, held: 30);
      expect(deaths, greaterThan(0));
    });
  });

  test('one picture held back and then silence is a quiet camera', () {
    run((async, c) {
      film(async, c, 5, sent: 30);
      c.held++;
      film(async, c, 4);
      expect(deaths, 0, reason: 'a quiet camera gets five seconds');
      film(async, c, 3);
      expect(deaths, greaterThan(0));
    });
  });

  test('one held back after a silence is no dead filter', () {
    run((async, c) {
      film(async, c, 5, sent: 30);
      film(async, c, 2);
      film(async, c, 1, held: 1);
      expect(deaths, 0);
      film(async, c, 3, sent: 30);
      expect(deaths, 0);
    });
  });

  test('one held back as the phone leaves the screen is no dead filter', () {
    run((async, c) {
      film(async, c, 5, sent: 30);
      c.held++;
      CameraBlur.debugOffScreen = true;
      film(async, c, 8);
      expect(deaths, 0);
    });
  });

  test('now and then one held back is no dead filter', () {
    run((async, c) {
      film(async, c, 3, sent: 30);
      for (var i = 0; i < 5; i++) {
        film(async, c, 1, sent: 30, held: 1);
      }
      film(async, c, 3);
      expect(deaths, 0);
    });
  });

  test('a slow flip is no failure, however many pictures it holds back', () {
    run((async, c) {
      film(async, c, 3, sent: 30);
      final gate = Completer<void>();
      unawaited(blur.flipping(() => gate.future));
      film(async, c, 8, held: 30);
      gate.complete();
      async.flushMicrotasks();
      film(async, c, 1);
      film(async, c, 5, sent: 30);
      expect(deaths, 0);
      film(async, c, 3, held: 30);
      expect(deaths, greaterThan(0), reason: 'the watch is back');
    });
  });

  test('a new lens that starts slowly gets its time from the flip on', () {
    run((async, c) {
      film(async, c, 3, sent: 30);
      final gate = Completer<void>();
      unawaited(blur.flipping(() => gate.future));
      final before = fakeBlur.readings;
      film(async, c, 3, held: 30);
      expect(fakeBlur.readings, before, reason: 'a flip is not asked about');
      gate.complete();
      async.flushMicrotasks();
      film(async, c, 2, held: 30);
      film(async, c, 3, sent: 30);
      expect(deaths, 0);
    });
  });

  test('a flip that fails gives the watch back as well', () {
    run((async, c) {
      Object? error;
      blur
          .flipping<void>(() async => throw StateError('no lens'))
          .catchError((Object e) => error = e);
      async.flushMicrotasks();
      expect(error, isStateError);
      film(async, c, 3, held: 30);
      expect(deaths, greaterThan(0));
    });
  });

  test('native saying blur is off ends the camera', () {
    run((async, c) {
      film(async, c, 2, sent: 30);
      c.on = false;
      film(async, c, 1, sent: 30);
      expect(deaths, 1);
      expect(problems, [CameraBlurProblem.stopped]);
    });
  });

  for (final (name, answer) in <(String, FutureOr<Object?> Function(String))>[
    ('nothing', (_) => null),
    ('no "on"', (_) => {'level': 1}),
    ('an error', (_) => throw StateError('x')),
    ('nothing ever', (_) => Completer<Object?>().future),
  ]) {
    test('readings that answer $name end the camera', () {
      run((async, c) {
        fakeBlur.readingAnswer = answer;
        film(async, c, 9, sent: 30);
        expect(deaths, greaterThan(0));
        expect(problems, [CameraBlurProblem.stopped]);
      });
    });
  }

  test('one lost reading is nothing', () {
    run((async, c) {
      fakeBlur.readingAnswer = (_) => null;
      film(async, c, 1, sent: 30);
      fakeBlur.readingAnswer = null;
      film(async, c, 1, sent: 30);
      fakeBlur.readingAnswer = (_) => null;
      film(async, c, 1, sent: 30);
      fakeBlur.readingAnswer = null;
      film(async, c, 2, sent: 30);
      expect(deaths, 0);
    });
  });

  test('with blur off nothing is watched', () {
    run((async, c) {
      film(async, c, 20);
      expect(fakeBlur.readings, 0);
      expect(deaths, 0);
      expect(lives.last, const CameraBlurLive(on: false));
    }, on: false);
  });

  group('the switch', () {
    test('says on only once native did', () {
      run((async, c) {
        final gate = Completer<void>();
        fakeBlur.beforeSwitch = (_) => gate.future;
        unawaited(blur.choose(true));
        async.elapse(s1);
        expect(lives.last, const CameraBlurLive(on: false, working: true));
        gate.complete();
        async.flushMicrotasks();
        expect(lives.last, const CameraBlurLive(on: true));
        expect(c.on, isTrue);
      }, on: false);
    });

    for (final (name, set) in <(String, void Function())>[
      ('refused', () => fakeBlur.dead = true),
      ('answered with off', () => fakeBlur.switchAnswer = (_) => {'on': false}),
      ('answered with nothing', () => fakeBlur.switchAnswer = (_) => null),
      ('never answered', () => fakeBlur.mute = true),
      ('refused for a picture that hangs', () => fakeBlur.hung = true),
    ]) {
      test('on, $name: the camera ends, and never shows as on', () {
        run((async, c) {
          set();
          unawaited(blur.choose(true));
          async.elapse(const Duration(seconds: 4));
          expect(deaths, 1);
          expect(problems, [CameraBlurProblem.stopped]);
          expect(lives.whereType<CameraBlurLive>().any((l) => l.on), isFalse);
          expect(blur.wanted, isTrue);
        }, on: false);
      });
    }

    test('off works on a dead filter, in the failed state too', () {
      run((async, c) {
        fakeBlur.dead = true;
        film(async, c, 3, held: 30);
        final before = deaths;
        expect(before, greaterThan(0));
        unawaited(blur.choose(false));
        async.flushMicrotasks();
        expect(c.on, isFalse);
        expect(lives.last, const CameraBlurLive(on: false));
        film(async, c, 5, sent: 30);
        expect(deaths, before);
      });
    });

    for (final (name, set) in <(String, void Function())>[
      ('refused', () => fakeBlur.hung = true),
      ('never answered', () => fakeBlur.mute = true),
    ]) {
      test('off, $name: the watch goes on and ends the camera', () {
        run((async, c) {
          film(async, c, 3, sent: 30);
          set();
          unawaited(blur.choose(false));
          film(async, c, 6);
          expect(deaths, greaterThan(0));
          expect(problems, [CameraBlurProblem.stopped]);
          expect(blur.wanted, isFalse);
          expect(c.on, isTrue, reason: 'nothing clear was sent');
        });
      });
    }

    test('off, refused, and the picture comes through after all: off then',
        () {
      run((async, c) {
        film(async, c, 3, sent: 30);
        fakeBlur.hung = true;
        unawaited(blur.choose(false));
        async.elapse(const Duration(milliseconds: 1010));
        expect(c.on, isTrue);
        expect(lives.last!.wanted, isFalse, reason: 'the next press is "on"');
        fakeBlur.hung = false;
        film(async, c, 2, sent: 30);
        expect(c.on, isFalse, reason: 'their press still counts');
        expect(lives.last, const CameraBlurLive(on: false));
        expect(deaths, 0);
        final before = fakeBlur.readings;
        film(async, c, 5, sent: 30);
        expect(fakeBlur.readings, before, reason: 'nothing left to watch');
      });
    });

    test('a camera that went quiet keeps its reason, whatever is pressed then',
        () {
      run((async, c) {
        film(async, c, 3, sent: 30);
        film(async, c, 6);
        expect(blur.failureOf('cam-0'), CameraBlurProblem.quiet);
        fakeBlur.hung = true;
        unawaited(blur.choose(false));
        async.elapse(const Duration(milliseconds: 1010));
        unawaited(blur.choose(true));
        async.elapse(const Duration(milliseconds: 1010));
        expect(blur.failureOf('cam-0'), CameraBlurProblem.quiet);
      });
    });

    test('off, asked for while a picture hangs, then on again', () {
      run((async, c) {
        film(async, c, 3, sent: 30);
        fakeBlur.hung = true;
        unawaited(blur.choose(false));
        async.elapse(const Duration(milliseconds: 1010));
        unawaited(blur.choose(true));
        film(async, c, 3);
        expect(deaths, greaterThan(0));
        expect(fakeBlur.clear, isEmpty);
      });
    });

    test('the last of quick presses wins, whatever comes back when', () {
      run((async, c) {
        final gates = [Completer<void>(), Completer<void>(), Completer<void>()];
        var n = 0;
        fakeBlur.beforeSwitch = (_) => gates[n++].future;
        unawaited(blur.choose(false));
        unawaited(blur.choose(true));
        unawaited(blur.choose(false));
        gates[2].complete();
        async.flushMicrotasks();
        gates[0].complete();
        gates[1].completeError(StateError('late'));
        async.flushMicrotasks();
        expect(lives.last, const CameraBlurLive(on: false));
        expect(deaths, 0);
      });
    });

    test('off, then on before off was answered: working, never on', () {
      run((async, c) {
        final off = Completer<void>(), on = Completer<void>();
        fakeBlur.beforeSwitch = (w) => w ? on.future : off.future;
        unawaited(blur.choose(false));
        async.elapse(const Duration(milliseconds: 100));
        unawaited(blur.choose(true));
        off.complete();
        async.elapse(s1);
        expect(c.on, isFalse, reason: 'native did the first one');
        expect(lives.last!.working, isTrue,
            reason: 'clear pictures leave while it is still turning on');
        expect(lives.last!.wanted, isTrue, reason: 'the next press is "off"');
        on.complete();
        async.flushMicrotasks();
        expect(c.on, isTrue);
        expect((lives.last!.on, lives.last!.working), (true, false));
      });
    });

    test('a camera closed or resumed has no failure left', () {
      run((async, c) {
        fakeBlur.dead = true;
        unawaited(blur.choose(true));
        async.flushMicrotasks();
        expect(blur.failureOf('cam-0'), CameraBlurProblem.stopped);
        expect(blur.failureOf('cam-1'), isNull);
        blur.running = false;
        fakeBlur.dead = false;
        bool? goesOn;
        blur.confirm().then((v) => goesOn = v);
        async.flushMicrotasks();
        expect(goesOn, isTrue);
        expect(blur.failureOf('cam-0'), isNull);
        blur.released(stream!);
        expect(blur.failureOf('cam-0'), isNull);
      }, on: false);
    });

    test('a choice only loaded turns blur on, never off, never against a press',
        () {
      run((async, c) {
        unawaited(blur.loaded(true));
        async.flushMicrotasks();
        expect(c.on, isTrue);
        unawaited(blur.loaded(false));
        unawaited(blur.refresh(() async => false, starting: false));
        async.flushMicrotasks();
        expect((c.on, blur.wanted), (true, true));
        unawaited(blur.waive());
        async.flushMicrotasks();
        unawaited(blur.loaded(true));
        unawaited(blur.refresh(() async => true, starting: true));
        async.flushMicrotasks();
        expect((c.on, blur.wanted), (false, false));
        blur.ended();
        unawaited(blur.refresh(() async => true, starting: true));
        async.flushMicrotasks();
        expect(blur.wanted, isTrue);
      }, on: false);
    });

    test('a camera closed under the question is no failure', () {
      run((async, c) {
        final gate = Completer<void>();
        fakeBlur.beforeSwitch = (_) => gate.future;
        unawaited(blur.choose(true));
        async.flushMicrotasks();
        fakeBlur.closed('cam-0');
        blur.released(stream!);
        gate.complete();
        async.elapse(s1);
        expect(deaths, 0);
        expect(lives.last, isNull);
      }, on: false);
    });

    test('a camera closed under the question, and another runs on', () {
      run((async, c) {
        MediaStream? other;
        openCameraCapture(
          blur: blur,
          modes: const [CameraMode(CameraResolution.p720)],
          current: () => true,
        ).then((o) => other = o.camera!.stream);
        async.elapse(const Duration(milliseconds: 10));
        final gate = Completer<void>();
        fakeBlur.beforeSwitch = (_) => gate.future;
        unawaited(blur.choose(true));
        async.flushMicrotasks();
        fakeBlur.closed('cam-0');
        blur.released(stream!);
        gate.complete();
        async.elapse(const Duration(milliseconds: 500));
        expect(deaths, 0, reason: 'nobody has the closed one any more');
        expect(lives.last, const CameraBlurLive(on: true));
        blur.released(other!);
      }, on: false);
    });

    test('a paused camera takes the press, and a refusal at its return', () {
      run((async, c) {
        blur.running = false;
        expect(lives.last, isNull);
        fakeBlur.dead = true;
        unawaited(blur.choose(true));
        async.elapse(s1);
        expect(deaths, 0);
        bool? goesOn;
        blur.confirm().then((v) => goesOn = v);
        async.elapse(s1);
        expect(goesOn, isFalse);
        expect(problems, [CameraBlurProblem.notStarted]);
        unawaited(blur.choose(false));
        blur.confirm().then((v) => goesOn = v);
        async.elapse(s1);
        expect(goesOn, isTrue, reason: 'their own press');
      }, on: false);
    });
  });

  group('everything blurred', () {
    test('shows on the tile and is told once', () {
      run((async, c) {
        c
          ..trouble = 1
          ..level = 3;
        film(async, c, 3, sent: 30);
        expect(problems, [CameraBlurProblem.tooSlow]);
        expect(lives.last,
            const CameraBlurLive(on: true, trouble: CameraBlurTrouble.tooSlow));
        c.trouble = 0;
        film(async, c, 1, sent: 30);
        expect(lives.last, const CameraBlurLive(on: true));
        c.trouble = 2;
        film(async, c, 1, sent: 30);
        expect(lives.last!.trouble, CameraBlurTrouble.noPerson);
        expect(problems, hasLength(1));
        expect(deaths, 0);
      });
    });

    test('is not told while something is still done about it', () {
      run((async, c) {
        c.trouble = 1;
        helps = true;
        film(async, c, 2, sent: 30);
        expect(problems, isEmpty);
        expect(lives.last, const CameraBlurLive(on: true));
        helps = false;
        film(async, c, 1, sent: 30);
        expect(problems, [CameraBlurProblem.tooSlow]);
      });
    });

    test('nobody found has its own words', () {
      run((async, c) {
        c.trouble = 2;
        film(async, c, 1, sent: 30);
        expect(problems, [CameraBlurProblem.noPerson]);
      });
    });
  });

  test('a reading is taken as it stands, half of it missing too', () {
    expect(CameraBlurReading.of('x'), isNull);
    expect(CameraBlurReading.of({'on': 1}), isNull);
    final r = CameraBlurReading.of({
      'on': true,
      'level': 2,
      'trouble': 7,
      'wants30': 1,
      'msAverage': 12.5,
    })!;
    expect((r.level, r.trouble, r.wants30, r.msAverage, r.msSinceSent),
        (2, CameraBlurTrouble.tooSlow, true, 12.5, -1));
  });
}
