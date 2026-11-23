import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/rust/frb_generated.dart';

/// Records the reaction adds that reach the core.
class _ReactApi implements RustLibApi {
  final added = <String>[];

  @override
  Future<void> crateApiNetworkAddChannelReaction(
      {required String serverId,
      required String channelId,
      required String messageId,
      required String emoji}) async {
    added.add('channel:$emoji');
  }

  @override
  Future<void> crateApiNetworkAddDmReaction(
      {required String peerId,
      required String messageId,
      required String emoji}) async {
    added.add('dm:$emoji');
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Me extends IdentityNotifier {
  @override
  IdentityState build() => const IdentityState(peerId: 'me', isLoaded: true);
}

const _three = {
  'a': ['me'],
  'b': ['me'],
  'c': ['me'],
};

void main() {
  final api = _ReactApi();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(api.added.clear);

  ProviderContainer container() {
    final c = ProviderContainer(
        overrides: [identityProvider.overrideWith(_Me.new)]);
    addTearDown(c.dispose);
    return c;
  }

  // Three latest win: a fourth reaction goes to the core, which replaces the
  // person's oldest one; nothing here holds it back.
  test('a fourth channel reaction is sent', () async {
    final c = container();
    final notifier = c.read(channelChatProvider.notifier);
    // ignore: invalid_use_of_protected_member, invalid_use_of_visible_for_testing_member
    notifier.state = {
      's:c': [
        ChannelChatMessage(
            senderId: 'other',
            text: 'post',
            isMe: false,
            messageId: 'm1',
            reactions: _three),
      ],
    };
    await notifier.addReaction('s', 'c', 'm1', 'd');
    expect(api.added, ['channel:d']);
  });

  test('a fourth DM reaction is sent', () async {
    final c = container();
    final notifier = c.read(chatProvider.notifier);
    // ignore: invalid_use_of_protected_member, invalid_use_of_visible_for_testing_member
    notifier.state = {
      'peer': [
        ChatMessage(
            text: 'hello', isMe: false, messageId: 'm1', reactions: _three),
      ],
    };
    await notifier.addReaction('peer', 'm1', 'd');
    expect(api.added, ['dm:d']);
  });
}
