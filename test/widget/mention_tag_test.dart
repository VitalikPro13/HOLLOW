// The coloured "@name" tag in a message: the names a server's members go by
// for everyone, found by the rule the notifications follow (mention_names).
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/mention_names.dart';
import 'package:hollow/src/core/peer_id_label.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/message_text_parser.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

class _Profiles extends ProfileNotifier {
  @override
  Map<String, storage_api.UserProfile> build() => {
        kFriendPeerId1: const storage_api.UserProfile(
          peerId: kFriendPeerId1,
          displayName: 'Alice Smith',
          status: '',
          aboutMe: '',
          updatedAt: 0,
          twitchUsername: '',
          showcaseBoard: '',
          avatarFrame: '',
          avatarAnim: '',
          bannerAnim: '',
          supportCreds: '',
          nameColor: '',
          background: '',
        ),
      };
}

Future<List<String>> _tags(
    WidgetTester tester, String text, MemberNames? names) async {
  await tester.pumpWidget(MaterialApp(
    theme: HollowThemeData.dark(),
    home: Scaffold(
      body: Builder(
          builder: (context) =>
              buildMessageText(text, context, memberNames: names)),
    ),
  ));
  return [
    for (final t in tester.widgetList<Text>(find.byType(Text)))
      if (t.data?.startsWith('@') ?? false) t.data!,
  ];
}

void main() {
  testWidgets('whole names, any case, the longest first, as written',
      (tester) async {
    final names = MemberNames(const ['probe-g', 'probe-gx', 'Ann']);
    expect(await _tags(tester, 'hi @Probe-GX, x@Ann', names), ['@Probe-GX']);
    expect(
        await _tags(tester, 'hi @probe-gx', MemberNames(const ['probe-g'])),
        isEmpty);
    expect(await _tags(tester, '@everyone @ann', names), ['@everyone', '@ann']);
    expect(await _tags(tester, '@everyone @ann', null), ['@everyone']);
  });

  testWidgets('a tag shows inside bold, italic and beside a code block',
      (tester) async {
    final names = MemberNames(const ['Ann']);
    expect(await _tags(tester, '**hi @Ann** ~~@Ann~~ *@Ann*', names),
        ['@Ann', '@Ann', '@Ann']);
    expect(await _tags(tester, '@Ann ```\n@Ann\n``` @ann', names),
        ['@Ann', '@Ann', '@ann'],
        reason: 'the middle one is the code itself');
    // Underscores are word characters to the rule, so this one notifies nobody.
    expect(await _tags(tester, '_@Ann_', names), isEmpty);
  });

  testWidgets('our own nickname for someone names nobody in a message',
      (tester) async {
    setLocalNicknamesRef(const {kFriendPeerId1: 'Boss'});
    addTearDown(() => setLocalNicknamesRef(const {}));
    final c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      profileProvider.overrideWith(_Profiles.new),
      serverMembersProvider(kServerId1).overrideWith((_) async => const [
            crdt_api.MemberFfi(
              peerId: kFriendPeerId1,
              displayName: '12D3...abcd',
              role: 'member',
              nickname: 'Chief',
              twitchUsername: '',
              labels: [],
            ),
          ]),
    ]));
    addTearDown(c.dispose);
    await c.read(serverMembersProvider(kServerId1).future);
    final names = c.read(serverMemberNamesProvider(kServerId1));
    final short = shortPeerLabel(kFriendPeerId1);
    expect(
        await _tags(
            tester, '@Boss @alice smith @Chief @$short @12D3...abcd', names),
        ['@alice smith', '@Chief', '@$short', '@12D3...abcd']);
  });
}
