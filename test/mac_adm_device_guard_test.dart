/// macOS call audio on WebRTC-SDK's stock CoreAudio device module (Dec 3 hand
/// checks): a mic picked in Settings must reach the module, and playout must
/// follow a device that changes rate (AirPods mic = Bluetooth HFP, 24 kHz).
/// The native proofs are `run_native_tests.sh gum-source-darwin
/// adm-device-darwin adm-rate-darwin`; this guard keeps the plugin wired to
/// them on every host.
library;

import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

String _read(String path) =>
    File(path).readAsStringSync().replaceAll('\r\n', '\n');

const _classes = 'packages/flutter_webrtc/common/darwin/Classes';

String _method(String src, String signature, String next) {
  final from = src.indexOf(signature);
  expect(from, isNonNegative, reason: '$signature not found');
  final to = src.indexOf(next, from + signature.length);
  return src.substring(from, to < 0 ? src.length : to);
}

void main() {
  test('getUserMedia applies the sourceId on macOS', () {
    final body = _method(_read('$_classes/FlutterRTCMediaStream.m'),
        '- (void)getUserAudio:', '- (void)getUserMedia:');
    final select = body.indexOf('[self selectAudioInput:audioDeviceId');
    expect(select, isNonNegative);
    final guard = body.lastIndexOf('#if', select);
    // TargetConditionals defines TARGET_OS_IPHONE (as 0) on macOS, so a
    // `!defined(TARGET_OS_IPHONE)` guard compiles the selection out there.
    expect(body.substring(guard, body.indexOf('\n', guard)), '#if TARGET_OS_OSX');
    expect(body, isNot(contains('!defined(TARGET_OS_IPHONE)')));
  });

  test('macOS device picks go through MacAdmDevices, off the platform thread', () {
    final src = _read('$_classes/FlutterRTCMediaStream.m');
    final input = _method(src, '- (void)selectAudioInput:', '- (void)selectAudioOutput:');
    // The async pick: each move blocks on the device, never on the platform
    // thread.
    expect(input, matches(RegExp(r'\[MacAdmDevices pickInput:deviceId\s+on:\S+\s+completion:')));
    final output = _method(src, '- (void)selectAudioOutput:', '\n@end');
    expect(output, matches(RegExp(r'\[MacAdmDevices pickOutput:deviceId\s+on:\S+\s+completion:')));
    // The raw setters are refused while a side runs and know no CoreAudio UID.
    expect(input, isNot(contains('setInputDevice:')));
    expect(output, isNot(contains('setOutputDevice:')));
  });

  test('the plugin re-applies picks per connection and watches the format', () {
    final plugin = _read('$_classes/FlutterWebRTCPlugin.m');
    final create = _method(plugin, '@"createPeerConnection" isEqualToString',
        '@"getUserMedia" isEqualToString');
    expect(create, contains('[MacAdmDevices applyPicksLaterOn:'));
    final init = _method(plugin, '- (void)initialize:(NSArray*)networkIgnoreMask',
        'RTCPeerConnectionFactoryOptions');
    expect(init, contains('[[MacAdmFormatWatch alloc] initWithModule:'));
    expect(init, contains('[_admFormatWatch start]'));
  });
}
