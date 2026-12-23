/// A layout read that a local write held back is made up when its guard ends:
/// another manager's edit in that time stayed hidden, and our next edit wrote the
/// old layout over theirs for everyone.
library;

import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/models/channel_layout.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/rust/frb_generated.dart';

/// A device's store: [saved] is what a read answers, category names only. A write
/// lands at once, or waits in [queued] while [busy] (the node has not got to it).
class _Store implements RustLibApi {
  final saved = <String, List<String>>{};
  final writes = <String>[];
  final queued = <void Function()>[];
  final slow = <String, Completer<void>>{};
  final reads = <String>[];
  bool busy = false;
  bool broken = false;

  void reset() {
    saved
      ..clear()
      ..['s'] = ['Town']
      ..['other'] = ['Cove'];
    writes.clear();
    queued.clear();
    slow.clear();
    reads.clear();
    busy = broken = false;
  }

  @override
  Future<String> crateApiCrdtGetChannelLayout({required String serverId}) async {
    reads.add(serverId);
    if (broken) throw 'Message store is not open';
    // Read first, answered later: what a slow read carries is already old.
    final answer =
        layoutToJson([for (final n in saved[serverId]!) CategoryItem(n)]);
    await slow[serverId]?.future;
    // Rust spells the same layout its own way.
    return ' $answer';
  }

  @override
  Future<void> crateApiCrdtUpdateChannelLayout(
      {required String serverId, required String layoutJson}) async {
    final names = [
      for (final i in parseLayoutJson(layoutJson)) (i as CategoryItem).name,
    ];
    writes.add(names.join(' '));
    void land() => saved[serverId] = names;
    busy ? queued.add(land) : land();
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

void main() {
  final store = _Store();
  setUpAll(() => RustLib.initMock(api: store));
  setUp(store.reset);

  /// The two notifiers an edit goes through, at the app's root or, like the right
  /// pane's, in a scope of their own.
  ({ProviderContainer c, ChannelLayoutNotifier layout}) open(
      {bool scoped = false}) {
    final root = ProviderContainer();
    addTearDown(root.dispose);
    var c = root;
    if (scoped) {
      c = ProviderContainer(parent: root, overrides: [
        channelListProvider.overrideWith(ChannelListNotifier.new),
        channelLayoutProvider.overrideWith(ChannelLayoutNotifier.new),
      ]);
      addTearDown(c.dispose);
    }
    c
        .read(channelListProvider.notifier)
        .setChannels(const <String, ChannelInfo>{}, serverId: 's');
    final layout = c.read(channelLayoutProvider.notifier)
      ..setLayout(layoutToJson(const [CategoryItem('Town')]), serverId: 's');
    return (c: c, layout: layout);
  }

  String shown(ProviderContainer c) => [
        for (final i in parseLayoutJson(c.read(channelLayoutProvider)))
          (i as CategoryItem).name,
      ].join(' ');

  void add(ChannelLayoutNotifier layout, String name) =>
      layout.mutate('s', (l) => l..add(CategoryItem(name)));

  const inGuard = Duration(milliseconds: 1400);
  const pastGuard = Duration(milliseconds: 200);
  const window = Duration(milliseconds: 1500);

  for (final scoped in [false, true]) {
    final where = scoped ? 'the right pane' : 'the open server';
    testWidgets("$where: another manager's edit within the guard shows when it "
        'ends, and our next edit keeps it', (tester) async {
      final (:c, :layout) = open(scoped: scoped);
      add(layout, 'Mine');
      store.saved['s'] = ['Town', 'Mine', 'Theirs'];
      layout.loadForServer('s');
      await tester.pump(inGuard);
      expect(shown(c), 'Town Mine', reason: 'the guard holds the reload back');
      await tester.pump(pastGuard);
      expect(shown(c), 'Town Mine Theirs');
      add(layout, 'Next');
      expect(store.writes.last, 'Town Mine Theirs Next');
      await tester.pump(const Duration(seconds: 4));
    });
  }

  testWidgets('with nothing held back the guard ends without a read',
      (tester) async {
    final (:c, :layout) = open();
    store.busy = true;
    add(layout, 'Mine');
    await tester.pump(const Duration(seconds: 5));
    expect(store.reads, isEmpty);
    expect(shown(c), 'Town Mine');
  });

  testWidgets('an edit the node has not saved yet is not undone by the read',
      (tester) async {
    final (:c, :layout) = open();
    store.busy = true;
    add(layout, 'Mine');
    layout.loadForServer('s');
    await tester.pump(inGuard + pastGuard);
    expect(store.reads, ['s'], reason: 'control: it read the old layout');
    expect(shown(c), 'Town Mine');
    // Ours is saved, then theirs, in the second window.
    store.queued.single();
    store.saved['s'] = [...store.saved['s']!, 'Theirs'];
    await tester.pump(window);
    expect(shown(c), 'Town Mine Theirs');
  });

  testWidgets('of two quick edits, the first one saved does not undo the second',
      (tester) async {
    final (:c, :layout) = open();
    add(layout, 'One');
    await tester.pump(const Duration(seconds: 1));
    store.busy = true;
    add(layout, 'Two');
    layout.loadForServer('s');
    await tester.pump(inGuard + pastGuard);
    expect(store.saved['s'], ['Town', 'One'], reason: 'control');
    expect(shown(c), 'Town One Two');
    store.queued.single();
    await tester.pump(window);
    expect(shown(c), 'Town One Two');
  });

  testWidgets('a layout another manager put back as it was still shows',
      (tester) async {
    final (:c, :layout) = open();
    add(layout, 'Mine');
    store.saved['s'] = ['Town'];
    layout.loadForServer('s');
    await tester.pump(const Duration(seconds: 8));
    expect(shown(c), 'Town');
  });

  testWidgets('a node seconds behind does not undo our edit, and our next one '
      'keeps it', (tester) async {
    final (:c, :layout) = open();
    store.busy = true;
    add(layout, 'Mine');
    layout.loadForServer('s');
    for (var i = 0; i < 4; i++) {
      await tester.pump(window);
      await tester.pump();
      expect(shown(c), 'Town Mine');
    }
    add(layout, 'Next');
    expect(store.writes.last, 'Town Mine Next');
    await tester.pump(const Duration(seconds: 10));
  });

  testWidgets('a made up read that fails or never answers is made up again',
      (tester) async {
    for (final fails in [true, false]) {
      store.reset();
      final (:c, :layout) = open();
      add(layout, 'Mine');
      store.saved['s'] = ['Town', 'Mine', 'Theirs'];
      layout.loadForServer('s');
      if (fails) {
        store.broken = true;
      } else {
        store.slow['s'] = Completer<void>();
      }
      await tester.pump(inGuard + pastGuard);
      expect(store.reads, ['s']);
      expect(shown(c), 'Town Mine');
      store.broken = false;
      store.slow.clear();
      await tester.pump(window);
      await tester.pump(window);
      expect(shown(c), 'Town Mine Theirs');
      await tester.pump(const Duration(seconds: 10));
    }
  });

  testWidgets('a read from before our edit, answered after the guard, does not '
      'undo it', (tester) async {
    final (:c, :layout) = open();
    final gate = store.slow['s'] = Completer<void>();
    layout.loadForServer('s');
    await tester.pump();
    store.slow.clear();
    add(layout, 'Mine');
    await tester.pump(inGuard + pastGuard);
    gate.complete();
    await tester.pump();
    await tester.pump();
    expect(shown(c), 'Town Mine');
    expect(store.reads, ['s', 's']);
  });

  testWidgets('a read on its way when the edit starts is made up too',
      (tester) async {
    final (:c, :layout) = open();
    store.saved['s'] = ['Town', 'Theirs'];
    final gate = store.slow['s'] = Completer<void>();
    layout.loadForServer('s');
    await tester.pump();
    add(layout, 'Mine');
    store.saved['s'] = ['Town', 'Mine', 'Later'];
    gate.complete();
    await tester.pump(inGuard);
    expect(shown(c), 'Town Mine');
    await tester.pump(pastGuard);
    expect(shown(c), 'Town Mine Later');
  });

  testWidgets('an edit that lands during the last read shows as well',
      (tester) async {
    final (:c, :layout) = open();
    add(layout, 'Mine');
    layout.loadForServer('s');
    final gate = store.slow['s'] = Completer<void>();
    await tester.pump(inGuard + pastGuard);
    expect(store.reads, ['s'], reason: 'control: the last read is on its way');
    store.saved['s'] = ['Town', 'Mine', 'Theirs'];
    layout.loadForServer('s');
    gate.complete();
    await tester.pump();
    await tester.pump();
    expect(shown(c), 'Town Mine Theirs');
  });

  testWidgets('a server no longer open is not read, and lands nowhere',
      (tester) async {
    final (:c, :layout) = open();
    add(layout, 'Mine');
    layout.loadForServer('s');
    final gate = store.slow['other'] = Completer<void>();
    layout.loadForServer('other');
    await tester.pump(const Duration(seconds: 4));
    expect(store.reads, ['other']);
    gate.complete();
    await tester.pump();
    expect(shown(c), 'Cove');
  });

  testWidgets('a server left during the last read does not come back',
      (tester) async {
    final (:c, :layout) = open();
    add(layout, 'Mine');
    layout.loadForServer('s');
    final gate = store.slow['s'] = Completer<void>();
    await tester.pump(inGuard + pastGuard);
    layout.setLayout(layoutToJson(const [CategoryItem('Cove')]),
        serverId: 'other');
    gate.complete();
    await tester.pump();
    expect(shown(c), 'Cove');
  });

  testWidgets('a layout built again during the guard is read at once',
      (tester) async {
    final (:c, :layout) = open();
    add(layout, 'Mine');
    c.invalidate(channelLayoutProvider);
    expect(c.read(channelLayoutProvider), '[]');
    c.read(channelLayoutProvider.notifier).loadForServer('s');
    await tester.pump();
    expect(shown(c), 'Town Mine');
    await tester.pump(const Duration(seconds: 4));
  });

  for (final (what, end) in <(String, void Function(ProviderContainer))>[
    ('cleared', (c) => c.read(channelLayoutProvider.notifier).clear()),
    ('disposed', (c) => c.dispose()),
    ('built again', (c) => c.invalidate(channelLayoutProvider)),
  ]) {
    testWidgets('a layout $what meanwhile is not read again', (tester) async {
      final c = ProviderContainer();
      c
          .read(channelListProvider.notifier)
          .setChannels(const <String, ChannelInfo>{}, serverId: 's');
      final layout = c.read(channelLayoutProvider.notifier)
        ..setLayout('[]', serverId: 's');
      add(layout, 'Mine');
      layout.loadForServer('s');
      end(c);
      if (what != 'disposed') expect(c.read(channelLayoutProvider), '[]');
      await tester.pump(const Duration(seconds: 4));
      expect(store.reads, isEmpty);
      if (what == 'disposed') return;
      expect(c.read(channelLayoutProvider), '[]');
      c.dispose();
    });
  }
}
