import 'dart:async';

import 'package:audioplayers/audioplayers.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';

/// Windows, by hand: `flutter test integration_test/windows_audio_dispose_test.dart
/// -d windows`. A source loads on a thread of its own, and disposing the player under
/// it (a call answered at the first ring) ended the process.
void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('a player disposed while its source loads leaves the app alive', (
    tester,
  ) async {
    const rounds = 100, atOnce = 4;
    await tester.runAsync(() async {
      for (var round = 0; round < rounds; round++) {
        await Future.wait([
          for (var i = 0; i < atOnce; i++) _loadAndDrop((round + i * 11) % 45),
        ]);
      }
      // A load still under way when its player went ends within this.
      await Future<void>.delayed(const Duration(seconds: 2));
    });
  });

  testWidgets('a sound still plays to its end', (tester) async {
    await tester.runAsync(() async {
      final player = AudioPlayer();
      final done = player.onPlayerComplete.first;
      await player.setVolume(0);
      await player.play(AssetSource('sounds/join_voice.wav'));
      await done.timeout(const Duration(seconds: 15));
      await player.dispose();
    });
  });

  testWidgets('a sound played from its bytes plays to its end', (tester) async {
    await tester.runAsync(() async {
      final wav = await rootBundle.load('assets/sounds/join_voice.wav');
      final player = AudioPlayer();
      final done = player.onPlayerComplete.first;
      await player.setVolume(0);
      await player.play(BytesSource(Uint8List.sublistView(wav)));
      await done.timeout(const Duration(seconds: 15));
      await player.dispose();
    });
  });

  // The way of a received file: the chat plays it from its bytes.
  testWidgets('bytes that are no sound are an error, not the end of the app', (
    tester,
  ) async {
    await tester.runAsync(() async {
      final junk = Uint8List.fromList(
        List.generate(20000, (i) => (i * 31 + 7) & 0xff),
      );
      final player = AudioPlayer();
      await expectLater(
        player
            .setSource(BytesSource(junk))
            .timeout(const Duration(seconds: 10)),
        throwsA(isNot(isA<TimeoutException>())),
      );
      await player.dispose();
    });
  });
}

Future<void> _loadAndDrop(int afterMs) async {
  final player = AudioPlayer();
  await player.setVolume(0);
  // Never completes for a player that went first.
  unawaited(
    player.setSource(AssetSource('sounds/default_ringtone.wav')).catchError((_) {}),
  );
  await Future<void>.delayed(Duration(milliseconds: afterMs));
  // [AudioPlayer.dispose] waits for nothing but the platform calls.
  await player.dispose().timeout(const Duration(seconds: 5), onTimeout: () {});
}
