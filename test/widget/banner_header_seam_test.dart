/// #182: the server banner header meets the channel list with no seam at any
/// window size, zoom or display scale. A header whose bottom edge fell between
/// two physical pixels (a restored window gives the banner a fractional
/// height) let the banner show through the scrim's last row as a bright line,
/// which read as a gap above the channel list.
library;

import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/node_status.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/server_banner_provider.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/shell/channel_sidebar.dart';

import '../helpers/test_app.dart';

final String _hash = 'c' * 64;

class _SeededBannerNotifier extends ServerBannerNotifier {
  final Map<String, ServerBannerEntry> seed;
  _SeededBannerNotifier(this.seed);

  @override
  Map<String, ServerBannerEntry> build() => seed;
}

/// A banner of one bright colour, so any of it left below the scrim shows.
Future<Uint8List> _brightPng() async {
  final recorder = ui.PictureRecorder();
  Canvas(recorder).drawRect(
      const Rect.fromLTWH(0, 0, 64, 16), Paint()..color = const Color(0xFFFFFF00));
  final image = await recorder.endRecording().toImage(64, 16);
  final data = await image.toByteData(format: ui.ImageByteFormat.png);
  return data!.buffer.asUint8List();
}

void main() {
  const server = ServerInfo(serverId: 'srv-1', name: 'Test Server');
  const boundary = Key('sidebar');

  // Window heights a restored window gives (fractional banner heights) and the
  // display scales Windows ships, with the full-height case beside them.
  for (final (height, dpr) in const [
    (513.0, 1.25),
    (497.0, 1.5),
    (521.0, 1.75),
    (509.0, 1.0),
    (800.0, 1.25),
  ]) {
    testWidgets('no banner row shows below the header at h=$height x$dpr',
        (tester) async {
      final png = (await tester.runAsync(_brightPng))!;
      tester.view.physicalSize = Size(400 * dpr, height * dpr);
      tester.view.devicePixelRatio = dpr;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(ProviderScope(
        overrides: hollowTestOverrides(extra: [
          serverBannerProvider.overrideWith(() => _SeededBannerNotifier({
                'srv-1': ServerBannerEntry(
                    bytes: png, hash: _hash, animated: false),
              })),
        ]),
        child: MaterialApp(
          theme: HollowThemeData.dark(),
          home: Scaffold(
            body: RepaintBoundary(
              key: boundary,
              child: ChannelSidebar(
                peers: const {},
                lastMessages: const {},
                selectedPeerId: null,
                nodeStatus: NodeStatus.connected,
                onPeerSelected: (_) {},
                lastMessage: (_) => null,
                formatTime: (_) => '',
                selectedServer: server,
                showUserBar: false,
              ),
            ),
          ),
        ),
      ));
      // The banner decodes off the test clock.
      for (var i = 0; i < 10; i++) {
        await tester.runAsync(
            () => Future<void>.delayed(const Duration(milliseconds: 20)));
        await tester.pump(const Duration(milliseconds: 50));
      }
      await tester.pump(const Duration(milliseconds: 400));

      final header = find.byKey(ValueKey('header-Test Server-$_hash'));
      final bottom = tester.getBottomLeft(header).dy;
      final surface = HollowTheme.of(tester.element(header)).surface;

      final rgba = (await tester.runAsync(() async {
        final render = tester.renderObject<RenderRepaintBoundary>(
            find.byKey(boundary));
        final image = await render.toImage(pixelRatio: dpr);
        final bytes =
            await image.toByteData(format: ui.ImageByteFormat.rawRgba);
        return (image.width, bytes!);
      }))!;
      final (width, bytes) = rgba;

      // The banner is bright yellow on a near-black surface: its blue channel
      // is 0, its red one 255. Any header row whose red rises above the
      // surface's by more than a rounding step carries banner.
      final surfaceRed = (surface.r * 255).round();
      // The scrim is still easing to opaque a few rows up; the rows that
      // touch the edge and those below it must be surface.
      final firstRow = (bottom * dpr).floor() - 1;
      final lastRow = (bottom * dpr).ceil() + 1;
      var worst = 0;
      for (var row = firstRow; row <= lastRow; row++) {
        for (final x in [width ~/ 4, width ~/ 2, 3 * width ~/ 4]) {
          final red = bytes.getUint8((row * width + x) * 4);
          if (red - surfaceRed > worst) worst = red - surfaceRed;
        }
      }
      expect(worst, lessThanOrEqualTo(3),
          reason: 'banner shows $worst/255 above the surface in the rows '
              'around the header bottom (${bottom * dpr} physical)');
    });
  }
}
