/// How a server is named on screen: its name, else "Unnamed server" for one we hold
/// without a name yet, or "this server" where the name sits inside a sentence.
String serverNameShown(String? name, {bool inSentence = false}) {
  if (name != null && name.trim().isNotEmpty) return name;
  return inSentence ? 'this server' : 'Unnamed server';
}

/// Information about a server the user has joined.
class ServerInfo {
  final String serverId;
  final String name;
  final int memberCount;
  final int channelCount;

  /// The owner flagged the server 18+ (shown as an NSFW badge by its name).
  final bool isNsfw;

  /// Our own fold no longer counts us here (Rust `ServerFfi.held_out`): the
  /// server shows that we may no longer be a member, with a Leave.
  final bool heldOut;

  /// A restore of the server keeps our seat while our own app does not count us
  /// (Rust `ServerFfi.restoring`): we wait to learn whether we are still a
  /// member, with no channels, no posting and a Leave that waits for the answer.
  final bool restoring;

  /// Neither channels nor members are shown: held out, or waiting on a restore.
  bool get channelsWithheld => heldOut || restoring;

  const ServerInfo({
    required this.serverId,
    required this.name,
    this.memberCount = 0,
    this.channelCount = 0,
    this.isNsfw = false,
    this.heldOut = false,
    this.restoring = false,
  });

  ServerInfo copyWith({
    String? serverId,
    String? name,
    int? memberCount,
    int? channelCount,
    bool? isNsfw,
    bool? heldOut,
    bool? restoring,
  }) {
    return ServerInfo(
      serverId: serverId ?? this.serverId,
      name: name ?? this.name,
      memberCount: memberCount ?? this.memberCount,
      channelCount: channelCount ?? this.channelCount,
      isNsfw: isNsfw ?? this.isNsfw,
      heldOut: heldOut ?? this.heldOut,
      restoring: restoring ?? this.restoring,
    );
  }
}
