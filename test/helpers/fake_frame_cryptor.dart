import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';

/// Opens every voice, for tests of how loud one plays: the app opens one per
/// leg and plays nothing without a decryptor (`voice_opens_test.dart`).
class OpensEveryVoice extends FrameCryptorService {
  OpensEveryVoice({FrameCryptorFactory? factory})
      : super(factory: factory ?? FakeFrameCryptorFactory());

  @override
  bool opens(String peerId, String receiverId, {String kind = 'audio'}) => true;
}

/// The native side of SFrame, recording every call in order.
class FakeFrameCryptorFactory implements FrameCryptorFactory {
  /// Made inside a test, it fails that test if native would have crashed.
  FakeFrameCryptorFactory({List<String>? calls}) : calls = calls ?? [] {
    try {
      addTearDown(() {
        if (nativeTrackRule) {
          expect(nativeCrashes, isEmpty,
              reason: 'native crashes on a cryptor without a track');
        }
      });
    } on StateError {
      // Made outside a test body (setUpAll, a helper at load).
    }
  }

  final List<String> calls;
  final keys = FakeKeyProvider();
  KeyProviderOptions? options;
  int _made = 0;

  /// Every cryptor made, in order, so a test can drive its state.
  final made = <FakeFrameCryptor>[];

  /// Sender cryptors fail to create, as a stopped sender's do.
  bool failSenders = false;

  /// Sender cryptors for the senders it names fail to create.
  bool Function(RTCRtpSender sender)? failSender;

  /// Runs before a sender cryptor is made (a test holds one there).
  Future<void> Function(RTCRtpSender sender)? beforeSender;

  /// Receiver cryptors fail to create.
  bool failReceivers = false;

  /// Native reads the track's kind to make a cryptor and crashes the app on
  /// a sender or receiver without a track (`rtc_frame_cryptor_impl.cc`). With
  /// [nativeTrackRule] (on unless a rig turns it off) the fake records each
  /// such attempt in [nativeCrashes] and throws, and the test fails at its
  /// end, since the real app does not survive one.
  bool nativeTrackRule = true;
  final nativeCrashes = <String>[];

  /// Cryptors are made and then refuse to be switched on: native attached one
  /// that lets every frame through as it is.
  bool failEnable = false;

  /// Whether a live cryptor that is on was made on this very sender object.
  /// With no key in its slot it drops every frame (`encryptFrame`, m150).
  bool seals(RTCRtpSender sender) =>
      made.any((c) => identical(c.sender, sender) && !c.disposed && c.on);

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
    if (nativeTrackRule && sender.track == null) {
      nativeCrashes.add('sender ${sender.senderId}');
      throw StateError('native crash: a sender cryptor without a track');
    }
    await beforeSender?.call(sender);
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
    if (nativeTrackRule && receiver.track == null) {
      nativeCrashes.add('receiver ${receiver.receiverId}');
      throw StateError('native crash: a receiver cryptor without a track');
    }
    if (failReceivers) throw StateError('no receiver cryptor');
    return _keep(FakeFrameCryptor('rx${_made++}', participantId, calls)
      ..receiver = receiver);
  }

  FakeFrameCryptor _keep(FakeFrameCryptor c) {
    c.failEnable = failEnable;
    made.add(c);
    return c;
  }
}

class FakeKeyProvider implements KeyProvider {
  List<String> calls = [];
  final slots = <int, Uint8List>{};

  /// Native refuses every key.
  bool fail = false;

  @override
  String get id => 'keys';

  @override
  Future<void> setSharedKey({required Uint8List key, int index = 0}) async {
    if (fail) throw StateError('no key set');
    slots[index] = Uint8List.fromList(key);
    calls.add('setSharedKey:$index');
  }

  /// Whether its owner disposed it (the end of a cryptor service).
  bool disposed = false;

  @override
  Future<void> dispose() async {
    disposed = true;
    onDispose?.call();
  }

  /// Runs as it is disposed, so a test can act inside a teardown.
  void Function()? onDispose;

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

  /// Whether it is switched on; off, native passes frames on untouched.
  bool on = false;
  bool failEnable = false;

  /// Native refuses to move it to another key.
  bool stuck = false;

  /// The key slot it seals or opens with; null = never told one.
  int? slot;

  @override
  String get participantId => _participantId;

  @override
  Future<bool> setEnabled(bool enabled) async {
    if (enabled && failEnable) throw StateError('not switched on');
    on = enabled;
    calls.add('$name.setEnabled:$enabled');
    return true;
  }

  @override
  Future<bool> get enabled async => true;

  @override
  Future<bool> setKeyIndex(int index) async {
    if (stuck) throw StateError('no such cryptor');
    slot = index;
    calls.add('$name.setKeyIndex:$index');
    return true;
  }

  @override
  Future<int> get keyIndex async => slot ?? 0;

  @override
  Future<void> updateCodec(String codec) async {}

  @override
  Future<void> dispose() async {
    disposed = true;
    calls.add('$name.dispose');
  }
}

/// A sender carrying a [kind] track, as one native makes cryptors on.
class FakeRtpSender extends Fake implements RTCRtpSender {
  FakeRtpSender([this.senderId = 'tx', String kind = 'video'])
      : track = FakeMediaTrack('t-$senderId', kind);

  /// One listed with no track, as Windows lists beside a share's own sender.
  FakeRtpSender.trackless([this.senderId = 'tx']) : track = null;

  @override
  final String senderId;
  @override
  final MediaStreamTrack? track;
}

/// A receiver carrying a [kind] track.
class FakeRtpReceiver extends Fake implements RTCRtpReceiver {
  FakeRtpReceiver([this.receiverId = 'rx', String kind = 'video'])
      : track = FakeMediaTrack('t-$receiverId', kind);

  /// One listed with no track.
  FakeRtpReceiver.trackless([this.receiverId = 'rx']) : track = null;

  @override
  final String receiverId;
  @override
  final MediaStreamTrack? track;
}

class FakeMediaTrack extends Fake implements MediaStreamTrack {
  FakeMediaTrack(this.id, this.kind);
  @override
  final String id;
  @override
  final String kind;
}
