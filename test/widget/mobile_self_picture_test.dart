import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/status_provider.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/call/call_person_tile.dart';
import 'package:hollow/src/ui/mobile/mobile_call_video_view.dart';

import '../helpers/app_fonts.dart';
import '../helpers/fake_jsep.dart';
import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Our own picture in the corner of a phone's video call sits in a box of its
/// own shape: a 9:16 camera no longer has bars beside it.
///
/// With HOLLOW_SHOT_DIR set every shape is also drawn to a file, the picture
/// filled in where the video would be.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('shot');
  setUpAll(loadAppFonts);

  setUp(() {
    var textures = 0;
    final m = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    m.setMockMethodCallHandler(
        const MethodChannel('FlutterWebRTC.Event'), (_) async => null);
    m.setMockMethodCallHandler(const MethodChannel('FlutterWebRTC.Method'),
        (call) async {
      if (call.method != 'createVideoRenderer') return null;
      final id = ++textures;
      m.setMockMethodCallHandler(
          MethodChannel('FlutterWebRTC/Texture$id'), (_) async => null);
      return {'textureId': id};
    });
  });

  Future<RTCVideoRenderer> camera(WidgetTester tester, double w, double h,
      {int rotation = 0}) async {
    final r = RTCVideoRenderer();
    await tester.runAsync(() async {
      await r.initialize();
      // Without a stream the view draws no picture at all.
      r.srcObject = FakeJsepStream('cam');
      await Future<void>.delayed(const Duration(milliseconds: 5));
    });
    r.value =
        RTCVideoValue(width: w, height: h, rotation: rotation, renderVideo: w > 0);
    return r;
  }

  Future<void> show(WidgetTester tester, RTCVideoRenderer mine,
      {Size size = const Size(390, 844)}) async {
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    final theirs = await camera(tester, 1280, 720);
    await tester.pumpWidget(ProviderScope(
      overrides: [
        ...hollowTestOverrides(extra: [
          callProvider.overrideWith(() => _InCall(_Voice(mine, theirs))),
        ]),
        ringtonePathProvider.overrideWith(_NoRingtone.new),
        statusProvider.overrideWith(_QuietStatus.new),
      ],
      child: RepaintBoundary(
        key: shotKey,
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: HollowThemeData.dark(),
          home: const MobileCallScreen(peerId: kFriendPeerId1),
        ),
      ),
    ));
    await tester.pump(const Duration(milliseconds: 300));
  }

  Finder box() => find.byWidgetPredicate(
      (w) => w is CallPersonTile && w.person.isSelf);

  /// The screen with every picture filled in: the video texture is empty here.
  Future<void> shoot(WidgetTester tester, String name) async {
    final dir = Platform.environment['HOLLOW_SHOT_DIR'];
    if (dir == null) return;
    final frames = [
      for (final e in find.byType(Texture).evaluate())
        tester.getRect(find.byWidget(e.widget)),
    ];
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      final base = await boundary.toImage();
      final rec = ui.PictureRecorder();
      final canvas = Canvas(rec)..drawImage(base, Offset.zero, Paint());
      for (final (i, r) in frames.indexed) {
        canvas.drawRect(
            r,
            Paint()
              ..shader = ui.Gradient.linear(
                  r.topLeft,
                  r.bottomRight,
                  i == 0
                      ? const [Color(0xFF3B4A6B), Color(0xFF7A5C8E)]
                      : const [Color(0xFF2F8F7B), Color(0xFFE0B354)]));
        canvas.drawCircle(r.center, r.shortestSide * 0.22,
            Paint()..color = const Color(0x66FFFFFF));
      }
      final image =
          await rec.endRecording().toImage(base.width, base.height);
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      File('$dir/$name.png')
        ..parent.createSync(recursive: true)
        ..writeAsBytesSync(data!.buffer.asUint8List());
    });
  }

  for (final (name, w, h, rotation, expected) in [
    ('upright 9 to 16', 720.0, 1280.0, 0, const Size(90, 160)),
    ('wide 16 to 9', 1280.0, 720.0, 0, const Size(160, 90)),
    ('wide by its rotation', 720.0, 1280.0, 90, const Size(160, 90)),
    ('upright by its rotation', 1280.0, 720.0, 270, const Size(90, 160)),
    ('upright 3 to 4', 480.0, 640.0, 0, const Size(90, 120)),
    ('wide 4 to 3', 640.0, 480.0, 0, const Size(120, 90)),
    ('no frame yet', 0.0, 0.0, 0, const Size(90, 160)),
  ]) {
    testWidgets('$name sits in a ${expected.width.round()}x'
        '${expected.height.round()} box', (tester) async {
      debugDefaultTargetPlatformOverride = TargetPlatform.android;
      final mine = await camera(tester, w, h, rotation: rotation);
      await show(tester, mine);
      expect(tester.getSize(box()), expected);
      expect(tester.takeException(), isNull);
      await shoot(tester, name.replaceAll(' ', '_'));
      await tester.pumpWidget(const SizedBox());
      debugDefaultTargetPlatformOverride = null;
    });
  }

  testWidgets('a phone turned on its side turns the box, on the screen still',
      (tester) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    final mine = await camera(tester, 720, 1280);
    await show(tester, mine);
    // As far left as it goes; the first moves only win the gesture.
    await tester.timedDrag(
        box(), const Offset(-900, 0), const Duration(milliseconds: 300));
    await tester.pump();
    final corner = tester.getRect(box());
    expect(corner.left, inInclusiveRange(0, 40), reason: 'the drag moved it');
    mine.value = const RTCVideoValue(
        width: 1280, height: 720, renderVideo: true);
    await tester.pump();
    final turned = tester.getRect(box());
    expect(turned.size, const Size(160, 90));
    expect(turned.left, greaterThanOrEqualTo(0));
    expect(turned.right, lessThanOrEqualTo(390));
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    debugDefaultTargetPlatformOverride = null;
  });
}

class _Voice extends Fake implements VoiceService {
  _Voice(this.localRenderer, this.remoteRenderer);

  @override
  final RTCVideoRenderer localRenderer;

  @override
  final RTCVideoRenderer remoteRenderer;
}

class _InCall extends CallNotifier {
  _InCall(this._voice);
  final VoiceService _voice;

  @override
  VoiceService get voiceService => _voice;

  @override
  CallState build() => CallState(
        status: CallStatus.active,
        peerId: kFriendPeerId1,
        callId: 'c1',
        direction: CallDirection.outgoing,
        startedAt: DateTime.now(),
        isVideoCall: true,
        isVideoEnabled: true,
        remoteVideoEnabled: true,
      );
}

class _QuietStatus extends StatusNotifier {
  @override
  StatusState build() => const StatusState();
}

class _NoRingtone extends RingtonePathNotifier {
  @override
  Future<String?> build() async => null;
}
