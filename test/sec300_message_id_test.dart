// e15-sec300 (HOL-SEC-300): a post goes out under the id the node minted for it, and
// the channel list dedups by id alone. The minted id is pinned to the Rust KAT vector
// (test/mid1_vectors.json, read by node/mid_commit.rs too).
import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/service_providers.dart';
import 'package:hollow/src/core/services/network_service.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/frb_generated.dart';

class _Quiet implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

Map<String, Map<String, dynamic>> _vectors() {
  final doc = jsonDecode(File('test/mid1_vectors.json').readAsStringSync())
      as Map<String, dynamic>;
  return {
    for (final v in (doc['vectors'] as List).cast<Map<String, dynamic>>())
      v['name'] as String: v,
  };
}

/// The node as Dart sees it: it mints the vector's id for the vector's context.
class _Node extends NetworkService {
  final Map<String, Map<String, dynamic>> vectors;
  final sent = <({String context, String messageId})>[];
  _Node(this.vectors);

  String _mint(String context) => vectors.values
      .firstWhere((v) => v['context'] == context)['mid'] as String;

  @override
  String mintDmMessageId(String peerId) => _mint(peerId);

  @override
  String mintChannelMessageId(String serverId, String channelId) =>
      _mint('$serverId:$channelId');

  @override
  Future<void> sendChannelMessage({
    required String serverId,
    required String channelId,
    required String text,
    required String messageId,
    String? replyToMid,
    network_api.LinkPreviewRef? linkPreview,
  }) async =>
      sent.add((context: '$serverId:$channelId', messageId: messageId));
}

void main() {
  setUpAll(() => RustLib.initMock(api: _Quiet()));

  test('the KAT vector holds the 58-character id shape the node mints', () {
    for (final v in _vectors().values) {
      final mid = v['mid'] as String;
      expect(mid.length, 58);
      expect(RegExp(r'^m1[0-9a-f]{56}$').hasMatch(mid), isTrue, reason: mid);
      expect(mid.substring(2, 26), v['nonce'], reason: 'the nonce rides in the id');
    }
  });

  test('a sent message carries the node-minted id in the optimistic row and the send',
      () async {
    final vectors = _vectors();
    final node = _Node(vectors);
    final c = ProviderContainer(
        overrides: [networkServiceProvider.overrideWithValue(node)]);
    addTearDown(c.dispose);
    final ctx = (vectors['channel']!['context'] as String).split(':');
    final mid = await c
        .read(channelChatProvider.notifier)
        .sendMessage(ctx[0], ctx[1], 'hello');
    expect(mid, vectors['channel']!['mid']);
    expect(node.sent.single.messageId, mid, reason: 'the send carries it');
    final rows = c.read(channelChatProvider)['${ctx[0]}:${ctx[1]}']!;
    expect(rows.single.messageId, mid, reason: 'so does the optimistic row');
  });

  test('two posts with the same words in one millisecond both show', () {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final chats = c.read(channelChatProvider.notifier);
    chats.receiveMessage('srv', 'chan', 'alice', 'same', 1700000000000, 'id-1', '');
    chats.receiveMessage('srv', 'chan', 'alice', 'same', 1700000000000, 'id-2', '');
    chats.receiveMessage('srv', 'chan', 'alice', 'same', 1700000000000, 'id-2', '');
    final rows = c.read(channelChatProvider)['srv:chan']!;
    expect(rows.map((m) => m.messageId), ['id-1', 'id-2'],
        reason: 'dedup by id, never by words');
  });
}
