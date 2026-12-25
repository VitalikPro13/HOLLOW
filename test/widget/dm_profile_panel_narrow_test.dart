import 'dart:async';
import 'dart:collection';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/dm_stage.dart';
import 'package:hollow/src/core/providers/layout_prefs_provider.dart';
import 'package:hollow/src/core/providers/layout_provider.dart';
import 'package:hollow/src/core/providers/local_nickname_provider.dart';
import 'package:hollow/src/core/providers/split_view_provider.dart';
import 'package:hollow/src/core/providers/verified_peers_provider.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/chat_pane.dart';
import 'package:hollow/src/ui/chat/chat_pane_shared.dart';
import 'package:hollow/src/ui/chat/dm_profile_panel.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/panel_resize_handle.dart';
import 'package:hollow/src/ui/components/verified_mark.dart';
import 'package:hollow/src/ui/dialogs/profile_dialog.dart';
import 'package:hollow/src/ui/storage_node/node_link_status.dart';
import 'package:hollow/src/ui/storage_node/storage_node_copy.dart';

import '../helpers/test_app.dart';

/// A DM in a narrow pane (half of a split window) gives the chat the room: the
/// profile panel shrinks, then drops, and its button opens the profile instead.
const _bob = 'master_of_bob_456';

class _Api implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

class _Verified extends VerifiedPeersNotifier {
  @override
  Set<String> build() => {_bob};
}

class _Dock extends LayoutModeNotifier {
  @override
  LayoutMode build() => LayoutMode.dock;
}

class _InCall extends CallNotifier {
  @override
  CallState build() => const CallState(
      status: CallStatus.active, peerId: _bob, callId: 'c1');
}

/// Counts who asks for a nickname when the map changes: one read per listener.
class _CountedNicks extends MapBase<String, String> {
  static int reads = 0;
  @override
  String? operator [](Object? key) {
    reads++;
    return null;
  }

  @override
  void operator []=(String key, String value) {}
  @override
  void clear() {}
  @override
  Iterable<String> get keys => const [];
  @override
  String? remove(Object? key) => null;
}

class _Nicks extends LocalNicknameNotifier {
  @override
  Map<String, String> build() => _CountedNicks();
  int listeners() {
    _CountedNicks.reads = 0;
    state = _CountedNicks();
    return _CountedNicks.reads;
  }
}

late ProviderContainer _container;

Future<void> _pump(WidgetTester tester, double width,
    {double textScale = 1, bool stage = false, bool nodeProblem = false}) async {
  tester.view.physicalSize = Size(width, 700);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(ProviderScope(
    overrides: hollowTestOverrides(extra: [
      connectionStatusProvider.overrideWith(TestRelayStatus.new),
      verifiedPeersProvider.overrideWith(_Verified.new),
      layoutModeProvider.overrideWith(_Dock.new),
      localNicknameProvider.overrideWith(_Nicks.new),
      if (nodeProblem) nodeLinkProblemProvider.overrideWith((_, _) => true),
      if (stage) callProvider.overrideWith(_InCall.new),
      if (stage) dmStageOpenedProvider.overrideWith((_) => 'c1'),
    ]),
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      builder: (context, child) => MediaQuery(
        data: MediaQuery.of(context)
            .copyWith(textScaler: TextScaler.linear(textScale)),
        child: child!,
      ),
      home: const Scaffold(body: ChatPane(peerId: _bob, splitPaneIndex: 1)),
    ),
  ));
  _container =
      ProviderScope.containerOf(tester.element(find.byType(ChatPane)));
  _container.read(splitViewProvider.notifier).openSplit();
  await tester.pump(const Duration(milliseconds: 100));
}

Future<void> _resize(WidgetTester tester, double width) async {
  tester.view.physicalSize = Size(width, 700);
  await tester.pump();
  await tester.pump(const Duration(milliseconds: 100));
}

double _chatWidth(WidgetTester tester) =>
    tester.getSize(find.byType(ChatHeaderBar)).width;

HollowIconButton _button(WidgetTester tester, String label) =>
    tester.widget(find.byWidgetPredicate(
        (w) => w is HollowIconButton && w.label == label));

void main() {
  setUpAll(() {
    RustLib.initMock(api: _Api());
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });

  testWidgets('half of a 1280 window keeps the chat whole and drops the panel',
      (tester) async {
    await _pump(tester, 514);
    expect(tester.takeException(), isNull);
    expect(find.byType(DmProfilePanel), findsNothing);
    expect(_chatWidth(tester), 514);
    // The button and the header agree with what is on screen.
    expect(_button(tester, 'Show profile').selected, isFalse);
    expect(find.byType(VerifiedMark), findsOneWidget);
    expect(_container.read(dmProfilePanelProvider), isTrue);
  });

  testWidgets('its button opens the profile there and keeps the saved choice',
      (tester) async {
    await _pump(tester, 514);
    _button(tester, 'Show profile').onPressed!();
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    expect(find.byType(ProfileDialog), findsOneWidget);
    expect(_container.read(dmProfilePanelProvider), isTrue);
  });

  testWidgets('widening brings the panel back, a closed one stays closed',
      (tester) async {
    await _pump(tester, 514);
    await _resize(tester, 1000);
    expect(find.byType(DmProfilePanel), findsOneWidget);
    expect(_chatWidth(tester), 1000 - kPanelSeamWidth - 280);
    _button(tester, 'Hide profile').onPressed!();
    await tester.pump();
    expect(find.byType(DmProfilePanel), findsNothing);
    await _resize(tester, 514);
    await _resize(tester, 1000);
    expect(find.byType(DmProfilePanel), findsNothing);
  });

  testWidgets('the panel shrinks to its least before it goes', (tester) async {
    const least = 360 + kPanelSeamWidth + kMemberPanelWidthMin;
    await _pump(tester, least);
    expect(tester.takeException(), isNull);
    expect(find.byType(DmProfilePanel), findsOneWidget);
    expect(_chatWidth(tester), 360);
    await _resize(tester, least - 1);
    expect(find.byType(DmProfilePanel), findsNothing);
    expect(_chatWidth(tester), least - 1);
    // Shrinking to fit is not a choice of width.
    expect(_container.read(memberPanelWidthProvider), kMemberPanelWidthDefault);
  });

  testWidgets('dragging the panel wider stops where the chat needs its room',
      (tester) async {
    await _pump(tester, 700);
    await tester.drag(find.byType(PanelResizeHandle), const Offset(-300, 0));
    await tester.pump();
    expect(find.byType(DmProfilePanel), findsOneWidget);
    expect(_chatWidth(tester), 360);
    expect(_container.read(memberPanelWidthProvider),
        700 - 360 - kPanelSeamWidth);
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('asking for more than fits keeps the wider saved width',
      (tester) async {
    await _pump(tester, 600);
    expect(tester.getSize(find.byType(DmProfilePanel)).width,
        600 - 360);
    await tester.drag(find.byType(PanelResizeHandle), const Offset(-60, 0));
    await tester.pump();
    expect(_container.read(memberPanelWidthProvider), kMemberPanelWidthDefault);
    Focus.of(tester.element(find.descendant(
            of: find.byType(PanelResizeHandle),
            matching: find.byType(MouseRegion)).first))
        .requestFocus();
    await tester.pump();
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowLeft);
    await tester.pump();
    expect(_container.read(memberPanelWidthProvider), kMemberPanelWidthDefault);
    // Narrower is a real choice.
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
    await tester.pump();
    expect(_container.read(memberPanelWidthProvider),
        lessThan(600 - 360 - kPanelSeamWidth));
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('resizing the window does not pile up listeners', (tester) async {
    await _pump(tester, 500);
    final nicks = _container.read(localNicknameProvider.notifier) as _Nicks;
    final before = nicks.listeners();
    await tester.pump();
    for (var i = 1; i <= 30; i++) {
      await _resize(tester, 500.0 + i);
    }
    expect(nicks.listeners(), before);
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('beside a call: the profile panel where it fits, else the profile',
      (tester) async {
    await _pump(tester, 1000, stage: true);
    _button(tester, 'Show profile').onPressed!();
    await tester.pump();
    expect(find.byType(DmProfilePanel), findsOneWidget);
    expect(_button(tester, 'Hide profile').selected, isTrue);
    await _resize(tester, 514);
    expect(tester.takeException(), isNull);
    expect(find.byType(DmProfilePanel), findsNothing);
    _button(tester, 'Show profile').onPressed!();
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    expect(find.byType(ProfileDialog), findsOneWidget);
    await tester.pump(const Duration(seconds: 1));
  });

  for (final stage in [false, true]) {
    testWidgets(
        'the button warns of a storage node problem wherever the panel is not '
        'on screen${stage ? ', beside a call too' : ''}', (tester) async {
      const warns = 'Show profile, $kNodeLinkProblemLabel';
      final dot = find.byKey(const ValueKey('node-link-warning-dot'));
      await _pump(tester, 1000, stage: stage, nodeProblem: true);
      // Beside a call the chat holds the panel's place first.
      if (stage) {
        expect(dot, findsOneWidget);
        _button(tester, warns).onPressed!();
        await tester.pump();
      }
      expect(find.byType(DmProfilePanel), findsOneWidget);
      expect(_button(tester, 'Hide profile').selected, isTrue);
      expect(dot, findsNothing);
      await _resize(tester, 514);
      expect(find.byType(DmProfilePanel), findsNothing);
      expect(_button(tester, warns).selected, isFalse);
      expect(dot, findsOneWidget);
      await tester.pump(const Duration(seconds: 1));
    });
  }

  testWidgets('the narrow header holds at 2x text', (tester) async {
    await _pump(tester, 360, textScale: 2);
    expect(tester.takeException(), isNull);
    expect(find.byType(DmProfilePanel), findsNothing);
  });
}
