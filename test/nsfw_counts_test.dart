// Counts that are being read from the database while a channel hides, shows, is read
// or gets a message: what lands is judged as it lands (#137).
import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/rust/api/network.dart';
import 'package:hollow/src/rust/api/storage.dart'
    show ChannelSeen, SettingEntry, UnreadMentionCount;

import 'helpers/nsfw_world.dart';
import 'helpers/optin_server.dart';
import 'helpers/test_data.dart';

/// Counts that wait, each call for its own turn, and answer what was true when they
/// were asked.
class _Slow extends OptinServer {
  _Slow() : super(role: 'owner') {
    channel('general', 'general');
    channel('photos', 'photos');
    channel('dark', 'after-dark');
  }

  bool holds = false;
  final List<Completer<void>> held = [];
  Map<String, String> seen = {};

  /// Everything ever posted, for a channel asked about with no read place.
  final Map<String, int> all = {};

  @override
  Future<List<SettingEntry>> crateApiStorageLoadSettingsWithPrefix(
          {required String prefix}) async =>
      [
        for (final e in seen.entries) SettingEntry(key: e.key, value: e.value),
      ];

  @override
  Future<List<UnreadMentionCount>>
      crateApiStorageCountUnreadChannelsWithMentions(
          {required String serverId,
          required String localMaster,
          required List<ChannelSeen> channels}) async {
    final answer = [
      for (final c in channels)
        () {
          final n = (c.lastSeenMessageId == null ? all[c.channelId] : null) ??
              unread[c.channelId] ??
              0;
          return UnreadMentionCount(total: n, mentions: n);
        }(),
    ];
    if (holds) {
      final turn = Completer<void>();
      held.add(turn);
      await turn.future;
    }
    return answer;
  }
}

class _Slipping extends UnreadNotifier {
  void slip(String key, int n) =>
      state = state.copyWith(channelUnreadCounts: {
        ...state.channelUnreadCounts,
        key: n,
      });
}

const _photos = '$kServerId1:photos';
const _sync = NetworkEvent.syncCompleted(serverId: kServerId1, opsApplied: 1);

void main() {
  late _Slow server;
  late World w;

  Map<String, int> counts() => w.c.read(unreadProvider).channelUnreadCounts;
  Map<String, int> mentions() => w.c.read(unreadProvider).channelMentionCounts;
  Future<void> land(int call) async {
    server.held[call].complete();
    await turns();
  }

  Future<void> heard() async {
    await w.c.read(ageGateProvider.notifier).loadChannels(kServerId1);
    await turns();
  }

  void counted(String what, Future<void> Function() body) =>
      testWidgets(what, (tester) async {
        server = _Slow();
        w = World.over(server);
        await body();
        w.c.dispose();
        await tester.pump(const Duration(minutes: 1));
      });

  counted('a recount already running brings no count of a channel back that '
      'was marked meanwhile', () async {
    server.unread.addAll({'dark': 4, 'photos': 3});
    await w.open();
    w.event(message('dark'));
    expect(counts(), {kDark: 1}, reason: 'control');
    server.holds = true;
    w.event(_sync);
    await turns();
    server.marked.add('dark');
    await heard();
    expect(counts(), isEmpty, reason: 'dropped as it hides');
    await land(0);
    expect(counts(), {_photos: 3});
    expect(mentions(), {_photos: 3});
  });

  counted('the first count of a start brings none back either, and keeps what '
      'came in meanwhile', () async {
    server.unread.addAll({'dark': 4, 'photos': 3});
    await w.open();
    server.holds = true;
    final load = w.c.read(unreadProvider.notifier).loadAll({
      kServerId1: ['general', 'photos', 'dark']
    }, const []);
    await turns();
    server.marked.add('dark');
    await heard();
    w.event(message('general'));
    await land(0);
    await load;
    expect(counts(), {_photos: 3, '$kServerId1:general': 1});
  });

  counted('the switch turned on while a recount runs ends with the right counts',
      () async {
    server.unread.addAll({'dark': 4, 'photos': 3});
    server.marked.add('dark');
    await w.open();
    server.holds = true;
    w.event(_sync);
    await turns();
    await w.show(true);
    await land(1);
    expect(counts()[kDark], 4, reason: 'its own count landed');
    await land(0);
    expect(counts(), {kDark: 4, _photos: 3});
    // And turned off again under one that already asked about it.
    w.event(_sync);
    await turns();
    await w.show(false);
    await land(2);
    expect(counts(), {_photos: 3});
  });

  counted('the switch turned on while a start still counts goes by where the '
      'person last read', () async {
    server.unread['dark'] = 2;
    server.all['dark'] = 90;
    server.seen['seen:ch:$kDark'] = 'm7';
    server.marked.add('dark');
    await w.open();
    server.holds = true;
    final load = w.c.read(unreadProvider.notifier).loadAll({
      kServerId1: ['general', 'photos', 'dark']
    }, const []);
    await turns();
    await w.show(true);
    for (var i = server.held.length - 1; i >= 0; i--) {
      await land(i);
    }
    await load;
    expect(counts(), {kDark: 2});
  });

  counted('a message that comes in while a recount runs is kept, and a channel '
      'read meanwhile stays read', () async {
    server.unread.addAll({'photos': 3});
    await w.open();
    server.holds = true;
    w.event(_sync);
    await turns();
    w.event(message('general'));
    // Its write to the store never answers here.
    unawaited(w.c
        .read(unreadProvider.notifier)
        .markChannelSeen(kServerId1, 'photos', 'newest'));
    await land(0);
    expect(counts(), {'$kServerId1:general': 1});
  });

  counted('a server that hides while its recount runs gets no count back',
      () async {
    server.unread['photos'] = 3;
    await w.open(mode: AgeGateMode.phoneRemote);
    server.holds = true;
    w.event(_sync);
    await turns();
    server.hiddenServers.add(kServerId1);
    await w.c.read(ageGateProvider.notifier).load();
    w.c.read(unreadProvider.notifier).dropServers({kServerId1});
    await land(0);
    expect(counts(), isEmpty);
  });

  counted('a count that slipped in for a hidden channel goes with the next '
      'recount', () async {
    server.marked.add('dark');
    late _Slipping unread;
    w.unread = () => unread = _Slipping();
    await w.open();
    w.c.read(unreadProvider);
    unread.slip(kDark, 6);
    w.event(_sync);
    await turns();
    expect(counts(), isEmpty);
  });
}
