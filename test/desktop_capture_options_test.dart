import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/desktop_capture_support.dart';

/// The `hollowCapture` constraint picks the Windows share capturer: none off
/// Windows, the shipped switches by default, the measurement override on top.
void main() {
  Map<String, Object>? opts(String? env, {bool windows = true}) =>
      DesktopCaptureSupport.captureOptions(
        isWindows: windows,
        environment: {'HOLLOW_SHARE_CAPTURER': ?env},
      );

  test('never off Windows, whatever the override says', () {
    expect(opts('wgc', windows: false), isNull);
  });

  test('the shipped switches decide without an override', () {
    final expected = DesktopCaptureSupport.wgcWindowShares ||
            DesktopCaptureSupport.wgcScreenShares
        ? isNotNull
        : isNull;
    expect(opts(null), expected);
  });

  // 5d (Dec 20): WGC held 60 fps idle and busy for both kinds of share.
  test('window and screen shares ship on WGC', () {
    expect(opts(null), {'wgcWindow': true, 'wgcScreen': true, 'noFocus': true});
  });

  test('a window share on WGC is not raised; a screen-only switch raises it', () {
    expect(opts('wgc-window'),
        {'wgcWindow': true, 'wgcScreen': false, 'noFocus': true});
    expect(opts('wgc-screen'),
        {'wgcWindow': false, 'wgcScreen': true, 'noFocus': false});
    expect(opts('wgc'), {'wgcWindow': true, 'wgcScreen': true, 'noFocus': true});
    expect(opts('legacy'), isNull);
  });
}
