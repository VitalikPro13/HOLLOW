/// The call bar's More menu while watching a share: the share audio panel
/// between the items sits on the items' content edges, left and right
/// (Vitalik, Dec 3: it hugged the menu's borders while Record the call and
/// Audio and video settings sat inset).
library;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/call/call_stage_bar.dart';
import 'package:hollow/src/ui/call/call_stage_data.dart';
import 'package:hollow/src/ui/call/call_stage_sources.dart';
import 'package:hollow/src/ui/components/hollow_slider.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/components/share_volume_control.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import '../helpers/test_app.dart';

CallBarModel _watching() => CallBarModel(
      startedAt: DateTime.now(),
      muted: false,
      deafened: false,
      onMute: () {},
      onDeafen: () {},
      cameraOn: false,
      onCamera: () {},
      sharing: false,
      onShare: () {},
      layout: null,
      onLayout: null,
      fullscreen: false,
      onFullscreen: () {},
      watched: const [
        CallShare(
          owner: 'mira',
          master: 'mira',
          isMine: false,
          name: 'Mira',
          watched: true,
        ),
      ],
      leaveLabel: 'Leave the call',
      onLeave: () {},
    );

void main() {
  testWidgets('the share audio panel lines up with the menu items',
      (tester) async {
    tester.view.physicalSize = const Size(1400, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Align(
            alignment: Alignment.bottomCenter,
            child: CallStageBar(model: _watching()),
          ),
        ),
      ),
    ));
    await tester.pump();
    await tester.tap(find.byWidgetPredicate(
        (w) => w is CallToggleButton && w.label == 'More'));
    await tester.pump(const Duration(milliseconds: 400));
    expect(find.byType(ShareVolumePanel), findsOneWidget);

    // An item's content: its icon on the left, its label to the right end.
    final itemLeft = tester.getRect(find.byIcon(LucideIcons.settings2)).left;
    final itemRight =
        tester.getRect(find.text('Audio and video settings')).right;

    final panelLeft = [
      tester.getRect(find.text('Share audio')).left,
      tester.getRect(find.byIcon(LucideIcons.volume1)).left,
      tester.getRect(find.text('Quieter when people talk')).left,
    ];
    final panelRight = [
      tester.getRect(find.byType(HollowToggle)).right,
      tester.getRect(find.text('100%')).right,
    ];
    for (final left in panelLeft) {
      expect(left, closeTo(itemLeft, 0.01),
          reason: 'panel content starts on the item edge');
    }
    for (final right in panelRight) {
      expect(right, closeTo(itemRight, 0.01),
          reason: 'panel content ends on the item edge');
    }
    // The slider runs between the two, inside the same edges.
    final slider = tester.getRect(find.byType(HollowSlider));
    expect(slider.left, greaterThan(itemLeft));
    expect(slider.right, lessThan(itemRight));
    // A desktop menu: the switch draws at its own size, no touch padding.
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets('the DM peer volume row lines up with the menu items',
      (tester) async {
    tester.view.physicalSize = const Size(1000, 700);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Builder(
            builder: (context) => Center(
              child: GestureDetector(
                onTap: () => showDmPeerMenu(context, const Offset(300, 200),
                    onFocus: () {}),
                child: const Text('open'),
              ),
            ),
          ),
        ),
      ),
    ));
    await tester.tap(find.text('open'));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    final volume = tester.getRect(find.byIcon(LucideIcons.volume2));
    final item = tester.getRect(find.byIcon(LucideIcons.scanEye));
    expect(volume.left, closeTo(item.left, 0.01),
        reason: 'the slider row starts on the items\' icon edge');
    final percent = tester.getRect(find.textContaining('%').last);
    final label = tester.getRect(find.text('Focus'));
    expect(percent.right, closeTo(label.right, 0.01),
        reason: 'and ends on their content edge');
  });
}
