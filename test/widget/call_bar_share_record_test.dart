/// The call bar while we share and record: "Change what you share" sits next
/// to Stop sharing (#172), and our own recording carries its Stop beside the
/// REC timer whatever the stage does (#171), not only inside More.
library;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/recording_provider.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/call/call_stage_bar.dart';

import '../helpers/test_app.dart';

class _Rec extends RecordingNotifier {
  final RecordingState initial;
  _Rec(this.initial);
  int stops = 0;

  @override
  RecordingState build() => initial;

  @override
  Future<void> stopRecording() async {
    stops++;
    state = const RecordingState();
  }
}

CallBarModel _bar({required bool sharing, VoidCallback? onChangeSource}) =>
    CallBarModel(
      startedAt: DateTime.now(),
      muted: false,
      deafened: false,
      onMute: () {},
      onDeafen: () {},
      cameraOn: false,
      onCamera: () {},
      sharing: sharing,
      onShare: () {},
      onChangeSource: onChangeSource,
      layout: null,
      onLayout: null,
      fullscreen: false,
      onFullscreen: null,
      watching: false,
      leaveLabel: 'Leave the room',
      onLeave: () {},
    );

Finder _button(String label) => find.byWidgetPredicate(
    (w) => w is CallToggleButton && w.label == label);

void main() {
  Future<_Rec> pump(WidgetTester tester, CallBarModel model,
      {RecordingState rec = const RecordingState()}) async {
    tester.view.physicalSize = const Size(1400, 400);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(() {
      tester.view.resetPhysicalSize();
      tester.view.resetDevicePixelRatio();
    });
    final notifier = _Rec(rec);
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(
          extra: [recordingProvider.overrideWith(() => notifier)]),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(body: Center(child: CallStageBar(model: model))),
      ),
    ));
    await tester.pump();
    return notifier;
  }

  group('change what you share', () {
    testWidgets('offered next to Stop sharing while we share', (tester) async {
      var changes = 0;
      await pump(tester, _bar(sharing: true, onChangeSource: () => changes++));
      expect(_button('Stop sharing'), findsOneWidget);
      await tester.tap(_button('Change what you share'));
      expect(changes, 1);
    });

    testWidgets('absent while we share nothing', (tester) async {
      await pump(tester, _bar(sharing: false, onChangeSource: () {}));
      expect(_button('Change what you share'), findsNothing);
    });
  });

  group('our recording', () {
    testWidgets('stops from the bar itself', (tester) async {
      final rec = await pump(tester, _bar(sharing: false),
          rec: RecordingState(
              isMyRecording: true, myStartedAt: DateTime.now()));
      await tester.tap(_button('Stop recording'));
      await tester.pump();
      expect(rec.stops, 1);
      expect(_button('Stop recording'), findsNothing);
    });

    testWidgets("someone else's recording shows REC with no Stop",
        (tester) async {
      await pump(tester, _bar(sharing: false),
          rec: const RecordingState(remoteRecorders: {'mira'}));
      expect(find.text('REC'), findsOneWidget);
      expect(_button('Stop recording'), findsNothing);
    });
  });
}
