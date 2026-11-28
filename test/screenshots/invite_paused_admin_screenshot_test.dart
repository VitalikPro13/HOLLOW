import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/dialogs/invite_dialog.dart';
import 'package:hollow/src/ui/mobile/mobile_server_settings_route.dart';
import 'package:hollow/src/ui/server_settings/pages/access_page.dart';
import 'package:hollow/src/ui/server_settings/server_settings_place.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Before|after of the paused invite links line an ADMIN sees (HOL-SEC-235,
/// tmp7 item 11): Server settings > Access and the invite dialog, desktop
/// 1440x900 and phone 390x844, dark. "Before" is what the same admin saw with
/// links already paused: no word on Access and a link that lets nobody in.
/// Writes ONE combined image, plus one sheet of the line's other states: light,
/// phones 375 and 320 wide, text scale 2.0.
///
/// Output: $HOLLOW_SHOT_DIR/invite_paused_admin, else
/// build/ui_screenshots/invite_paused_admin.
final _desktop = TargetPlatformVariant.only(TargetPlatform.windows);
final _phone = TargetPlatformVariant.only(TargetPlatform.android);

class _Api implements RustLibApi {
  /// The member read; "before" stands for the build that had none.
  bool paused = false;

  /// Rust cannot tell (node down or slow): the t7 review's F1 state.
  bool unknown = false;

  @override
  Future<crdt_api.InviteLinkFfi?> crateApiCrdtInviteLink(
          {required String serverId}) async =>
      unknown
          ? null
          : crdt_api.InviteLinkFfi(
              ours: false, paused: paused, key: paused ? null : 'K' * 43);

  @override
  String? crateApiCrdtServerInviteKey({required String serverId}) => 'K' * 43;

  @override
  String? crateApiCrdtServerInviteOwner({required String serverId}) => null;

  @override
  String? crateApiCrdtServerHomeRelay({required String serverId}) => null;

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}

class _Servers extends ServerListNotifier {
  @override
  Map<String, ServerInfo> build() => {
        for (final e in testServers.entries)
          e.key: e.key == kServerId1 ? e.value.copyWith(name: 'Synth Lab') : e.value,
      };
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final sep = Platform.pathSeparator;
  final outDir =
      '${Platform.environment['HOLLOW_SHOT_DIR'] ?? '${Directory.current.path}${sep}build${sep}ui_screenshots'}'
      '${sep}invite_paused_admin';
  final api = _Api();
  final shots = <String, ui.Image>{};

  setUpAll(() async {
    RustLib.initMock(api: api);
    final lucide =
        await rootBundle.load('packages/lucide_icons_flutter/assets/lucide.ttf');
    await (FontLoader('packages/lucide_icons_flutter/Lucide')
          ..addFont(Future.value(lucide)))
        .load();
    final families = <String, List<ByteData>>{};
    for (final face in Directory('assets/fonts').listSync()) {
      final name = face.uri.pathSegments.last;
      if (!name.endsWith('.ttf')) continue;
      final family = name.startsWith('Onest')
          ? 'Onest'
          : name.startsWith('GeistMono')
              ? 'GeistMono'
              : null;
      if (family == null) continue;
      final bytes = File(face.path).readAsBytesSync();
      families.putIfAbsent(family, () => []).add(ByteData.view(bytes.buffer));
    }
    for (final e in families.entries) {
      final loader = FontLoader(e.key);
      for (final b in e.value) {
        loader.addFont(Future.value(b));
      }
      await loader.load();
    }
  });

  Future<void> settle(WidgetTester tester, {int rounds = 6}) async {
    for (var i = 0; i < rounds; i++) {
      await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 120)));
      await tester.pump(const Duration(milliseconds: 100));
    }
  }

  Future<void> capture(WidgetTester tester, String name) async {
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      shots[name] = await boundary.toImage();
    });
  }

  Future<void> finish(WidgetTester tester) async {
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(minutes: 2));
  }

  List<Override> overrides() => hollowTestOverrides(extra: [
        serverListProvider.overrideWith(_Servers.new),
        myPermissionsProvider(kServerId1).overrideWith((_) async => Permission.all),
        myRoleProvider(kServerId1).overrideWith((_) async => 'admin'),
        serverSettingProvider.overrideWith((ref, _) async => ''),
        serverCapacityProvider.overrideWith((ref, _) => null),
        serverMembersProvider(kServerId1).overrideWith((_) async => const []),
        serverLabelsProvider(kServerId1)
            .overrideWith((_) async => const <crdt_api.LabelFfi>[]),
        serverChannelsProvider(kServerId1).overrideWith((_) async => testChannels),
      ]);

  Future<void> pump(WidgetTester tester,
      {required bool phone,
      double width = 390,
      bool light = false,
      double scale = 1}) async {
    tester.view.physicalSize =
        phone ? Size(width, 844) : const Size(1440, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    final container = ProviderContainer(overrides: overrides());
    addTearDown(container.dispose);
    if (!phone) {
      container.read(selectedServerProvider.notifier).state = kServerId1;
      openServerSettings(container.read, kServerId1,
          page: ServerSettingsPage.access);
    }
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: RepaintBoundary(
        key: shotKey,
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
          builder: (context, child) => MediaQuery(
            data: MediaQuery.of(context)
                .copyWith(textScaler: TextScaler.linear(scale)),
            child: child!,
          ),
          home: phone
              ? const MobileServerSettingsRoute(serverId: kServerId1)
              : const Scaffold(body: ServerSettingsPlace()),
        ),
      ),
    ));
    await settle(tester, rounds: phone ? 2 : 6);
    if (phone) {
      await tester.tap(find.text('Access'));
      await settle(tester);
    }
  }

  Future<void> invite(WidgetTester tester) async {
    final ctx = tester.element(find.byType(AccessPage));
    showInviteDialog(ctx, kServerId1);
    await settle(tester);
  }

  for (final paused in [false, true]) {
    final tag = paused ? 'after' : 'before';
    testWidgets('desktop $tag', (t) async {
      api.paused = paused;
      await pump(t, phone: false);
      await capture(t, 'desktop_access_$tag');
      await invite(t);
      await capture(t, 'desktop_invite_$tag');
      await finish(t);
    }, variant: _desktop);

    testWidgets('phone $tag', (t) async {
      api.paused = paused;
      await pump(t, phone: true);
      await capture(t, 'phone_access_$tag');
      await invite(t);
      await capture(t, 'phone_invite_$tag');
      await finish(t);
    }, variant: _phone);
  }

  // The line's other states, all paused.
  const variants = [
    (name: 'light_desktop', phone: false, width: 390.0, light: true, scale: 1.0),
    (name: 'phone_375', phone: true, width: 375.0, light: false, scale: 1.0),
    (name: 'phone_320', phone: true, width: 320.0, light: false, scale: 1.0),
    (name: 'phone_320_scale2', phone: true, width: 320.0, light: false, scale: 2.0),
    (name: 'light_phone_375', phone: true, width: 375.0, light: true, scale: 1.0),
  ];
  for (final v in variants) {
    testWidgets('variant ${v.name}', (t) async {
      api.paused = true;
      await pump(t, phone: v.phone, width: v.width, light: v.light, scale: v.scale);
      if (v.scale > 1) {
        await t.scrollUntilVisible(find.text('Invite links are paused'), 200,
            scrollable: find.byType(Scrollable).first);
        await settle(t, rounds: 2);
      }
      await capture(t, '${v.name}_access');
      await invite(t);
      await capture(t, '${v.name}_invite');
      await finish(t);
    }, variant: v.phone ? _phone : _desktop);
  }

  // An unknown read: before, the dialog showed the link as if it worked (the
  // "before" invite shots above); now it says it could not check.
  for (final v in const [
    (name: 'desktop', phone: false, width: 390.0),
    (name: 'phone', phone: true, width: 390.0),
    (name: 'phone_320', phone: true, width: 320.0),
  ]) {
    testWidgets('unknown ${v.name}', (t) async {
      api
        ..paused = false
        ..unknown = true;
      await pump(t, phone: v.phone, width: v.width);
      await invite(t);
      await capture(t, '${v.name}_invite_unknown');
      api.unknown = false;
      await finish(t);
    }, variant: v.phone ? _phone : _desktop);
  }

  Future<void> sheet(List<List<String>> rows, String file) async {
    const gap = 24.0;
    double width = 0, height = 0;
    for (final r in rows) {
      final w = r.fold<double>(0, (a, n) => a + shots[n]!.width + gap) - gap;
      width = w > width ? w : width;
      final h = r.fold<int>(0, (a, n) => shots[n]!.height > a ? shots[n]!.height : a);
      height += h + gap;
    }
    final recorder = ui.PictureRecorder();
    final canvas = Canvas(recorder);
    // design-ignore: a neutral mat between screenshots, not app UI
    canvas.drawRect(Rect.fromLTWH(0, 0, width, height), Paint()..color = const Color(0xFF808080));
    double y = 0;
    for (final r in rows) {
      double x = 0;
      var h = 0;
      for (final n in r) {
        canvas.drawImage(shots[n]!, Offset(x, y), Paint());
        x += shots[n]!.width + gap;
        if (shots[n]!.height > h) h = shots[n]!.height;
      }
      y += h + gap;
    }
    final image = await recorder
        .endRecording()
        .toImage(width.toInt(), (height - gap).toInt());
    final data = await image.toByteData(format: ui.ImageByteFormat.png);
    final out = File('$outDir$sep$file');
    out.parent.createSync(recursive: true);
    out.writeAsBytesSync(data!.buffer.asUint8List());
    debugPrint('[screenshot] wrote ${out.path}');
  }

  testWidgets('combine before|after', (t) async {
    await t.runAsync(() async {
      await sheet([
        ['desktop_access_before', 'desktop_access_after'],
        ['desktop_invite_before', 'desktop_invite_after'],
        ['phone_access_before', 'phone_access_after', 'phone_invite_before', 'phone_invite_after'],
      ], 'invite_paused_admin_before_after.png');
      await sheet([
        ['light_desktop_access', 'light_desktop_invite'],
        ['phone_375_access', 'phone_375_invite', 'light_phone_375_access', 'light_phone_375_invite'],
        ['phone_320_access', 'phone_320_invite', 'phone_320_scale2_access', 'phone_320_scale2_invite'],
      ], 'invite_paused_admin_states.png');
      await sheet([
        ['desktop_invite_before', 'desktop_invite_unknown'],
        ['phone_invite_before', 'phone_invite_unknown', 'phone_320_invite_unknown'],
      ], 'invite_link_unknown_before_after.png');
    });
  });
}
