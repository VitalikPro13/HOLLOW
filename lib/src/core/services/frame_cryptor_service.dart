import 'dart:async';
import 'dart:math';
import 'dart:typed_data';

import 'package:flutter_webrtc/flutter_webrtc.dart';

import '../../rust/api/network.dart' as network_api;

void _fcLog(String msg) {
  network_api.logFromDart(message: msg);
}

/// What a [FrameCryptorService.rebindSender] or
/// [FrameCryptorService.rebindReceiver] left in place.
enum SframeBind {
  /// No key yet: nothing is bound, and both ends run untransformed (#27).
  unkeyed,

  /// The cryptor already sat on it.
  kept,

  /// A cryptor was made on it; none sat on another one.
  bound,

  /// A cryptor left another sender or receiver of the same (peer, kind) for it.
  moved,

  /// The native cryptor could not be made: nothing seals or opens it.
  failed,
}

/// The senders or receivers in [listed] a cryptor may be made on: those with
/// a track, one per native id. A connection may list one more than once (a
/// cryptor sits on the object it was made on), and Windows lists a trackless
/// sender beside a share's own. A trackless one sends nothing, and native
/// crashes making a cryptor on it (it reads the track's kind).
List<T> cryptorTargets<T>(List<T> listed, String Function(T) id,
    MediaStreamTrack? Function(T) track) {
  final seen = <String>{};
  return [
    for (final x in listed)
      if (track(x) != null && seen.add(id(x))) x
  ];
}

/// Whoever plays the sound a [FrameCryptorService] opens. Sealed sound that no
/// decryptor touches is played as noise, so it has to be silent by then.
abstract interface class SealedPlayback {
  /// The decryptor on [receiverId] is about to go, and `opens` already says so.
  /// It goes once this answers, or after a second.
  Future<void> onClosing(String receiverId);

  /// A decryptor sits on [receiverId] and is enabled.
  void onOpened(String receiverId);
}

/// Reusable service managing SFrame encryption for WebRTC audio and video,
/// wrapping flutter_webrtc's FrameCryptor and KeyProvider. One instance per
/// call session or voice channel session.
class FrameCryptorService {
  FrameCryptorService({
    FrameCryptorFactory? factory,
    this.staleKeyGrace = const Duration(seconds: 15),
  }) : _factory = factory ?? frameCryptorFactory;

  final FrameCryptorFactory _factory;

  /// The native side its cryptors come from.
  FrameCryptorFactory get factory => _factory;

  /// How long an earlier epoch's key keeps decrypting after a rotation: frames in
  /// flight, and members whose commit lands a moment later. After it, a device the
  /// rotation took out is not heard under the key it still holds.
  final Duration staleKeyGrace;

  KeyProvider? _keyProvider;

  /// Key-ring slots holding a real epoch key.
  final Set<int> _keyedSlots = {};

  final Set<Timer> _retireTimers = {};

  /// Sender-side frame cryptors, keyed "peerId:kind" where kind is 'audio' or
  /// 'video', so each track type has its own cryptor per peer.
  final Map<String, FrameCryptor> _senderCryptors = {};

  final Map<String, FrameCryptor> _receiverCryptors = {};

  /// The native sender or receiver id each cryptor is bound to, by the same keys.
  final Map<String, String> _bound = {};

  /// The sender or receiver object each cryptor was made on, by the same keys:
  /// libwebrtc names a new sender after its track, so a camera re-added on
  /// the same track gets the id of the sender it replaced (HOL-SEC-276).
  final Map<String, Object> _boundTo = {};

  final Map<String, SealedPlayback> _players = {};

  /// [player] plays what is opened under the name [peerId] from now on.
  void playsFor(String peerId, SealedPlayback player) =>
      _players[peerId] = player;

  /// [player] is done, unless another one took the name since.
  void stopsPlaying(String peerId, SealedPlayback player) {
    if (identical(_players[peerId], player)) _players.remove(peerId);
  }

  /// Whether an enabled decryptor of ours sits on [receiverId].
  bool opens(String peerId, String receiverId, {String kind = 'audio'}) =>
      _bound['rx:$peerId:$kind'] == receiverId;

  /// Serializes every mutation of the cryptor maps.
  ///
  /// [enableForReceiver] and [enableForSender] check their map, then `await`
  /// the native create, then insert: a check-then-act across a suspension
  /// point, so two callers arriving together BOTH pass the guard, BOTH create
  /// a native cryptor on the same receiver, and the map keeps only the second.
  /// The orphan stays attached natively and the two fight over the same frames.
  ///
  /// The heal ping fires two paths at once by design, so this is not
  /// hypothetical. Serializing rather than a smarter guard, because the real
  /// invariant is that a cryptor ladder (drop, re-create, set index) must not
  /// interleave with another ladder halfway through.
  Future<void> _mutations = Future<void>.value();

  /// Runs [op] after every previously queued mutation has finished.
  ///
  /// CRITICAL: never call this from inside another [_serialize] block. The
  /// public methods take the lock and delegate to `_*Unlocked` internals for
  /// exactly that reason; a nested acquisition would wait on itself forever.
  Future<T> _serialize<T>(Future<T> Function() op) {
    final result = _mutations.then((_) => op());
    // The chain must survive a failing op, or one thrown error wedges every
    // later cryptor change for the life of the call.
    _mutations = result.then((_) {}, onError: (Object _) {});
    return result;
  }

  /// Whether key material has been set. Enable paths gate on it: a cryptor is
  /// only useful once a key exists.
  bool _enabled = false;

  /// Current key index; new cryptors use it.
  int currentKeyIndex = 0;

  /// Fired on every cryptor state transition, in both directions. Drives the
  /// SFrame heal ladder: sustained MissingKey, DecryptionFailed or
  /// InternalError means the peer and we disagree on key material.
  void Function(String participantId, String kind, bool isReceiver,
      FrameCryptorState state)? onCryptorStateChanged;

  static bool isFailureState(FrameCryptorState state) =>
      state == FrameCryptorState.FrameCryptorStateMissingKey ||
      state == FrameCryptorState.FrameCryptorStateDecryptionFailed ||
      state == FrameCryptorState.FrameCryptorStateEncryptionFailed ||
      state == FrameCryptorState.FrameCryptorStateInternalError;

  /// Initializes the KeyProvider, once per session before enabling encryption.
  /// [sharedKey] true means all participants use the same key (server voice
  /// channels), false means per-participant keys (DM calls).
  Future<void> init({bool sharedKey = true}) async {
    final options = KeyProviderOptions(
      sharedKey: sharedKey,
      ratchetSalt: Uint8List.fromList('hollow-sframe-salt'.codeUnits),
      // Keys change by epoch index, never by ratchet; a ratchet window costs
      // every frame that fails to decrypt two PBKDF2 runs per step.
      ratchetWindowSize: 0,
      failureTolerance: -1, // unlimited
      keyRingSize: 16,
      discardFrameWhenCryptorNotReady: false,
    );
    _keyProvider = await _factory.createDefaultKeyProvider(options);
    _fcLog('[HOLLOW-SFRAME] KeyProvider initialized (sharedKey=$sharedKey)');
  }

  /// Sets the encryption key for a participant, or the shared key in
  /// sharedKey mode.
  Future<void> setKey(String participantId, int index, Uint8List key) async {
    if (_keyProvider == null) return;
    try {
      await _keyProvider!.setKey(
        participantId: participantId,
        index: index,
        key: key,
      );
      _enabled = true; // key material present — cryptors may be created
      _fcLog('[HOLLOW-SFRAME] Key set for $participantId at index $index (${key.length} bytes)');
    } finally {
      // Clear key material from memory.
      key.fillRange(0, key.length, 0);
    }
  }

  /// Sets a shared key, for server voice channels where all members share the
  /// MLS epoch key.
  Future<void> setSharedKey(int index, Uint8List key) async {
    if (_keyProvider == null) return;
    try {
      await _keyProvider!.setSharedKey(key: key, index: index);
      _enabled = true; // key material present — cryptors may be created
      _fcLog('[HOLLOW-SFRAME] Shared key set at index $index (${key.length} bytes)');
    } finally {
      // Clear key material from memory.
      key.fillRange(0, key.length, 0);
    }
  }

  /// Enables frame encryption for an RTP sender. [kind] distinguishes audio
  /// from video cryptors for the same peer.
  Future<void> enableForSender(String peerId, RTCRtpSender sender,
          {String kind = 'audio'}) =>
      _serialize(() => _enableForSenderUnlocked(peerId, sender, kind: kind));

  /// True when a cryptor of ours sits on [sender] for (peerId, kind) after it.
  Future<bool> _enableForSenderUnlocked(String peerId, RTCRtpSender sender,
      {String kind = 'audio'}) async {
    if (_keyProvider == null) return false;
    final key = '$peerId:$kind';
    if (_senderCryptors.containsKey(key)) {
      return identical(_boundTo['tx:$key'], sender);
    }

    try {
      final cryptor = await _factory.createFrameCryptorForRtpSender(
        participantId: peerId,
        sender: sender,
        algorithm: Algorithm.kAesGcm,
        keyProvider: _keyProvider!,
      );
      cryptor.onFrameCryptorStateChanged = (pid, state) {
        _fcLog('[HOLLOW-SFRAME] Sender $pid ($kind) state: $state');
        onCryptorStateChanged?.call(peerId, kind, false, state);
      };
      // A new cryptor starts on slot 0, which can hold an older epoch's key.
      await cryptor.setKeyIndex(currentKeyIndex);
      await cryptor.setEnabled(true);
      _senderCryptors[key] = cryptor;
      _bound['tx:$key'] = sender.senderId;
      _boundTo['tx:$key'] = sender;
      _enabled = true;
      _fcLog('[HOLLOW-SFRAME] Sender encryption enabled for $key');
      return true;
    } catch (e) {
      _fcLog('[HOLLOW-SFRAME] Failed to enable sender encryption for $key: $e');
      return false;
    }
  }

  /// Enables frame decryption for an RTP receiver. [kind] distinguishes audio
  /// from video cryptors for the same peer.
  Future<void> enableForReceiver(String peerId, RTCRtpReceiver receiver,
          {String kind = 'audio'}) =>
      _serialize(() => _enableForReceiverUnlocked(peerId, receiver, kind: kind));

  /// True when a decryptor of ours sits on [receiver] for (peerId, kind) after it.
  Future<bool> _enableForReceiverUnlocked(String peerId, RTCRtpReceiver receiver,
      {String kind = 'audio'}) async {
    if (_keyProvider == null) return false;
    final key = '$peerId:$kind';
    if (_receiverCryptors.containsKey(key)) {
      return identical(_boundTo['rx:$key'], receiver);
    }

    FrameCryptor? cryptor;
    try {
      cryptor = await _factory.createFrameCryptorForRtpReceiver(
        participantId: peerId,
        receiver: receiver,
        algorithm: Algorithm.kAesGcm,
        keyProvider: _keyProvider!,
      );
      cryptor.onFrameCryptorStateChanged = (pid, state) {
        _fcLog('[HOLLOW-SFRAME] Receiver $pid ($kind) state: $state');
        onCryptorStateChanged?.call(peerId, kind, true, state);
      };
      await cryptor.setKeyIndex(currentKeyIndex);
      await cryptor.setEnabled(true);
      _receiverCryptors[key] = cryptor;
      _bound['rx:$key'] = receiver.receiverId;
      _boundTo['rx:$key'] = receiver;
      _players[peerId]?.onOpened(receiver.receiverId);
      _fcLog('[HOLLOW-SFRAME] Receiver decryption enabled for $key');
      return true;
    } catch (e) {
      _fcLog('[HOLLOW-SFRAME] Failed to enable receiver decryption for $key: $e');
      // Else it stays attached natively, one more for every retry.
      try {
        await cryptor?.dispose();
      } catch (_) {}
      return false;
    }
  }

  /// Rotates the encryption key, on an MLS epoch change. The slot it leaves
  /// stops decrypting after [staleKeyGrace].
  Future<void> rotateKey(int newIndex, Uint8List newKey) =>
      _serialize(() async {
        if (_keyProvider == null) return;
        final previous = currentKeyIndex;
        currentKeyIndex = newIndex;
        try {
          await _keyProvider!.setSharedKey(key: newKey, index: newIndex);
        } catch (_) {
          // The slot may be empty or retired: a cryptor made on it now would
          // seal for nobody.
          currentKeyIndex = previous;
          rethrow;
        }
        _keyedSlots.add(newIndex);
        // CRITICAL: key material present means cryptors may be created. This
        // flag was historically only set in enableForSender while every VC
        // enable path guards on it, so voice-channel SFrame never engaged until
        // a screen share flipped it on ONE side, and the first epoch change then
        // made that side encrypt while the other had no decryptor (issue #27).
        _enabled = true;
        for (final cryptor in [
          ..._senderCryptors.values,
          ..._receiverCryptors.values,
        ]) {
          // One that will not move must not keep the others on the old key,
          // nor that key from retiring.
          try {
            await cryptor.setKeyIndex(newIndex);
          } catch (e) {
            _fcLog('[HOLLOW-SFRAME] A cryptor stayed on its old key: $e');
          }
        }
        if (previous != newIndex && _keyedSlots.contains(previous)) {
          late final Timer timer;
          timer = Timer(staleKeyGrace, () {
            _retireTimers.remove(timer);
            unawaited(_retireSlot(previous));
          });
          _retireTimers.add(timer);
        }
        _fcLog('[HOLLOW-SFRAME] Key rotated to index $newIndex');
      });

  /// Overwrites [slot] with a random key unless the epochs came back to it. The
  /// provider has no way to empty a slot, and an empty one would report
  /// MissingKey into the heal ladder for every frame of a removed device.
  Future<void> _retireSlot(int slot) => _serialize(() async {
        if (_keyProvider == null || slot == currentKeyIndex) return;
        if (!_keyedSlots.remove(slot)) return;
        final rng = Random.secure();
        final junk =
            Uint8List.fromList(List<int>.generate(32, (_) => rng.nextInt(256)));
        try {
          await _keyProvider!.setSharedKey(key: junk, index: slot);
          _fcLog('[HOLLOW-SFRAME] Retired key slot $slot');
        } catch (e) {
          _fcLog('[HOLLOW-SFRAME] Failed to retire key slot $slot: $e');
        }
      });

  /// Disposes the SENDER cryptor for (peerId, kind) so a REPLACEMENT RTP
  /// sender can be re-enabled. Without this, [enableForSender], idempotent per
  /// key, silently keeps the cryptor bound to the removed sender and the new
  /// track goes out undecryptable.
  Future<void> disableSender(String peerId, {String kind = 'audio'}) =>
      _serialize(() => _disableSenderUnlocked(peerId, kind: kind));

  Future<void> _disableSenderUnlocked(String peerId,
      {String kind = 'audio'}) async {
    final key = '$peerId:$kind';
    final sender = _senderCryptors.remove(key);
    _bound.remove('tx:$key');
    _boundTo.remove('tx:$key');
    if (sender == null) return;
    try {
      await sender.setEnabled(false);
      await sender.dispose();
      _fcLog('[HOLLOW-SFRAME] Sender cryptor dropped for $key (device switch)');
    } catch (e) {
      _fcLog('[HOLLOW-SFRAME] Failed to drop sender cryptor for $key: $e');
    }
  }

  /// Disposes the RECEIVER cryptor for (peerId, kind), the mirror of
  /// [disableSender]. A remote mid-call device switch lands as a NEW inbound
  /// transceiver, and without dropping the old cryptor [enableForReceiver]
  /// skips the new receiver and the fresh track plays as ciphertext.
  Future<void> disableReceiver(String peerId, {String kind = 'audio'}) =>
      _serialize(() => _disableReceiverUnlocked(peerId, kind: kind));

  Future<void> _disableReceiverUnlocked(String peerId,
      {String kind = 'audio'}) async {
    final key = '$peerId:$kind';
    final receiver = _receiverCryptors.remove(key);
    final receiverId = _bound.remove('rx:$key');
    _boundTo.remove('rx:$key');
    if (receiver == null) return;
    final player = _players[peerId];
    if (player != null && receiverId != null) {
      try {
        await player
            .onClosing(receiverId)
            .timeout(const Duration(seconds: 1));
      } catch (e) {
        _fcLog('[HOLLOW-SFRAME] $key was not silenced before its cryptor '
            'went: $e');
      }
    }
    try {
      await receiver.setEnabled(false);
      await receiver.dispose();
      _fcLog('[HOLLOW-SFRAME] Receiver cryptor dropped for $key (rebind)');
    } catch (e) {
      _fcLog('[HOLLOW-SFRAME] Failed to drop receiver cryptor for $key: $e');
    }
  }

  /// Sets the key index on all cryptors for one peer, such as newly created
  /// screen-share cryptors.
  Future<void> setKeyIndexForPeer(String peerId, int index) =>
      _serialize(() => _setKeyIndexForPeerUnlocked(peerId, index));

  Future<void> _setKeyIndexForPeerUnlocked(String peerId, int index) async {
    for (final entry in _senderCryptors.entries) {
      if (entry.key.startsWith('$peerId:')) {
        await entry.value.setKeyIndex(index);
      }
    }
    for (final entry in _receiverCryptors.entries) {
      if (entry.key.startsWith('$peerId:')) {
        await entry.value.setKeyIndex(index);
      }
    }
  }

  /// Re-binds BOTH directions for one peer as a single atomic ladder, for a
  /// transport rebuilt underneath us by an ICE restart: the cryptors are
  /// idempotent per (peer, kind), so a plain re-enable is a no-op on a stale
  /// binding and the old one has to be dropped first.
  ///
  /// One lock for the whole ladder, not one per step: taking it five times
  /// would let the heal ping or a mic switch interleave between the drop and
  /// the re-create, leaving a receiver with two competing cryptors or none.
  Future<void> reassert({
    required String peerId,
    RTCRtpSender? sender,
    RTCRtpReceiver? receiver,
    String kind = 'audio',
    int keyIndex = 0,
  }) =>
      _serialize(() async {
        await _disableSenderUnlocked(peerId, kind: kind);
        await _disableReceiverUnlocked(peerId, kind: kind);
        if (sender != null) {
          await _enableForSenderUnlocked(peerId, sender, kind: kind);
        }
        if (receiver != null) {
          await _enableForReceiverUnlocked(peerId, receiver, kind: kind);
        }
        // A freshly created cryptor defaults to index 0. DM calls do use 0,
        // but stating it is the rule everywhere else
        // (`feedback_sframe_key_index`), and a silent MissingKey is the
        // failure this whole method exists to stop.
        await _setKeyIndexForPeerUnlocked(peerId, keyIndex);
        _fcLog('[HOLLOW-SFRAME] Re-asserted $peerId:$kind '
            '(sender=${sender != null} receiver=${receiver != null})');
      });

  /// Moves the (peerId, kind) sender cryptor onto [sender], a track's NEW sender
  /// (every camera enable and device switch adds one), on the current slot. One
  /// ladder under one lock; nothing is created before a key exists. [fresh]: the
  /// caller just added [sender] (`addTrack`), so an equal id proves nothing and
  /// the cryptor is made again unless it was made on this very object.
  Future<SframeBind> rebindSender(String peerId, RTCRtpSender sender,
          {required String kind, bool fresh = false}) =>
      _serialize(() async {
        if (!_enabled) return SframeBind.unkeyed;
        final key = '$peerId:$kind';
        final held = _senderCryptors.containsKey(key);
        if (held && identical(_boundTo['tx:$key'], sender)) {
          return SframeBind.kept;
        }
        if (held && !fresh && _bound['tx:$key'] == sender.senderId) {
          return SframeBind.kept;
        }
        await _disableSenderUnlocked(peerId, kind: kind);
        if (!await _enableForSenderUnlocked(peerId, sender, kind: kind)) {
          return SframeBind.failed;
        }
        return held ? SframeBind.moved : SframeBind.bound;
      });

  /// Whether a cryptor of ours was made on this [sender] object for [peerId]'s
  /// [kind] and still is; a wrapper listed again (`getSenders`) is not it.
  bool encrypts(String peerId, RTCRtpSender sender, {required String kind}) =>
      _senderCryptors.containsKey('$peerId:$kind') &&
      identical(_boundTo['tx:$peerId:$kind'], sender);

  /// The kinds [peerId]'s senders go out sealed under now.
  Set<String> sealedKinds(String peerId) => {
        for (final key in _senderCryptors.keys)
          if (key.startsWith('$peerId:')) key.substring(peerId.length + 1),
      };

  /// The receiver id the (peerId, kind) decryptor sits on now.
  String? boundReceiver(String peerId, {String kind = 'audio'}) =>
      _bound['rx:$peerId:$kind'];

  /// The receiving mirror of [rebindSender], for a NEW inbound transceiver.
  /// [fresh] makes the decryptor again on a receiver it already sits on.
  Future<SframeBind> rebindReceiver(String peerId, RTCRtpReceiver receiver,
          {required String kind, bool fresh = false}) =>
      _serialize(() async {
        if (!_enabled) return SframeBind.unkeyed;
        final key = '$peerId:$kind';
        final held = _receiverCryptors.containsKey(key);
        if (held && !fresh && identical(_boundTo['rx:$key'], receiver)) {
          return SframeBind.kept;
        }
        if (held && !fresh && _bound['rx:$key'] == receiver.receiverId) {
          return SframeBind.kept;
        }
        await _disableReceiverUnlocked(peerId, kind: kind);
        if (!await _enableForReceiverUnlocked(peerId, receiver, kind: kind)) {
          return SframeBind.failed;
        }
        return held ? SframeBind.moved : SframeBind.bound;
      });

  /// Whether a decryptor of ours was made on this [receiver] object for
  /// [peerId]'s [kind] and still is.
  bool decrypts(String peerId, RTCRtpReceiver receiver,
          {required String kind}) =>
      _receiverCryptors.containsKey('$peerId:$kind') &&
      identical(_boundTo['rx:$peerId:$kind'], receiver);

  /// Disables and cleans up every cryptor for one peer: audio, video, screen
  /// share and the audio it forwards for others.
  Future<void> disableForPeer(String peerId) => _serialize(() async {
        await _disableSendersUnlocked(peerId);
        await _disableReceiversUnlocked(peerId);
      });

  /// Disables every SENDER cryptor for [peerId], any kind; its receivers stay.
  /// A share leg going one way names the peer the same as one coming back
  /// (`screen:<peer>`), so closing one must never touch the other (#194).
  Future<void> disableSendersFor(String peerId) =>
      _serialize(() => _disableSendersUnlocked(peerId));

  /// The receiving mirror of [disableSendersFor].
  Future<void> disableReceiversFor(String peerId) =>
      _serialize(() => _disableReceiversUnlocked(peerId));

  Future<void> _disableSendersUnlocked(String peerId) async {
    final prefix = '$peerId:';
    for (final key in _senderCryptors.keys
        .where((k) => k.startsWith(prefix))
        .toList()) {
      await _disableSenderUnlocked(peerId, kind: key.substring(prefix.length));
    }
  }

  Future<void> _disableReceiversUnlocked(String peerId) async {
    final prefix = '$peerId:';
    for (final key in _receiverCryptors.keys
        .where((k) => k.startsWith(prefix))
        .toList()) {
      await _disableReceiverUnlocked(peerId,
          kind: key.substring(prefix.length));
    }
  }

  /// Drops the (peerId, kind) cryptors in both directions.
  Future<void> disableKind(String peerId, String kind) => _serialize(() async {
        await _disableSenderUnlocked(peerId, kind: kind);
        await _disableReceiverUnlocked(peerId, kind: kind);
      });

  bool get isEnabled => _enabled;

  Future<void> dispose() async {
    for (final timer in _retireTimers) {
      timer.cancel();
    }
    _retireTimers.clear();
    _keyedSlots.clear();
    for (final cryptor in _senderCryptors.values) {
      try { await cryptor.setEnabled(false); } catch (_) {}
      try { await cryptor.dispose(); } catch (_) {}
    }
    _senderCryptors.clear();
    for (final cryptor in _receiverCryptors.values) {
      try { await cryptor.setEnabled(false); } catch (_) {}
      try { await cryptor.dispose(); } catch (_) {}
    }
    _receiverCryptors.clear();
    _players.clear();
    _bound.clear();
    _boundTo.clear();
    try { await _keyProvider?.dispose(); } catch (_) {}
    _keyProvider = null;
    _enabled = false;
    _fcLog('[HOLLOW-SFRAME] Disposed');
  }
}
