import 'package:fake_async/fake_async.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/mic_seal.dart';

/// What follows a microphone that could not be sealed always ends, whatever
/// the native side leaves unanswered (HOL-SEC-332).
void main() {
  late int tried, rebuilt, givenUp;
  late MicSealTries tries;
  setUp(() {
    tried = rebuilt = givenUp = 0;
    tries = MicSealTries(
      again: () => tried++,
      rebuild: () => rebuilt++,
      onGiveUp: () => givenUp++,
    );
  });
  const second = Duration(seconds: 1);
  (int, int, int) counts() => (tried, rebuilt, givenUp);

  /// Every fresh sender failed; the fresh connection is under way.
  void untilRebuild() {
    for (var i = 0; i <= MicSealTries.spacing.length; i++) {
      tries.failed();
    }
    expect(counts(), (0, 1, 0), reason: 'control');
  }

  test('a try that never says anything is a failed one', () {
    fakeAsync((time) {
      tries.failed();
      time.elapse(MicSealTries.spacing[0]);
      expect(counts(), (1, 0, 0));
      time.elapse(MicSealTries.tryWait + MicSealTries.spacing[1]);
      expect(counts(), (2, 0, 0));
      time.elapse(MicSealTries.tryWait);
      expect(counts(), (2, 1, 0));
      time.elapse(MicSealTries.rebuildWait);
      expect(counts(), (2, 1, 1));
      // So is the one an unmute asks for.
      tries.restart();
      expect(counts(), (3, 1, 1));
      time.elapse(MicSealTries.tryWait + MicSealTries.spacing[1]);
      expect(counts(), (4, 1, 1));
      tries.stop();
    });
  });

  test('a seal begun late on the fresh connection gets no longer', () {
    fakeAsync((time) {
      untilRebuild();
      time.elapse(MicSealTries.rebuildWait - second);
      tries.sealing();
      expect(givenUp, 0);
      time.elapse(second);
      expect(givenUp, 1);
    });
  });

  test('a seal that never answers after giving up is told too', () {
    fakeAsync((time) {
      untilRebuild();
      time.elapse(MicSealTries.rebuildWait);
      expect(givenUp, 1);
      tries.sealing();
      time.elapse(MicSealTries.tryWait);
      expect(givenUp, 2);
      expect(time.pendingTimers, isEmpty);
    });
  });
}
