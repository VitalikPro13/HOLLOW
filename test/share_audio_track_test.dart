import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
// ignore: implementation_imports
import 'package:flutter_webrtc/src/native/event_channel.dart';

/// The Dart face of the fork's share-audio track. What the native half does
/// with these calls is run_native_tests.sh share-audio.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const channel = MethodChannel('FlutterWebRTC.Method');
  final messenger =
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
  final calls = <MethodCall>[];
  var starts = true, held = false;
  var run = 0;

  /// What native says between a call and its answer.
  void Function()? beforeAnswer;
  void event(Map<String, Object?> map) =>
      FlutterWebRTCEventChannel.instance.eventListener(map);
  void ended(int run, {String id = 't1'}) =>
      event({'event': 'shareAudioEnded', 'trackId': id, 'run': run});

  setUp(() {
    calls.clear();
    starts = true;
    held = false;
    run = 0;
    beforeAnswer = null;
    messenger.setMockMethodCallHandler(channel, (call) async {
      if (call.method == 'initialize') return null;
      calls.add(call);
      final source = call.method == 'createShareAudioTrack'
          ? call.arguments
          : (call.arguments as Map)['source'];
      if (call.method != 'disposeShareAudioTrack' && source != null) run++;
      final now = run;
      beforeAnswer?.call();
      await pumpEventQueue();
      return switch (call.method) {
        'createShareAudioTrack' => {
            'trackId': 't1',
            'started': starts,
            'run': now,
          },
        'setShareAudioSource' => {
            'started': source != null && starts,
            'run': now,
          },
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

  test('a helper that quits by itself is told once, and never one that was '
      'replaced', () async {
    final share = await ShareAudioTrack.create(one);
    var ends = 0;
    share.onEnded = () => ends++;
    ended(1, id: 'another');
    await pumpEventQueue();
    expect(ends, 0);
    expect(share.hasSource, isTrue);

    ended(1);
    await pumpEventQueue();
    expect(ends, 1);
    expect(share.hasSource, isFalse, reason: 'the track is silent');
    ended(1);
    await pumpEventQueue();
    expect(ends, 1);

    expect(await share.setSource(two), isTrue);
    // The first one's end, late: the second still runs.
    ended(1);
    await pumpEventQueue();
    expect(share.hasSource, isTrue);
    expect(ends, 1);
    await share.dispose();
  });

  test('a helper that quit before its answer never reads as started', () async {
    beforeAnswer = () => ended(run);
    final share = await ShareAudioTrack.create(one);
    var ends = 0;
    share.onEnded = () => ends++;
    expect(share.hasSource, isFalse);
    expect(await share.setSource(two), isFalse);
    expect(share.hasSource, isFalse);
    expect(ends, 0, reason: 'the answer already says so');
    beforeAnswer = null;
    expect(await share.setSource(one), isTrue);
    await share.dispose();
  });

  test('what a helper writes about itself reaches the app', () async {
    final lines = <String>[];
    ShareAudioTrack.onLog = lines.add;
    addTearDown(() => ShareAudioTrack.onLog = null);
    final share = await ShareAudioTrack.create(one);
    event({'event': 'shareAudioLog', 'trackId': 't1', 'line': '[PIPE] hello'});
    await pumpEventQueue();
    expect(lines, ['[PIPE] hello']);
    await share.dispose();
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
          // The native tests stand in for a whole track factory.
          if (RegExp(r'\.(cc|cpp|h)$').hasMatch(f.path) &&
              !f.uri.pathSegments.contains('test') &&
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
