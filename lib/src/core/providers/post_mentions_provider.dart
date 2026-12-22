import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;

/// All the mention rule reads of a post. An edit is another key, so it is
/// judged again.
typedef PostWords = ({String text, String? replyToMid});

PostWords postWords(ChannelChatMessage m) =>
    (text: m.text, replyToMid: m.replyToMid);

/// Which posts shown from one server mention us. Rust judges
/// (`node/mentions.rs`), so the highlight and the notifications agree; each
/// post is asked about once and the verdict kept while its chat is open.
final postMentionsProvider = NotifierProvider.autoDispose
    .family<PostMentionsNotifier, Map<PostWords, bool>, String>(
        PostMentionsNotifier.new);

class PostMentionsNotifier
    extends AutoDisposeFamilyNotifier<Map<PostWords, bool>, String> {
  final Set<PostWords> _asked = {};

  /// Bumped when the names change or the chat closes, so an answer still on
  /// its way lands nowhere.
  int _round = 0;

  @override
  Map<PostWords, bool> build(String serverId) {
    ref.onDispose(() => _round++);
    // A meeting has no member list to ask.
    if (!serverId.startsWith('conf:')) {
      ref.listen(serverNicknamesProvider(serverId), (prev, next) {
        if (!mapEquals(prev, next)) _judgeAgain();
      });
    }
    // Not a `select`: Riverpod allows no ref.read inside a selector.
    ref.listen(profileProvider, (prev, next) {
      final me = ref.read(identityProvider).peerId ?? '';
      if (prev?[me]?.displayName != next[me]?.displayName) _judgeAgain();
    });
    return const {};
  }

  /// Asks about the posts not judged yet. Cheap to call on every rebuild.
  void judge(Iterable<ChannelChatMessage> posts) {
    final fresh = <PostWords>[];
    for (final m in posts) {
      // Our own posts never mention us, and one with neither can mention
      // nobody.
      if (m.isMe || (m.replyToMid == null && !m.text.contains('@'))) continue;
      final words = postWords(m);
      if (!state.containsKey(words) && _asked.add(words)) fresh.add(words);
    }
    if (fresh.isNotEmpty) _ask(fresh);
  }

  /// The old verdicts stay up until the new ones arrive.
  void _judgeAgain() {
    final all = {...state.keys, ..._asked}.toList();
    _round++;
    _asked.addAll(all);
    if (all.isNotEmpty) _ask(all);
  }

  Future<void> _ask(List<PostWords> posts) async {
    final round = _round;
    List<bool>? verdicts;
    try {
      verdicts = await storage_api.postsMentionMe(
        serverId: arg,
        localMaster: ref.read(identityProvider).peerId ?? '',
        posts: [
          for (final p in posts)
            storage_api.ShownPost(text: p.text, replyToMid: p.replyToMid),
        ],
      );
    } catch (e) {
      debugPrint('[HOLLOW-UNREAD] mentions not judged: $e');
    }
    if (round != _round) return;
    // Not answered: the next rebuild asks again.
    _asked.removeAll(posts);
    if (verdicts == null || verdicts.length != posts.length) return;
    state = {
      ...state,
      for (var i = 0; i < posts.length; i++) posts[i]: verdicts[i],
    };
  }
}
