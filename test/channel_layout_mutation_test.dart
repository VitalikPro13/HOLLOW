import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/models/channel_layout.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';

/// Contract tests for the ONE channel-layout mutation path (issue #61).
///
/// Every layout edit — the sidebar's category menu, the Channels settings
/// editor — goes through [ChannelLayoutNotifier.mutate]. Three properties make
/// that path correct, and all three were bugs before it existed:
///
///  1. The mutator sees a NORMALISED layout. Appending a category to a server
///     whose layout was `[]` used to write "one category, no channels", which
///     the sidebar drew as an empty category while the settings editor drew
///     every channel nested under it.
///  2. State is published BEFORE the FFI. `update_channel_layout` only queues
///     a CRDT op, so a read-back returns the previous value.
///  3. A reload cannot stomp a fresh local write. Server events call
///     `loadForServer` constantly, and the DB still holds the pre-write layout
///     for as long as the op is queued.
///
/// These run with no FFI: the bridge is uninitialised, so the write throws and
/// the reload fails, which is exactly the hostile case the guards must survive.
void main() {
  /// Two channels whose alphabetical order is the REVERSE of their map order,
  /// so a test can tell "sorted by name" from "whatever order the map had".
  Map<String, ChannelInfo> channels() => {
        'id-beta': const ChannelInfo(channelId: 'id-beta', name: 'beta'),
        'id-alpha': const ChannelInfo(channelId: 'id-alpha', name: 'alpha'),
      };

  /// 'srv' open, with its channels and an empty stored layout read.
  ProviderContainer container() {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    c
        .read(channelListProvider.notifier)
        .setChannels(channels(), serverId: 'srv');
    c.read(channelLayoutProvider.notifier).setLayout('[]', serverId: 'srv');
    return c;
  }

  test('the mutator receives every channel, in sidebar order', () {
    final c = container();
    final notifier = c.read(channelLayoutProvider.notifier);

    List<LayoutItem>? seen;
    notifier.mutate('srv', (layout) {
      seen = List.of(layout);
      return layout;
    });

    expect(seen, isNotNull);
    expect(seen!.whereType<ChannelItem>().map((i) => i.channelId).toList(),
        ['id-alpha', 'id-beta'],
        reason: 'an empty stored layout must still present both channels, '
            'sorted by name the way the sidebar renders unplaced channels');
  });

  test('a new category lands at the bottom and starts empty', () {
    final c = container();
    final notifier = c.read(channelLayoutProvider.notifier);

    notifier.mutate('srv', (layout) => layout..add(const CategoryItem('New')));

    final items = parseLayoutJson(c.read(channelLayoutProvider));
    expect(items.length, 3);
    expect(items.last, isA<CategoryItem>(),
        reason: 'appending to a normalised layout puts the category AFTER '
            'every channel, so it cannot appear to swallow them');
  });

  test('state is published synchronously, before the write can land', () {
    final c = container();
    final notifier = c.read(channelLayoutProvider.notifier);

    notifier.mutate('srv', (layout) => layout..add(const CategoryItem('Instant')));

    expect(c.read(channelLayoutProvider), contains('Instant'),
        reason: 'the optimistic publish must not wait on the FFI');
  });

  test('a reload during the pending window cannot stomp the write', () async {
    final c = container();
    final notifier = c.read(channelLayoutProvider.notifier);

    notifier.mutate('srv', (layout) => layout..add(const CategoryItem('Survives')));
    final afterWrite = c.read(channelLayoutProvider);

    // What a server event does. With no bridge this resolves to '[]', which is
    // precisely the stale value that used to overwrite the local edit.
    await notifier.loadForServer('srv');

    expect(c.read(channelLayoutProvider), afterWrite,
        reason: 'the pending-write guard must hold the local layout');
  });

  test('a reload for a DIFFERENT server is not blocked by the guard', () async {
    final c = container();
    final notifier = c.read(channelLayoutProvider.notifier);
    notifier.setLayout('[{"type":"category","name":"Old"}]', serverId: 'srv');

    notifier.mutate('srv', (layout) => layout..add(const CategoryItem('Mine')));

    // Switching to another server must still be able to load, or the sidebar
    // would show the previous server's layout.
    await notifier.loadForServer('other-srv');
    expect(c.read(channelLayoutProvider), '[]',
        reason: 'the guard is scoped to the server that was written');
  });

  test('setLayout for the SAME server cannot undo a pending write', () {
    final c = container();
    final notifier = c.read(channelLayoutProvider.notifier);

    notifier.mutate('srv', (layout) => layout..add(const CategoryItem('Mine')));
    final afterWrite = c.read(channelLayoutProvider);

    // Every setLayout caller is a "navigate to server X" flow that just read
    // the DB. For the server we are mid-write on, that read is stale by
    // construction — landing it is what made a new category jump back to the
    // top and re-swallow every channel after a server switch.
    notifier.setLayout('[{"type":"category","name":"Stale"}]', serverId: 'srv');

    expect(c.read(channelLayoutProvider), afterWrite);
  });

  test('setLayout for a DIFFERENT server applies and ends the guard', () async {
    final c = container();
    final notifier = c.read(channelLayoutProvider.notifier);

    notifier.mutate('srv', (layout) => layout..add(const CategoryItem('Mine')));

    // Switching away must always win, or the sidebar would show the previous
    // server's layout.
    notifier.setLayout('[{"type":"category","name":"Other"}]',
        serverId: 'other-srv');
    expect(c.read(channelLayoutProvider), contains('Other'));

    await notifier.loadForServer('srv');
    expect(c.read(channelLayoutProvider), '[]',
        reason: 'the guard ended when we left the server that was written');
  });

  test('a pending write is never reconciled from the DB behind our back',
      () async {
    final c = container();
    final notifier = c.read(channelLayoutProvider.notifier);

    notifier.mutate('srv', (layout) => layout..add(const CategoryItem('Kept')));
    final afterWrite = c.read(channelLayoutProvider);

    // Past the guard window. The state we published IS what we wrote, so the
    // DB can only be equal to it or behind it; a timer that re-read would only
    // ever be able to make this worse.
    await Future<void>.delayed(const Duration(milliseconds: 1800));

    expect(c.read(channelLayoutProvider), afterWrite);
  });

  test('normalisation drops channels that no longer exist', () {
    final c = container();
    final notifier = c.read(channelLayoutProvider.notifier);
    notifier.setLayout(
        '[{"type":"channel","channel_id":"id-alpha"},'
        '{"type":"channel","channel_id":"deleted-id"}]',
        serverId: 'srv');

    notifier.mutate('srv', (layout) => layout);

    final ids = parseLayoutJson(c.read(channelLayoutProvider))
        .whereType<ChannelItem>()
        .map((i) => i.channelId)
        .toList();
    expect(ids, ['id-alpha', 'id-beta']);
    expect(ids, isNot(contains('deleted-id')));
  });

  // A write reaches every member of the server it names, so what it edits must be
  // that server's: split view once wrote the left server's list into the right one.
  group("a write is refused unless both the list and the layout are the server's",
      () {
    const town = '[{"type":"category","name":"Town"}]';
    for (final (what, set) in <(String, void Function(ProviderContainer))>[
      (
        "another server's list",
        (c) => c
            .read(channelListProvider.notifier)
            .setChannels(channels(), serverId: 'other')
      ),
      (
        "another server's layout",
        (c) => c
            .read(channelLayoutProvider.notifier)
            .setLayout(town, serverId: 'other')
      ),
      ('a cleared list', (c) => c.read(channelListProvider.notifier).clear()),
      ('a cleared layout', (c) => c.read(channelLayoutProvider.notifier).clear()),
      ('a list never read', (c) => c.invalidate(channelListProvider)),
      ('a layout never read', (c) => c.invalidate(channelLayoutProvider)),
    ]) {
      test(what, () {
        final c = container();
        set(c);
        final before = c.read(channelLayoutProvider);
        var ran = false;
        expect(
            () => c.read(channelLayoutProvider.notifier).mutate('srv', (l) {
                  ran = true;
                  return l;
                }),
            throwsA(isA<FriendlyException>()));
        expect(ran, isFalse);
        expect(c.read(channelLayoutProvider), before);
      });
    }

    test('and it says whether trying again can help', () {
      Matcher says(String text) => throwsA(
          isA<FriendlyException>().having((e) => e.message, 'message', text));
      final c = container();
      final notifier = c.read(channelLayoutProvider.notifier);
      final list = c.read(channelListProvider.notifier);
      // On its way: the read failed or has not ended.
      list.clear();
      list.loadForServer('srv');
      expect(() => notifier.mutate('srv', (l) => l), says(kChannelsNotLoaded));
      // Another server was opened under the dialog, or a direct message.
      list.setChannels(channels(), serverId: 'other');
      expect(() => notifier.mutate('srv', (l) => l), says(kChannelListGone));
      list.setChannels(channels(), serverId: 'srv');
      notifier.setLayout(town, serverId: 'other');
      expect(() => notifier.mutate('srv', (l) => l), says(kChannelListGone));
      notifier.clear();
      list.clear();
      expect(() => notifier.mutate('srv', (l) => l), says(kChannelListGone));
    });

    test('a layout that could not be read is not an empty one', () async {
      final c = container();
      final notifier = c.read(channelLayoutProvider.notifier);
      notifier.setLayout(town, serverId: 'other');
      await notifier.loadForServer('srv');
      expect(() => notifier.mutate('srv', (l) => l),
          throwsA(isA<FriendlyException>()));
    });

    test('a failed re-read keeps the layout we hold', () async {
      final c = container();
      final notifier = c.read(channelLayoutProvider.notifier);
      notifier.setLayout(town, serverId: 'srv');
      await notifier.loadForServer('srv');
      expect(c.read(channelLayoutProvider), town);
    });
  });

  test('a row left out keeps the places of the rows below it', () {
    final base = parseLayoutJson('[{"type":"category","name":"One"},'
        '{"type":"channel","channel_id":"id-alpha"},'
        '{"type":"category","name":"Two"},'
        '{"type":"channel","channel_id":"id-beta"}]');
    final rows = shownLayout(
        base, channels(), {'id-beta': channels()['id-beta']!});
    expect([
      for (final r in rows)
        (r.index, r.item is CategoryItem ? 'category' : 'channel')
    ], [
      (0, 'category'),
      (2, 'category'),
      (3, 'channel'),
    ]);
  });

  // The two properties the SIDEBAR depends on. It renders the effective layout
  // rather than the stored one, and these say why it has to.

  test('everything below a trailing category is inside it', () {
    // The bug this pins down: the sidebar used to draw the stored layout and
    // then append the channels missing from it, outside the loop that tracks
    // the current category. A channel drawn directly under a category was
    // therefore not IN it, so collapsing the category left the channel on
    // screen. Normalisation says it is in it; the sidebar now agrees.
    final effective = effectiveLayoutFrom(
        parseLayoutJson('[{"type":"category","name":"Cat"}]'), channels());

    expect(effective.first, isA<CategoryItem>());
    expect(effective.skip(1).whereType<ChannelItem>().map((i) => i.channelId),
        ['id-alpha', 'id-beta'],
        reason: 'a category at the end of the layout owns every channel that '
            'follows it, and unplaced channels follow it');
  });

  test('a dangling channel id shifts the categories after it', () {
    // Categories are edited by INDEX, and every menu action resolves that
    // index against the NORMALISED layout. Normalisation drops a reference to
    // a channel that no longer exists, so an index taken from the stored
    // layout points one item too far to the right. Rendering from the stored
    // layout and editing against the normalised one is a silent mis-edit.
    final stored = parseLayoutJson('[{"type":"channel","channel_id":"gone"},'
        '{"type":"category","name":"Cat"}]');

    expect(stored.indexWhere((i) => i is CategoryItem), 1);
    expect(
        effectiveLayoutFrom(stored, channels())
            .indexWhere((i) => i is CategoryItem),
        0,
        reason: 'whoever renders the category must render the layout its '
            'index will be resolved against');
  });
}
