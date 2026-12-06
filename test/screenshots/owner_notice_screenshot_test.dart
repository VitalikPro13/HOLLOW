import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/owner_notice_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/mobile/mobile_server_settings_route.dart';
import 'package:hollow/src/ui/server_settings/server_settings_place.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Before|after of the owner's notices on Server settings > Access
/// (HOL-SEC-260, HOL-SEC-264): joins waiting over the daily limit for new
/// members, and a server too big for a fresh saved copy, plus the new members
/// per day field. Desktop 1440x900 and phone 390x844, dark and light.
///
/// Run once per tree with SHOT_MODE=before (the base) and SHOT_MODE=after; the
/// after run's last test puts each before beside its after, one image per
/// screen. Output: $HOLLOW_SHOT_DIR/owner_notice, else
/// build/ui_screenshots/owner_notice.
final _desktop = TargetPlatformVariant.only(TargetPlatform.windows);
final _phone = TargetPlatformVariant.only(TargetPlatform.android);

class _Api implements RustLibApi {
  @override
  Future<crdt_api.InviteLinkFfi?> crateApiCrdtInviteLink(
          {required String serverId}) async =>
      crdt_api.InviteLinkFfi(ours: true, paused: false, key: 'K' * 43);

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

class _Notices extends OwnerNoticeNotifier {
  final OwnerNotice notice;
  _Notices(this.notice);
  @override
  Map<String, Set<OwnerNotice>> build() => {
        kServerId1: {notice}
      };
}

typedef _Shot = ({
  String name,
  bool phone,
  double width,
  bool light,
  double scale,
  OwnerNotice notice,
});

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final sep = Platform.pathSeparator;
  final outDir =
      '${Platform.environment['HOLLOW_SHOT_DIR'] ?? '${Directory.current.path}${sep}build${sep}ui_screenshots'}'
      '${sep}owner_notice';
  final mode = Platform.environment['SHOT_MODE'] ?? 'after';
  final after = mode == 'after';

  setUpAll(() async {
    RustLib.initMock(api: _Api());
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
      final image = await boundary.toImage();
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      final out = File('$outDir$sep$mode$sep$name.png');
      out.parent.createSync(recursive: true);
      out.writeAsBytesSync(data!.buffer.asUint8List());
    });
  }

  Future<void> finish(WidgetTester tester) async {
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(minutes: 2));
  }

  Future<void> pump(WidgetTester tester, _Shot s) async {
    tester.view.physicalSize =
        s.phone ? Size(s.width, 844) : Size(s.width, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    final container = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      serverListProvider.overrideWith(_Servers.new),
      myPermissionsProvider(kServerId1).overrideWith((_) async => Permission.all),
      myRoleProvider(kServerId1).overrideWith((_) async => 'owner'),
      serverSettingProvider.overrideWith((ref, _) async => ''),
      serverCapacityProvider.overrideWith((ref, _) => null),
      serverMembersProvider(kServerId1).overrideWith((_) async => const []),
      serverLabelsProvider(kServerId1)
          .overrideWith((_) async => const <crdt_api.LabelFfi>[]),
      serverChannelsProvider(kServerId1).overrideWith((_) async => testChannels),
      ownerNoticeProvider.overrideWith(() => _Notices(s.notice)),
    ]));
    addTearDown(container.dispose);
    if (!s.phone) {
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
          theme: s.light ? HollowThemeData.light() : HollowThemeData.dark(),
          builder: (context, child) => MediaQuery(
            data: MediaQuery.of(context)
                .copyWith(textScaler: TextScaler.linear(s.scale)),
            child: child!,
          ),
          home: s.phone
              ? const MobileServerSettingsRoute(serverId: kServerId1)
              : const Scaffold(body: ServerSettingsPlace()),
        ),
      ),
    ));
    await settle(tester, rounds: s.phone ? 2 : 6);
    if (s.phone) {
      await tester.tap(find.text('Access'));
      await settle(tester);
    }
  }

  const joins = OwnerNotice.joinsWaiting;
  const full = OwnerNotice.checkpointTooLarge;
  // Shot both before and after, then paired.
  const paired = <_Shot>[
    (name: 'desktop_dark_joins', phone: false, width: 1440, light: false, scale: 1, notice: joins),
    (name: 'desktop_light_joins', phone: false, width: 1440, light: true, scale: 1, notice: joins),
    (name: 'desktop_dark_checkpoint', phone: false, width: 1440, light: false, scale: 1, notice: full),
    (name: 'phone_dark_joins', phone: true, width: 390, light: false, scale: 1, notice: joins),
    (name: 'phone_light_joins', phone: true, width: 390, light: true, scale: 1, notice: joins),
    (name: 'phone_dark_checkpoint', phone: true, width: 390, light: false, scale: 1, notice: full),
    (name: 'phone_light_checkpoint', phone: true, width: 390, light: true, scale: 1, notice: full),
  ];
  // The after's other states: narrow widths, text scale 2, Raise limit pressed.
  const extras = <_Shot>[
    (name: 'desktop_800_joins', phone: false, width: 800, light: false, scale: 1, notice: joins),
    (name: 'desktop_raise', phone: false, width: 1440, light: false, scale: 1, notice: joins),
    (name: 'phone_375_joins', phone: true, width: 375, light: false, scale: 1, notice: joins),
    (name: 'phone_320_checkpoint', phone: true, width: 320, light: false, scale: 1, notice: full),
    (name: 'phone_320_scale2_joins', phone: true, width: 320, light: false, scale: 2, notice: joins),
  ];

  for (final s in paired) {
    testWidgets('$mode ${s.name}', (t) async {
      await pump(t, s);
      await capture(t, s.name);
      await finish(t);
    }, variant: s.phone ? _phone : _desktop);
  }

  for (final s in extras) {
    testWidgets('$mode ${s.name}', (t) async {
      if (!after) return;
      await pump(t, s);
      if (s.scale > 1) {
        await t.scrollUntilVisible(
            find.text('New members are waiting to join'), 200,
            scrollable: find.byType(Scrollable).first);
        await settle(t, rounds: 2);
      }
      if (s.name == 'desktop_raise') {
        await t.tap(find.text('Raise limit'));
        await settle(t, rounds: 3);
      }
      await capture(t, s.name);
      await finish(t);
    }, variant: s.phone ? _phone : _desktop);
  }

  Future<ui.Image?> load(String m, String name) async {
    final f = File('$outDir$sep$m$sep$name.png');
    if (!f.existsSync()) return null;
    final codec = await ui.instantiateImageCodec(f.readAsBytesSync());
    return (await codec.getNextFrame()).image;
  }

  Future<void> sheet(List<List<String>> rows, String file) async {
    const gap = 24.0;
    final images = <List<ui.Image>>[];
    for (final r in rows) {
      final row = <ui.Image>[];
      for (final key in r) {
        final i = key.indexOf(':');
        final img = await load(key.substring(0, i), key.substring(i + 1));
        if (img != null) row.add(img);
      }
      if (row.isNotEmpty) images.add(row);
    }
    if (images.isEmpty) return;
    double width = 0, height = 0;
    for (final r in images) {
      final w = r.fold<double>(0, (a, i) => a + i.width + gap) - gap;
      width = w > width ? w : width;
      height += r.fold<int>(0, (a, i) => i.height > a ? i.height : a) + gap;
    }
    final recorder = ui.PictureRecorder();
    final canvas = Canvas(recorder);
    // design-ignore: a neutral mat between screenshots, not app UI
    canvas.drawRect(Rect.fromLTWH(0, 0, width, height), Paint()..color = const Color(0xFF808080));
    double y = 0;
    for (final r in images) {
      double x = 0;
      var h = 0;
      for (final i in r) {
        canvas.drawImage(i, Offset(x, y), Paint());
        x += i.width + gap;
        if (i.height > h) h = i.height;
      }
      y += h + gap;
    }
    final image = await recorder
        .endRecording()
        .toImage(width.toInt(), (height - gap).toInt());
    final data = await image.toByteData(format: ui.ImageByteFormat.png);
    final out = File('$outDir$sep$file');
    out.writeAsBytesSync(data!.buffer.asUint8List());
    debugPrint('[screenshot] wrote ${out.path}');
  }

  testWidgets('combine before|after', (t) async {
    if (!after) return;
    List<String> pair(String n) => ['before:$n', 'after:$n'];
    await t.runAsync(() async {
      await sheet([
        pair('desktop_dark_joins'),
        pair('desktop_light_joins'),
        pair('desktop_dark_checkpoint'),
      ], 'owner_notice_desktop_before_after.png');
      await sheet([
        [...pair('phone_dark_joins'), ...pair('phone_light_joins')],
        [...pair('phone_dark_checkpoint'), ...pair('phone_light_checkpoint')],
      ], 'owner_notice_phone_before_after.png');
      await sheet([
        ['after:desktop_800_joins', 'after:desktop_raise'],
        ['after:phone_375_joins', 'after:phone_320_checkpoint', 'after:phone_320_scale2_joins'],
      ], 'owner_notice_states.png');
    });
  });
}
