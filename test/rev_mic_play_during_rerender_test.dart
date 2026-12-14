// Reviewer probe (#203): Play processed is live during a re-render, and the
// render landing deletes the file that press is opening.
// ignore_for_file: depend_on_referenced_packages
import 'dart:async';
import 'dart:io';

import 'package:audioplayers_platform_interface/audioplayers_platform_interface.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/mic_level_capture.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/voice/voice_chain_settings.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/ui/settings/voice_mic_test.dart';

import 'helpers/fake_mic.dart';

class _Api implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Future<void>.value();
}

class _Global implements GlobalAudioplayersPlatformInterface {
  @override
  Stream<GlobalAudioEvent> getGlobalEventStream() => const Stream.empty();
  @override
  dynamic noSuchMethod(Invocation invocation) => Future<void>.value();
}

class _Players implements AudioplayersPlatformInterface {
  final events = <String, StreamController<AudioEvent>>{};
  Completer<void>? sourceGate;
  final opened = <String>[];
  final stopped = <String>[];

  @override
  Stream<AudioEvent> getEventStream(String playerId) =>
      (events[playerId] ??= StreamController<AudioEvent>.broadcast()).stream;

  @override
  Future<void> setSourceUrl(String playerId, String url,
      {bool? isLocal, String? mimeType}) async {
    final g = sourceGate;
    if (g != null) await g.future; // the player is still opening the file
    opened.add(url);
    events[playerId]!.add(
        const AudioEvent(eventType: AudioEventType.prepared, isPrepared: true));
  }

  @override
  Future<void> stop(String playerId) async => stopped.add(playerId);

  @override
  Future<int?> getCurrentPosition(String playerId) async => 0;

  @override
  Future<int?> getDuration(String playerId) async => 1000;

  @override
  dynamic noSuchMethod(Invocation invocation) => Future<void>.value();
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => RustLib.initMock(api: _Api()));

  test('a play pressed during a re-render is not left on a deleted file',
      () async {
    GlobalAudioplayersPlatformInterface.instance = _Global();
    final players = _Players();
    AudioplayersPlatformInterface.instance = players;

    final dir = Directory.systemTemp.createTempSync('rev203p_');
    addTearDown(() => dir.deleteSync(recursive: true));
    MicTestController.tempDir = () => dir.path;
    final mic = FakeMic([], closeDelay: Duration.zero);
    micPcmBackendFactory = () => mic;
    debugOverlayMic = overlayMicOn(FakeMic([]), resumeDelay: Duration.zero);
    Completer<void>? gate;
    MicTestController.render = (inPath, outPath, s) async {
      final g = gate;
      if (g != null) await g.future;
      File(outPath).writeAsBytesSync(File(inPath).readAsBytesSync());
      return true;
    };
    addTearDown(() {
      MicTestController.render = renderVoiceTake;
      micPcmBackendFactory = MicPcmBackend.forPlatform;
    });
    var current = VoiceChainSettings.defaults;
    final c = MicTestController(
      inCall: () => false,
      inputDeviceId: () => null,
      deviceName: (_) => null,
      settings: () => current,
      notify: (_, _) {},
    );
    await c.start();
    for (var i = 0; i < 20; i++) {
      mic.feed(8000);
    }
    await Future<void>.delayed(Duration.zero);
    await c.finish();
    final previous = c.processedPath!;

    // A slider pause starts a re-render.
    gate = Completer<void>();
    current = VoiceChainSettings.natural;
    c.settingsChanged();
    await Future<void>.delayed(const Duration(milliseconds: 450));
    expect(c.rerendering, isTrue);

    // The person presses Play processed; the player is still opening it when
    // the render lands.
    players.sourceGate = Completer<void>();
    final playing = c.play(previous);
    await Future<void>.delayed(const Duration(milliseconds: 10));
    gate.complete();
    await Future<void>.delayed(const Duration(milliseconds: 20));
    players.sourceGate!.complete();
    await playing;
    await Future<void>.delayed(const Duration(milliseconds: 20));

    final stale = c.playingPath == previous;
    final deleted = !File(previous).existsSync();
    c.dispose();
    expect(stale && deleted, isFalse,
        reason: 'playing $previous (deleted=$deleted) while the panel offers '
            '${c.processedPath}');
  });

  test('a play pressed during a re-render plays the new take once it lands',
      () async {
    GlobalAudioplayersPlatformInterface.instance = _Global();
    final players = _Players();
    AudioplayersPlatformInterface.instance = players;

    final dir = Directory.systemTemp.createTempSync('rev203q_');
    addTearDown(() => dir.deleteSync(recursive: true));
    MicTestController.tempDir = () => dir.path;
    final mic = FakeMic([], closeDelay: Duration.zero);
    micPcmBackendFactory = () => mic;
    debugOverlayMic = overlayMicOn(FakeMic([]), resumeDelay: Duration.zero);
    Completer<void>? gate;
    MicTestController.render = (inPath, outPath, s) async {
      final g = gate;
      if (g != null) await g.future;
      File(outPath).writeAsBytesSync(File(inPath).readAsBytesSync());
      return true;
    };
    addTearDown(() {
      MicTestController.render = renderVoiceTake;
      micPcmBackendFactory = MicPcmBackend.forPlatform;
    });
    var current = VoiceChainSettings.defaults;
    final c = MicTestController(
      inCall: () => false,
      inputDeviceId: () => null,
      deviceName: (_) => null,
      settings: () => current,
      notify: (_, _) {},
    );
    addTearDown(c.dispose);
    await c.start();
    for (var i = 0; i < 20; i++) {
      mic.feed(8000);
    }
    await Future<void>.delayed(Duration.zero);
    await c.finish();
    final previous = c.processedPath!;

    gate = Completer<void>();
    current = VoiceChainSettings.natural;
    c.settingsChanged();
    await Future<void>.delayed(const Duration(milliseconds: 450));
    expect(c.rerendering, isTrue);

    await c.play(previous);
    expect(c.playPending, isTrue, reason: 'waits for the new take');
    expect(players.opened, isEmpty, reason: 'the file being replaced stays shut');

    gate.complete();
    await Future<void>.delayed(const Duration(milliseconds: 50));
    expect(c.playPending, isFalse);
    expect(c.processedPath, isNot(previous));
    expect(c.playingPath, c.processedPath);
    expect(players.opened.single, contains(c.processedPath!.split(Platform.pathSeparator).last));
  });
}
