import 'dart:async';

/// What follows a microphone that is off one peer's connection because it could
/// not be sealed there (HOL-SEC-332), or because a step on the way to its seal
/// failed: a fresh sender after each of [spacing], then a fresh connection, then
/// [onGiveUp]. Never a loop, and never a wait without an end.
class MicSealTries {
  MicSealTries({
    required this.again,
    required this.rebuild,
    required this.onGiveUp,
  });

  static List<Duration> spacing = const [
    Duration(seconds: 1),
    Duration(seconds: 4),
  ];

  /// How long the fresh connection may take: the rebuild can be refused or
  /// held back, and the person must not talk into silence meanwhile.
  static Duration rebuildWait = const Duration(seconds: 20);

  /// How long one try may go without an outcome: a native step that never
  /// answers is a failed one.
  static Duration tryWait = const Duration(seconds: 20);

  /// Puts the microphone on a fresh sender; the outcome comes back through
  /// [failed] or [stop].
  final void Function() again;
  final void Function() rebuild;
  final void Function() onGiveUp;

  int _failures = 0;
  bool _gaveUp = false;
  Timer? _next;

  /// The peer is shown as one who does not hear us.
  bool marked = false;

  /// The microphone is off for want of a cryptor, and only this puts it back.
  bool get off => _failures > 0;
  bool get gaveUp => _gaveUp;

  void _in(Duration wait, void Function() then) {
    _next?.cancel();
    _next = Timer(wait, () {
      _next = null;
      then();
    });
  }

  void _try() {
    _in(tryWait, failed);
    again();
  }

  /// A seal is under way; one that says nothing for [tryWait] has failed.
  void sealing() {
    if (_next == null) _in(tryWait, failed);
  }

  void failed() {
    pause();
    _failures++;
    if (_failures <= spacing.length) {
      _in(spacing[_failures - 1], _try);
    } else if (_failures == spacing.length + 1) {
      _in(rebuildWait, _giveUp);
      rebuild();
    } else {
      _giveUp();
    }
  }

  void _giveUp() {
    _gaveUp = true;
    onGiveUp();
  }

  /// The connection is going and the next one tries by itself.
  void pause() {
    _next?.cancel();
    _next = null;
  }

  /// Sealed, or nobody is left to hear it.
  void stop() {
    pause();
    _failures = 0;
    _gaveUp = false;
  }

  /// The person wants to be heard: one more round after giving up.
  void restart() {
    if (!_gaveUp) return;
    _gaveUp = false;
    _failures = 1;
    _try();
  }
}
