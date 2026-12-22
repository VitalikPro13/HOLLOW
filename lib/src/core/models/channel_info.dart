/// Type of channel within a server.
enum ChannelType { text, voice }

/// Information about a channel within a server.
class ChannelInfo {
  final String channelId;
  final String name;
  final String? category;
  final ChannelType channelType;
  final String visibility;
  final String posting;

  /// Slow mode: minimum seconds between messages per member (0 = off).
  final int slowModeSecs;

  /// Media-only: only images/GIFs/videos (with optional captions) allowed.
  final bool mediaOnly;

  /// Label gate for visibility (label ids; non-empty = only holders of any
  /// listed label, plus Admin+/Owner, see the channel). A cosmetic label among
  /// them makes the channel opt-in, since members pick those themselves.
  final List<String> visibilityLabels;

  /// Label gate for posting; same semantics as [visibilityLabels].
  final List<String> postingLabels;

  /// Whether the LOCAL user can see / post in this channel, computed by Rust
  /// with the full predicate (tier ladder + label gates + unexpired grants +
  /// SEND_MESSAGES). Dart must never re-implement that ladder. Defaults to true
  /// for optimistically-constructed instances. Both are false for a channel this
  /// device hides as NSFW, which [nsfwHidden] tells from one without access.
  final bool meCanSee;
  final bool meCanPost;

  /// False for a voice channel while the server has text chat in voice rooms
  /// turned off (#107): its chat is hidden, and Rust refuses posts into it.
  final bool chatOpen;

  /// A voice channel's own text chat setting: 'server' (follow it), 'on' or
  /// 'off'. Only for the settings control; visibility reads [chatOpen].
  final String voiceChat;

  /// Marked NSFW (#137), and hidden on this device for it though the person has
  /// access: what a count of hidden channels may count.
  final bool nsfw;
  final bool nsfwHidden;

  /// Whether the person may see it at all, hidden on this device or not.
  bool get hasAccess => meCanSee || nsfwHidden;

  /// Whether only some members may see it. Mirrors Rust `ChannelInfo::restricted`.
  bool get restricted =>
      visibility != 'everyone' || visibilityLabels.isNotEmpty;

  /// Whether the channel is cryptographically isolated in its own MLS subgroup.
  /// Mirrors Rust `channel_uses_subgroup`, a key-domain rule, never the admin-tier
  /// stamp.
  bool get usesSubgroup => restricted;

  const ChannelInfo({
    required this.channelId,
    required this.name,
    this.category,
    this.channelType = ChannelType.text,
    this.visibility = 'everyone',
    this.posting = 'everyone',
    this.slowModeSecs = 0,
    this.mediaOnly = false,
    this.visibilityLabels = const [],
    this.postingLabels = const [],
    this.meCanSee = true,
    this.meCanPost = true,
    this.chatOpen = true,
    this.voiceChat = 'server',
    this.nsfw = false,
    this.nsfwHidden = false,
  });

  ChannelInfo copyWith({
    String? channelId,
    String? name,
    String? category,
    ChannelType? channelType,
    String? visibility,
    String? posting,
    int? slowModeSecs,
    bool? mediaOnly,
    List<String>? visibilityLabels,
    List<String>? postingLabels,
    bool? meCanSee,
    bool? meCanPost,
    bool? chatOpen,
    String? voiceChat,
    bool? nsfw,
    bool? nsfwHidden,
  }) {
    return ChannelInfo(
      channelId: channelId ?? this.channelId,
      name: name ?? this.name,
      category: category ?? this.category,
      channelType: channelType ?? this.channelType,
      visibility: visibility ?? this.visibility,
      posting: posting ?? this.posting,
      slowModeSecs: slowModeSecs ?? this.slowModeSecs,
      mediaOnly: mediaOnly ?? this.mediaOnly,
      visibilityLabels: visibilityLabels ?? this.visibilityLabels,
      postingLabels: postingLabels ?? this.postingLabels,
      meCanSee: meCanSee ?? this.meCanSee,
      meCanPost: meCanPost ?? this.meCanPost,
      chatOpen: chatOpen ?? this.chatOpen,
      voiceChat: voiceChat ?? this.voiceChat,
      nsfw: nsfw ?? this.nsfw,
      nsfwHidden: nsfwHidden ?? this.nsfwHidden,
    );
  }
}
