import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/dialogs/friends_manager_dialog.dart';
import 'package:hollow/src/ui/mobile/tabs/mobile_friends_tab.dart';

import '../helpers/test_app.dart';

/// tmp7 item 9: requests Rust turned away for a full share are named by one
/// line under the received requests, on the desktop Friends manager and the
/// phone's Friends tab, and by nothing while none wait.
class _Api implements RustLibApi {
  int waiting = 0;

  @override
  Future<List<storage_api.FriendFfi>> crateApiStorageLoadFriends(
          {String? status}) async =>
      const [];

  @override
  Future<int> crateApiStorageWaitingFriendRequests() async => waiting;

  @override
  Future<Uint8List?> crateApiStorageGetAvatar({required String peerId}) async =>
      null;

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

final _api = _Api();

FriendInfo _incoming(int i) => FriendInfo(
      peerId: '12D3KooWWaitingRequestPeer${i.toString().padLeft(4, '0')}',
      status: 'pending',
      direction: 'incoming',
      requestedAt: 1700000000000 + i,
      updatedAt: 1700000000000 + i,
    );

class _Friends extends FriendsNotifier {
  _Friends(this.rows);
  final int rows;

  @override
  Map<String, FriendInfo> build() =>
      {for (var i = 0; i < rows; i++) _incoming(i).peerId: _incoming(i)};
}

List<Override> _overrides({required int waiting, int rows = 3}) => [
      friendsProvider.overrideWith(() => _Friends(rows)),
      waitingFriendRequestsProvider.overrideWith((_) => waiting),
    ];

Future<void> _openDesktop(WidgetTester tester,
    {required int waiting, int rows = 3, double width = 1280}) async {
  tester.view.physicalSize = Size(width, 800);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  late BuildContext host;
  await tester.pumpWidget(ProviderScope(
    overrides:
        hollowTestOverrides(extra: _overrides(waiting: waiting, rows: rows)),
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      home: Scaffold(body: Builder(builder: (context) {
        host = context;
        return const SizedBox.expand();
      })),
    ),
  ));
  showFriendsManager(host, tab: FriendsManagerTab.requests);
  await tester.pumpAndSettle();
}

Future<void> _pumpPhone(WidgetTester tester,
    {required double width, required int waiting, int rows = 3}) async {
  tester.view.physicalSize = Size(width, 800);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(ProviderScope(
    overrides:
        hollowTestOverrides(extra: _overrides(waiting: waiting, rows: rows)),
    child: MaterialApp(
      debugShowCheckedModeBanner: false,
      theme: HollowThemeData.dark(),
      home: const Scaffold(body: MobileFriendsTab()),
    ),
  ));
  await tester.pump();
}

final _note = find.text(kFriendRequestsWaitingNote);

void main() {
  setUpAll(() => RustLib.initMock(api: _api));

  test('the copy carries no em dash and no colon', () {
    expect(kFriendRequestsWaitingNote.contains('—'), isFalse);
    expect(kFriendRequestsWaitingNote.contains(':'), isFalse);
  });

  testWidgets('loading the friends list reads how many wait for room',
      (tester) async {
    final container = ProviderContainer(overrides: [
      friendsProvider.overrideWith(FriendsNotifier.new),
    ]);
    addTearDown(container.dispose);
    _api.waiting = 4;
    await container.read(friendsProvider.notifier).loadAll();
    expect(container.read(waitingFriendRequestsProvider), 4);
    _api.waiting = 0;
    await container.read(friendsProvider.notifier).loadAll();
    expect(container.read(waitingFriendRequestsProvider), 0,
        reason: 'a share that drained clears the line');
  });

  group('desktop Friends manager', () {
    for (final width in [800.0, 1280.0, 2500.0]) {
      testWidgets('the line sits under the last received request at $width',
          (tester) async {
        await _openDesktop(tester, waiting: 2, width: width);
        expect(_note, findsOneWidget);
        expect(tester.takeException(), isNull);
        final lastRow = find.textContaining('Wants to be friends').last;
        expect(tester.getTopLeft(_note).dy,
            greaterThan(tester.getBottomLeft(lastRow).dy));
        expect(tester.getTopLeft(_note).dx,
            tester.getTopLeft(find.text('Received')).dx,
            reason: 'on the section title edge');
      });
    }

    testWidgets('no line while nothing waits', (tester) async {
      await _openDesktop(tester, waiting: 0);
      expect(_note, findsNothing);
    });

    testWidgets('the line replaces "No requests waiting", never sits beside it',
        (tester) async {
      await _openDesktop(tester, waiting: 1, rows: 0);
      expect(_note, findsOneWidget);
      expect(find.text('No requests waiting'), findsNothing);
    });
  });

  group('phone Friends tab', () {
    for (final width in [320.0, 375.0]) {
      testWidgets('the line wraps inside the gutters at $width',
          (tester) async {
        await _pumpPhone(tester, width: width, waiting: 3);
        expect(_note, findsOneWidget);
        expect(tester.takeException(), isNull);
        final box = tester.getRect(_note);
        expect(box.left, HollowSpacing.lg);
        expect(box.right, lessThanOrEqualTo(width - HollowSpacing.lg));
        final lastRow = find.textContaining('Wants to be friends').last;
        expect(box.top, greaterThan(tester.getBottomLeft(lastRow).dy));
      });
    }

    testWidgets('no line while nothing waits', (tester) async {
      await _pumpPhone(tester, width: 375, waiting: 0);
      expect(_note, findsNothing);
    });

    testWidgets('the Received section stays for the line with no rows',
        (tester) async {
      await _pumpPhone(tester, width: 375, waiting: 1, rows: 0);
      expect(find.text('Received'), findsOneWidget);
      expect(_note, findsOneWidget);
    });

    testWidgets('a search hides the line with the requests', (tester) async {
      await _pumpPhone(tester, width: 375, waiting: 3);
      await tester.enterText(find.byType(TextField).first, 'zzz');
      await tester.pump();
      expect(_note, findsNothing);
    });
  });
}
