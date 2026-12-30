/// Whether the person at this computer is away (#109): not heard, no camera, no share, not
/// watching one, and no input on the whole computer, all for the same length of time.
class AfkClock {
  AfkClock({required DateTime seatedAt}) : _lastActive = seatedAt;

  DateTime _lastActive;

  /// The person did something here: spoke, or showed or watched a picture.
  void active(DateTime now) => _lastActive = now;

  /// How long they have been away. [systemIdle] is the time since the last input anywhere
  /// on the computer; null = this system cannot say, and then nobody is ever away, since a
  /// quiet listener would be taken out of the talk.
  Duration awayFor(DateTime now, Duration? systemIdle) {
    if (systemIdle == null || systemIdle.isNegative) return Duration.zero;
    final quiet = now.difference(_lastActive);
    if (quiet.isNegative) return Duration.zero;
    return quiet < systemIdle ? quiet : systemIdle;
  }
}
