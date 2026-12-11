import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';

/// The native side of SFrame, recording every call in order.
class FakeFrameCryptorFactory implements FrameCryptorFactory {
  final calls = <String>[];
  final keys = FakeKeyProvider();
  KeyProviderOptions? options;
  int _made = 0;

  /// Every cryptor made, in order, so a test can drive its state.
  final made = <FakeFrameCryptor>[];

  /// Sender cryptors fail to create, as a stopped sender's do.
  bool failSenders = false;

  /// Sender cryptors for the senders it names fail to create.
  bool Function(RTCRtpSender sender)? failSender;

  /// Receiver cryptors fail to create.
  bool failReceivers = false;

  /// Whether a live cryptor was made on this very sender object.
  bool seals(RTCRtpSender sender) =>
      made.any((c) => identical(c.sender, sender) && !c.disposed);

  /// Whether a live decryptor was made on this very receiver object.
  bool opens(RTCRtpReceiver receiver) =>
      made.any((c) => identical(c.receiver, receiver) && !c.disposed);

  @override
  Future<KeyProvider> createDefaultKeyProvider(KeyProviderOptions options) async {
    this.options = options;
    keys.calls = calls;
    return keys;
  }

  @override
  Future<FrameCryptor> createFrameCryptorForRtpSender({
    required String participantId,
    required RTCRtpSender sender,
    required Algorithm algorithm,
    required KeyProvider keyProvider,
  }) async {
    if (failSenders || (failSender?.call(sender) ?? false)) {
      throw StateError('no sender cryptor');
    }
    return _keep(FakeFrameCryptor('tx${_made++}', participantId, calls)
      ..sender = sender);
  }

  @override
  Future<FrameCryptor> createFrameCryptorForRtpReceiver({
    required String participantId,
    required RTCRtpReceiver receiver,
    required Algorithm algorithm,
    required KeyProvider keyProvider,
  }) async {
    if (failReceivers) throw StateError('no receiver cryptor');
    return _keep(FakeFrameCryptor('rx${_made++}', participantId, calls)
      ..receiver = receiver);
  }

  FakeFrameCryptor _keep(FakeFrameCryptor c) {
    made.add(c);
    return c;
  }
}

class FakeKeyProvider implements KeyProvider {
  List<String> calls = [];
  final slots = <int, Uint8List>{};

  @override
  String get id => 'keys';

  @override
  Future<void> setSharedKey({required Uint8List key, int index = 0}) async {
    slots[index] = Uint8List.fromList(key);
    calls.add('setSharedKey:$index');
  }

  /// Whether its owner disposed it (the end of a cryptor service).
  bool disposed = false;

  @override
  Future<void> dispose() async => disposed = true;

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class FakeFrameCryptor extends FrameCryptor {
  FakeFrameCryptor(this.name, this._participantId, this.calls);
  final String name;
  final String _participantId;
  final List<String> calls;

  /// What native attached it to.
  RTCRtpSender? sender;
  RTCRtpReceiver? receiver;
  bool disposed = false;

  @override
  String get participantId => _participantId;

  @override
  Future<bool> setEnabled(bool enabled) async {
    calls.add('$name.setEnabled:$enabled');
    return true;
  }

  @override
  Future<bool> get enabled async => true;

  @override
  Future<bool> setKeyIndex(int index) async {
    calls.add('$name.setKeyIndex:$index');
    return true;
  }

  @override
  Future<int> get keyIndex async => 0;

  @override
  Future<void> updateCodec(String codec) async {}

  @override
  Future<void> dispose() async {
    disposed = true;
    calls.add('$name.dispose');
  }
}

class FakeRtpSender extends Fake implements RTCRtpSender {
  FakeRtpSender([this.senderId = 'tx']);
  @override
  final String senderId;
}

class FakeRtpReceiver extends Fake implements RTCRtpReceiver {
  FakeRtpReceiver([this.receiverId = 'rx']);
  @override
  final String receiverId;
}
