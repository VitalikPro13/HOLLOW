// e16-s7 (D05, A-S7-8): a quit or an update restart asks only while a file is
// still on its way to our storage node, always offers the anyway button, and
// goes ahead when Rust cannot say.
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/app_lock_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/saved_messages_provider.dart';
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/dialogs/storage_node_exit_guard.dart';

import 'helpers/test_app.dart';

const _me = '12D3KooWMeMeMeMeMeMeMeMeMeMeMeMeMeMeMeMeMeMeMe0000';
const _friend = '12D3KooWFriendAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA0123456789';

class _Api implements RustLibApi {
  node_api.BusyFfi busy = const node_api.BusyFfi(sealing: 0, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 0);
  Object? error;
  int reads = 0;

  @override
  node_api.BusyFfi crateApiStorageNodeStorageNodeBusy() {
    reads++;
    if (error != null) throw error!;
    return busy;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Locked extends AppLockedNotifier {
  @override
  bool build() => true;
}

void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api
      ..busy = const node_api.BusyFfi(sealing: 0, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 0)
      ..error = null
      ..reads = 0;
  });

  group('the warning', () {
    StorageExitWarning? w(node_api.BusyFfi b, {bool restart = false}) =>
        storageExitWarning(b,
            restart: restart, ownMaster: _me, nameOf: (_) => 'Ada');

    test('nothing at stake, nothing said', () {
      expect(w(const node_api.BusyFfi(sealing: 0, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 0)), isNull);
    });

    test('a pass still sealing speaks first, per exit kind', () {
      const b = node_api.BusyFfi(
          sealing: 1, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 2, firstPeer: _friend);
      expect(
          w(b),
          const StorageExitWarning('Hollow is still preparing a file to send',
              'If you quit now, this starts over the next time you open Hollow.'));
      expect(w(b, restart: true)!.body,
          'If you restart now, this starts over afterwards.');
    });

    test('one cut short too often is lost, and the warning says so', () {
      const b = node_api.BusyFfi(
          sealing: 2, sealingLastTry: 1, waiting: 0, nodeOnlyCopying: 0);
      expect(w(b)!.body, "If you quit now, it won't be sent.");
      expect(w(b, restart: true)!.body,
          "If you restart now, it won't be sent.");
    });

    test('one that is ready and only waits is not being prepared', () {
      const b = node_api.BusyFfi(
          sealing: 0,
          sealingLastTry: 0,
          waiting: 1,
          nodeOnlyCopying: 1,
          firstPeer: _friend);
      expect(
          w(b),
          const StorageExitWarning(
              'A file is still waiting to be sent',
              'If you quit now, Hollow prepares the file again the next time '
                  'you open it.'));
      expect(w(b, restart: true)!.body,
          'If you restart now, Hollow prepares the file again afterwards.');
      const both = node_api.BusyFfi(
          sealing: 1, sealingLastTry: 0, waiting: 1, nodeOnlyCopying: 0);
      expect(w(both)!.title, 'Hollow is still preparing a file to send');
    });

    test('a node-only copy names who waits', () {
      const title = 'Hollow is still copying a file to your storage node';
      expect(
          w(const node_api.BusyFfi(
              sealing: 0, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 1, firstPeer: _friend)),
          const StorageExitWarning(
              title, "Ada can't get it until the copy is done."));
      expect(
          w(const node_api.BusyFfi(
                  sealing: 0, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 1, firstPeer: _me))!
              .body,
          "Your other devices can't get it until the copy is done.");
      expect(
          w(const node_api.BusyFfi(sealing: 0, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 1))!.body,
          "It can't be downloaded until the copy is done.");
    });
  });

  group('the dialog', () {
    late BuildContext host;
    Future<void> pump(WidgetTester tester, {bool locked = false}) async {
      await tester.pumpWidget(ProviderScope(
        overrides: hollowTestOverrides(extra: [
          savedMessagesPeerIdProvider.overrideWithValue(_me),
          if (locked) appLockedProvider.overrideWith(_Locked.new),
        ]),
        child: MaterialApp(
          theme: HollowThemeData.dark(),
          home: Builder(builder: (context) {
            host = context;
            return const SizedBox.expand();
          }),
        ),
      ));
    }

    testWidgets('not busy: goes ahead with no dialog', (tester) async {
      await pump(tester);
      final go = await confirmExitWhileStorageBusy(host, restart: false);
      expect(go, isTrue);
      expect(find.text('Keep Hollow open'), findsNothing);
      expect(api.reads, 1);
    });

    testWidgets('Rust cannot say: goes ahead with no dialog', (tester) async {
      await pump(tester);
      api.error = StateError('no store');
      expect(await confirmExitWhileStorageBusy(host, restart: true), isTrue);
      expect(find.text('Restart anyway'), findsNothing);
    });

    testWidgets('locked: nothing routes above the cover', (tester) async {
      await pump(tester, locked: true);
      api.busy = const node_api.BusyFfi(sealing: 1, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 0);
      expect(await confirmExitWhileStorageBusy(host, restart: false), isTrue);
      expect(find.text('Quit anyway'), findsNothing);
    });

    for (final restart in [false, true]) {
      final anyway = restart ? 'Restart anyway' : 'Quit anyway';
      testWidgets('busy: asks, and $anyway goes ahead', (tester) async {
        await pump(tester);
        api.busy = const node_api.BusyFfi(
            sealing: 0, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 1, firstPeer: _friend);
        final pending = confirmExitWhileStorageBusy(host, restart: restart);
        await tester.pumpAndSettle();
        final name = displayNameFor(const {}, _friend);
        expect(find.text('Hollow is still copying a file to your storage node'),
            findsOneWidget);
        expect(find.text("$name can't get it until the copy is done."),
            findsOneWidget);
        expect(find.text('Keep Hollow open'), findsOneWidget);
        await tester.tap(find.text(anyway));
        await tester.pumpAndSettle();
        expect(await pending, isTrue);
      });

      testWidgets('busy: Keep Hollow open stays (${restart ? 'update' : 'quit'})',
          (tester) async {
        await pump(tester);
        api.busy = const node_api.BusyFfi(sealing: 1, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 0);
        final pending = confirmExitWhileStorageBusy(host, restart: restart);
        await tester.pumpAndSettle();
        expect(find.text(anyway), findsOneWidget);
        await tester.tap(find.text('Keep Hollow open'));
        await tester.pumpAndSettle();
        expect(await pending, isFalse);
      });
    }

    testWidgets('no screen to ask on goes ahead', (tester) async {
      api.busy = const node_api.BusyFfi(sealing: 1, sealingLastTry: 0, waiting: 0, nodeOnlyCopying: 0);
      expect(await confirmExitWhileStorageBusy(null, restart: true), isTrue);
    });
  });

  test('the quit and update paths ask the guard', () {
    // Source pins: the two exits and the updater call it before acting.
    final main = _read('lib/main.dart');
    expect(RegExp(r'Future<void> _quitApp\(\) async \{\s*if \(!await _mayQuit\(\)\) return;')
        .hasMatch(main), isTrue);
    expect(RegExp(r'Future<void> _linuxQuit\(\) async \{\s*if \(!await _mayQuit\(\)\) return;')
        .hasMatch(main), isTrue);
    expect(main.contains('busy.waiting == 0'), isTrue,
        reason: 'a file that only waits brings the window back too');
    final updates = _read('lib/src/ui/settings/updates_section.dart');
    expect(updates.contains('confirmExitWhileStorageBusy(context, restart: true)'),
        isTrue);
  });
}

String _read(String path) =>
    File(path).readAsStringSync().replaceAll('\r\n', '\n');
