import 'package:hollow/src/core/mute_deafen.dart';

/// Whose hand changes the room this device sits in (#109).
enum SeatHand {
  /// The person's own click, "Go back" included.
  own,

  /// Someone allowed to moderate, by a move the node judged.
  other,

  /// The app itself, for a person who is away.
  afk,
}

/// The mic and the deafen a person arrives with after a change of room: never more open
/// than [now], what they had in the room they leave.
///
/// Moved by someone else out of a silent room ([fromSilent]) or while [away], they arrive
/// muted: nobody is there to notice a microphone that opens in an empty home. Their own
/// click brings back what they had.
MuteDeafen micAfterSwitch(
  MuteDeafen now, {
  required SeatHand hand,
  required bool fromSilent,
  required bool away,
}) =>
    hand == SeatHand.other && (fromSilent || away) ? keptMuted(now) : now;

/// [now] with the mic shut until the person opens it, a deafen's end included.
MuteDeafen keptMuted(MuteDeafen now) => MuteDeafen(
    muted: true, deafened: now.deafened, mutedBeforeDeafen: now.deafened);

/// The mic on its way from one room to the next.
class CarriedMic {
  const CarriedMic(this.mic, {required this.hand, required this.fromSilent});

  final MuteDeafen mic;
  final SeatHand hand;
  final bool fromSilent;

  /// The same mic after [next] took the change over.
  CarriedMic by(SeatHand next) =>
      CarriedMic(mic, hand: next, fromSilent: fromSilent);

  /// The same change with [next] for its mic: the person pressed Mute or Deafen on the way.
  CarriedMic holding(MuteDeafen next) =>
      CarriedMic(next, hand: hand, fromSilent: fromSilent);
}

/// The mic a seat starts with. [silent] says whether the room is the AFK room, null when
/// that could not be read: it then counts as an ordinary room, and a person who comes out
/// of a silent one stays muted. So does one the app itself moved, unless they landed where
/// no mic is open.
MuteDeafen micOnLanding(CarriedMic? carried, {required bool? silent}) {
  if (carried == null) return const MuteDeafen();
  if (silent == true) return carried.mic;
  final shut = carried.hand == SeatHand.afk ||
      (silent == null && carried.fromSilent);
  return shut ? keptMuted(carried.mic) : carried.mic;
}
