import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/peer_id_label.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/roster_provider.dart';
import 'package:hollow/src/rust/api/roster.dart' as roster_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/peer_id_text.dart';
import 'package:hollow/src/ui/settings/pages/devices_page.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import '../helpers/test_app.dart';

class _Labels extends DeviceLabelNotifier {
  final Map<String, String> seed;
  _Labels(this.seed);

  @override
  Map<String, String> build() => seed;
}

class _Api implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

const _asker = '12D3KooWT3CzWvzTVyNsXZYEvzRuKP88qbEanuVDYaiMYxppX7AX';
// As long as a device name may be (the rename dialog's cap, 32).
const _longName = 'Kitchen laptop in the guest room';

roster_api.RosterStatus _status() => const roster_api.RosterStatus(
      member: true,
      protected: true,
      backupWait: false,
      devices: [
        roster_api.RosterDevice(devicePeerId: 'me', state: 'member', thisDevice: true, added: []),
        roster_api.RosterDevice(
          devicePeerId: _asker,
          state: 'pending',
          thisDevice: false,
          added: [],
          firstSeenMs: 1_795_000_060_000,
          cutOffAtMs: 1_795_000_000_000,
          cutOff: 'maybe',
        ),
      ],
    );

/// The Settings > Devices row of a device waiting for approval, at the widths
/// and text scales a phone meets: the title stays on one line, and on a phone
/// Refuse and Approve sit under the explanation instead of squeezing it into a
/// column beside them.
/// The real faces: the square test font measures every glyph a full em, which
/// would decide the row's fit on widths the app never has.
Future<void> _loadFonts() async {
  for (final (family, files) in const [
    ('GeistMono', ['GeistMono-400.ttf', 'GeistMono-500.ttf']),
    ('Onest', ['Onest-400.ttf', 'Onest-500.ttf', 'Onest-600.ttf']),
  ]) {
    final loader = FontLoader(family);
    for (final f in files) {
      loader.addFont(rootBundle.load('assets/fonts/$f'));
    }
    await loader.load();
  }
}

void main() {
  setUpAll(() async {
    RustLib.initMock(api: _Api());
    await _loadFonts();
  });

  Future<void> pump(WidgetTester tester,
      {required double width, required double scale, required bool touch, String? label}) async {
    tester.view.physicalSize = Size(width, 1400);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        myDevicesProvider.overrideWithValue(const [
          MyDevice(peerId: 'me', isThisDevice: true, online: true, label: 'Desk'),
        ]),
        rosterStatusProvider.overrideWith((ref) async => _status()),
        if (label != null) deviceLabelProvider.overrideWith(() => _Labels({_asker: label})),
      ]),
      child: MaterialApp(
        debugShowCheckedModeBanner: false,
        theme: HollowThemeData.dark(),
        builder: (context, child) => MediaQuery(
          data: MediaQuery.of(context).copyWith(textScaler: TextScaler.linear(scale)),
          child: child!,
        ),
        home: Scaffold(
          body: SingleChildScrollView(
            // The phone's settings sub-page gutters; desktop's Settings place pads wider.
            padding: EdgeInsets.symmetric(horizontal: touch ? HollowSpacing.lg : HollowSpacing.xl),
            child: SettingsDensity(touch: touch, child: const DevicesSettingsPage()),
          ),
        ),
      ),
    ));
    await tester.pumpAndSettle();
    expect(find.text('Waiting'), findsOneWidget);
  }

  /// The title as drawn: a given name is a Text, an id fallback a [PeerIdText].
  Finder title(String? label) => label != null
      ? find.text(label)
      : find.byWidgetPredicate((w) =>
          (w is PeerIdText && w.peerId.endsWith('xppX7AX')) ||
          (w is Text && w.data == shortPeerLabel(_asker)));

  Finder subtitle() => find.textContaining('Your recovery phrase cut off your old devices');

  Finder button(String text) =>
      find.ancestor(of: find.text(text), matching: find.byType(HollowButton));

  void expectOneLineTitle(WidgetTester tester, String? label, double scale, {required bool touch}) {
    final t = title(label);
    expect(t, findsOneWidget);
    final box = tester.getRect(t);
    // One line of the row's title role (body 14 / bodyTouch 16, line height 1.4).
    final line = (touch ? 16 : 14) * scale * 1.4;
    expect(box.height, lessThan(line * 1.5), reason: 'title wrapped: ${box.height} vs one line $line');
    final badge = tester.getRect(find.text('Waiting'));
    expect((badge.center.dy - box.center.dy).abs(), lessThan(line / 2),
        reason: 'the Waiting badge left the title line');
    expect(badge.left, greaterThan(box.right - 1), reason: 'the badge sits after the title');
    if (label == null) {
      final ending = _asker.substring(_asker.length - kPeerIdEnding);
      final render = tester.renderObject(t);
      if (render is RenderPeerIdText) {
        expect(render.shown, endsWith(ending), reason: 'an id keeps its ending');
        expect(render.peerId, _asker, reason: 'the whole id, shortened once');
        expect(render.style.fontFamily, HollowTypography.monoFamily, reason: 'an id is in the console voice');
      } else {
        expect((render as RenderParagraph).didExceedMaxLines, isFalse,
            reason: 'an id lost its ending to an ellipsis');
      }
    }
    // The device tile sits on the title's line, not halfway down the explanation.
    final tile = tester.getRect(find.byIcon(LucideIcons.monitorSmartphone).last);
    expect(tile.top, lessThan(box.bottom), reason: 'the tile drifted off the title line');
  }

  void expectButtonsReachable(WidgetTester tester, double width, {required bool touch}) {
    for (final b in ['Refuse', 'Approve']) {
      expect(button(b).hitTestable(), findsOneWidget, reason: '$b is not tappable');
      final r = tester.getRect(button(b));
      expect(r.left, greaterThanOrEqualTo(0));
      expect(r.right, lessThanOrEqualTo(width));
      if (touch) expect(r.height, greaterThanOrEqualTo(HollowButton.touchHeight), reason: '$b under 44 px on a phone');
    }
    final refuse = tester.getRect(button('Refuse'));
    final approve = tester.getRect(button('Approve'));
    if ((refuse.top - approve.top).abs() < 0.5) {
      expect(approve.left - refuse.right, closeTo(HollowSpacing.sm, 0.5));
    } else {
      // Too wide for one line: one full-width column, Approve last.
      expect(approve.top, greaterThan(refuse.bottom));
      expect(refuse.width, closeTo(approve.width, 0.5));
    }
  }

  // 430 is the widest phone: beside the buttons its explanation would still be
  // a narrow column. 320 at x2.0 is where an id title must give up its start.
  for (final (width, scales) in const [
    (320.0, [1.0, 1.3, 2.0]),
    (375.0, [1.0, 1.3]),
    (430.0, [1.0, 1.3]),
  ]) {
    for (final scale in scales) {
      for (final label in const [null, _longName]) {
        final named = label == null ? 'id title' : 'long name';
        testWidgets('phone $width x$scale, $named: actions under the text, title on one line', (tester) async {
          await pump(tester, width: width, scale: scale, touch: true, label: label);
          expectOneLineTitle(tester, label, scale, touch: true);
          expectButtonsReachable(tester, width, touch: true);
          final sub = tester.getRect(subtitle());
          final approve = tester.getRect(button('Approve'));
          expect(approve.top, greaterThanOrEqualTo(sub.bottom),
              reason: 'Approve squeezed beside the explanation on a phone');
          // The explanation runs under the title at the text column's full width.
          expect(sub.right, greaterThan(width - HollowSpacing.lg - HollowSpacing.xxl),
              reason: 'the explanation is a narrow column');
          // The link row below follows suit: a touch-sized button, and its text never
          // squeezed under three fifths of the row.
          final link = tester.getRect(button('Link a device'));
          expect(link.height, greaterThanOrEqualTo(HollowButton.touchHeight));
          expect(link.right, lessThanOrEqualTo(width));
          final linkSub = tester.getRect(find.textContaining('Show a code here'));
          expect(link.top >= linkSub.bottom || linkSub.width >= (width - 2 * HollowSpacing.lg) * 0.6 - 1, isTrue,
              reason: 'the link row text is a narrow column (${linkSub.width})');
        });
      }
    }
  }

  for (final label in const [null, _longName]) {
    final named = label == null ? 'id title' : 'long name';
    testWidgets('desktop 900, $named: actions stay beside the text', (tester) async {
      await pump(tester, width: 900, scale: 1.0, touch: false, label: label);
      expectOneLineTitle(tester, label, 1.0, touch: false);
      expectButtonsReachable(tester, 900, touch: false);
      final sub = tester.getRect(subtitle());
      final approve = tester.getRect(button('Approve'));
      expect(approve.left, greaterThan(sub.right), reason: 'desktop keeps its actions trailing');
      expect(approve.top, lessThan(sub.bottom));
    });
  }
}
