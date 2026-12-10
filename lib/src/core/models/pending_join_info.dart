/// One parked server join, as the UI sees it.
///
/// Mirrors Rust's `PendingJoinFfi` row. A join lands here when every member
/// was offline at request time: Rust persists it and answers whenever a member
/// returns, which can be days, so nothing about this state spins.
class PendingJoinInfo {
  /// The only thing an invite link carries, and therefore the only identity a
  /// parked join has: there is no name and no icon until a member answers.
  final String serverId;

  /// Unix milliseconds. Doubles as the request nonce on the wire.
  final int requestedAt;

  /// `pending` while we wait, `rejected` once a member turned us down. Kept as
  /// the raw FFI string so the two sides can never drift over an enum name.
  final String state;

  /// The raw rejection reason (`banned`, `server_private:{name}`, ...).
  /// Empty while pending. Render it through [pendingJoinReasonText].
  final String reason;

  const PendingJoinInfo({
    required this.serverId,
    required this.requestedAt,
    this.state = statePending,
    this.reason = '',
  });

  static const String statePending = 'pending';
  static const String stateRejected = 'rejected';

  /// Dart's own state from the Join tap until Rust answers (joined, parked or
  /// refused); never persisted and never from Rust.
  static const String stateJoining = 'joining';

  bool get isRejected => state == stateRejected;

  bool get isJoining => state == stateJoining;

  PendingJoinInfo copyWith({String? state, String? reason, int? requestedAt}) {
    return PendingJoinInfo(
      serverId: serverId,
      requestedAt: requestedAt ?? this.requestedAt,
      state: state ?? this.state,
      reason: reason ?? this.reason,
    );
  }
}

/// The server name and member limit of a `server_full:{name}:{max}` reason. The
/// name may itself hold colons, so the limit is what follows the last one.
({String name, int? max}) serverFullReason(String reason) {
  final rest = reason.substring('server_full:'.length);
  final at = rest.lastIndexOf(':');
  final max = at < 0 ? null : int.tryParse(rest.substring(at + 1));
  return (name: (max == null ? rest : rest.substring(0, at)).trim(), max: max);
}

/// Turns a wire rejection reason into the one sentence the user reads.
///
/// ONE function, shared by the toast, the desktop menu and the mobile sheet.
String pendingJoinReasonText(String reason) {
  if (reason == 'banned') return 'You are banned from this server';

  if (reason.startsWith('server_private:')) {
    final name = reason.substring('server_private:'.length).trim();
    return name.isEmpty ? 'This server is private' : '$name is private';
  }

  if (reason.startsWith('server_full:')) {
    final name = serverFullReason(reason).name;
    return name.isEmpty ? 'This server is full' : '$name is full';
  }

  if (reason.startsWith('twitch_failed:')) return 'Twitch verification failed';

  if (reason == 'invite_outdated') {
    return 'This invite link is from before the update. Ask for a new one.';
  }

  if (reason == 'invite_reset') {
    return 'This invite link was reset. Ask for a new one.';
  }

  // An ask of ours covered by a withdrawal we sent earlier, from this device or
  // another of ours.
  if (reason == 'join_withdrawn') {
    return 'This request was withdrawn. Request again to join.';
  }

  // The server keeps a bounded history per person; past it only staff admit.
  if (reason == 'rejoin_limit') {
    return 'You have left and rejoined this server too many times. A moderator or the owner can still let you in.';
  }

  return reason.trim().isEmpty ? 'The request was declined' : reason;
}
