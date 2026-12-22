/// Opt-in channels (#137): a cosmetic label on a channel's gate lets anyone in.
/// The Labels page says which channels each label opens, a flip from Access to
/// Cosmetic names them before it saves, clearing a gate never opens it wider,
/// and Profile joins and leaves them with one switch per label.
library;

import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/core/label_channels.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_chip.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/mobile/mobile_channel_actions.dart';
import 'package:hollow/src/ui/server_settings/pages/profile_page.dart';
import 'package:hollow/src/ui/settings/category_bulk_access_dialog.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/shell/channel_context_menus.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import '../helpers/optin_server.dart';
import '../helpers/test_data.dart';

Finder _chip(String label) =>
    find.byWidgetPredicate((w) => w is HollowChip && w.label == label);

/// The row titled [title], and the switch in it.
Finder _row(String title) =>
    find.byWidgetPredicate((w) => w is SettingsRow && w.title == title);
Finder _switch(String title) =>
    find.descendant(of: _row(title), matching: find.byType(HollowToggle));
String? _line(WidgetTester tester, String title) =>
    tester.widget<SettingsRow>(_row(title)).subtitle;
bool _on(WidgetTester tester, String title) =>
    tester.widget<HollowToggle>(_switch(title)).value;

/// Pumps [seconds], a tenth at a time, and returns every toast line seen.
Future<Set<String>> _toasts(WidgetTester tester, int seconds) async {
  final said = <String>{};
  for (var i = 0; i < seconds * 10; i++) {
    await tester.pump(const Duration(milliseconds: 100));
    for (final e in find.textContaining(RegExp('(Memes|Games)( |\\.)')).evaluate()) {
      said.add((e.widget as Text).data!);
    }
  }
  return said;
}

void main() {
  test('a label opens a channel once, and a voice channel has no posting gate',
      () {
    ChannelInfo channel(String name, ChannelType type,
            {List<String> see = const []}) =>
        ChannelInfo(
            channelId: name,
            name: name,
            channelType: type,
            visibilityLabels: see,
            postingLabels: const ['fun']);
    final opens = LabelChannels.of('fun', [
      channel('lounge', ChannelType.voice),
      channel('both', ChannelType.text, see: ['fun']),
      channel('news', ChannelType.text),
    ]);
    expect([for (final c in opens.see) c.name], ['both']);
    expect([for (final c in opens.post) c.name], ['news']);
  });

  test('the number a refused pick names is the one Rust enforces', () {
    final limits =
        File('rust/hollow_core/src/crdt/limits.rs').readAsStringSync();
    final cap = RegExp(r'MAX_SELF_REMEMBERED_LABELS: usize = (\d+);')
        .firstMatch(limits)!
        .group(1);
    expect('$kLabelsAMemberCanPick', cap);
  });

  group('Profile', () {
    testWidgets('a label that opens channels is a switch naming them',
        (tester) async {
      await pumpOptinPage(tester, optinServer()..mine.add('games'),
          ServerSettingsPage.profile);
      expect(find.text('Opt-in channels'), findsOneWidget);
      expect(find.textContaining('Others see the label on your profile.'),
          findsOneWidget);
      expect(_line(tester, 'Games'), 'You see #games and #raid-planning');
      expect(_line(tester, 'Memes'), 'Opens #memes');
      expect(_line(tester, 'Artist'), 'Lets you post in #gallery');
      expect(_on(tester, 'Games'), isTrue);
      expect(_on(tester, 'Memes'), isFalse);
      expect(
          tester.getTopLeft(find.text('Opt-in channels')).dy,
          lessThan(tester.getTopLeft(find.text('Your labels')).dy));
      // One place each: a switch is not a chip too.
      expect(_chip('Games'), findsNothing);
      expect(_chip('Night owl'), findsOneWidget);
    });

    testWidgets('a channel staff keep closed is never named', (tester) async {
      await pumpOptinPage(tester, optinServer(), ServerSettingsPage.profile);
      // Staff opens #mod-room, and Night owl only lets people post there.
      expect(find.textContaining('mod-room'), findsNothing);
      expect(_row('Staff'), findsNothing);
      expect(_row('Night owl'), findsNothing);
      expect(_chip('Staff'), findsOneWidget);
    });

    testWidgets('the switch picks the label at once, and drops it',
        (tester) async {
      final server = optinServer();
      final c =
          await pumpOptinPage(tester, server, ServerSettingsPage.profile);
      await tester.tap(_switch('Memes'));
      await tester.pump();
      expect(_on(tester, 'Memes'), isTrue);
      expect(server.calls, ['assign memes']);
      await optinUpdated(tester, c);
      expect(_line(tester, 'Memes'), 'You see #memes');
      await tester.tap(_switch('Memes'));
      await tester.pump();
      expect(_on(tester, 'Memes'), isFalse);
      expect(_line(tester, 'Memes'), 'You see #memes',
          reason: 'the channel is closing, so "already" would be wrong');
      expect(server.calls, ['assign memes', 'unassign memes']);
      await optinUpdated(tester, c);
      expect(c.read(visibleChannelsProvider).keys, isNot(contains('memes')));
      await tester.pump(const Duration(seconds: 5));
    });

    testWidgets('someone who gets in anyway is not promised a change',
        (tester) async {
      final server = optinServer(role: 'admin')..mine.addAll(['games', 'art']);
      await pumpOptinPage(tester, server, ServerSettingsPage.profile);
      expect(_line(tester, 'Memes'), 'You already see #memes');
      // The switch on says what is so, never that the label does it.
      expect(_line(tester, 'Games'), 'You see #games and #raid-planning');
      expect(_line(tester, 'Artist'), 'You can post in #gallery');
      server.mine.remove('art');
      await optinUpdated(tester,
          ProviderScope.containerOf(tester.element(_row('Artist'))));
      expect(_line(tester, 'Artist'), 'You can already post in #gallery');
      expect(find.textContaining('leave them'), findsNothing);
    });

    testWidgets('a pick the server refused goes back and says so',
        (tester) async {
      final server = optinServer()..refuseWrites = true;
      await pumpOptinPage(tester, server, ServerSettingsPage.profile);
      await tester.tap(_switch('Memes'));
      await tester.pump();
      expect(_on(tester, 'Memes'), isTrue);
      final said = await _toasts(tester, 5);
      expect(_on(tester, 'Memes'), isFalse);
      expect(said.single, startsWith("Couldn't pick Memes."));
      expect(said.single, contains('at most 12 different labels'));
      expect(said.single, contains('ones you dropped count too'));
      expect(said.single, contains('Staff can still give it to you.'));
      await tester.pump(const Duration(seconds: 10));
    });

    testWidgets('a label staff must take off says that, not the limit',
        (tester) async {
      final server = optinServer()
        ..mine.add('memes')
        ..refuseWrites = true;
      await pumpOptinPage(tester, server, ServerSettingsPage.profile);
      await tester.tap(_switch('Memes'));
      expect(await _toasts(tester, 5),
          {"Couldn't take Memes off. Staff can do that for you."});
      expect(_on(tester, 'Memes'), isTrue);
      await tester.pump(const Duration(seconds: 10));
    });

    testWidgets('a refused chip under Your labels says so too', (tester) async {
      final server = optinServer()
        ..channels.remove('memes')
        ..refuseWrites = true;
      await pumpOptinPage(tester, server, ServerSettingsPage.profile);
      await tester.tap(_chip('Memes'));
      expect(await _toasts(tester, 5), hasLength(1));
      expect(tester.widget<HollowChip>(_chip('Memes')).selected, isFalse);
      await tester.pump(const Duration(seconds: 10));
    });

    testWidgets('a slow pick stays on and raises no alarm', (tester) async {
      final server = optinServer()..slowWrites = true;
      final c =
          await pumpOptinPage(tester, server, ServerSettingsPage.profile);
      await tester.tap(_switch('Memes'));
      expect(await _toasts(tester, 12), isEmpty);
      expect(_on(tester, 'Memes'), isTrue, reason: 'nobody said no');
      server.landSlow();
      await optinUpdated(tester, c);
      expect(await _toasts(tester, 30), isEmpty);
      expect(_on(tester, 'Memes'), isTrue);
      expect(_line(tester, 'Memes'), 'You see #memes');
    });

    testWidgets('one refusal does not blame a pick that landed',
        (tester) async {
      final server = optinServer();
      final c =
          await pumpOptinPage(tester, server, ServerSettingsPage.profile);
      await tester.tap(_switch('Games'));
      // Apart, so a toast about Games would not vanish under the next one.
      await tester.pump(const Duration(milliseconds: 500));
      server.refuseWrites = true;
      await tester.tap(_switch('Memes'));
      await tester.pump();
      await optinUpdated(tester, c);
      expect((await _toasts(tester, 5)).single, contains('Memes'));
      expect(_on(tester, 'Games'), isTrue);
      expect(_on(tester, 'Memes'), isFalse);
      await tester.pump(const Duration(seconds: 10));
    });

    testWidgets('a pick with no answer at all goes back and says so',
        (tester) async {
      final server = optinServer()..slowWrites = true;
      await pumpOptinPage(tester, server, ServerSettingsPage.profile);
      await tester.tap(_switch('Memes'));
      expect(await _toasts(tester, 40),
          {"Memes isn't saved yet. Check again in a moment."});
      expect(_on(tester, 'Memes'), isFalse);
      await tester.pump(const Duration(seconds: 10));
    });

    testWidgets('an older write that fails late leaves a newer tap alone',
        (tester) async {
      final server = optinServer()..slowWrites = true;
      await pumpOptinPage(tester, server, ServerSettingsPage.profile);
      final first = server.holdWrite = Completer<void>();
      await tester.tap(_switch('Memes'));
      await tester.pump();
      await tester.tap(_switch('Memes'));
      await tester.pump();
      await tester.tap(_switch('Memes'));
      await tester.pump();
      expect(server.calls, ['assign memes', 'unassign memes', 'assign memes']);
      first.completeError('Node is not running');
      await settle(tester);
      expect(_on(tester, 'Memes'), isTrue);
      await tester.pump(const Duration(seconds: 40));
      await tester.pump(const Duration(seconds: 10));
    });

    testWidgets('an older check that answers late leaves a newer tap alone',
        (tester) async {
      final server = optinServer();
      final c =
          await pumpOptinPage(tester, server, ServerSettingsPage.profile);
      await tester.tap(_switch('Memes'));
      await optinUpdated(tester, c);
      final read = server.holdMembers = Completer<void>();
      await tester.pump(const Duration(seconds: 3));
      server.slowWrites = true;
      await tester.tap(_switch('Memes'));
      await tester.pump();
      expect(_on(tester, 'Memes'), isFalse);
      read.complete();
      await settle(tester);
      expect(_on(tester, 'Memes'), isFalse);
      server.landSlow();
      await optinUpdated(tester, c);
      await tester.pump(const Duration(seconds: 5));
    });

    testWidgets('a failed write flips back and says so', (tester) async {
      final server = optinServer()..failWrites = true;
      await pumpOptinPage(tester, server, ServerSettingsPage.profile);
      await tester.tap(_switch('Memes'));
      await settle(tester);
      expect(_on(tester, 'Memes'), isFalse);
      expect(find.textContaining('starting up'), findsOneWidget);
      await tester.pump(const Duration(seconds: 5));
    });

    testWidgets('a pick made on another device shows here', (tester) async {
      final server = optinServer();
      final c =
          await pumpOptinPage(tester, server, ServerSettingsPage.profile);
      server.mine.add('memes');
      await optinUpdated(tester, c);
      expect(_on(tester, 'Memes'), isTrue);
    });

    testWidgets('no opt-in channels, no section', (tester) async {
      final server = optinServer()
        ..channels.removeWhere((id, _) => id != 'general' && id != 'mods');
      await pumpOptinPage(tester, server, ServerSettingsPage.profile);
      expect(find.text('Opt-in channels'), findsNothing);
      expect(_chip('Games'), findsOneWidget);
    });

    testWidgets('channels that will not load leave the labels usable',
        (tester) async {
      final server = optinServer()..failChannels = true;
      await pumpOptinPage(tester, server, ServerSettingsPage.profile);
      expect(find.text('Opt-in channels'), findsNothing);
      expect(_chip('Games'), findsOneWidget);
    });

    testWidgets('the phone switches a label of a server that is not selected',
        (tester) async {
      final server = optinServer();
      final c = await pumpOptinPage(tester, server, ServerSettingsPage.profile,
          phone: true);
      expect(_line(tester, 'Memes'), 'Opens #memes');
      await tester.tap(_switch('Memes'));
      await optinUpdated(tester, c);
      expect(_on(tester, 'Memes'), isTrue);
      expect(server.mine, contains('memes'));
      await tester.pump(const Duration(seconds: 5));
    });
  });

  group('Labels', () {
    testWidgets('a cosmetic label shows what it opens like an access one',
        (tester) async {
      final server = optinServer(role: 'owner');
      server.has['p_nova']!.addAll(['games', 'staff']);
      await pumpOptinPage(tester, server, ServerSettingsPage.labels);
      expect(_line(tester, 'Games'), 'Cosmetic · opens 2 channels · 1 member');
      expect(_line(tester, 'Memes'), 'Cosmetic · opens #memes · 0 members');
      expect(_line(tester, 'Artist'),
          'Cosmetic · posting in #gallery · 0 members');
      expect(_line(tester, 'Staff'), 'Access · opens 2 channels · 1 member');
    });

    Future<void> edit(WidgetTester tester, String label, String kind) async {
      final more = find.bySemanticsLabel('More for $label').first;
      await tester.ensureVisible(more);
      await settle(tester);
      await tester.tap(more);
      await settle(tester);
      await tester.tap(find.text('Edit'));
      await settle(tester);
      await tester.tap(_chip(kind));
      await settle(tester);
    }

    Future<void> rename(WidgetTester tester, String label, String name) async {
      final more = find.bySemanticsLabel('More for $label').first;
      await tester.ensureVisible(more);
      await settle(tester);
      await tester.tap(more);
      await settle(tester);
      await tester.tap(find.text('Edit'));
      await settle(tester);
      await tester.enterText(find.byType(TextField).last, name);
      await settle(tester);
    }

    testWidgets('renaming an open label asks nothing and keeps its kind',
        (tester) async {
      final server = optinServer(role: 'owner');
      await pumpOptinPage(tester, server, ServerSettingsPage.labels);
      await rename(tester, 'Memes', 'Jokes');
      await tester.tap(find.text('Save'));
      await settle(tester);
      expect(server.calls, ['update memes access=false']);
    });

    testWidgets('a label that became Access under the editor saves nothing yet',
        (tester) async {
      final server = optinServer(role: 'owner');
      final c = await pumpOptinPage(tester, server, ServerSettingsPage.labels);
      await rename(tester, 'Night owl', 'Owl');
      server.labels['owl'] =
          optinLabel('owl', 'Night owl', '#3B82F6', access: true);
      server.channel('vault', 'vault', see: ['owl']);
      await optinUpdated(tester, c);
      await tester.tap(find.text('Save'));
      await settle(tester);
      expect(server.calls, isEmpty);
      expect(find.textContaining('This is an access label now.'),
          findsOneWidget);
      expect(tester.widget<HollowChip>(_chip('Access')).selected, isTrue);
      // The rename alone leaves the new kind be, with nothing to ask.
      await tester.tap(find.text('Save'));
      await settle(tester);
      expect(server.calls, ['update owl access=true']);
    });

    testWidgets('making it cosmetic after all asks first', (tester) async {
      final server = optinServer(role: 'owner');
      final c = await pumpOptinPage(tester, server, ServerSettingsPage.labels);
      await rename(tester, 'Night owl', 'Owl');
      server.labels['owl'] =
          optinLabel('owl', 'Night owl', '#3B82F6', access: true);
      server.channel('vault', 'vault', see: ['owl']);
      await optinUpdated(tester, c);
      await tester.tap(_chip('Cosmetic'));
      await tester.tap(find.text('Save'));
      await settle(tester);
      expect(server.calls, isEmpty);
      await tester.tap(find.text('Save'));
      await settle(tester);
      expect(find.text('Let anyone into #vault?'), findsOneWidget);
      expect(server.calls, isEmpty);
    });

    testWidgets('a label deleted under the editor is not written back',
        (tester) async {
      final server = optinServer(role: 'owner');
      final c = await pumpOptinPage(tester, server, ServerSettingsPage.labels);
      await rename(tester, 'Night owl', 'Owl');
      server.labels.remove('owl');
      await optinUpdated(tester, c);
      await tester.tap(find.text('Save'));
      await settle(tester);
      expect(server.calls, isEmpty);
      expect(find.text('This label was deleted.'), findsOneWidget);
    });

    testWidgets("the row drops our own edit once it hid someone else's",
        (tester) async {
      final server = optinServer(role: 'owner');
      final c = await pumpOptinPage(tester, server, ServerSettingsPage.labels);
      await rename(tester, 'Night owl', 'Owl');
      await tester.tap(find.text('Save'));
      await settle(tester);
      // Another edit landed on top, so the store never shows ours.
      server.labels['owl'] =
          optinLabel('owl', 'Night owl', '#3B82F6', access: true);
      await optinUpdated(tester, c);
      server.calls.clear();
      await rename(tester, 'Owl', 'Owls');
      await tester.tap(find.text('Save'));
      await settle(tester);
      expect(server.calls, isEmpty);
      await tester.tap(find.text('Cancel'));
      await settle(tester);
      expect(_line(tester, 'Night owl'), startsWith('Access'));
    });

    for (final phone in [false, true]) {
      testWidgets(
          'Access to Cosmetic names its channels and waits for a yes '
          '(${phone ? 'phone' : 'desktop'})', (tester) async {
        final server = optinServer(role: 'owner');
        await pumpOptinPage(tester, server, ServerSettingsPage.labels,
            phone: phone);
        await edit(tester, 'Staff', 'Cosmetic');
        await tester.tap(find.text('Save'));
        await settle(tester);
        expect(server.calls, isEmpty, reason: 'nothing saves before the yes');
        expect(find.text('Let anyone into #mod-room and #raid-planning?'),
            findsOneWidget);
        expect(find.textContaining('older messages included'), findsOneWidget);

        await tester.tap(find.text('Cancel').last);
        await settle(tester);
        expect(server.calls, isEmpty);
        expect(find.text('Edit label'), findsOneWidget);

        await tester.tap(find.text('Save'));
        await settle(tester);
        await tester.tap(find.text('Make it cosmetic'));
        await settle(tester);
        expect(server.calls, ['update staff access=false']);
        expect(find.text('Edit label'), findsNothing);
      });
    }

    testWidgets('the question names every channel, however many', (tester) async {
      final server = optinServer(role: 'owner')..channels.clear();
      for (var i = 1; i <= 6; i++) {
        server.channel('s$i', 'staff-$i', see: ['staff']);
      }
      await pumpOptinPage(tester, server, ServerSettingsPage.labels);
      await edit(tester, 'Staff', 'Cosmetic');
      await tester.tap(find.text('Save'));
      await settle(tester);
      expect(find.text('Let anyone into #staff-1, #staff-2 and 4 more?'),
          findsOneWidget);
      expect(
          find.textContaining('#staff-1, #staff-2, #staff-3, #staff-4, '
              '#staff-5 and #staff-6'),
          findsOneWidget);
    });

    testWidgets('a posting gate is named too', (tester) async {
      final server = optinServer(role: 'owner')
        ..channels.clear()
        ..channel('news', 'news', post: ['staff']);
      await pumpOptinPage(tester, server, ServerSettingsPage.labels);
      await edit(tester, 'Staff', 'Cosmetic');
      await tester.tap(find.text('Save'));
      await settle(tester);
      expect(find.text('Let anyone who can see #news post there?'),
          findsOneWidget);
      expect(find.textContaining('post in #news if they can see it'),
          findsOneWidget);
      expect(find.textContaining('older messages'), findsNothing);
      expect(server.calls, isEmpty);
    });

    testWidgets('a flip saves nothing while its channels cannot be read',
        (tester) async {
      final server = optinServer(role: 'owner');
      await pumpOptinPage(tester, server, ServerSettingsPage.labels);
      server.failChannels = true;
      await edit(tester, 'Staff', 'Cosmetic');
      await tester.tap(find.text('Save'));
      await settle(tester);
      expect(server.calls, isEmpty);
      expect(find.text('Edit label'), findsOneWidget);
      // The error leaves Save usable.
      server.failChannels = false;
      await tester.tap(find.text('Save'));
      await settle(tester);
      expect(find.textContaining('Let anyone into'), findsOneWidget);
    });

    testWidgets('a label that opens nothing flips without a question',
        (tester) async {
      final server = optinServer(role: 'owner');
      server.channels.remove('mods');
      server.channels.remove('raids');
      await pumpOptinPage(tester, server, ServerSettingsPage.labels);
      await edit(tester, 'Staff', 'Cosmetic');
      await tester.tap(find.text('Save'));
      await settle(tester);
      expect(server.calls, ['update staff access=false']);
    });

    testWidgets('Cosmetic to Access says who keeps it', (tester) async {
      final server = optinServer(role: 'owner');
      server.has['p_nova']!.add('games');
      server.has['p_kestrel']!.add('games');
      await pumpOptinPage(tester, server, ServerSettingsPage.labels);
      await edit(tester, 'Games', 'Access');
      expect(find.textContaining('The 2 members who have it now keep it.'),
          findsOneWidget);
      await tester.tap(find.text('Save'));
      await settle(tester);
      expect(server.calls, ['update games access=true']);
    });

    testWidgets('deleting a label says which channels it stops opening',
        (tester) async {
      await pumpOptinPage(
          tester, optinServer(role: 'owner'), ServerSettingsPage.labels);
      await tester.tap(find.bySemanticsLabel('More for Memes').first);
      await settle(tester);
      await tester.tap(find.text('Delete'));
      await settle(tester);
      expect(find.textContaining('their way into #memes'), findsOneWidget);
    });
  });

  group('Channels', () {
    Future<(OptinServer, ProviderContainer)> openGames(
        WidgetTester tester) async {
      final server = optinServer(role: 'owner');
      final c =
          await pumpOptinPage(tester, server, ServerSettingsPage.channels);
      await tester
          .tap(find.textContaining('games', findRichText: true).first);
      await settle(tester);
      return (server, c);
    }

    testWidgets('an opt-in gate looks and reads unlike a staff one',
        (tester) async {
      final (_, _) = await openGames(tester);
      expect(tester.widget<HollowChip>(_chip('Games')).icon, LucideIcons.tag);
      expect(tester.widget<HollowChip>(_chip('Games')).semanticLabel,
          'Who can see #games, Games, opt-in');
      expect(_line(tester, 'Who can see it'),
          'Anyone can join by picking a label');
      await tester.tap(find.textContaining('mod-room', findRichText: true).first);
      await settle(tester);
      expect(tester.widget<HollowChip>(_chip('Staff')).icon,
          LucideIcons.shieldCheck);
      expect(_line(tester, 'Who can see it'), 'Only members staff gave a label');
      // Only staff see #mod-room, so its opt-in posting is not for "anyone".
      expect(_line(tester, 'Who can post'),
          'Anyone who can see it can post by picking a label');
    });

    testWidgets('taking the last label off closes the channel to admins',
        (tester) async {
      final (server, c) = await openGames(tester);
      await tester.tap(_chip('Games'));
      await settle(tester);
      await tester.tap(find.text('Labels…'));
      await settle(tester);
      await tester.tap(_chip('Games').last);
      await settle(tester);
      await tester.tap(find.text('Apply'));
      await settle(tester);
      // The Admin+ tier, which clears the labels in Rust: never the bare
      // clear, which would leave whatever tier lies under the gate.
      expect(server.calls, ['see games admin']);
      final now = c.read(channelListProvider)['games']!;
      expect(now.visibility, 'admin');
      expect(now.visibilityLabels, isEmpty);
    });

    testWidgets('an unchanged pick writes nothing', (tester) async {
      final (server, _) = await openGames(tester);
      await tester.tap(_chip('Games'));
      await settle(tester);
      await tester.tap(find.text('Labels…'));
      await settle(tester);
      await tester.tap(find.text('Apply'));
      await settle(tester);
      expect(server.calls, isEmpty);
    });

    testWidgets('a cosmetic label can be put on a gate', (tester) async {
      final (server, _) = await openGames(tester);
      await tester.tap(_chip('Games'));
      await settle(tester);
      await tester.tap(find.text('Labels…'));
      await settle(tester);
      await tester.tap(_chip('Memes'));
      await settle(tester);
      await tester.tap(find.text('Apply'));
      await settle(tester);
      expect(server.calls, ['see games labels=games,memes']);
    });
  });
  group('Outside settings', () {
    /// Opens the desktop channel menu or the phone sheet for #games.
    Future<(OptinServer, ProviderContainer)> open(WidgetTester tester,
        {required bool phone}) async {
      final server = optinServer(role: 'owner');
      OptinApi.use(server);
      final c = ProviderContainer(overrides: optinOverrides(server));
      addTearDown(c.dispose);
      c.read(selectedServerProvider.notifier).state = kServerId1;
      await c.read(channelListProvider.notifier).loadForServer(kServerId1);
      final games = c.read(channelListProvider)['games']!;
      await tester.pumpWidget(UncontrolledProviderScope(
        container: c,
        child: MaterialApp(
          theme: HollowThemeData.dark(),
          home: Scaffold(
            body: Consumer(
              builder: (context, ref, _) => TextButton(
                onPressed: () => phone
                    ? showMobileChannelActions(
                        context: context,
                        serverId: kServerId1,
                        channel: games,
                        canManage: true)
                    : showChannelTileMenu(
                        context: context,
                        ref: ref,
                        serverId: kServerId1,
                        channel: games,
                        canManage: true,
                        anchor: const Offset(100, 100)),
                child: const Text('open'),
              ),
            ),
          ),
        ),
      ));
      await tester.tap(find.text('open'));
      await settle(tester);
      return (server, c);
    }

    for (final phone in [false, true]) {
      final where = phone ? 'phone sheet' : 'right-click menu';
      testWidgets('the $where says opt-in and writes the picked labels',
          (tester) async {
        final (server, _) = await open(tester, phone: phone);
        expect(find.text('Opt-in'), findsOneWidget);
        await tester.tap(find.text('Visibility'));
        await settle(tester);
        await tester.tap(find.textContaining('Edit labels'));
        await settle(tester);
        await tester.tap(_chip('Memes'));
        await settle(tester);
        await tester.tap(find.text('Apply'));
        await settle(tester);
        expect(server.calls, ['see games labels=games,memes']);
      });

      testWidgets('the $where asks before a role replaces the labels',
          (tester) async {
        final (server, _) = await open(tester, phone: phone);
        await tester.tap(find.text('Visibility'));
        await settle(tester);
        await tester.tap(find.text('Everyone'));
        await settle(tester);
        expect(server.calls, isEmpty);
        await tester.tap(find.text('Open to everyone'));
        await settle(tester);
        expect(server.calls, ['see games everyone']);
      });

      testWidgets('the $where says so when the write fails', (tester) async {
        final (server, c) = await open(tester, phone: phone);
        server.failWrites = true;
        await tester.tap(find.text('Visibility'));
        await settle(tester);
        await tester.tap(find.textContaining('Edit labels'));
        await settle(tester);
        await tester.tap(_chip('Memes'));
        await settle(tester);
        await tester.tap(find.text('Apply'));
        await settle(tester);
        expect(find.textContaining(phone ? 'starting up' : 'Could not update'),
            findsOneWidget);
        expect(c.read(channelListProvider)['games']!.visibilityLabels,
            ['games']);
        await tester.pump(const Duration(seconds: 5));
      });
    }

    test('a category stamps labels, or admins once they are all off',
        () async {
      final server = optinServer(role: 'owner')
        ..channel('lounge', 'lounge', type: 'voice');
      OptinApi.use(server);
      final c = ProviderContainer(overrides: optinOverrides(server));
      addTearDown(c.dispose);
      await c.read(channelListProvider.notifier).loadForServer(kServerId1);
      Future<void> apply(CategoryBulkAccess access) => applyCategoryBulkAccess(
          read: c.read,
          serverId: kServerId1,
          channelIds: ['games', 'lounge'],
          access: access);
      await apply(const CategoryBulkAccess(
          changeVisibility: true,
          visMode: 'admin',
          visLabels: ['memes'],
          changePosting: true,
          postMode: 'moderator',
          postLabels: []));
      expect(server.calls, [
        'see games labels=memes',
        'post games moderator',
        'see lounge labels=memes',
      ]);
      server.calls.clear();
      await apply(const CategoryBulkAccess(
          changeVisibility: true,
          visMode: 'admin',
          visLabels: [],
          changePosting: false,
          postMode: 'everyone',
          postLabels: []));
      expect(server.calls, ['see games admin', 'see lounge admin']);
      expect(c.read(channelListProvider)['games']!.visibilityLabels, isEmpty);
    });
  });
}
