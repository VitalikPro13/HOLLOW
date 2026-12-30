// The licenses page's two hand-off files: the cargo-about output for the Rust
// core and the hand-kept credits for what no generator sees.
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/rust_licenses.dart';

Set<String> _packages(String asset) => {
      for (final LicenseEntry e
          in parseLicenseFile(File(asset).readAsStringSync(), fdroid: false))
        ...e.packages,
    };

void main() {
  test('the Rust credits cover the crates the app ships', () {
    final rust = _packages('assets/rust_licenses.txt');
    expect(rust.length, greaterThan(500));
    // Only built with `--features forwarder`, which every app build passes.
    expect(rust, contains('str0m 0.21.0'));
    expect(rust, contains('hollow_blur 0.1.0'));
    expect(rust, contains('hollow_dpdf 0.1.0'));
    expect(rust, contains('hollow_voice 0.1.0'));
    expect(rust, contains('nnnoiseless 0.5.2'));
    expect(rust, contains('libsqlite3-sys 0.40.0'));
    expect(rust, isNot(contains('deep_filter 0.5.6')));
  });

  test('the hand-kept credits name the natives, the fonts and the model '
      'notice cargo-about cannot carry', () {
    final extra = _packages('assets/extra_licenses.txt');
    for (final name in [
      'OpenSSL',
      'SQLCipher',
      'WebRTC',
      'libwebrtc (webrtc-sdk)',
      'boringssl (in WebRTC)',
      'openh264 (in WebRTC)',
      'ffmpeg (in WebRTC)',
      'flutter_webrtc',
      'svpng',
      'FFmpeg (ffmpeg.exe and ffmpeg-9.dll, Windows)',
      'audioswitch (Android)',
      'libwebp',
      'Firebase (Firebase, Android)',
      'Kotlin (Firebase, Android)',
      'Onest',
      'Geist Mono',
      'Noto Color Emoji',
      'Simple Icons',
      'DPDFNet-2 speech enhancement model (Ceva, in hollow_dpdf)',
      'MediaPipe selfie segmentation models (Google, in hollow_blur)',
    ]) {
      expect(extra, contains(name));
    }
  });

  test('every hand-kept entry names its package and carries a text', () {
    final entries =
        parseLicenseFile(File('assets/extra_licenses.txt').readAsStringSync(), fdroid: false);
    expect(entries.length, greaterThanOrEqualTo(66));
    for (final LicenseEntry e in entries) {
      expect(e.packages, isNotEmpty);
      expect(e.paragraphs.map((p) => p.text).join().trim(), isNotEmpty);
    }
  });

  test('the F-Droid page never names Firebase and keeps what still ships', () {
    List<String> names({required bool fdroid}) => [
          for (final asset in ['assets/rust_licenses.txt', 'assets/extra_licenses.txt'])
            for (final e in parseLicenseFile(File(asset).readAsStringSync(),
                fdroid: fdroid))
              ...[
                ...e.packages,
                if (e.paragraphs.any((p) => p.text.contains('Firebase'))) 'Firebase in a text',
              ],
        ];
    final page = names(fdroid: true);
    expect(page.where((n) => n.contains('Firebase')), isEmpty);
    expect(page, containsAll(['Kotlin (Android)', 'Guava JDK7 (Android)', 'OpenSSL']));
    expect(names(fdroid: false).length - page.length, 3);
  });

  test('both files are listed as assets', () {
    final pubspec = File('pubspec.yaml').readAsStringSync();
    expect(pubspec, contains('- assets/rust_licenses.txt'));
    expect(pubspec, contains('- assets/extra_licenses.txt'));
  });
}
