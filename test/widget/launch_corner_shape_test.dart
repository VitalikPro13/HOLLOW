/// The person's shapes are read before the shell opens, or every launch draws the
/// old ones first.
library;

import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/corner_shape_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/rust/api/identity.dart';
import 'package:hollow/src/rust/api/roster.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/corner_shape.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/ui/mobile/mobile_shell.dart';
import 'package:hollow/src/ui/shell/hollow_shell.dart';

import '../helpers/test_app.dart';

/// Every call takes 1 ms, as a trip to Rust and back does.
Future<T> _trip<T>(T v) =>
    Future.delayed(const Duration(milliseconds: 1), () => v);

class _Api implements RustLibApi {
  @override
  Future<bool> crateApiStorageHasIdentity() => _trip(true);
  @override
  Future<bool> crateApiStorageHasPendingWipe() => _trip(false);
  @override
  Future<bool> crateApiStorageSettleLinkThrowaway() => _trip(false);
  @override
  Future<bool> crateApiStorageHasPendingLink() => _trip(false);
  @override
  Future<void> crateApiRecoverySettleRelink() => _trip(null);
  @override
  Future<void> crateApiIdentitySettleKeychainMove() => _trip(null);
  @override
  Future<IdentityInfo> crateApiIdentityUnlockIdentity({String? password}) =>
      _trip(const IdentityInfo(peerId: 'me', devicePeerId: 'dev'));
  @override
  Future<ProtectionStatus> crateApiIdentityGetIdentityProtectionStatus() =>
      _trip(const ProtectionStatus(
          isEncrypted: false,
          hasPassword: false,
          hasOsKeychain: false,
          osKeychainAvailable: true));
  @override
  Future<RosterStatus> crateApiRosterRosterStatus() => _trip(const RosterStatus(
      member: true, protected: true, backupWait: false, devices: []));
  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) {
    return _trip(key == 'avatar_shape' ? 'circle' : null);
  }

  @override
  dynamic noSuchMethod(Invocation i) {
    final name = i.memberName.toString();
    if (name.contains('crateApi')) {
      return _trip<Null>(null);
    }
    return super.noSuchMethod(i);
  }
}

class _Identity extends IdentityNotifier {
  @override
  IdentityState build() => const IdentityState();
  @override
  Future<void> load() async =>
      state = const IdentityState(peerId: 'me', isLoaded: true);
}

final class _NoFiles extends IOOverrides {
  @override
  File createFile(String path) =>
      ['profiles.json', 'identity.key', 'custom_background.img']
              .any(path.endsWith)
          ? _Missing(path)
          : super.createFile(path);
}

class _Missing implements File {
  _Missing(this.path);
  @override
  final String path;
  @override
  bool existsSync() => false;
  @override
  Future<bool> exists() async => false;
  @override
  dynamic noSuchMethod(Invocation i) => super.noSuchMethod(i);
}

void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));

  testWidgets('the shell opens in the shape the person chose',
      (tester) async {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            const MethodChannel('plugins.flutter.io/path_provider'),
            (_) async => null);
    IOOverrides.global = _NoFiles();
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    try {
      tester.view.physicalSize = const Size(390, 844);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      await tester.pumpWidget(ProviderScope(
        overrides: hollowTestOverrides(
            extra: [identityProvider.overrideWith(_Identity.new)]),
        child: Consumer(
          builder: (context, ref, _) => MaterialApp(
              theme: ref.watch(appThemeProvider), home: const HollowShell()),
        ),
      ));
      var wrong = 0;
      var opened = false;
      AvatarShape? last;
      for (var i = 0; i < 1500; i++) {
        await tester.pump(const Duration(milliseconds: 1));
        final shell = find.byType(MobileShell);
        if (shell.evaluate().isEmpty) continue;
        opened = true;
        last = HollowTheme.of(tester.element(shell)).avatarShape;
        if (last == AvatarShape.circle) break;
        wrong++;
      }
      expect(opened, isTrue, reason: 'the shell never opened');
      expect(last, AvatarShape.circle, reason: 'the shape never loaded');
      // A theme change is drawn from the frame after it, so one is the floor.
      expect(wrong, lessThanOrEqualTo(1),
          reason: 'frames of the open shell that drew Soft for a Circle person');
    } finally {
      debugDefaultTargetPlatformOverride = null;
      IOOverrides.global = null;
      // The rest of the start runs on; it may not outlive the shell.
      await tester.pump(const Duration(seconds: 5));
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(minutes: 1));
    }
  });
}
