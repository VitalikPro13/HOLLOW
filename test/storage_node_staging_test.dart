// e16-s7 (D01, Share removal 2.11): staging asks Rust for the large files'
// routes in a DM; a file our storage node carries joins, marked, and every other
// large file is left out with one toast naming why. A channel never asks, and a
// failed route read refuses every large file (fail closed).

import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/staged_attachments.dart';
import 'package:hollow/src/core/file_send_limit.dart';

class _Routes implements RustLibApi {
  List<node_api.SendRouteFfi> answer = const [];
  Object? error;
  final asked = <List<String>>[];
  final askedPaths = <List<String>>[];

  @override
  Future<List<node_api.SendRouteFfi>> crateApiStorageNodeStorageNodeSendRoutes(
      {required String peerId,
      required List<node_api.SendRouteAsk> files}) async {
    asked.add([for (final f in files) f.name]);
    askedPaths.add([for (final f in files) f.path]);
    if (error != null) throw error!;
    return answer;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

const _mb = 1024 * 1024;

node_api.SendRouteFfi _route(String friend, {String? why, int? limit}) =>
    node_api.SendRouteFfi(
      own: friend == 'node',
      friend: friend,
      why: why,
      limitBytes: limit == null ? null : BigInt.from(limit),
    );

void main() {
  final api = _Routes();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api
      ..answer = const []
      ..error = null
      ..asked.clear()
      ..askedPaths.clear();
  });

  late BuildContext host;
  Future<void> pumpHost(WidgetTester tester) async {
    await tester.pumpWidget(MaterialApp(
      theme: HollowThemeData.dark(),
      home: Builder(builder: (context) {
        host = context;
        return const SizedBox.expand();
      }),
    ));
  }

  /// Starts an admission and returns its future without settling it.
  Future<List<StagedAttachment>> admit(
    List<StagedAttachment> files, {
    String? dm = 'friend',
  }) =>
      admitStagedAttachments(host,
          current: const [], incoming: files, dmPeerId: dm, friendName: 'Ada');

  const big = StagedAttachment(
      path: '/tmp/a.zip', name: 'Archive.zip', sizeBytes: 200 * _mb);
  const small =
      StagedAttachment(path: '/tmp/b.txt', name: 'notes.txt', sizeBytes: 10);

  /// Runs an admission to its end, the toast it shows pumped in.
  Future<List<StagedAttachment>> settle(
      WidgetTester tester, List<StagedAttachment> files,
      {String? dm = 'friend'}) async {
    final out = await tester.runAsync(() => admit(files, dm: dm));
    await tester.pump();
    return out!;
  }

  Future<void> clearToast(WidgetTester tester) async {
    await tester.pump(const Duration(seconds: 6));
    await tester.pumpAndSettle();
  }

  testWidgets('a file our node carries joins, marked, with no toast',
      (tester) async {
    await pumpHost(tester);
    api.answer = [_route('node')];
    final out = await settle(tester, [big, small]);
    expect(api.asked.single, ['Archive.zip'], reason: 'only large files ask');
    // M1: Rust reads the staged file itself to judge what kind of file it is.
    expect(api.askedPaths.single, ['/tmp/a.zip']);
    expect(out.map((a) => a.name), ['Archive.zip', 'notes.txt']);
    expect(out.first.viaNode, isTrue);
    expect(out.last.viaNode, isFalse);
    expect(find.textContaining('too big'), findsNothing);
  });

  final reasons = <String, (node_api.SendRouteFfi, String)>{
    'over_limit': (
      _route('refused', why: 'over_limit', limit: 100 * _mb),
      '"Archive.zip" is too big to send. Your storage node takes files up to 100 MB.'
    ),
    'node_down': (
      _route('refused', why: 'node_down'),
      '"Archive.zip" can\'t be sent right now because your storage node isn\'t answering.'
    ),
    'node_full': (
      _route('refused', why: 'node_full'),
      '"Archive.zip" is too big for the space left on your storage node.'
    ),
    'too_big': (
      _route('refused', why: 'too_big'),
      '"Archive.zip" is too big for the space left on your storage node.'
    ),
    'no_space': (
      _route('refused', why: 'no_space'),
      '"Archive.zip" needs more free space on this device before it can be sent.'
    ),
    'declined': (
      _route('refused', why: 'declined'),
      '"Archive.zip" is too big to send. Ada doesn\'t use your storage node.'
    ),
    'not_offered': (
      _route('refused', why: 'not_offered'),
      '"Archive.zip" is too big to send. Ada can get big files once you offer them your storage node.'
    ),
    'home_only': (
      _route('refused', why: 'home_only'),
      '"Archive.zip" is too big to send. Ada can\'t reach your storage node from outside your network.'
    ),
    'too_big_to_clean': (
      _route('refused', why: 'too_big_to_clean', limit: 256 * _mb),
      '"Archive.zip" is too big to send. Hollow can\'t remove location and camera details from photos over 256 MB.'
    ),
    'no_node': (_route('refused', why: 'no_node'), fileTooLargeNotice('Archive.zip')),
    'unknown': (_route('refused', why: 'something_new'), fileTooLargeNotice('Archive.zip')),
  };
  for (final e in reasons.entries) {
    testWidgets('a refused route says why: ${e.key}', (tester) async {
      await pumpHost(tester);
      api.answer = [e.value.$1];
      final out = await settle(tester, [big, small]);
      expect(find.text(e.value.$2), findsOneWidget);
      expect(out.map((a) => a.name), ['notes.txt'], reason: 'the large file is left out');
      await clearToast(tester);
    });
  }

  testWidgets('a channel never asks Rust and keeps the 34 MB notice',
      (tester) async {
    await pumpHost(tester);
    final out = await settle(tester, [big], dm: null);
    expect(api.asked, isEmpty);
    expect(find.text(fileTooLargeNotice('Archive.zip')), findsOneWidget);
    expect(out, isEmpty);
    await clearToast(tester);
  });

  testWidgets('routes unavailable refuse every large file', (tester) async {
    await pumpHost(tester);
    api.error = StateError('node not running');
    final out = await settle(tester, [big, small]);
    expect(find.text(fileTooLargeNotice('Archive.zip')), findsOneWidget);
    expect(out.map((a) => a.name), ['notes.txt']);
    await clearToast(tester);
  });

  testWidgets('an answer that does not line up refuses every large file',
      (tester) async {
    await pumpHost(tester);
    api.answer = [_route('node'), _route('node')];
    final out = await settle(tester, [big]);
    expect(out, isEmpty, reason: 'two routes for one file');
    await clearToast(tester);
  });

  testWidgets('a mixed batch sends what the node carries and names the rest',
      (tester) async {
    await pumpHost(tester);
    const big2 = StagedAttachment(
        path: '/tmp/c.iso', name: 'Disk.iso', sizeBytes: 900 * _mb);
    const big3 = StagedAttachment(
        path: '/tmp/d.iso', name: 'Other.iso', sizeBytes: 900 * _mb);
    api.answer = [_route('node'), _route('refused', why: 'node_down')];
    var out = await settle(tester, [big, big2]);
    expect(
        find.text('"Disk.iso" can\'t be sent right now because your storage '
            'node isn\'t answering.'),
        findsOneWidget);
    expect(out.map((a) => (a.name, a.viaNode)), [('Archive.zip', true)]);
    await clearToast(tester);
    api.answer = [
      _route('node'),
      _route('refused', why: 'node_down'),
      _route('refused', why: 'declined'),
    ];
    out = await settle(tester, [big, big2, big3]);
    // L2: the node carries large files here, so the count names no 34 MB cap.
    expect(find.text(nodeFilesRefusedNotice(2)), findsOneWidget, reason: 'several left out: one count');
    expect(find.text(filesTooLargeNotice(2)), findsNothing);
    expect(out.map((a) => a.name), ['Archive.zip']);
    await clearToast(tester);
  });

  testWidgets('several large files with no node of ours keep the 34 MB count',
      (tester) async {
    await pumpHost(tester);
    const big2 = StagedAttachment(
        path: '/tmp/c.iso', name: 'Disk.iso', sizeBytes: 900 * _mb);
    api.answer = [
      _route('refused', why: 'no_node'),
      _route('refused', why: 'no_node'),
    ];
    final out = await settle(tester, [big, big2]);
    expect(find.text(filesTooLargeNotice(2)), findsOneWidget);
    expect(out, isEmpty);
    await clearToast(tester);
  });

  test('sizes read as the refusal lines write them', () {
    expect(fileSizeLabel(100 * _mb), '100 MB');
    expect(fileSizeLabel(1536 * _mb), '1.5 GB');
  });

  // N7: the only way past the limit is a "node" route.
  test('a refused route is never admitted', () {
    final src = File('lib/src/ui/chat/staged_attachments.dart').readAsStringSync();
    expect(src, contains("if (routes[i].friend == 'node' && "));
  });

  // Merge with 0.15.2: Android's photo picker hands over a pick it did not keep
  // as a size with no path, and the phone picker's copies are deleted once used.
  testWidgets('a pick with no bytes on this phone never goes to the node',
      (tester) async {
    await pumpHost(tester);
    api.answer = [_route('node')];
    final out = await settle(tester, const [
      StagedAttachment(path: '', name: 'long.mp4', sizeBytes: 200 * _mb),
    ]);
    expect(out, isEmpty, reason: 'there is nothing on disk to send');
    expect(find.textContaining('"long.mp4" is too big to send'), findsOneWidget);
    await clearToast(tester);
  });

  testWidgets('a picked file sent through the node stays a picker copy',
      (tester) async {
    await pumpHost(tester);
    api.answer = [_route('node')];
    final out = await settle(tester, const [
      StagedAttachment(
          path: '/tmp/a.mov', name: 'a.mov', sizeBytes: 200 * _mb, picked: true),
    ]);
    expect(out.single.viaNode, isTrue);
    expect(out.single.picked, isTrue, reason: 'or its plain copy is never deleted');
  });

  // S9 FINDING C: the not-offered toast carries Offer when the composer can
  // offer; no other reason ever does.
  group('S9 Offer on the not-offered toast', () {
    Future<List<StagedAttachment>> admitWith(WidgetTester tester,
        Future<void> Function()? offerNode,
        {VoidCallback? openNodeSetting, bool offers = true}) async {
      final out = await tester.runAsync(() => admitStagedAttachments(host,
          current: const [],
          incoming: const [big],
          dmPeerId: 'friend',
          friendName: 'Ada',
          offerNode: offerNode == null
              ? null
              : () async {
                  await offerNode();
                  return offers;
                },
          openNodeSetting: openNodeSetting));
      await tester.pump();
      return out!;
    }

    Future<void> clear(WidgetTester tester) async {
      await tester.pump(const Duration(seconds: 12));
      await tester.pumpAndSettle();
    }

    testWidgets('Offer offers the node and says what happens next',
        (tester) async {
      await pumpHost(tester);
      api.answer = [_route('refused', why: 'not_offered')];
      var offered = 0;
      final out = await admitWith(tester, () async => offered++);
      expect(out, isEmpty, reason: 'the file is still not sent');
      expect(find.text(kNodeOfferAction), findsOneWidget);
      await tester.tap(find.text(kNodeOfferAction));
      await tester.pump();
      await tester.pump();
      expect(offered, 1);
      expect(find.text(nodeOfferedNotice('Ada')), findsOneWidget);
      await clear(tester);
    });

    for (final why in ['declined', 'home_only', 'node_down']) {
      testWidgets('no Offer for $why', (tester) async {
        await pumpHost(tester);
        api.answer = [_route('refused', why: why)];
        await admitWith(tester, () async {});
        expect(find.text(kNodeOfferAction), findsNothing);
        await clear(tester);
      });
    }

    testWidgets('an Offer that no longer applies says nothing was offered',
        (tester) async {
      await pumpHost(tester);
      api.answer = [_route('refused', why: 'not_offered')];
      await admitWith(tester, () async {}, offers: false);
      await tester.tap(find.text(kNodeOfferAction));
      await tester.pump();
      await tester.pump();
      expect(find.text(nodeOfferedNotice('Ada')), findsNothing);
      await clear(tester);
    });

    testWidgets('an Offer pressed after the chat closed still offers and says so',
        (tester) async {
      final open = ValueNotifier(true);
      addTearDown(open.dispose);
      await tester.pumpWidget(MaterialApp(
        theme: HollowThemeData.dark(),
        home: ValueListenableBuilder(
          valueListenable: open,
          builder: (_, isOpen, _) => isOpen
              ? Builder(builder: (context) {
                  host = context;
                  return const SizedBox.expand();
                })
              : const SizedBox(),
        ),
      ));
      api.answer = [_route('refused', why: 'not_offered')];
      var offered = 0;
      await admitWith(tester, () async => offered++);
      open.value = false;
      await tester.pump(const Duration(milliseconds: 400));
      expect(host.mounted, isFalse);
      await tester.tap(find.text(kNodeOfferAction));
      await tester.pump();
      await tester.pump();
      expect(offered, 1);
      expect(find.text(nodeOfferedNotice('Ada')), findsOneWidget);
      await clear(tester);
    });

    // Vitalik, Dec 21: under Nobody the refusal says where to change that and
    // opens it.
    testWidgets('under Nobody the toast points to the setting and opens it',
        (tester) async {
      await pumpHost(tester);
      api.answer = [_route('refused', why: 'not_offered')];
      var opened = 0;
      await admitWith(tester, null, openNodeSetting: () => opened++);
      expect(
          find.text('"Archive.zip" is too big to send. To send it, let Ada '
              'use your storage node in Security settings.'),
          findsOneWidget);
      expect(find.text(kNodeOfferAction), findsNothing);
      await tester.tap(find.text(kNodeOpenSettings));
      await tester.pumpAndSettle();
      expect(opened, 1);
      expect(find.text(kNodeOpenSettings), findsNothing, reason: 'closed');
      await clear(tester);
    });

    testWidgets('a screen reader hears what each toast button acts on',
        (tester) async {
      final semantics = tester.ensureSemantics();
      await pumpHost(tester);
      api.answer = [_route('refused', why: 'not_offered')];
      await admitWith(tester, () async {});
      await tester.pump(const Duration(milliseconds: 400));
      expect(tester.getSemantics(find.text(kNodeOfferAction)),
          isSemantics(label: 'Offer your storage node to Ada', isButton: true));
      await admitWith(tester, null, openNodeSetting: () {});
      await tester.pump(const Duration(milliseconds: 400));
      expect(
          tester.getSemantics(find.text(kNodeOpenSettings)),
          isSemantics(
              label: 'Open settings to choose who may use your storage node',
              isButton: true));
      semantics.dispose();
      await clear(tester);
    });

    for (final why in ['node_down', 'declined', 'home_only', 'no_node', null]) {
      testWidgets('Nobody does not change the refusal for $why',
          (tester) async {
        await pumpHost(tester);
        api.answer = [_route('refused', why: why)];
        await admitWith(tester, null, openNodeSetting: () {});
        expect(find.text(kNodeOpenSettings), findsNothing);
        expect(find.textContaining('is too big to send').evaluate().length +
            find.textContaining("can't be sent right now").evaluate().length, 1);
        expect(find.textContaining('Security settings'), findsNothing);
        await clear(tester);
      });
    }

    testWidgets('no Offer when the composer cannot offer', (tester) async {
      await pumpHost(tester);
      api.answer = [_route('refused', why: 'not_offered')];
      await admitWith(tester, null);
      expect(find.text(kNodeOfferAction), findsNothing);
      await clear(tester);
    });
  });
}
