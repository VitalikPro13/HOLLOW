import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/afk_clock.dart';
import 'package:hollow/src/core/mute_deafen.dart';
import 'package:hollow/src/core/services/system_idle.dart';
import 'package:hollow/src/core/voice_seat.dart';

void main() {
  final t = DateTime(2026, 12, 25, 12);
  const hour = Duration(hours: 1);
  DateTime at(int minutes) => t.add(Duration(minutes: minutes));

  group('away', () {
    test('is the shorter of the quiet time and the time without input', () {
      final clock = AfkClock(seatedAt: t);
      expect(clock.awayFor(at(20), hour), const Duration(minutes: 20));
      expect(clock.awayFor(at(20), const Duration(minutes: 3)),
          const Duration(minutes: 3),
          reason: 'they are at the computer, only quiet');
      clock.active(at(18));
      expect(clock.awayFor(at(20), hour), const Duration(minutes: 2),
          reason: 'they spoke two minutes ago');
    });

    test('starts at the seat, not at the last touch before it', () {
      expect(AfkClock(seatedAt: t).awayFor(at(1), hour),
          const Duration(minutes: 1));
    });

    test('is never true where the system cannot tell', () {
      final clock = AfkClock(seatedAt: t);
      expect(clock.awayFor(at(600), null), Duration.zero);
      expect(clock.awayFor(at(600), const Duration(seconds: -1)), Duration.zero);
    });

    test('a clock set back counts nothing', () {
      expect(AfkClock(seatedAt: t).awayFor(at(-5), hour), Duration.zero);
    });
  });

  group('the mic after a change of room', () {
    const states = [
      MuteDeafen(),
      MuteDeafen(muted: true),
      MuteDeafen(muted: true, deafened: true),
      MuteDeafen(muted: true, deafened: true, mutedBeforeDeafen: true),
    ];

    test('is never more open than before, whoever moved them', () {
      for (final now in states) {
        for (final hand in SeatHand.values) {
          for (final silent in [false, true]) {
            for (final away in [false, true]) {
              final next = micAfterSwitch(now,
                  hand: hand, fromSilent: silent, away: away);
              final why = '$now $hand silent=$silent away=$away';
              expect(next.muted || !now.muted, isTrue, reason: why);
              expect(next.deafened, now.deafened, reason: why);
              // Ending the deafen must not open a mic either.
              expect(next.tapDeafen().muted || !now.tapDeafen().muted, isTrue,
                  reason: why);
            }
          }
        }
      }
    });

    test('is shut when someone else moves them out of a silent room or away',
        () {
      for (final now in states) {
        for (final (silent, away) in [(true, false), (false, true)]) {
          final next = micAfterSwitch(now,
              hand: SeatHand.other, fromSilent: silent, away: away);
          expect(next.muted, isTrue);
          if (now.deafened) expect(next.tapDeafen().muted, isTrue);
        }
      }
      expect(
          micAfterSwitch(const MuteDeafen(),
              hand: SeatHand.other, fromSilent: false, away: false),
          const MuteDeafen(),
          reason: 'someone present keeps talking');
    });

    test('their own click brings back what they had', () {
      for (final now in states) {
        expect(
            micAfterSwitch(now,
                hand: SeatHand.own, fromSilent: true, away: true),
            now);
      }
    });
  });

  group('the system idle time', () {
    test('has no source under Wayland, on phones or where a library is missing',
        () {
      expect(linuxIdleAllowed({'XDG_SESSION_TYPE': 'wayland', 'DISPLAY': ':0'}),
          isFalse);
      expect(linuxIdleAllowed({'WAYLAND_DISPLAY': 'wayland-0', 'DISPLAY': ':0'}),
          isFalse);
      expect(linuxIdleAllowed({'XDG_SESSION_TYPE': 'x11'}), isFalse);
      expect(linuxIdleAllowed({'XDG_SESSION_TYPE': 'x11', 'DISPLAY': ':0'}),
          isTrue);
    });

    test('Windows ticks survive the 49 day wrap', () {
      expect(windowsIdle(now: 5000, lastInput: 2000),
          const Duration(milliseconds: 3000));
      expect(windowsIdle(now: 1000, lastInput: 0xFFFFFFFF - 999),
          const Duration(milliseconds: 2000));
    });

    test('macOS answers a real time', () {
      final idle = SystemIdle.forPlatform()?.idleFor();
      expect(idle, isNotNull);
      expect(idle!.isNegative, isFalse);
    }, testOn: 'mac-os');
  });
}
