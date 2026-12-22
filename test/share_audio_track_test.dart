import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';

/// The Dart face of the fork's share-audio track. What the native half does
/// with these calls is run_native_tests.sh share-audio.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const channel = MethodChannel('FlutterWebRTC.Method');
  final messenger =
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
  final calls = <MethodCall>[];
  var starts = true, held = false;

  setUp(() {
    calls.clear();
    starts = true;
    held = false;
    messenger.setMockMethodCallHandler(channel, (call) async {
      if (call.method == 'initialize') return null;
      calls.add(call);
      final source = call.method == 'createShareAudioTrack'
          ? call.arguments
          : (call.arguments as Map)['source'];
      return switch (call.method) {
        'createShareAudioTrack' => {'trackId': 't1', 'started': starts},
        'setShareAudioSource' => {'started': source != null && starts},
        'disposeShareAudioTrack' => {'disposed': !held},
        _ => throw MissingPluginException(call.method),
      };
    });
  });
  tearDown(() => messenger.setMockMethodCallHandler(channel, null));

  const one = ShareAudioSource('/app/capturer', ['--out', 'pcm']);
  const two = ShareAudioSource('/app/capturer', ['--window-xid', '7']);

  test('one track carries every source of a share', () async {
    final share = await ShareAudioTrack.create(one);
    expect(share.hasSource, isTrue);
    expect(share.track.id, 't1');
    expect(share.track.kind, 'audio');
    expect(await share.setSource(null), isFalse);
    expect(share.hasSource, isFalse);
    expect(await share.setSource(two), isTrue);
    expect(share.hasSource, isTrue);
    expect(await share.dispose(), isTrue);
    expect(share.hasSource, isFalse);
    expect([
      for (final c in calls) [c.method, c.arguments],
    ], [
      ['createShareAudioTrack', one.toMap()],
      ['setShareAudioSource', {'trackId': 't1', 'source': null}],
      ['setShareAudioSource', {'trackId': 't1', 'source': two.toMap()}],
      ['disposeShareAudioTrack', {'trackId': 't1'}],
    ]);
  });

  test('a helper that does not start and a dispose under a sender both say so',
      () async {
    starts = false;
    held = true;
    final share = await ShareAudioTrack.create(one);
    expect(share.hasSource, isFalse);
    expect(await share.setSource(two), isFalse);
    expect(await share.dispose(), isFalse);
  });

  test('every native child on Windows gets only the handles it is given', () {
    final spawners = [
      for (final dir in ['common/cpp', 'windows'])
        for (final f in Directory('packages/flutter_webrtc/$dir')
            .listSync(recursive: true)
            .whereType<File>())
          if (RegExp(r'\.(cc|cpp|h)$').hasMatch(f.path) &&
              RegExp(r'\bCreateProcess[AW]\s*\(')
                  .hasMatch(f.readAsStringSync()))
            f.uri.pathSegments.last,
    ];
    expect(spawners, ['hollow_spawn.cc'],
        reason: 'a child made outside SpawnHelper inherits every open pipe '
            'end, and another helper\'s end of file never comes');
    expect(
        File('packages/flutter_webrtc/windows/hollow_spawn.cc')
            .readAsStringSync(),
        contains('PROC_THREAD_ATTRIBUTE_HANDLE_LIST'));
  });

  test('a desktop capture opens no audio of its own', () {
    final asks = [
      for (final dir in ['common/cpp', 'windows', 'linux'])
        for (final f in Directory('packages/flutter_webrtc/$dir')
            .listSync(recursive: true)
            .whereType<File>())
          if (RegExp(r'\.(cc|cpp|h)$').hasMatch(f.path) &&
              RegExp(r'SourceType::kCustom|\bLoopbackCapturer\b')
                  .hasMatch(f.readAsStringSync()))
            f.uri.pathSegments.last,
    ];
    expect(asks, ['flutter_share_audio.cc'],
        reason: 'upstream\'s getDisplayMedia audio (#2060, #2115) keeps one '
            'unlocked capturer that two threads stop, and its sound carries '
            'the call\'s voices');
  });
}
