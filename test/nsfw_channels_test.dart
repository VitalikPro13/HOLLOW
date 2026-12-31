// NSFW channels (#137, part 2): every Dart path that shows, counts, notifies or opens
// a channel follows what this device hides. One case per path; [_paths] is the list
// from the design, so a path without a case fails.
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/device_proof_copy.dart';
import 'package:hollow/src/core/label_channels.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/models/channel_layout.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_navigation.dart';
import 'package:hollow/src/core/providers/channel_peek_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/hidden_channels_provider.dart';
import 'package:hollow/src/core/providers/mention_preview_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/os_call_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/system_notification_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/rust/api/device_proof.dart' as dp;
import 'package:hollow/src/rust/api/network.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/components/notification_overlay.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';
import 'package:hollow/src/ui/mobile/server/mobile_server_channels.dart';
import 'package:hollow/src/ui/shell/server_context_menus.dart' show markServerRead;
import 'package:hollow/src/ui/mobile/server/mobile_server_navigation.dart';
import 'package:hollow/src/ui/mobile/server/mobile_server_switcher.dart';
import 'package:hollow/src/ui/settings/server_template.dart';
import 'package:hollow/src/ui/shell/home_inbox.dart';
import 'package:hollow/src/ui/shell/home_rail.dart';

import 'helpers/nsfw_world.dart';
import 'helpers/optin_server.dart';
import 'helpers/test_data.dart';


/// The paths whose Dart side the design changes, by their number in its table. The ones
/// proven on a real surface are in [_elsewhere].
const _paths = {
  2: "the Dart copy of a server's list carries the mark",
  3: 'the selected server lists no hidden channel, and nothing with no server',
  5: 'a phone back from away lists no marked channel until the relay is back',
  6: 'the phone list, and its categories',
  10: 'the swipe back to the last channel of a server',
  12: 'a server opens on a channel it lists, a room left too',
  15: 'the landing channel after a join',
  17: 'a jump to a hidden channel opens its server',
  18: 'a tap on the card inside the app',
  20: 'a phone opens no hidden channel',
  25: 'unread counts at start',
  26: 'the level it notifies at',
  27: 'the level it counts at',
  28: 'a live message counts, previews and toasts nothing',
  29: 'an unread hint counts nothing',
  30: 'the recount after a sync',
  31: 'the recount after a message sync',
  32: 'hiding drops counts, showing counts again from the last read',
  34: "Home's mention rows",
  35: 'the mention preview in memory',
  36: 'banners already up are withdrawn',
  38: 'marking a server read leaves a hidden channel unread',
  47: 'the relay is told nothing of it',
  49: "Home's live rooms",
  50: "the phone's line under a server",
  53: 'the room we sit in when it is marked',
  56: 'the call screen of the system names no hidden room',
  67: 'older messages kept in memory',
  74: 'a layout edit keeps the channels the page leaves out',
  78: 'what an opt-in label may name',
  82: 'the lost device review',
  84: 'server templates carry the mark',
};

/// Paths whose test needs a surface of its own: the file that holds a test named by the
/// path's number.
const _elsewhere = {
  4: 'widget/nsfw_shell_test.dart',
  7: 'widget/nsfw_shell_test.dart',
  8: 'widget/nsfw_shell_test.dart',
  9: 'widget/nsfw_shell_test.dart',
  14: 'widget/nsfw_shell_test.dart',
  19: 'age_gate_test.dart',
  12: 'widget/nsfw_shell_test.dart',
  13: 'widget/nsfw_shell_test.dart',
  21: 'widget/nsfw_open_pages_test.dart',
  22: 'widget/nsfw_open_pages_test.dart',
  23: 'widget/nsfw_shell_test.dart',
  24: 'widget/nsfw_open_pages_test.dart',
  37: 'nsfw_phone_banner_test.dart',
  68: 'widget/nsfw_settings_rows_test.dart',
  70: 'widget/nsfw_shell_test.dart',
  71: 'widget/nsfw_settings_rows_test.dart',
  76: 'widget/nsfw_channels_ui_test.dart',
  77: 'widget/nsfw_settings_rows_test.dart',
  79: 'widget/nsfw_settings_rows_test.dart',
  80: 'widget/nsfw_settings_rows_test.dart',
  81: 'widget/nsfw_settings_rows_test.dart',
  83: 'widget/nsfw_settings_rows_test.dart',
  84: 'widget/nsfw_settings_rows_test.dart',
};

/// Paths that change with no test of this change here, and why.
const _open = {
  33: 'reads the map of path 32',
  51: 'goes with the row of path 4',
  75: 'the write behind path 74',
  16: 'the room left, with path 12',
};

/// Rust or native code, or no change planned: nothing of these is Dart's to prove.
const _notDart = {
  11, 39, 40, 41, 42, 43, 44, 45, 46, 48, 52, 54, 55, 57, 58, 59, 60, 61, 62, //
  63, 64, 65, 66, 69, 72, 73, 85,
};

/// Remembers where each channel was read up to.
class _Chats extends ChannelChatNotifier {
  @override
  Map<String, List<ChannelChatMessage>> build() => const {};
  @override
  String? latestIdOf(String serverId, String channelId) => 'newest-$channelId';
}

class _Cards extends SystemNotificationNotifier {
  _Cards(this.channels);
  final List<String> channels;
  @override
  List<NotificationCard> build() => [
        for (final id in channels)
          NotificationCard(
              sourceKey: '$kServerId1:$id',
              title: 'card $id',
              avatarId: kServerId1,
              isDm: false,
              serverId: kServerId1,
              channelId: id),
      ];
}

class _Peeks extends ChannelPeekNotifier {
  @override
  Map<String, ChannelPeek> build() {
    super.build();
    return {
      for (final id in ['dark', 'photos'])
        '$kServerId1:$id': const ChannelPeek(),
    };
  }
}

final Map<int, Future<void> Function(WidgetTester tester, World w)> _cases = {
  2: (_, w) async {
    await w.open();
    final list = await ChannelListNotifier.fetchChannels(kServerId1);
    expect((list['dark']!.nsfw, list['dark']!.nsfwHidden), (true, true));
    expect((list['general']!.nsfw, list['general']!.nsfwHidden), (false, false));
  },
  3: (_, w) async {
    await w.open();
    expect(w.listed, ['general', 'photos']);
    await w.show(true);
    expect(w.listed, containsAll(['dark', 'lounge']));
    w.c.read(selectedServerProvider.notifier).state = null;
    expect(w.listed, isEmpty);
  },
  5: (_, w) async {
    w.server.showsNsfw = true;
    await w.open(mode: AgeGateMode.phoneRemote);
    expect(w.listed, contains('dark'), reason: 'control');
    w.c.read(ageGateProvider.notifier).hold();
    expect(w.listed, ['general', 'photos']);
    expect(w.gate.withHeld(false).showsChannel(
            w.c.read(channelListProvider)['dark']!), isTrue,
        reason: 'an open page stays through the hold');
    w.c.read(ageGateProvider.notifier).release();
    expect(w.listed, contains('dark'));
  },
  6: (_, w) async {
    await w.open(mode: AgeGateMode.phoneRemote);
    final all = w.c.read(channelListProvider);
    List<String> rows(AgeGateState gate, {String? ownRoom}) => [
          for (final e in mobileChannelEntries(all, w.server.layout,
              gate: gate, ownRoom: ownRoom))
            if (e is MobileCategoryEntry)
              e.name
            else if (e is MobileChannelRowEntry)
              e.channel.channelId,
        ];
    expect(rows(gOpen), ['Town', 'general', 'photos']);
    expect(rows(gLocked), ['Town', 'general', 'photos']);
    expect(rows(gShowing), hasLength(6));
    expect(rows(gOpen, ownRoom: 'lounge'),
        ['Town', 'general', 'photos', 'Late', 'lounge']);
    expect(rows(gLocked, ownRoom: 'lounge'), ['Town', 'general', 'photos']);
    // The line: only channels the person has access to, never on a closed phone.
    int count(AgeGateState gate, {String? ownRoom}) =>
        hiddenChannelCount(gate, all, ownRoom: ownRoom);
    expect((count(gOpen), count(gOpen, ownRoom: 'lounge')), (2, 1));
    expect((count(gLocked), count(gHeld), count(gShowing)), (0, 0, 0));
    expect(
        hiddenChannelCount(gOpen, {
          'x': const ChannelInfo(
              channelId: 'x', name: 'staff', nsfw: true, meCanSee: false),
        }),
        0,
        reason: 'the line would list a channel the person may not know of');
  },
  12: (_, w) async {
    await w.open();
    final shown = w.c.read(visibleChannelsProvider);
    String? opens(String? last) =>
        channelToOpen(shown, w.server.layout, last: last);
    expect((opens('dark'), opens('photos'), opens(null)),
        ('general', 'photos', 'general'));
    expect(channelToOpen(const {}, w.server.layout, last: 'dark'), isNull);
    // The room was opened from the text channel that is hidden since.
    w.c.read(selectedChannelProvider.notifier).state = 'lounge';
    w.c.read(voiceChannelProvider.notifier).preVcChannelId = 'dark';
    w.event(const NetworkEvent.voiceChannelLeft(
        serverId: kServerId1, channelId: 'lounge', peerId: 'me', isSelf: true));
    expect(w.c.read(selectedChannelProvider), 'general');
  },
  15: (_, w) async {
    await w.open();
    w.server.layout = '[{"type":"channel","channel_id":"dark"},'
        '{"type":"channel","channel_id":"photos"}]';
    applyServerJoined(w.c.read,
        serverId: kServerId1, name: 'x', quiet: false, fromSibling: false);
    await turns();
    expect(w.c.read(selectedChannelProvider), 'photos');
  },
  17: (_, w) async {
    await w.open();
    await openServerChannel(w.c, kServerId1, 'dark');
    expect(w.c.read(selectedChannelProvider), 'general');
    await openServerChannel(w.c, kServerId1, 'photos');
    expect(w.c.read(selectedChannelProvider), 'photos', reason: 'control');
  },
  18: (tester, w) async {
    w.overrides = [
      systemNotificationProvider.overrideWith(() => _Cards(['photos', 'dark'])),
    ];
    await w.open();
    await tester.pumpWidget(UncontrolledProviderScope(
        container: w.c,
        child: MaterialApp(
            theme: HollowThemeData.dark(),
            home: const Stack(children: [NotificationOverlay()]))));
    await tester.pump(const Duration(seconds: 1));
    for (final (card, opens) in [('photos', 'photos'), ('dark', 'general')]) {
      await tester.tap(find.text('card $card'));
      await tester.pump(const Duration(milliseconds: 100));
      expect(w.c.read(selectedChannelProvider), opens);
    }
  },
  20: (tester, w) async {
    await w.open(mode: AgeGateMode.phoneRemote);
    await tester.pumpWidget(UncontrolledProviderScope(
        container: w.c,
        child: MaterialApp(
            navigatorKey: hollowNavigatorKey, home: const SizedBox())));
    await openMobileChannelOn(hollowNavigatorKey.currentState!,
        serverId: kServerId1, channelId: 'dark', channelName: 'after-dark');
    expect(w.c.read(selectedChannelProvider), isNull);
    expect(hollowNavigatorKey.currentState!.canPop(), isFalse);
  },
  25: (_, w) async {
    w.server.unread.addAll({'dark': 4, 'photos': 3});
    await w.open();
    await w.c.read(unreadProvider.notifier).loadAll({
      kServerId1: ['general', 'photos', 'dark']
    }, const []);
    expect(w.c.read(unreadProvider).channelUnreadCounts,
        {'$kServerId1:photos': 3});
  },
  26: (_, w) async {
    await w.open();
    final levels = w.c.read(notificationSettingsProvider.notifier);
    expect(levels.effectiveChannelLevel(kServerId1, 'dark'),
        NotificationLevel.nothing);
    expect(levels.effectiveChannelLevel(kServerId1, 'photos'),
        defaultServerLevel);
  },
  27: (_, w) async {
    await w.open();
    final levels = w.c.read(notificationSettingsProvider.notifier);
    expect(levels.effectiveUnreadLevel(kServerId1, 'dark'),
        NotificationLevel.nothing);
    expect(levels.effectiveUnreadLevel(kServerId1, 'photos'),
        NotificationLevel.all);
  },
  28: (tester, w) async {
    await w.open();
    w.event(message('dark'));
    await tester.pump(const Duration(seconds: 3));
    expect(w.c.read(unreadProvider).channelUnreadCounts, isEmpty);
    expect(w.c.read(mentionPreviewProvider), isEmpty);
    expect(w.c.read(systemNotificationProvider), isEmpty);
    w.event(message('photos', id: 'm2'));
    expect(w.c.read(unreadProvider).channelUnreadCounts,
        {'$kServerId1:photos': 1},
        reason: 'control');
    await tester.pump(const Duration(seconds: 3));
  },
  29: (_, w) async {
    await w.open();
    for (final (channel, id) in [('dark', 'h1'), ('photos', 'h2')]) {
      w.event(NetworkEvent.channelNotificationHint(
          serverId: kServerId1,
          channelId: channel,
          fromPeer: 'p_nova',
          messageId: id,
          mentionsMe: true));
    }
    expect(w.c.read(unreadProvider).channelMentionCounts,
        {'$kServerId1:photos': 1});
  },
  30: (_, w) async {
    w.server.marked.clear();
    w.server.unread.addAll({'dark': 4, 'photos': 3});
    await w.open();
    // The mark comes with the very sync that is recounted, ahead of the set.
    w.server.marked.add('dark');
    w.event(const NetworkEvent.syncCompleted(
        serverId: kServerId1, opsApplied: 1));
    await turns();
    expect(w.c.read(unreadProvider).channelUnreadCounts,
        {'$kServerId1:photos': 3});
  },
  31: (_, w) async {
    w.server.unread.addAll({'dark': 4, 'photos': 3});
    await w.open();
    w.event(const NetworkEvent.messageSyncCompleted(
        serverId: kServerId1, newMessageCount: 2));
    await turns();
    expect(w.c.read(unreadProvider).channelUnreadCounts,
        {'$kServerId1:photos': 3});
  },
  32: (_, w) async {
    w.server.marked.clear();
    await w.open();
    w.event(message('dark'));
    expect(w.c.read(unreadProvider).serverUnreadCount(kServerId1), 1);
    await w.mark('dark');
    expect(w.c.read(unreadProvider).serverUnreadCount(kServerId1), 0);
    w.server.unread['dark'] = 5;
    await w.show(true);
    expect(w.c.read(unreadProvider).channelUnreadCounts, {kDark: 5});
  },
  34: (tester, w) async {
    w.server.marked.clear();
    await w.open();
    w.event(message('dark'));
    expect(await ask0(tester, w, homeMentionConversations), hasLength(1),
        reason: 'control');
    // Marked, with the counts not dropped yet: the row judges for itself.
    w.server.marked.add('dark');
    w.c.invalidate(serverChannelsProvider(kServerId1));
    await w.c.read(serverChannelsProvider(kServerId1).future);
    expect(w.c.read(unreadProvider).channelMentionCounts, isNotEmpty);
    expect(await ask0(tester, w, homeMentionConversations), isEmpty);
  },
  35: (_, w) async {
    w.server.marked.clear();
    await w.open();
    w.event(message('dark'));
    w.event(message('photos', id: 'm2'));
    await w.mark('dark');
    expect(w.c.read(mentionPreviewProvider).keys, ['$kServerId1:photos']);
  },
  36: (_, w) async {
    w.server.marked.clear();
    await w.open();
    await w.mark('dark');
    expect(w.sink.withdrawn, [kDark]);
  },
  38: (tester, w) async {
    w.overrides = [channelChatProvider.overrideWith(_Chats.new)];
    await w.open();
    final ref = await ask0(tester, w, (ref) => ref);
    markServerRead(ref, kServerId1);
    await tester.pump();
    expect(w.c.read(unreadProvider).channelLastSeen, {
      '$kServerId1:general': 'newest-general',
      '$kServerId1:photos': 'newest-photos',
    });
  },
  47: (_, w) async {
    await w.open();
    final levels = w.c.read(notificationSettingsProvider.notifier);
    levels.effectiveChannelLevel(kServerId1, 'dark');
    final state = w.c.read(notificationSettingsProvider);
    expect(state.channelOverrides, isEmpty);
    expect(state.serverLevels, isEmpty);
    final told = jsonEncode(pushPrefsForRelay(
        serverLevels: state.serverLevels,
        channelOverrides: state.channelOverrides,
        mutedDmDevices: const {}));
    expect(told, isNot(contains('dark')));
    expect(told, isNot(contains(kServerId1)));
  },
  49: (tester, w) async {
    await w.open();
    expect(await ask0(tester, w, homeVoiceRooms), isEmpty);
    await w.show(true);
    await w.c.read(serverChannelsProvider(kServerId1).future);
    final rooms = await ask0(tester, w, homeVoiceRooms);
    expect(rooms.single.channelName, 'late-lounge');
  },
  50: (tester, w) async {
    await w.open(mode: AgeGateMode.phoneRemote);
    String line(WidgetRef ref) => mobileServerSubline(ref, kServerId1);
    expect(await ask0(tester, w, line), '5 members');
    await w.show(true);
    await w.c.read(serverChannelsProvider(kServerId1).future);
    expect(await ask0(tester, w, line), '2 in late-lounge');
  },
  53: (tester, w) async {
    w.server.marked.clear();
    await w.open(room: 'lounge');
    await w.mark('lounge');
    w.event(const NetworkEvent.serverUpdated(serverId: kServerId1));
    await tester.pump(const Duration(seconds: 2));
    expect(w.voice.left, 0, reason: 'a computer stays in the room');
    expect(w.listed, contains('lounge'), reason: 'and keeps its row');
    expect(
        w.c.read(canPostInChannelProvider(
            (serverId: kServerId1, channelId: 'lounge'))),
        isTrue);
    // 18+ is taken back: a phone leaves at once.
    w.server.allowsNsfw = false;
    await w.c.read(ageGateProvider.notifier).load();
    await turns();
    expect(w.voice.left, 1);
    expect(w.listed, isNot(contains('lounge')));
  },
  56: (_, w) async {
    const session = OsSession(
        key: 'k',
        kind: OsCallKind.room,
        live: true,
        muted: false,
        video: false,
        outgoing: false);
    w.server.marked.clear();
    await w.open(mode: AgeGateMode.phoneRemote, room: 'lounge');
    expect(osCallTitle(w.c.read, session), startsWith('late-lounge'),
        reason: 'control');
    await w.mark('lounge');
    expect(osCallTitle(w.c.read, session), 'Hollow');
  },
  10: (tester, w) async {
    await w.open(mode: AgeGateMode.phoneRemote);
    HollowSwipeIn? back(String id) => lastMobileChannelSwipeIn(
        tester.element(find.byType(SizedBox)),
        serverId: kServerId1,
        channelId: id,
        channels: w.c.read(shownServerChannelsProvider(kServerId1)),
        preview: (_) => (_) => const SizedBox());
    await ask0(tester, w, (_) => 0);
    expect(back('dark'), isNull);
    expect(back('photos'), isNotNull);
    // Shown, then the phone comes back from away.
    await w.show(true);
    await w.c.read(serverChannelsProvider(kServerId1).future);
    expect(back('dark'), isNotNull);
    w.c.read(ageGateProvider.notifier).hold();
    expect(back('dark'), isNull);
  },
  67: (_, w) async {
    w.server.marked.clear();
    w.overrides = [channelPeekProvider.overrideWith(_Peeks.new)];
    await w.open();
    expect(w.c.read(channelPeekProvider).keys, contains(kDark), reason: 'control');
    await w.mark('dark');
    expect(w.c.read(channelPeekProvider).keys, ['$kServerId1:photos']);
  },
  74: (_, w) async {
    await w.open();
    final all = w.c.read(channelListProvider);
    final base = parseLayoutJson(w.server.layout);
    final rows = shownLayout(base, all, {
      for (final e in all.entries)
        if (!e.value.nsfw) e.key: e.value,
    });
    expect([for (final r in rows) r.index], [0, 1, 2],
        reason: 'each row keeps its place in the whole layout');
    // With the hidden ones in the middle too.
    final middle = shownLayout(
        parseLayoutJson('[{"type":"channel","channel_id":"dark"},'
            '{"type":"channel","channel_id":"lounge"},'
            '{"type":"category","name":"Town"},'
            '{"type":"channel","channel_id":"general"}]'),
        all,
        {'general': all['general']!});
    expect([for (final r in middle) r.index], [2, 3]);
    // A category of channels one has no access to keeps its name, as before.
    final staff = shownLayout(
        base,
        {for (final e in all.entries) e.key: e.value.copyWith(nsfw: false)},
        {'general': all['general']!});
    expect(staff.where((r) => r.item is CategoryItem), hasLength(2));
  },
  78: (_, w) async {
    const marked = ChannelInfo(
        channelId: 'a',
        name: 'after-dark',
        visibilityLabels: ['l'],
        nsfw: true,
        meCanSee: false);
    const plain =
        ChannelInfo(channelId: 'b', name: 'games', visibilityLabels: ['l']);
    final opens = LabelChannels.of('l', [marked, plain]);
    expect(opens.sayable(false).see, [plain]);
    expect(opens.sayable(true).see, hasLength(2));
  },
  82: (_, w) async {
    String line(dp.RefoldItemKind kind, {required bool named}) {
      final t = refoldItemText(
          dp.RefoldItem(
              key: 'k',
              group: dp.RefoldGroup.other,
              kind: kind,
              channelId: 'dark',
              channelName: 'after-dark',
              opens: false),
          RefoldNames(
              server: 's',
              member: 'Nova',
              person: (_) => null,
              unnamedPerson: (m) => m,
              channel: (_) => 'after-dark',
              label: (_) => null,
              role: (r) => r,
              marked: (_) => true,
              namesMarked: named));
      return t.line;
    }

    expect(line(dp.RefoldItemKind.channelNsfw, named: true),
        'The NSFW mark on #after-dark was changed. Undoing puts it back as it was.');
    for (final kind in dp.RefoldItemKind.values) {
      final said = line(kind, named: false);
      expect(said, isNot(contains('after-dark')), reason: '$kind');
      expect(said, isNot(contains('NSFW')), reason: '$kind');
    }
  },
  84: (_, w) async {
    TemplateChannel round(TemplateChannel c) =>
        TemplateChannel.fromJson(c.toJson());
    const dark = TemplateChannel(
        templateId: 't', name: 'after-dark', channelType: 'text', nsfw: true);
    expect(round(dark).nsfw, isTrue);
    TemplateDiff diff(bool template, bool server) => computeTemplateDiff(
          template: ServerTemplate(
              version: 1,
              exportedAt: '',
              name: 's',
              description: '',
              channels: [
                TemplateChannel(
                    templateId: 't',
                    name: 'after-dark',
                    channelType: 'text',
                    nsfw: template),
              ],
              channelLayout: const []),
          currentName: 's',
          currentDescription: '',
          currentIcon: null,
          currentChannels: [
            ChannelInfo(channelId: 'dark', name: 'after-dark', nsfw: server),
          ],
        );
    expect(diff(true, false).channelsToMark.single.channelId, 'dark');
    expect(diff(true, false).isEmpty, isFalse);
    expect(diff(false, true).isEmpty, isTrue,
        reason: 'an old template never opens a marked channel');
  },
};

void main() {
  test('every path of the design has its case', () {
    expect(_cases.keys.toSet(), _paths.keys.toSet());
    for (final MapEntry(key: row, value: file) in _elsewhere.entries) {
      final names = RegExp(r"'([^'\n]*path [^:\n]*):")
          .allMatches(File('test/$file').readAsStringSync())
          .expand((m) => RegExp(r'\d+').allMatches(m[1]!))
          .map((n) => int.parse(n[0]!));
      expect(names, contains(row), reason: 'no test of path $row in $file');
    }
    final design = {
      for (var row = 2; row <= 85; row++)
        if (!_notDart.contains(row)) row,
    };
    expect({..._cases.keys, ..._elsewhere.keys, ..._open.keys}, design,
        reason: 'every path that changes in Dart is proven, or says why not');
  });

  for (final MapEntry(key: row, value: what) in _paths.entries) {
    testWidgets('path $row: $what', (tester) async {
      final w = World();
      await _cases[row]!(tester, w);
      // Before the binding counts timers: the container owns some.
      await tester.pumpWidget(const SizedBox());
      if (w.opened) w.c.dispose();
      await tester.pump(const Duration(seconds: 10));
    });
  }

  test('the one rule', () {
    const plain = ChannelInfo(channelId: 'c', name: 'c');
    const marked =
        ChannelInfo(channelId: 'c', name: 'c', nsfw: true, nsfwHidden: true, meCanSee: false);
    const noAccess =
        ChannelInfo(channelId: 'c', name: 'c', nsfw: true, meCanSee: false);
    for (final (gate, shows, inRoom) in [
      (gOpen, false, true),
      (gShowing, true, true),
      (gLocked, false, false),
      (gHeld, false, true),
    ]) {
      expect(gate.showsChannel(plain), isTrue);
      expect(gate.showsChannel(marked), shows, reason: '$gate');
      expect(gate.showsChannel(marked, ownRoom: 'c'), inRoom);
      expect(gate.showsChannel(noAccess, ownRoom: 'c'), isFalse,
          reason: 'the switch gives no access');
    }
  });

  for (final what in ['the hidden set', 'the gate status', 'both']) {
    testWidgets('$what will not read: nothing opens', (tester) async {
      final w = World();
      w.server.unread.addAll({'dark': 4, 'photos': 3});
      void fail(bool on) {
        w.server.failHidden = on && what != 'the gate status';
        w.server.failStatus = on && what != 'the hidden set';
      }

      // The first read of all: every marked channel is hidden.
      fail(true);
      await w.open();
      expect(w.listed, ['general', 'photos']);
      expect(w.gate.hidesChannel(kServerId1, 'dark'), isTrue);
      expect(w.gate.hidesChannel(kServerId1, 'photos'), isFalse);
      w.event(message('dark'));
      expect(w.c.read(unreadProvider).channelUnreadCounts, isEmpty);
      expect(w.c.read(mentionPreviewProvider), isEmpty);

      // Later ones: what was read last stays, hidden and shown alike.
      fail(false);
      await w.c.read(ageGateProvider.notifier).load();
      final held = w.gate.hiddenChannels;
      expect(held, {kDark, kLounge});
      fail(true);
      await w.c.read(ageGateProvider.notifier).load();
      await w.c.read(ageGateProvider.notifier).loadChannels(kServerId1);
      expect(w.gate.hiddenChannels, held);
      fail(false);
      await w.show(true);
      fail(true);
      await w.c.read(ageGateProvider.notifier).load();
      expect(w.gate.showNsfwChannels, isTrue);
      expect(w.gate.hiddenChannels, isEmpty);
      w.c.dispose();
      await tester.pump(const Duration(minutes: 1));
    });
  }

  testWidgets('not even the marks will read: no channel speaks, and the counts '
      'come once they do', (tester) async {
    final w = World();
    w.server.unread.addAll({'dark': 4, 'photos': 3});
    w.server
      ..failHidden = true
      ..failChannels = true;
    await expectLater(w.open(), throwsA(anything));
    await tester.pump();
    w.event(message('dark'));
    w.event(message('photos', id: 'm2'));
    expect(w.c.read(unreadProvider).channelUnreadCounts, isEmpty);
    w.server
      ..failHidden = false
      ..failChannels = false;
    // No event asks for it: it is read again by itself.
    await tester.pump(const Duration(seconds: 5));
    await tester.pump();
    expect(w.gate.hiddenChannels, {kDark, kLounge});
    expect(w.c.read(unreadProvider).channelUnreadCounts,
        {'$kServerId1:photos': 3});
    w.c.dispose();
    await tester.pump(const Duration(minutes: 1));
  });

  testWidgets('a server just joined whose marks will not read hides them',
      (tester) async {
    final w = World();
    w.server.marked.clear();
    await w.open();
    w.server
      ..marked.add('dark')
      ..failHidden = true;
    w.event(const NetworkEvent.serverJoined(
        serverId: kServerId1, name: 'x', quiet: true, fromSibling: false));
    await turns();
    expect(w.gate.hidesChannel(kServerId1, 'dark'), isTrue);
    w.c.dispose();
    await tester.pump(const Duration(minutes: 1));
  });

  testWidgets('a gate that closes turns the switch off, and opening it again '
      'brings no channel back', (tester) async {
    final w = World();
    w.server.showsNsfw = true;
    await w.open(mode: AgeGateMode.phoneRemote);
    expect(w.listed, contains('dark'), reason: 'control');
    w.server.closeGate();
    w.event(const NetworkEvent.ageGateChanged(allowed: false));
    await turns();
    expect((w.gate.allowedHere, w.gate.showNsfwChannels), (false, false));
    expect(w.listed, ['general', 'photos']);
    w.server.allowsNsfw = true;
    w.event(const NetworkEvent.ageGateChanged(allowed: true));
    await turns();
    expect((w.gate.allowedHere, w.gate.showNsfwChannels), (true, false));
    expect(w.listed, ['general', 'photos']);
    w.c.dispose();
    await tester.pump(const Duration(minutes: 1));
  });

  test('a read of one server never undoes a newer one, nor another server',
      () async {
    final w = World();
    await w.open();
    expect(w.gate.hiddenChannels, {kDark, kLounge});
    w.server.marked.remove('dark');
    await w.c.read(ageGateProvider.notifier).loadChannels(kServerId1);
    expect(w.gate.hiddenChannels, {kLounge});
    final same = w.gate.hiddenChannels;
    await w.c.read(ageGateProvider.notifier).loadChannels();
    expect(identical(w.gate.hiddenChannels, same), isTrue);
    w.c.dispose();
  });

  testWidgets('the page under a channel says why it went, once and only then',
      (tester) async {
    await tester.pumpWidget(MaterialApp(
        theme: HollowThemeData.dark(),
        navigatorKey: hollowNavigatorKey,
        home: const SizedBox()));
    final server = OptinServer();
    OptinApi.use(server);
    const before = ChannelInfo(channelId: 'c', name: 'after-dark');
    final now = before.copyWith(nsfw: true, nsfwHidden: true, meCanSee: false);
    Future<List<String>> said(AgeGateState gate,
        {ChannelInfo? was = before, ChannelInfo? is_, int times = 1}) async {
      final c = ProviderContainer(
          overrides: [ageGateProvider.overrideWith(() => FixedGate(gate))]);
      server.logged.clear();
      final toasts = <String>[];
      for (var i = 0; i < times; i++) {
        sayChannelHidden(c.read, before: was, now: is_ ?? now);
        await tester.pump(const Duration(milliseconds: 300));
        toasts.addAll([
          for (final t in [channelMarkedText('after-dark'), kChannelHiddenText])
            if (find.text(t).evaluate().isNotEmpty) t,
        ]);
      }
      expect(server.logged, hasLength(toasts.isEmpty ? 0 : 1));
      await tester.pump(const Duration(seconds: 10));
      await tester.pump(const Duration(seconds: 1));
      c.dispose();
      return toasts.toSet().toList();
    }

    expect(await said(gOpen, times: 3), [channelMarkedText('after-dark')]);
    expect(await said(gLocked, times: 3), [kChannelHiddenText]);
    expect(await said(gOpen, was: now), isEmpty,
        reason: 'their own switch turned off');
    expect(await said(gOpen, is_: before.copyWith(meCanSee: false)), isEmpty,
        reason: 'lost access is not a mark');
  });

  test('the raw channel lists are read only where every channel belongs', () {
    // Each reads hidden channels on purpose: it filters them itself, manages the
    // server, or looks up a channel already on screen.
    const allowed = {
      'core/age_gate.dart',
      'core/providers/afk_room_provider.dart',
      'core/providers/seat_notice_provider.dart',
      'core/providers/archive_provider.dart',
      'core/providers/channel_provider.dart',
      'core/providers/event_provider.dart',
      'core/providers/hidden_channels_provider.dart',
      'core/providers/system_notification_provider.dart',
      'core/providers/voice_channel_provider.dart',
      'core/providers/channel_navigation.dart',
      'ui/dialogs/export_archive_dialog.dart',
      'ui/mobile/mobile_chat_route.dart',
      'ui/mobile/mobile_server_settings_route.dart',
      'ui/mobile/mobile_shell.dart',
      'ui/mobile/server/mobile_server_channels.dart',
      'ui/mobile/server/mobile_server_navigation.dart',
      'ui/mobile/tabs/mobile_chats_tab.dart',
      'ui/server_settings/afk_room_setting.dart',
      'ui/server_settings/pages/channels_page.dart',
      'ui/server_settings/pages/labels_page.dart',
      'ui/server_settings/pages/lost_devices_page.dart',
      'ui/server_settings/pages/notifications_page.dart',
      'ui/server_settings/pages/profile_page.dart',
      'ui/server_settings/server_settings_place.dart',
      'ui/settings/category_bulk_access_dialog.dart',
      'ui/settings/manage_member_dialog.dart',
      'ui/settings/notification_settings_section.dart',
      'ui/settings/server_template.dart',
      'ui/settings/storage_section.dart',
      'ui/shell/bottom_bar.dart',
      // Names only the rooms the node answered with, hidden ones left out.
      'ui/shell/voice_move.dart',
      'ui/shell/channel_context_menus.dart',
      'ui/shell/hollow_shell.dart',
      'ui/shell/server_context_menus.dart',
      'ui/shell/server_strip.dart',
      'ui/shell/voice_channel_panel.dart',
    };
    final raw = RegExp(
        r'getServerChannels\(|fetchChannels\(|\bserverChannelsProvider\(|channelListProvider(\)|\s*\.select)');
    final found = <String>{};
    for (final f in Directory('lib/src').listSync(recursive: true)) {
      if (f is! File || !f.path.endsWith('.dart')) continue;
      final path = f.path.replaceAll(r'\', '/').substring('lib/src/'.length);
      if (path.startsWith('rust/')) continue;
      final code = f.readAsStringSync().replaceAll(RegExp(r'//.*'), '');
      if (raw.hasMatch(code)) found.add(path);
    }
    expect(found.difference(allowed), isEmpty,
        reason: 'read shownServerChannelsProvider or visibleChannelsProvider, '
            'or say here why every channel belongs');
    expect(allowed.difference(found), isEmpty, reason: 'stale entries');
  });
}
