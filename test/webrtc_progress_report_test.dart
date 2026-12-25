import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/webrtc_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

/// Rust takes a file for still arriving while it hears of its bytes, so a slow data
/// channel has to be heard of too, and a stalled one must not be.
void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(api.reports.clear);

  const mb = 1024 * 1024;

  test('a slow transfer reports every two seconds, once', () async {
    final r = await _Rig.open();
    r.first(size: 4 * mb, payload: 1000);
    expect(api.reports, [1000]);
    // 10 KB twice a second: the byte step alone is 25 s away.
    for (var i = 0; i < 12; i++) {
      r.clock = r.clock.add(const Duration(milliseconds: 500));
      r.more(5000);
    }
    expect(api.reports, [1000, 21000, 41000, 61000]);
    await r.service.dispose();
  });

  test('a fast transfer reports at its byte steps only', () async {
    final r = await _Rig.open();
    r.first(size: 4 * mb, payload: 0);
    const chunk = 64 * 1024;
    while (r.sent < 4 * mb) {
      r.clock = r.clock.add(const Duration(milliseconds: 100));
      r.more(chunk);
    }
    expect(api.reports, [for (var i = 0; i <= 8; i++) i * 512 * 1024]);
    await r.service.dispose();
  });

  test('a stalled transfer goes silent, and so does a frame without bytes',
      () async {
    final r = await _Rig.open();
    r.first(size: 4 * mb, payload: 1000);
    r.clock = r.clock.add(const Duration(minutes: 1));
    await Future<void>.delayed(const Duration(milliseconds: 20));
    r.more(0);
    expect(api.reports, [1000]);
    r.more(1);
    expect(api.reports, [1000, 1001]);
    await r.service.dispose();
  });

  test('nothing is reported once the transfer ended', () async {
    final r = await _Rig.open();
    r.first(size: 2000, payload: 1000);
    r.more(1000);
    expect(api.reports, [1000, 2000]);
    r.clock = r.clock.add(const Duration(minutes: 1));
    r.more(1000);
    expect(api.reports, [1000, 2000]);

    // Discarded for running past its size.
    r.first(size: 2000, payload: 1000);
    r.clock = r.clock.add(const Duration(minutes: 1));
    r.more(1500);
    r.more(500);
    expect(api.reports, [1000, 2000, 1000]);
    await r.service.dispose();
  });
}

/// A service with one open data channel, whose frames and clock the test drives.
class _Rig {
  _Rig._();

  static Future<_Rig> open() async {
    final r = _Rig._();
    r.service = WebRtcService(
      localPeerId: 'a',
      iceServers: const {'iceServers': <Object>[]},
      newPeerConnection: (_) async => r._pc,
      now: () => r.clock,
    );
    await r.service.connectToPeer('b');
    return r;
  }

  late final WebRtcService service;
  final _pc = _FakePc();
  DateTime clock = DateTime.utc(2026, 12, 24, 12);
  int sent = 0;

  static final _id = ascii.encode('f1' * 32);

  void first({required int size, required int payload}) {
    sent = payload;
    _deliver([
      0x00,
      ..._id,
      ...(ByteData(8)..setUint64(0, size, Endian.little)).buffer.asUint8List(),
      ...Uint8List(payload),
    ]);
  }

  void more(int payload) {
    sent += payload;
    _deliver([0xFF, ..._id, ...Uint8List(payload)]);
  }

  void _deliver(List<int> frame) => _pc.channel!.onMessage!(
      RTCDataChannelMessage.fromBinary(Uint8List.fromList(frame)));
}

class _FakePc extends RTCPeerConnection {
  _FakeDc? channel;

  @override
  Future<RTCDataChannel> createDataChannel(
          String label, RTCDataChannelInit dataChannelDict) async =>
      channel = _FakeDc();

  @override
  Future<RTCSessionDescription> createOffer(
          [Map<String, dynamic>? constraints]) async =>
      RTCSessionDescription('v=0 offer', 'offer');

  @override
  Future<void> setLocalDescription(RTCSessionDescription description) async {}

  @override
  Future<void> close() async {}

  @override
  Future<void> dispose() async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _FakeDc extends RTCDataChannel {
  @override
  RTCDataChannelState? get state => RTCDataChannelState.RTCDataChannelOpen;

  @override
  String? get label => 'fake';

  @override
  Future<void> send(RTCDataChannelMessage message) async {}

  @override
  Future<void> close() async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Api implements RustLibApi {
  /// The byte counts Rust heard, in order.
  final reports = <int>[];

  @override
  Future<void> crateApiNetworkWebrtcTransferProgress(
          {required String transferId,
          required String senderPeerId,
          required BigInt bytesReceived,
          required BigInt totalBytes}) async =>
      reports.add(bytesReceived.toInt());

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}
